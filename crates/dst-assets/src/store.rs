//! Unified cross-platform `AssetStore` virtual filesystem, catalog indexer, extractor, and renderer.

mod catalog;
mod index;
mod render;

pub use catalog::{AssetCatalog, CatalogEntry, CatalogKind};
pub(crate) use index::read_dir_bounded;
pub use render::{RenderOptions, RenderVariant};

use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

use once_cell::sync::OnceCell;
use serde::{Deserialize, Serialize};

use crate::{
    BitmapFormat, Error, Result, RgbaImage,
    atlas::{AtlasMatch, parse_atlas_source},
    encode_bitmap,
    io::{
        MAX_ENTRY_BYTES, MAX_EXTRACT_TOTAL_BYTES, MAX_ZIP_BYTES, MAX_ZIP_ENTRIES,
        check_case_collisions, check_output, glob_match, normalize_logical_path, open_zip_file,
        read_bounded_file, read_zip_entry, safe_join, write_atomic,
    },
    ktex::{KtexDecodeOptions, decode_atlas_texture, decode_ktex},
    lua_meta::{LoadingScreen, LootTable, Recipe, ScrapbookEntry, Skin, TechTree},
};

use index::{
    Fingerprint, SourceLayout, compute_fingerprint, detect_directory_layout,
    find_nearby_version_txt, index_loose_dir, index_zip_bundle, read_version_text,
};
use render::AnimBankIndex;

const MAIN_LUA_PATH: &str = "scripts/main.lua";
const CONSTANTS_PATH: &str = "scripts/constants.lua";
const TUNING_PATH: &str = "scripts/tuning.lua";
const RECIPES_PATH: &str = "scripts/recipes.lua";
const SCRAPBOOK_PATH: &str = "scripts/screens/redux/scrapbookdata.lua";
const MISC_ITEMS_PATH: &str = "scripts/misc_items.lua";
const SKIN_PREFABS_PATH: &str = "scripts/prefabs/skinprefabs.lua";
const CLOTHING_PATH: &str = "scripts/clothing.lua";
const BEEFALO_CLOTHING_PATH: &str = "scripts/beefalo_clothing.lua";
const CHINESE_S_PO_PATH: &str = "scripts/languages/chinese_s.po";
const CHINESE_T_PO_PATH: &str = "scripts/languages/chinese_t.po";
const STRINGS_POT_PATH: &str = "scripts/languages/strings.pot";

const WATCHED_METADATA_PATHS: &[&str] = &[
    MAIN_LUA_PATH,
    CONSTANTS_PATH,
    TUNING_PATH,
    RECIPES_PATH,
    SCRAPBOOK_PATH,
    MISC_ITEMS_PATH,
    SKIN_PREFABS_PATH,
    CLOTHING_PATH,
    BEEFALO_CLOTHING_PATH,
    CHINESE_S_PO_PATH,
    CHINESE_T_PO_PATH,
    STRINGS_POT_PATH,
];

type BundlePool<'a> = HashMap<&'a Path, zip::ZipArchive<fs::File>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    InstallRoot,
    DataDir,
    BundlesDir,
    ScriptsDir,
    ZipFile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AssetOrigin {
    Loose { path: PathBuf },
    Bundle { bundle: PathBuf, entry: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    pub logical_path: String,
    pub size: u64,
    pub compressed_size: Option<u64>,
    pub origin: AssetOrigin,
}

impl AssetEntry {
    fn read<'a>(&'a self, bundles: &mut BundlePool<'a>) -> Result<Vec<u8>> {
        // An indexed file disappearing is a read failure, not a missing optional asset.
        self.origin.read(bundles).map_err(|error| match error {
            Error::NotFound(_) => std::io::Error::new(std::io::ErrorKind::NotFound, error).into(),
            error => error,
        })
    }
}

