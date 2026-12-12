//! Build and verify the SDK's native DST script bundle without executing Lua.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use dst_assets::scripts::{
    GENERATION_HOOKS, WORLDGEN, digest, is_sdk_owned, source_digest, strip_generation_hook,
};
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub use dst_assets::scripts::{
    ENTRYPOINT, MANIFEST, ORIGINAL_ENTRYPOINT, SDK_BOOTSTRAP as BOOTSTRAP,
};
const MAIN: &str = "scripts/main.lua";
pub(crate) const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
static LUA: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../resources/lua");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptBundle {
    pub path: PathBuf,
    pub source_digest: String,
    pub native_files: usize,
    pub sdk_files: usize,
    pub entrypoint: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    source_digest: String,
    files: BTreeMap<String, String>,
    sdk_files: Vec<String>,
}

struct Inspected {
    names: Vec<String>,
    native: BTreeMap<String, String>,
    generation: BTreeMap<&'static str, String>,
    manifest: Option<Manifest>,
}

fn payload() -> Result<BTreeMap<String, Vec<u8>>> {
    let mut files = BTreeMap::new();
    let mut directories = vec![&LUA];
    while let Some(directory) = directories.pop() {
        directories.extend(directory.dirs());
        for file in directory
            .files()
            .filter(|file| file.path().extension().is_some_and(|ext| ext == "lua"))
        {
            let name = format!(
                "scripts/{}",
                file.path().to_str().context("invalid embedded Lua path")?
            );
            files.insert(name, file.contents().to_vec());
        }
    }
    validate_payload(&files)?;
    Ok(files)
}

fn validate_payload(files: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    ensure!(
        files.keys().all(|name| is_sdk_owned(name)),
        "SDK Lua resources are outside the bundle namespace"
    );
    for required in [
        "scripts/dst_server.lua",
        "scripts/dst_server/bootstrap.lua",
        "scripts/components/dst_server_runtime.lua",
    ] {
        ensure!(
            files.contains_key(required),
            "SDK Lua resources are incomplete"
        );
    }
    Ok(())
}

fn valid_name(name: &str) -> bool {
    name.starts_with("scripts/")
        && !name.contains(['\\', '\0'])
        && name
            .strip_suffix('/')
            .unwrap_or(name)
            .split('/')
            .all(|part| !matches!(part, "" | "." | ".."))
}

fn open_archive(path: &Path) -> Result<ZipArchive<File>> {
    Ok(dst_assets::io::open_zip_file(
        path,
        MAX_ARCHIVE_BYTES,
        MAX_ENTRIES,
    )?)
}

fn read_entry(archive: &mut ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    Ok(dst_assets::io::read_zip_entry(
        archive,
        name,
        MAX_ENTRY_BYTES,
    )?)
}

fn check_startup(source: &[u8]) -> Result<()> {
    let source = std::str::from_utf8(source).context("native main.lua must be UTF-8")?;
    let ast = crate::lua::parse_script(source).context("invalid native main.lua")?;
    let found = crate::lua::top_level_string_calls(&ast, false)?
        .into_iter()
        .any(|(function, name)| function == "require" && name == "globalvariableoverrides");
    ensure!(
        found,
        "native main.lua no longer loads globalvariableoverrides at top level"
    );
    Ok(())
}

