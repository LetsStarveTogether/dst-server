//! Clean extraction of vanilla DST Lua scripts (stripping any `dst-server` SDK bundle injections).

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    Error, Result,
    io::{MAX_EXTRACT_TOTAL_BYTES, safe_join, write_atomic},
    store::{AssetStore, ListFilter, check_outputs, read_dir_bounded, visit_entries},
};

/// Shared SDK script-bundle namespace constants (reused by `dst-server::tools::scripts`).
pub const ENTRYPOINT: &str = "scripts/globalvariableoverrides.lua";
pub const MANIFEST: &str = "scripts/dst_server_bundle.json";
pub const ORIGINAL_ENTRYPOINT: &[u8] = b"-- Intentionally blank\n";
pub const SDK_BOOTSTRAP: &[u8] = b"require(\"dst_server.bootstrap\").start()\n";

/// The main and worldgen VMs only share the serialized generation parameters.
/// Keep both substitutions reversible so extraction and verification see Klei's source.
pub const WORLDGEN: &str = "scripts/worldgen_main.lua";
pub const GENERATION_HOOKS: [(&str, &str, &str); 2] = [
    (
        "scripts/screens/worldgenscreen.lua",
        "json.encode(world_gen_data)",
        r#"require("dst_server.bootstrap").encode_worldgen(world_gen_data)"#,
    ),
    (
        WORLDGEN,
        "function SetWorldGenSeed(seed)",
        r#"do
    local seed, rest = string.match(GEN_PARAMETERS or "", '^{"_dst_seed":(%d+),()')
    if seed then
        SEED = tonumber(seed)
        GEN_PARAMETERS = "{" .. string.sub(GEN_PARAMETERS, rest)
    end
end
function SetWorldGenSeed(seed)"#,
    ),
];

pub fn strip_generation_hook(name: &str, source: &[u8]) -> Option<Vec<u8>> {
    let (_, original, hook) = GENERATION_HOOKS
        .iter()
        .find(|(path, ..)| name.eq_ignore_ascii_case(path))?;
    let source = std::str::from_utf8(source).ok()?;
    source
        .contains(hook)
        .then(|| source.replacen(hook, original, 1).into_bytes())
}

pub fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Hash the sorted filename-to-SHA256 map used by the SDK bundle manifest.
pub fn source_digest(files: &BTreeMap<String, String>) -> Result<String> {
    let json = serde_json::to_vec(files).map_err(|err| Error::invalid_format(err.to_string()))?;
    Ok(digest(&json))
}

/// Return true if a logical path belongs to the `dst-server` injected Lua namespace.
pub fn is_sdk_owned(logical_path: &str) -> bool {
    let lower = logical_path.to_ascii_lowercase();
    lower.starts_with("scripts/dst_server/")
        || matches!(
            lower.as_str(),
            "scripts/dst_server.lua" | "scripts/components/dst_server_runtime.lua"
        )
}

fn is_sdk_stripped(logical_path: &str) -> bool {
    is_sdk_owned(logical_path) || logical_path.eq_ignore_ascii_case(MANIFEST)
}