impl AssetOrigin {
    fn read<'a>(&'a self, bundles: &mut BundlePool<'a>) -> Result<Vec<u8>> {
        use std::collections::hash_map::Entry;
        match self {
            AssetOrigin::Loose { path } => read_bounded_file(path, MAX_ENTRY_BYTES),
            AssetOrigin::Bundle { bundle, entry } => {
                let archive = match bundles.entry(bundle) {
                    Entry::Occupied(slot) => slot.into_mut(),
                    Entry::Vacant(slot) => {
                        slot.insert(open_zip_file(bundle, MAX_ZIP_BYTES, MAX_ZIP_ENTRIES)?)
                    }
                };
                read_zip_entry(archive, entry, MAX_ENTRY_BYTES)
            }
        }
    }
}

/// Process one file at a time, reusing each bundle's open ZIP directory.
pub(crate) fn visit_entries<'a>(
    entries: impl IntoIterator<Item = &'a AssetEntry>,
    limit: u64,
    mut visit: impl FnMut(&'a str, Vec<u8>) -> Result<()>,
) -> Result<()> {
    let mut bundles = BundlePool::new();
    let mut total = 0;
    for entry in entries {
        let raw = entry.read(&mut bundles)?;
        total += raw.len() as u64;
        if total > limit {
            return Err(Error::limit("total read bytes", limit, total));
        }
        visit(&entry.logical_path, raw)?;
    }
    Ok(())
}