fn inspect(
    archive: &mut ZipArchive<File>,
    expected: Option<&BTreeMap<String, Vec<u8>>>,
) -> Result<Inspected> {
    let mut names = Vec::new();
    let mut seen = BTreeSet::new();
    let mut total = 0_u64;
    for index in 0..archive.len() {
        let file = archive.by_index(index)?;
        let name = file.name()?.into_owned();
        ensure!(
            valid_name(&name)
                && seen.insert(name.clone())
                && (!file.is_dir() || file.size() == 0)
                && !file.is_symlink()
                && !file.encrypted()
                && matches!(
                    file.compression(),
                    CompressionMethod::Stored | CompressionMethod::Deflated
                ),
            "unsupported or duplicate script archive entry"
        );
        total = total
            .checked_add(file.size())
            .context("script archive size overflow")?;
        ensure!(
            file.size() <= MAX_ENTRY_BYTES && total <= MAX_ARCHIVE_BYTES,
            "script archive exceeds the uncompressed size limit"
        );
        names.push(name);
    }
    ensure!(
        seen.contains(ENTRYPOINT) && seen.contains(MAIN),
        "archive does not contain native DST startup scripts"
    );
    check_startup(&read_entry(archive, MAIN)?)?;
    let manifest = if seen.contains(MANIFEST) {
        Some(
            crate::model::parse_unique_json::<Manifest>(&read_entry(archive, MANIFEST)?)
                .context("invalid script bundle manifest")?,
        )
    } else {
        None
    };
    let mut files = BTreeMap::new();
    for name in names
        .iter()
        .filter(|name| name.as_str() != MANIFEST && !name.ends_with('/'))
    {
        files.insert(name.clone(), digest(&read_entry(archive, name)?));
    }
    let mut generation = BTreeMap::new();
    for (name, anchor, _) in GENERATION_HOOKS {
        if files.contains_key(name) {
            let raw = read_entry(archive, name)?;
            let original = if manifest.is_some() {
                strip_generation_hook(name, &raw).context("missing SDK generation hook")?
            } else {
                raw
            };
            let source = String::from_utf8(original)?;
            ensure!(
                source.matches(anchor).count() == 1,
                "native generation entry changed in {name}"
            );
            generation.insert(name, source);
        }
    }
    let Some(manifest) = manifest else {
        ensure!(
            read_entry(archive, ENTRYPOINT)? == ORIGINAL_ENTRYPOINT,
            "native globalvariableoverrides.lua entrypoint has changed"
        );
        ensure!(
            !files.keys().any(|name| is_sdk_owned(name)),
            "unmanaged archive contains files in the SDK namespace"
        );
        return Ok(Inspected {
            names,
            native: files,
            generation,
            manifest: None,
        });
    };
    let declared: BTreeSet<_> = manifest.sdk_files.iter().cloned().collect();
    let actual: BTreeSet<_> = files
        .keys()
        .filter(|name| is_sdk_owned(name))
        .cloned()
        .collect();
    ensure!(
        manifest.files == files
            && declared.len() == manifest.sdk_files.len()
            && declared == actual
            && files.get(ENTRYPOINT) == Some(&digest(BOOTSTRAP)),
        "managed script bundle contents do not match its manifest"
    );
    let mut native: BTreeMap<_, _> = files
        .iter()
        .filter(|(name, _)| !is_sdk_owned(name))
        .map(|(name, hash)| (name.clone(), hash.clone()))
        .collect();
    native.insert(ENTRYPOINT.to_owned(), digest(ORIGINAL_ENTRYPOINT));
    for (&name, source) in &generation {
        native.insert(name.to_owned(), digest(source.as_bytes()));
    }
    ensure!(
        source_digest(&native)? == manifest.source_digest,
        "managed script bundle native contents do not match its source digest"
    );
    if let Some(payload) = expected {
        let expected: BTreeMap<_, _> = payload
            .iter()
            .map(|(name, bytes)| (name.clone(), digest(bytes)))
            .collect();
        let actual: BTreeMap<_, _> = files
            .into_iter()
            .filter(|(name, _)| is_sdk_owned(name))
            .collect();
        ensure!(
            actual == expected,
            "managed script bundle does not match the installed SDK"
        );
    }
    Ok(Inspected {
        names,
        native,
        generation,
        manifest: Some(manifest),
    })
}

/// Verify all content and the embedded SDK. Supply a trusted native source to
/// verify provenance; an archive's own manifest only detects corruption.
pub fn verify_bundle(path: impl AsRef<Path>, source: Option<&Path>) -> Result<ScriptBundle> {
    verify_with_payload(path.as_ref(), source, &payload()?)
}

fn verify_with_payload(
    path: &Path,
    source: Option<&Path>,
    payload: &BTreeMap<String, Vec<u8>>,
) -> Result<ScriptBundle> {
    let inspected = inspect(&mut open_archive(path)?, Some(payload))?;
    let manifest = inspected
        .manifest
        .context("script archive has not been built with the SDK")?;
    if let Some(source) = source {
        let original = inspect(&mut open_archive(source)?, None)?;
        ensure!(
            inspected.native == original.native,
            "script bundle does not preserve the supplied native source"
        );
    }
    Ok(ScriptBundle {
        path: std::path::absolute(path)?,
        source_digest: manifest.source_digest,
        native_files: inspected.native.len(),
        sdk_files: manifest.sdk_files.len(),
        entrypoint: ENTRYPOINT.to_owned(),
    })
}

