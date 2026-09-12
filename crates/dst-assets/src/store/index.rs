//! Source layout detection, bundle/loose filesystem indexing, and staleness fingerprinting.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{AssetEntry, AssetOrigin, SourceKind};
use crate::{
    Error, Result,
    io::{
        MAX_DIR_DEPTH, MAX_ZIP_BYTES, MAX_ZIP_ENTRIES, normalize_logical_path, open_zip_file,
        read_bounded_file,
    },
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Fingerprint {
    version_text: Option<String>,
    files: Vec<(PathBuf, u64, Option<SystemTime>)>,
}

pub(super) struct SourceLayout {
    pub(super) kind: SourceKind,
    pub(super) data_dir: Option<PathBuf>,
    pub(super) bundles_dir: Option<PathBuf>,
    pub(super) version_file: Option<PathBuf>,
    pub(super) bundles: Vec<PathBuf>,
    pub(super) loose_roots: Vec<(PathBuf, String)>,
}

pub(super) fn read_version_text(version_file: Option<&Path>) -> Option<String> {
    version_file
        .and_then(|p| read_bounded_file(p, 4096).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(super) fn find_nearby_version_txt(path: &Path) -> Option<PathBuf> {
    let mut cur = path.parent();
    for _ in 0..4 {
        let dir = cur?;
        let candidate = dir.join("version.txt");
        if candidate.is_file() {
            return Some(candidate);
        }
        cur = dir.parent();
    }
    None
}

pub(super) fn detect_directory_layout(root: &Path) -> Result<SourceLayout> {
    let install_candidates = [
        root.join("data"),
        root.join("Contents/data"),
        root.join("dontstarve_steam.app/Contents/data"),
    ];
    for data_dir in install_candidates {
        if data_dir.is_dir()
            && (data_dir.join("databundles").is_dir() || data_dir.join("scripts").is_dir())
        {
            let version_file = root
                .join("version.txt")
                .is_file()
                .then(|| root.join("version.txt"))
                .or_else(|| {
                    data_dir
                        .parent()
                        .map(|p| p.join("version.txt"))
                        .filter(|p| p.is_file())
                });
            let bdir = data_dir.join("databundles");
            let bundles = collect_bundle_zips(&bdir)?;
            return Ok(SourceLayout {
                kind: SourceKind::InstallRoot,
                data_dir: Some(data_dir.clone()),
                bundles_dir: bdir.is_dir().then_some(bdir),
                version_file,
                bundles,
                loose_roots: vec![(data_dir, String::new())],
            });
        }
    }

    if root.join("databundles").is_dir() || root.join("scripts/main.lua").is_file() {
        let bdir = root.join("databundles");
        let bundles = collect_bundle_zips(&bdir)?;
        return Ok(SourceLayout {
            kind: SourceKind::DataDir,
            data_dir: Some(root.to_path_buf()),
            bundles_dir: bdir.is_dir().then_some(bdir),
            version_file: find_nearby_version_txt(root),
            bundles,
            loose_roots: vec![(root.to_path_buf(), String::new())],
        });
    }

    if root.join("main.lua").is_file() {
        return Ok(SourceLayout {
            kind: SourceKind::ScriptsDir,
            data_dir: None,
            bundles_dir: None,
            version_file: find_nearby_version_txt(root),
            bundles: Vec::new(),
            loose_roots: vec![(root.to_path_buf(), "scripts".to_string())],
        });
    }

    let bundles = collect_bundle_zips(root)?;
    if !bundles.is_empty() {
        return Ok(SourceLayout {
            kind: SourceKind::BundlesDir,
            data_dir: None,
            bundles_dir: Some(root.to_path_buf()),
            version_file: find_nearby_version_txt(root),
            bundles,
            loose_roots: Vec::new(),
        });
    }

    Err(Error::invalid_path(format!(
        "unrecognized DST asset source layout at {}",
        root.display()
    )))
}

fn collect_bundle_zips(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut zips = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() || !ft.is_file() {
            continue;
        }
        let path = entry.path();
        if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            zips.push(path);
        }
    }
    zips.sort();
    Ok(zips)
}

fn insert_entry(entries: &mut BTreeMap<String, AssetEntry>, entry: AssetEntry) -> Result<()> {
    let key = entry.logical_path.to_ascii_lowercase();
    if let Some(prev) = entries.get(&key) {
        let same_source = match (&prev.origin, &entry.origin) {
            (AssetOrigin::Loose { .. }, AssetOrigin::Loose { .. }) => true,
            (AssetOrigin::Bundle { bundle: a, .. }, AssetOrigin::Bundle { bundle: b, .. }) => {
                a == b
            }
            _ => false,
        };
        if same_source {
            return Err(Error::Conflict(format!(
                "duplicate asset paths: {} and {}",
                prev.logical_path, entry.logical_path
            )));
        }
    }
    entries.insert(key, entry);
    Ok(())
}

pub(super) fn index_zip_bundle(
    bundle: &Path,
    entries: &mut BTreeMap<String, AssetEntry>,
) -> Result<()> {
    let archive = open_zip_file(bundle, MAX_ZIP_BYTES, MAX_ZIP_ENTRIES)?;
    for i in 0..archive.len() {
        let item = archive
            .by_index_data(i)
            .map_err(|err| Error::invalid_format(format!("read ZIP index {i}: {err}")))?;
        let Ok(raw_name_cow) = item.name() else {
            continue;
        };
        let raw_name = raw_name_cow.into_owned();
        if item.is_dir() || raw_name.ends_with('/') {
            continue;
        }
        let Ok(logical_path) = normalize_logical_path(&raw_name) else {
            continue;
        };
        insert_entry(
            entries,
            AssetEntry {
                logical_path: logical_path.to_owned(),
                size: item.size(),
                compressed_size: Some(item.compressed_size()),
                origin: AssetOrigin::Bundle {
                    bundle: bundle.to_path_buf(),
                    entry: raw_name,
                },
            },
        )?;
    }
    Ok(())
}

pub(crate) fn read_dir_bounded(dir: &Path, depth: usize) -> Result<fs::ReadDir> {
    if depth > MAX_DIR_DEPTH {
        return Err(Error::limit(
            "directory depth",
            MAX_DIR_DEPTH as u64,
            depth as u64,
        ));
    }
    Ok(fs::read_dir(dir)?)
}

pub(super) fn index_loose_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    entries: &mut BTreeMap<String, AssetEntry>,
    watched_loose: &mut Vec<PathBuf>,
) -> Result<()> {
    let mut children = read_dir_bounded(dir, depth)?.collect::<std::io::Result<Vec<_>>>()?;
    // Even an empty directory can gain a loose override for a bundled asset.
    watched_loose.push(dir.to_owned());
    children.sort_by_key(|e| e.file_name());
    for child in children {
        let file_type = child.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let name = child.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        // Skip hidden dotfiles/dotdirs (such as `.git` in `dst-scripts/scripts`).
        if name_str.starts_with('.') {
            continue;
        }
        // Skip `databundles/` itself when walking `data/` (already indexed as ZIP bundles).
        if depth == 0 && prefix.is_empty() && name_str.eq_ignore_ascii_case("databundles") {
            continue;
        }
        let joined = if prefix.is_empty() {
            name_str.to_string()
        } else {
            format!("{prefix}/{name_str}")
        };
        let path = child.path();
        if file_type.is_dir() {
            index_loose_dir(&path, &joined, depth + 1, entries, watched_loose)?;
        } else if file_type.is_file() {
            let Ok(logical_path) = normalize_logical_path(&joined) else {
                continue;
            };
            let size = child.metadata()?.len();
            insert_entry(
                entries,
                AssetEntry {
                    logical_path: logical_path.to_owned(),
                    size,
                    compressed_size: None,
                    origin: AssetOrigin::Loose { path },
                },
            )?;
        }
    }
    Ok(())
}

pub(super) fn compute_fingerprint(
    version_file: Option<&Path>,
    bundles_dir: Option<&Path>,
    indexed_bundles: &[PathBuf],
    watched_loose: &[PathBuf],
    version_text: &Option<String>,
) -> Fingerprint {
    let mut files = Vec::new();
    let mut push_stat = |p: &Path| {
        if let Ok(meta) = fs::metadata(p) {
            files.push((p.to_path_buf(), meta.len(), meta.modified().ok()));
        } else {
            files.push((p.to_path_buf(), 0, None));
        }
    };
    if let Some(vf) = version_file {
        push_stat(vf);
    }
    if let Some(bdir) = bundles_dir {
        if let Ok(current_zips) = collect_bundle_zips(bdir) {
            for z in &current_zips {
                push_stat(z);
            }
        }
    } else {
        for b in indexed_bundles {
            push_stat(b);
        }
    }
    for p in watched_loose {
        push_stat(p);
    }
    Fingerprint {
        version_text: version_text.clone(),
        files,
    }
}