pub(crate) fn check_outputs<'a>(
    dest: &Path,
    paths: impl Iterator<Item = &'a str> + Clone,
    overwrite: bool,
) -> Result<()> {
    check_case_collisions(paths.clone())?;
    for path in paths {
        check_output(&safe_join(dest, path)?, overwrite)?;
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoreInfo {
    pub kind: SourceKind,
    pub root: PathBuf,
    pub data_dir: Option<PathBuf>,
    pub build_version: Option<String>,
    pub bundle_count: usize,
    pub file_count: usize,
    pub loose_file_count: usize,
    pub bundle_file_count: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListFilter {
    pub prefix: Option<String>,
    pub glob: Option<String>,
    pub extension: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractOptions {
    pub filter: ListFilter,
    pub overwrite: bool,
    pub convert_tex: bool,
    pub slice_atlases: bool,
    /// Output format for converted textures and sliced sprites.
    pub format: BitmapFormat,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractReport {
    pub files_written: usize,
    pub total_bytes: u64,
    pub tex_converted: usize,
    pub sprites_sliced: usize,
}

impl ExtractReport {
    fn write(&mut self, path: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
        self.total_bytes += bytes.len() as u64;
        if self.total_bytes > MAX_EXTRACT_TOTAL_BYTES {
            return Err(Error::limit(
                "extract total bytes",
                MAX_EXTRACT_TOTAL_BYTES,
                self.total_bytes,
            ));
        }
        write_atomic(path, bytes, overwrite)?;
        self.files_written += 1;
        Ok(())
    }
}

#[derive(Default)]
struct StoreCaches {
    catalog: OnceCell<AssetCatalog>,
    atlas_index: OnceCell<HashMap<String, Vec<AtlasMatch>>>,
    anim_bank: OnceLock<AnimBankIndex>,
    scrapbook: OnceCell<Option<BTreeMap<String, ScrapbookEntry>>>,
    characters: OnceCell<Option<Vec<String>>>,
    loading_screens: OnceCell<Option<BTreeMap<String, LoadingScreen>>>,
    recipes: OnceCell<Option<BTreeMap<String, Recipe>>>,
    tech_tree: OnceCell<Option<TechTree>>,
    loot_tables: OnceCell<Option<BTreeMap<String, LootTable>>>,
    skins: OnceCell<Option<BTreeMap<String, Skin>>>,
}

/// Unified read-only handle over any DST installation, `data/`, `databundles/`, `scripts/`, or `.zip`.
pub struct AssetStore {
    kind: SourceKind,
    root: PathBuf,
    data_dir: Option<PathBuf>,
    bundles_dir: Option<PathBuf>,
    version_file: Option<PathBuf>,
    build_version: Option<String>,
    bundles: Vec<PathBuf>,
    watched_loose: Vec<PathBuf>,
    entries: BTreeMap<String, AssetEntry>,
    fingerprint: Fingerprint,
    caches: StoreCaches,
}

fn optional<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::NotFound(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

fn cached_optional<T>(
    slot: &OnceCell<Option<T>>,
    load: impl FnOnce() -> Result<T>,
) -> Result<Option<&T>> {
    slot.get_or_try_init(|| optional(load()))
        .map(Option::as_ref)
}

fn ends_with_ci(text: &str, suffix: &str) -> bool {
    text.len() >= suffix.len()
        && text
            .get(text.len() - suffix.len()..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

impl AssetStore {
    /// Open any DST asset source path, auto-detecting its layout cross-platform.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let input = path.as_ref();
        let meta = fs::metadata(input).map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Error::not_found(input.display().to_string())
            } else {
                Error::Io(err)
            }
        })?;
        let root = input.canonicalize().unwrap_or_else(|_| input.to_path_buf());

        let SourceLayout {
            kind,
            data_dir,
            bundles_dir,
            version_file,
            bundles,
            loose_roots,
        } = if meta.is_file() {
            if !root
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
            {
                return Err(Error::invalid_path(format!(
                    "expected a directory or .zip archive: {}",
                    root.display()
                )));
            }
            SourceLayout {
                kind: SourceKind::ZipFile,
                data_dir: None,
                bundles_dir: None,
                version_file: find_nearby_version_txt(&root),
                bundles: vec![root.clone()],
                loose_roots: Vec::new(),
            }
        } else if meta.is_dir() {
            detect_directory_layout(&root)?
        } else {
            return Err(Error::invalid_path(format!(
                "unsupported asset source: {}",
                root.display()
            )));
        };

        let build_version = read_version_text(version_file.as_deref());
        let mut entries = BTreeMap::new();

        // Index bundles first so loose files in `data/` always override bundles (matching DST VFS).
        for bundle in &bundles {
            index_zip_bundle(bundle, &mut entries)?;
        }
        let mut watched_loose = Vec::new();
        for (dir, prefix) in &loose_roots {
            index_loose_dir(dir, prefix, 0, &mut entries, &mut watched_loose)?;
        }
        for key in WATCHED_METADATA_PATHS {
            if let Some(AssetEntry {
                origin: AssetOrigin::Loose { path },
                ..
            }) = entries.get(*key)
            {
                watched_loose.push(path.clone());
            }
        }

        let fingerprint = compute_fingerprint(
            version_file.as_deref(),
            bundles_dir.as_deref(),
            &bundles,
            &watched_loose,
            &build_version,
        );
        Ok(Self {
            kind,
            root,
            data_dir,
            bundles_dir,
            version_file,
            build_version,
            bundles,
            watched_loose,
            entries,
            fingerprint,
            caches: StoreCaches::default(),
        })
    }

    pub fn info(&self) -> StoreInfo {
        let mut loose_file_count = 0usize;
        let mut bundle_file_count = 0usize;
        for entry in self.entries.values() {
            match entry.origin {
                AssetOrigin::Loose { .. } => loose_file_count += 1,
                AssetOrigin::Bundle { .. } => bundle_file_count += 1,
            }
        }
        StoreInfo {
            kind: self.kind,
            root: self.root.clone(),
            data_dir: self.data_dir.clone(),
            build_version: self.build_version.clone(),
            bundle_count: self.bundles.len(),
            file_count: self.entries.len(),
            loose_file_count,
            bundle_file_count,
        }
    }

    pub fn build_version(&self) -> Option<&str> {
        self.build_version.as_deref()
    }

    /// Check the version, bundles, loose directories and selected metadata files for changes since `open()`.
    pub fn is_stale(&self) -> bool {
        let current_version = read_version_text(self.version_file.as_deref());
        compute_fingerprint(
            self.version_file.as_deref(),
            self.bundles_dir.as_deref(),
            &self.bundles,
            &self.watched_loose,
            &current_version,
        ) != self.fingerprint
    }

    pub fn contains(&self, logical_path: &str) -> bool {
        self.entry(logical_path).is_some()
    }

    pub fn entry(&self, logical_path: &str) -> Option<&AssetEntry> {
        let path = normalize_logical_path(logical_path).ok()?;
        self.entries.get(&path.to_ascii_lowercase())
    }

    // Explicit data/ references are rooted. Otherwise prefer the XML directory
    // before trying a path relative to the asset root.
    fn atlas_texture_path(&self, xml: &str, texture: &str) -> String {
        if let Some(path) = texture.strip_prefix("data/") {
            return path.to_owned();
        }
        if let Some((dir, _)) = xml.rsplit_once('/') {
            let relative = format!("{dir}/{texture}");
            if !texture.contains('/') || self.contains(&relative) {
                return relative;
            }
        }
        texture.to_owned()
    }

    pub fn list(&self, filter: &ListFilter) -> Vec<AssetEntry> {
        self.matching(filter).cloned().collect()
    }

    pub(crate) fn matching<'a>(
        &'a self,
        filter: &'a ListFilter,
    ) -> impl Iterator<Item = &'a AssetEntry> {
        let prefix = filter
            .prefix
            .as_deref()
            .unwrap_or("")
            .trim_start_matches("./")
            .to_ascii_lowercase();
        let ext = filter
            .extension
            .as_deref()
            .map(|e| format!(".{}", e.trim_start_matches('.').to_ascii_lowercase()));
        self.entries
            .iter()
            .filter(move |(path, _)| {
                path.starts_with(&prefix)
                    && ext.as_ref().is_none_or(|ext| path.ends_with(ext))
                    && filter
                        .glob
                        .as_ref()
                        .is_none_or(|glob| glob_match(glob, path))
            })
            .map(|(_, entry)| entry)
            .take(filter.limit.unwrap_or(usize::MAX))
    }

    fn read_with<'a>(
        &'a self,
        bundles: &mut BundlePool<'a>,
        logical_path: &str,
    ) -> Result<Vec<u8>> {
        self.entry(logical_path)
            .ok_or_else(|| Error::not_found(logical_path))?
            .read(bundles)
    }

    fn read_text_with<'a>(
        &'a self,
        bundles: &mut BundlePool<'a>,
        logical_path: &str,
    ) -> Result<String> {
        let raw = self.read_with(bundles, logical_path)?;
        String::from_utf8(raw).map_err(|_| {
            Error::invalid_format(format!("asset {logical_path:?} is not valid UTF-8"))
        })
    }

    pub fn read(&self, logical_path: &str) -> Result<Vec<u8>> {
        self.read_with(&mut BundlePool::new(), logical_path)
    }

    pub fn read_text(&self, logical_path: &str) -> Result<String> {
        self.read_text_with(&mut BundlePool::new(), logical_path)
    }

    /// Extract filtered entries to `dest`, optionally converting textures and slicing XML atlases.
    pub fn extract(&self, dest: impl AsRef<Path>, opts: &ExtractOptions) -> Result<ExtractReport> {
        let dest = dest.as_ref();
        let mut selected = Vec::new();
        let mut xml = Vec::new();
        let mut outputs = Vec::new();
        let mut converted = HashMap::new();
        let extension = opts.format.extension();
        let mut declared = 0u64;
        for entry in self.matching(&opts.filter) {
            declared = declared.saturating_add(entry.size);
            if declared > MAX_EXTRACT_TOTAL_BYTES {
                return Err(Error::limit(
                    "extract total bytes",
                    MAX_EXTRACT_TOTAL_BYTES,
                    declared,
                ));
            }
            let logical = entry.logical_path.as_str();
            if opts.convert_tex && ends_with_ci(logical, ".tex") {
                let bitmap = format!("{}.{extension}", &logical[..logical.len() - 4]);
                converted.insert(logical, bitmap.clone());
                outputs.push(bitmap);
            } else {
                outputs.push(logical.to_owned());
            }
            if (opts.slice_atlases || opts.convert_tex) && ends_with_ci(logical, ".xml") {
                xml.push(entry);
            } else {
                selected.push(entry);
            }
        }
        if outputs.is_empty() {
            return Err(Error::not_found("no assets matched extract filter"));
        }

        // Resolve references and all generated paths before writing the first file.
        let mut documents = Vec::new();
        let mut slices = BTreeMap::<_, Vec<_>>::new();
        visit_entries(xml, catalog::MAX_ATLAS_INDEX_BYTES, |logical, mut raw| {
            if let Some((atlas, filename)) = parse_atlas_source(&raw)? {
                let texture_path = self.atlas_texture_path(logical, &atlas.texture);
                let texture = self.entry(&texture_path);
                if let Some(bitmap) =
                    texture.and_then(|entry| converted.get(entry.logical_path.as_str()))
                {
                    let path = if atlas.texture.starts_with("data/") {
                        format!("data/{bitmap}")
                    } else {
                        // The indexed entry can differ in case from the XML.
                        let base = texture_path.len() - atlas.texture.len();
                        bitmap[base..].to_owned()
                    };
                    raw.splice(filename, quick_xml::escape::escape(&path).bytes());
                }
                if opts.slice_atlases && !atlas.elements.is_empty() {
                    let texture = texture.ok_or_else(|| Error::not_found(texture_path))?;
                    let base = &logical[..logical.len() - 4];
                    let start = outputs.len();
                    outputs.extend(
                        atlas
                            .sprite_filenames(opts.format)?
                            .into_iter()
                            .map(|file| format!("{base}/{file}")),
                    );
                    slices
                        .entry(texture.logical_path.as_str())
                        .or_default()
                        .extend(atlas.elements.into_iter().zip(start..outputs.len()));
                }
            }
            documents.push((logical, raw));
            Ok(())
        })?;
        check_outputs(dest, outputs.iter().map(String::as_str), opts.overwrite)?;

        let mut report = ExtractReport::default();
        let mut textures = BundlePool::new();
        let decode = KtexDecodeOptions::default();
        let write_sprites =
            |logical: &str, image: &RgbaImage, report: &mut ExtractReport| -> Result<()> {
                for (el, index) in slices.get(logical).into_iter().flatten() {
                    let out = safe_join(dest, &outputs[*index])?;
                    report.write(&out, &el.encode(image, opts.format)?, opts.overwrite)?;
                    report.sprites_sliced += 1;
                }
                Ok(())
            };
        // Converted textures are sliced from the same decoded image below.
        for &logical in slices.keys() {
            if !converted.contains_key(logical) {
                let raw = self.read_with(&mut textures, logical)?;
                write_sprites(logical, &decode_atlas_texture(&raw, &decode)?, &mut report)?;
            }
        }
        visit_entries(selected, MAX_EXTRACT_TOTAL_BYTES, |logical, raw| {
            if let Some(bitmap) = converted.get(logical) {
                let decoded = decode_ktex(&raw, &decode)?;
                write_sprites(logical, &decoded, &mut report)?;
                let path = safe_join(dest, bitmap)?;
                report.write(
                    &path,
                    &encode_bitmap(&decoded, opts.format)?,
                    opts.overwrite,
                )?;
                report.tex_converted += 1;
                return Ok(());
            }
            report.write(&safe_join(dest, logical)?, &raw, opts.overwrite)
        })?;
        for (path, raw) in documents {
            report.write(&safe_join(dest, path)?, &raw, opts.overwrite)?;
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use tempfile::tempdir;
    use zip::{ZipWriter, write::SimpleFileOptions};

    use super::*;
    use crate::{KtexEncodeOptions, PixelFormat, decode_bitmap, ktex::encode_ktex};

    #[test]
    fn preflight_rejects_broken_atlases_and_existing_files_before_writing() -> Result<()> {
        let root = tempdir()?;
        let source = root.path().join("data");
        let dest = root.path().join("out");
        fs::create_dir_all(source.join("databundles"))?;
        fs::write(source.join("a.txt"), b"first")?;
        let sheet = source.join("sheet.xml");
        let opts = ExtractOptions {
            slice_atlases: true,
            ..Default::default()
        };
        fs::write(
            &sheet,
            "<Atlas><Texture filename='missing.tex'/><Element name='icon' u1='0' u2='1' v1='0' v2='1'/></Atlas>",
        )?;
        let store = AssetStore::open(&source)?;
        assert!(matches!(
            store.extract(&dest, &opts),
            Err(Error::NotFound(_))
        ));
        fs::write(
            &sheet,
            "<Atlas><Texture filename='a.png'/><Element name='bad'/></Atlas>",
        )?;
        assert!(matches!(
            store.extract(&dest, &opts),
            Err(Error::InvalidFormat(_))
        ));
        assert!(!dest.exists());

        let config = "<Config><Texture filename='missing.tex'/></Config>";
        fs::write(&sheet, config)?;
        fs::create_dir(&dest)?;
        fs::write(dest.join("sheet.xml"), b"keep")?;
        assert!(matches!(
            store.extract(&dest, &opts),
            Err(Error::Conflict(_))
        ));
        assert!(!dest.join("a.txt").exists());
        store.extract(
            &dest,
            &ExtractOptions {
                overwrite: true,
                ..opts
            },
        )?;
        assert_eq!(fs::read_to_string(dest.join("sheet.xml"))?, config);
        Ok(())
    }

    #[test]
    fn webp_extraction_updates_atlas_references_and_rejects_collisions() -> Result<()> {
        let source = tempdir()?;
        let dest = tempdir()?;
        fs::create_dir(source.path().join("databundles"))?;
        let images = source.path().join("images");
        fs::create_dir(&images)?;
        let pixels = RgbaImage::from_pixel(2, 2, image::Rgba([0, 255, 0, 128]));
        let tex = encode_ktex(
            pixels.clone(),
            &KtexEncodeOptions {
                format: PixelFormat::Rgba8,
                ..Default::default()
            },
        )?;
        fs::write(images.join("sheet.TEX"), tex)?;
        fs::write(
            images.join("sheet.xml"),
            r#"<Atlas><Texture filename='data/images/sheet.tex'/><Elements>
            <Element name="icon.png" variant="3" u1="0" u2="1" v1="0" v2="1"/>
            </Elements></Atlas>"#,
        )?;
        fs::copy(images.join("sheet.xml"), images.join("second.xml"))?;
        let opts = ExtractOptions {
            convert_tex: true,
            slice_atlases: true,
            format: BitmapFormat::WebP,
            overwrite: true,
            ..Default::default()
        };
        let store = AssetStore::open(source.path())?;
        let report = store.extract(dest.path(), &opts)?;
        assert_eq!(report.files_written, 5);
        assert_eq!(report.tex_converted, 1);
        assert_eq!(report.sprites_sliced, 2);
        let out = dest.path().join("images");
        let xml = fs::read_to_string(out.join("sheet.xml"))?;
        let texture = crate::parse_atlas(&xml)?.texture;
        assert_eq!(texture, "data/images/sheet.webp");
        assert_eq!(
            store.atlas_texture_path("images/sheet.xml", &texture),
            "images/sheet.webp"
        );
        assert!(xml.contains(r#"name="icon.png" variant="3""#));
        assert_eq!(
            store.find_atlas_element("icon")?.unwrap().tex_path,
            "images/sheet.tex"
        );
        for path in ["sheet.webp", "sheet/icon.webp", "second/icon.webp"] {
            let bytes = fs::read(out.join(path))?;
            assert_eq!(
                image::guess_format(&bytes).unwrap(),
                image::ImageFormat::WebP
            );
            assert_eq!(decode_bitmap(&bytes)?, pixels);
        }

        fs::write(out.join("sheet.webp"), b"keep")?;
        fs::create_dir(images.join("sheet"))?;
        for duplicate in ["sheet/icon.webp", "Sheet.WEBP"] {
            fs::write(images.join(duplicate), b"duplicate")?;
            let store = AssetStore::open(source.path())?;
            assert!(matches!(
                store.extract(dest.path(), &opts),
                Err(Error::Conflict(_))
            ));
            assert_eq!(fs::read(out.join("sheet.webp"))?, b"keep");
            fs::remove_file(images.join(duplicate))?;
        }
        Ok(())
    }

    #[test]
    fn loose_files_override_bundle_entries_but_duplicates_in_one_zip_conflict() {
        let dir = tempdir().unwrap();
        let data = dir.path().join("data");
        let bundles = data.join("databundles");
        fs::create_dir_all(&bundles).unwrap();
        let bundle = bundles.join("scripts.zip");
        let write_zip = |names: &[&str]| {
            let mut zip = ZipWriter::new(fs::File::create(&bundle).unwrap());
            for name in names {
                zip.start_file(*name, SimpleFileOptions::default()).unwrap();
                zip.write_all(b"original").unwrap();
            }
            zip.finish().unwrap();
        };

        write_zip(&["scripts/Main.lua", "scripts/main.lua"]);
        assert!(matches!(AssetStore::open(&bundle), Err(Error::Conflict(_))));
        write_zip(&["scripts/main.lua"]);
        fs::create_dir(data.join("scripts")).unwrap();
        fs::write(data.join("scripts/Main.lua"), "loose").unwrap();
        let version = dir.path().join("version.txt");
        fs::write(&version, "768513").unwrap();
        let store = AssetStore::open(dir.path()).unwrap();
        assert_eq!(store.info().file_count, 1);
        assert_eq!(store.read_text("scripts/main.lua").unwrap(), "loose");
        assert!(!store.is_stale());
        fs::write(version, "768999").unwrap();
        assert!(store.is_stale());
    }

    #[test]
    fn editing_loose_metadata_invalidates_store() {
        let dir = tempdir().unwrap();
        let scripts = dir.path().join("scripts");
        fs::create_dir(&scripts).unwrap();
        fs::write(scripts.join("main.lua"), "").unwrap();
        let clothing = scripts.join("clothing.lua");
        let recipes = scripts.join("recipes.lua");
        fs::write(&clothing, "CLOTHING = {}").unwrap();
        fs::write(&recipes, "").unwrap();
        let store = AssetStore::open(&scripts).unwrap();
        assert!(store.catalog().unwrap().entries.is_empty());
        fs::write(&recipes, r#"Recipe2("spear", {}, TECH.NONE)"#).unwrap();
        assert!(store.is_stale());

        let store = AssetStore::open(&scripts).unwrap();
        fs::write(&clothing, r#"CLOTHING = { cape = { type = "body" } }"#).unwrap();
        assert!(store.is_stale());
    }

    #[test]
    fn concurrent_readers_share_a_missing_metadata_result() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering::Relaxed},
        };

        let slot = OnceCell::new();
        let start = Barrier::new(8);
        let reads = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    start.wait();
                    let result = cached_optional::<()>(&slot, || {
                        reads.fetch_add(1, Relaxed);
                        Err(Error::not_found("recipes.lua"))
                    });
                    assert_eq!(result.unwrap(), None);
                });
            }
        });
        assert_eq!(reads.load(Relaxed), 1);
    }

    #[test]
    fn catalog_skips_absent_metadata_and_retries_failed_reads() {
        let dir = tempdir().unwrap();
        let scripts = dir.path().join("scripts");
        fs::create_dir(&scripts).unwrap();
        fs::write(scripts.join("main.lua"), "").unwrap();
        let store = AssetStore::open(&scripts).unwrap();
        assert!(store.catalog().unwrap().entries.is_empty());
        assert!(matches!(store.read_skins(), Err(Error::NotFound(_))));
        assert!(matches!(store.read_loot_tables(), Err(Error::NotFound(_))));
        let constants = scripts.join("constants.lua");
        fs::write(&constants, [0xff]).unwrap();
        let store = AssetStore::open(scripts).unwrap();
        assert!(matches!(store.catalog(), Err(Error::InvalidFormat(_))));
        fs::remove_file(&constants).unwrap();
        assert!(matches!(store.catalog(), Err(Error::Io(_))));
        fs::write(constants, r#"DST_CHARACTERLIST = {"wilson"}"#).unwrap();
        assert_eq!(store.read_characters().unwrap(), ["wilson"]);
        assert_eq!(store.catalog().unwrap().entries.len(), 1);
    }

    #[test]
    #[ignore = "requires a local dst-scripts checkout"]
    fn degrades_gracefully_on_real_scripts_only_dir() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dst-scripts/scripts");
        let store = AssetStore::open(&root).unwrap();
        assert_eq!(store.info().kind, SourceKind::ScriptsDir);
        assert!(!store.contains("scripts/.git"));
        let recipes = store.read_recipes().unwrap();
        let tech = store.read_tech_tree().unwrap();
        let loot = store.read_loot_tables().unwrap();
        let skins = store.read_skins().unwrap();
        assert_eq!(recipes["spear"].tech, "SCIENCE_ONE");
        assert!(!recipes["spear"].variable_yield);
        assert!(recipes["slingshotammo_rock"].variable_yield);
        assert!(
            tech.stations_for("SCIENCE_ONE")
                .unwrap()
                .contains(&"SCIENCEMACHINE")
        );
        assert!(
            loot["krampus"].pools[0]
                .drops
                .iter()
                .any(|d| d.item == "krampus_sack" && d.chance == 0.01)
        );
        assert_eq!(loot["spider"].pools[0].random_weights["silk"], 0.5);
        for key in ["slurtle", "snurtle"] {
            assert!(
                loot[key]
                    .pools
                    .iter()
                    .any(|pool| pool.fallback_items == ["slurtle_shellpieces"])
            );
        }
        let werepig = loot["pigman"]
            .pools
            .iter()
            .find(|p| p.function.as_deref() == Some("SetWerePig"))
            .unwrap();
        assert_eq!(werepig.drops[0].rolls, 2);
        assert!(werepig.random_weights.is_empty());
        // Verify multi-prefab attribution & daywalker2/frankenpig fixes on real scripts.
        assert!(
            loot["knight"]
                .pools
                .iter()
                .all(|p| p.drops.iter().all(|d| d.item != "yoth_knighthat"))
        );
        assert!(
            loot["knight_gilded"]
                .pools
                .iter()
                .any(|p| p.drops.iter().any(|d| d.item == "yoth_knighthat"))
        );
        assert!(loot.contains_key("dragonflychest"));
        assert!(loot.contains_key("treasurechest"));
        assert!(!loot.contains_key("terrariumchest_fx"));
        assert!(loot.contains_key("oceantree"));
        assert!(!loot.contains_key("oceantree_falling"));
        assert!(
            loot["daywalker2"]
                .pools
                .iter()
                .any(|p| p.random_weights.contains_key("wagpunkbits_kit")
                    && p.random_rolls == Some(1))
        );
        assert_eq!(skins["wendy_rosep"].build, "wendy_rose");
        assert_eq!(skins["wanda_none"].states["young_skin"], "wanda_young");
        assert_eq!(skins["body_wendy_rose"].kind, "body");
        assert_eq!(skins["beefalo_body_beast"].kind, "beef_body");
        let spear_skin = store
            .search("spear_rose", Some(CatalogKind::Skin), 1)
            .unwrap();
        assert_eq!(spear_skin[0].icon_tex.as_deref(), Some("spear_rose.tex"));
        let catapult_skin = store
            .search("winona_catapult_fancy", Some(CatalogKind::Skin), 1)
            .unwrap();
        assert_eq!(
            catapult_skin[0].icon_tex.as_deref(),
            Some("winona_catapult_item_fancy.tex")
        );
        let bat = store
            .search("dragonling_bat_builder", Some(CatalogKind::Skin), 1)
            .unwrap();
        assert_eq!(bat[0].name_zh.as_deref(), Some("吸血小蝙蝠"));
        for (query, expected) in [
            ("温蒂", "wendy"),
            ("威尔逊", "wilson"),
            ("薇克巴顿", "wickerbottom"),
            ("毒菌蟾蜍", "toadstool"),
            ("wendy", "wendy"),
            ("sapling", "sapling"),
        ] {
            assert_eq!(
                store.search(query, None, 1).unwrap()[0].key,
                expected,
                "search mismatch for {query}"
            );
        }
        assert!(matches!(
            store.render_with(
                "wendy",
                &RenderOptions {
                    variant: RenderVariant::Portrait,
                    ..RenderOptions::default()
                }
            ),
            Err(Error::NotFound(_))
        ));
    }
}