/// Atomically build or rebuild a bundle while the game is stopped.
/// Source and output may name the same file.
pub fn build_bundle(source: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<ScriptBundle> {
    BundleSource::open(source.as_ref())?.for_seed(output.as_ref(), None)
}

/// The frozen source file can be read concurrently, with one inspection for all its derivatives.
pub(crate) struct BundleSource {
    source: PathBuf,
    inspected: Inspected,
    permissions: std::fs::Permissions,
}

impl BundleSource {
    pub(crate) fn open(source: &Path) -> Result<Self> {
        let mut archive = open_archive(source)?;
        let inspected = inspect(&mut archive, None)?;
        Ok(Self {
            source: source.to_owned(),
            inspected,
            permissions: source.metadata()?.permissions(),
        })
    }

    pub(crate) fn for_seed(&self, output: &Path, seed: Option<u32>) -> Result<ScriptBundle> {
        self.write(output, seed, &payload()?)
    }

    fn write(
        &self,
        output: &Path,
        seed: Option<u32>,
        payload: &BTreeMap<String, Vec<u8>>,
    ) -> Result<ScriptBundle> {
        validate_payload(payload)?;
        let path = std::path::absolute(output)?;
        path.to_str().context("bundle path must be valid UTF-8")?;
        let original = &mut open_archive(&self.source)?;
        let mut files = self.inspected.native.clone();
        let mut generation = self.inspected.generation.clone();
        if let Some(seed) = seed {
            let main = generation
                .get_mut(WORLDGEN)
                .context("missing worldgen_main.lua")?;
            main.insert_str(0, &format!("SEED = {seed}\n"));
            files.insert(WORLDGEN.into(), digest(main.as_bytes()));
        }
        let native_digest = source_digest(&files)?;
        for (name, anchor, hook) in GENERATION_HOOKS {
            if let Some(source) = generation.get_mut(name) {
                *source = source.replacen(anchor, hook, 1);
                files.insert(name.into(), digest(source.as_bytes()));
            }
        }
        files.insert(ENTRYPOINT.to_owned(), digest(BOOTSTRAP));
        files.extend(
            payload
                .iter()
                .map(|(name, bytes)| (name.clone(), digest(bytes))),
        );
        let manifest = Manifest {
            source_digest: native_digest,
            files,
            sdk_files: payload.keys().cloned().collect(),
        };
        let parent = output
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let filename = output
            .file_name()
            .context("bundle output must have a filename")?
            .to_string_lossy();
        let mut temporary = tempfile::Builder::new()
            .prefix(&format!(".{filename}."))
            .suffix(".tmp")
            .tempfile_in(parent)?;
        {
            let mut writer = ZipWriter::new(temporary.as_file_mut());
            writer.set_raw_comment(original.comment().into())?;
            for name in self
                .inspected
                .names
                .iter()
                .filter(|name| name.as_str() != MANIFEST && !is_sdk_owned(name))
            {
                let file = original.by_name(name)?;
                let replacement = if name == ENTRYPOINT {
                    Some(BOOTSTRAP)
                } else {
                    generation
                        .get(name.as_str())
                        .map(|source| source.as_bytes())
                };
                if let Some(bytes) = replacement {
                    let options = file
                        .options()
                        .into_full_options()
                        .with_file_comment(file.comment());
                    writer.start_file(name, options)?;
                    writer.write_all(bytes)?;
                } else {
                    writer.raw_copy_file(file)?;
                }
            }
            let options = SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .unix_permissions(0o644);
            for (name, bytes) in payload {
                writer.start_file(name, options)?;
                writer.write_all(bytes)?;
            }
            writer.start_file(MANIFEST, options)?;
            serde_json::to_writer(&mut writer, &manifest)?;
            writer.write_all(b"\n")?;
            writer.finish()?;
        }
        temporary
            .as_file()
            .set_permissions(self.permissions.clone())?;
        temporary.as_file().sync_all()?;
        let mut result = verify_with_payload(temporary.path(), None, payload)?;
        temporary.persist(output).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        result.path = path;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