// Asset lookup folds case, but the exported tree always starts at scripts/.
fn script_name(logical: &str) -> &str {
    &logical["scripts/".len()..]
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractScriptsOptions {
    pub overwrite: bool,
    pub strip_sdk_bundle: bool,
    pub include_non_lua: bool,
}

impl Default for ExtractScriptsOptions {
    fn default() -> Self {
        Self {
            overwrite: false,
            strip_sdk_bundle: true,
            include_non_lua: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtractedScripts {
    pub source: PathBuf,
    pub output: PathBuf,
    pub build_version: Option<String>,
    pub source_digest: String,
    pub file_count: usize,
    pub total_bytes: u64,
    pub stripped_sdk_files: usize,
}

fn check_clean_output(dir: &Path, depth: usize, expected: &HashSet<PathBuf>) -> Result<()> {
    for child in read_dir_bounded(dir, depth)? {
        let child = child?;
        let kind = child.file_type()?;
        let path = child.path();
        if kind.is_dir() {
            check_clean_output(&path, depth + 1, expected)?;
        } else if !kind.is_file() || !expected.contains(&path) {
            return Err(Error::Conflict(format!(
                "unexpected entry in script output: {}, use a fresh directory",
                path.display()
            )));
        }
    }
    Ok(())
}

/// Extract vanilla DST scripts from an install root, `data/`, `databundles/`, `scripts.zip`,
/// or `scripts/` directory into `output/scripts/...`.
pub fn extract_scripts(
    source: impl AsRef<Path>,
    output: impl AsRef<Path>,
    opts: &ExtractScriptsOptions,
) -> Result<ExtractedScripts> {
    let source_path = source.as_ref();
    let output_path = output.as_ref();
    let store = AssetStore::open(source_path)?;

    let scripts = ListFilter {
        prefix: Some("scripts/".to_string()),
        ..ListFilter::default()
    };
    let mut stripped_sdk_files = 0usize;
    let mut selected = Vec::new();
    for entry in store.matching(&scripts) {
        if opts.strip_sdk_bundle && is_sdk_stripped(&entry.logical_path) {
            stripped_sdk_files += 1;
            continue;
        }
        if !opts.include_non_lua && !entry.logical_path.to_ascii_lowercase().ends_with(".lua") {
            continue;
        }
        selected.push(entry);
    }
    if selected.is_empty() {
        return Err(Error::not_found(format!(
            "no script files matched in {}",
            source_path.display()
        )));
    }

    let scripts_dir = output_path.join("scripts");
    if let Ok(meta) = fs::symlink_metadata(&scripts_dir)
        && (!opts.overwrite || !meta.is_dir())
    {
        return Err(Error::Conflict(format!(
            "output scripts directory already exists: {}",
            scripts_dir.display()
        )));
    }
    let paths = selected.iter().map(|e| script_name(&e.logical_path));
    check_outputs(&scripts_dir, paths.clone(), opts.overwrite)?;
    if opts.overwrite && opts.strip_sdk_bundle && scripts_dir.is_dir() {
        let expected = paths.map(|path| scripts_dir.join(path)).collect();
        check_clean_output(&scripts_dir, 0, &expected)?;
    }

    let mut digests = BTreeMap::new();
    let mut total_bytes = 0u64;

    visit_entries(selected, MAX_EXTRACT_TOTAL_BYTES, |logical, raw| {
        let restored;
        let content = if opts.strip_sdk_bundle
            && logical.eq_ignore_ascii_case(ENTRYPOINT)
            && raw.trim_ascii_end() == SDK_BOOTSTRAP.trim_ascii_end()
        {
            ORIGINAL_ENTRYPOINT
        } else if opts.strip_sdk_bundle {
            restored = strip_generation_hook(logical, &raw);
            restored.as_deref().unwrap_or(&raw)
        } else {
            &raw
        };
        let name = script_name(logical);
        let dest = safe_join(&scripts_dir, name)?;
        write_atomic(&dest, content, opts.overwrite)?;
        total_bytes += content.len() as u64;
        digests.insert(format!("scripts/{name}"), digest(content));
        Ok(())
    })?;

    Ok(ExtractedScripts {
        source: source_path.to_path_buf(),
        output: output_path.to_path_buf(),
        build_version: store.build_version().map(ToOwned::to_owned),
        source_digest: source_digest(&digests)?,
        file_count: digests.len(),
        total_bytes,
        stripped_sdk_files,
    })
}

#[cfg(test)]
mod tests {
    use crate::anim::test_support::zip;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn extracts_and_strips_sdk_bundle_injections_including_crlf() -> Result<()> {
        let dir = tempdir()?;
        let bundles = dir.path().join("data/databundles");
        fs::create_dir_all(&bundles)?;
        fs::write(dir.path().join("version.txt"), "768513\n")?;
        fs::write(
            bundles.join("scripts.zip"),
            zip(&[
                ("Scripts/main.lua", b"-- main\n"),
                (ENTRYPOINT, b"require(\"dst_server.bootstrap\").start()\r\n"),
                ("scripts/dst_server.lua", b"return {}\n"),
                ("scripts/dst_server/bootstrap.lua", b"return {}\n"),
                (MANIFEST, b"{}"),
            ]),
        )?;

        let out = dir.path().join("extracted");
        let extract = |opts: &ExtractScriptsOptions| extract_scripts(dir.path(), &out, opts);
        let conflict = |opts: &ExtractScriptsOptions| {
            assert!(matches!(extract(opts), Err(Error::Conflict(_))))
        };
        let mut options = ExtractScriptsOptions::default();
        let report = extract(&options)?;
        assert_eq!(report.build_version.as_deref(), Some("768513"));
        assert_eq!(report.file_count, 2);
        assert_eq!(report.stripped_sdk_files, 3);
        assert!(!out.join("scripts/dst_server.lua").exists());
        assert_eq!(fs::read(out.join(ENTRYPOINT))?, ORIGINAL_ENTRYPOINT);
        conflict(&options);

        options.overwrite = true;
        assert_eq!(extract(&options)?, report);
        let main = out.join("scripts/main.lua");
        let other = out.join("scripts/MAIN.lua");
        fs::rename(&main, &other)?;
        conflict(&options);
        fs::remove_file(other)?;
        fs::create_dir(&main)?;
        fs::write(out.join(ENTRYPOINT), b"keep")?;
        conflict(&options);
        assert_eq!(fs::read(out.join(ENTRYPOINT))?, b"keep");
        fs::remove_dir(&main)?;

        #[cfg(unix)]
        {
            use std::os::unix::{fs::symlink, net::UnixListener};

            let link = out.join("scripts/dst_server.lua");
            for target in [out.join(ENTRYPOINT), out.clone(), out.join("missing")] {
                symlink(&target, &link)?;
                conflict(&options);
                assert_eq!(fs::read_link(&link)?, target);
                fs::remove_file(&link)?;
            }
            let _socket = UnixListener::bind(&main)?;
            conflict(&options);
            fs::remove_file(&main)?;
        }

        let hidden = out.join("scripts/.old.lua");
        fs::write(&hidden, b"old")?;
        conflict(&options);
        assert_eq!(fs::read(out.join(ENTRYPOINT))?, b"keep");
        options.strip_sdk_bundle = false;
        extract(&options)?;
        fs::remove_file(hidden)?;
        options.strip_sdk_bundle = true;
        conflict(&options);
        assert!(out.join("scripts/dst_server.lua").exists());
        Ok(())
    }
}
