//! Build and verify the SDK's native DST script bundle without executing Lua.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use full_moon::ast::Stmt;
use include_dir::{Dir, include_dir};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

pub const ENTRYPOINT: &str = "scripts/globalvariableoverrides.lua";
pub const MANIFEST: &str = "scripts/dst_server_bundle.json";
pub const ORIGINAL_ENTRYPOINT: &[u8] = b"-- Intentionally blank\n";
pub const BOOTSTRAP: &[u8] = b"require(\"dst_server.bootstrap\").start()\n";
const MAIN: &str = "scripts/main.lua";
const MAX_ARCHIVE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 20_000;
const SDK_VERSION: &str = env!("CARGO_PKG_VERSION");
static LUA: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../resources/lua");

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptBundle {
    pub path: PathBuf,
    pub sdk_version: String,
    pub source_digest: String,
    pub native_files: usize,
    pub sdk_files: usize,
    pub entrypoint: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    sdk_version: String,
    source_digest: String,
    files: BTreeMap<String, String>,
    sdk_files: Vec<String>,
}

struct Inspected {
    names: Vec<String>,
    native: BTreeMap<String, String>,
    manifest: Option<Manifest>,
}

fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn source_digest(files: &BTreeMap<String, String>) -> Result<String> {
    Ok(digest(&serde_json::to_vec(files)?))
}

fn owned(name: &str) -> bool {
    name.starts_with("scripts/dst_server/")
        || matches!(
            name,
            "scripts/dst_server.lua" | "scripts/components/dst_server_runtime.lua"
        )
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
        files.keys().all(|name| owned(name)),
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
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("open script archive {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "script archive must be a regular file"
    );
    crate::archive::zip::open(file, MAX_ARCHIVE_BYTES, MAX_ENTRIES)
}

fn read_entry(archive: &mut ZipArchive<File>, name: &str) -> Result<Vec<u8>> {
    let mut file = archive.by_name(name)?;
    let size = file.size();
    ensure!(
        size <= MAX_ENTRY_BYTES,
        "script archive entry exceeds the size limit"
    );
    let mut content = Vec::new();
    (&mut file)
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut content)?;
    ensure!(
        content.len() as u64 == size,
        "script archive entry length is inconsistent"
    );
    Ok(content)
}

fn check_startup(source: &[u8]) -> Result<()> {
    let source = std::str::from_utf8(source).context("native main.lua must be UTF-8")?;
    let ast = crate::lua::parse_script(source).context("invalid native main.lua")?;
    let found = ast.nodes().stmts().any(|statement| {
        let Stmt::FunctionCall(call) = statement else {
            return false;
        };
        matches!(crate::lua::string_call(call), Some(("require", name)) if name == "globalvariableoverrides")
    });
    ensure!(
        found,
        "native main.lua no longer loads globalvariableoverrides at top level"
    );
    Ok(())
}

fn inspect(
    archive: &mut ZipArchive<File>,
    expected: Option<(&BTreeMap<String, Vec<u8>>, &str)>,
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
            serde_json::from_slice::<Manifest>(&read_entry(archive, MANIFEST)?)
                .context("invalid script bundle manifest")?,
        )
    } else {
        None
    };
    let mut files = BTreeMap::new();
    for name in names.iter().filter(|name| name.as_str() != MANIFEST) {
        files.insert(name.clone(), digest(&read_entry(archive, name)?));
    }
    let Some(manifest) = manifest else {
        ensure!(
            read_entry(archive, ENTRYPOINT)? == ORIGINAL_ENTRYPOINT,
            "native globalvariableoverrides.lua entrypoint has changed"
        );
        ensure!(
            !files.keys().any(|name| owned(name)),
            "unmanaged archive contains files in the SDK namespace"
        );
        return Ok(Inspected {
            names,
            native: files,
            manifest: None,
        });
    };
    let declared: BTreeSet<_> = manifest.sdk_files.iter().cloned().collect();
    let actual: BTreeSet<_> = files.keys().filter(|name| owned(name)).cloned().collect();
    ensure!(
        manifest.files == files
            && declared.len() == manifest.sdk_files.len()
            && declared == actual
            && files.get(ENTRYPOINT) == Some(&digest(BOOTSTRAP)),
        "managed script bundle contents do not match its manifest"
    );
    let mut native: BTreeMap<_, _> = files
        .iter()
        .filter(|(name, _)| !owned(name))
        .map(|(name, hash)| (name.clone(), hash.clone()))
        .collect();
    native.insert(ENTRYPOINT.to_owned(), digest(ORIGINAL_ENTRYPOINT));
    ensure!(
        source_digest(&native)? == manifest.source_digest,
        "managed script bundle native contents do not match its source digest"
    );
    if let Some((payload, version)) = expected {
        let expected: BTreeMap<_, _> = payload
            .iter()
            .map(|(name, bytes)| (name.clone(), digest(bytes)))
            .collect();
        let actual: BTreeMap<_, _> = files.into_iter().filter(|(name, _)| owned(name)).collect();
        ensure!(
            actual == expected && manifest.sdk_version == version,
            "managed script bundle does not match the installed SDK"
        );
    }
    Ok(Inspected {
        names,
        native,
        manifest: Some(manifest),
    })
}

/// Verify all content and the embedded SDK. Supply a trusted native source to
/// verify provenance; an archive's own manifest only detects corruption.
pub fn verify_bundle(path: impl AsRef<Path>, source: Option<&Path>) -> Result<ScriptBundle> {
    verify_with_payload(path.as_ref(), source, &payload()?, SDK_VERSION)
}

fn verify_with_payload(
    path: &Path,
    source: Option<&Path>,
    payload: &BTreeMap<String, Vec<u8>>,
    version: &str,
) -> Result<ScriptBundle> {
    let inspected = inspect(&mut open_archive(path)?, Some((payload, version)))?;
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
        sdk_version: manifest.sdk_version,
        source_digest: manifest.source_digest,
        native_files: inspected.native.len(),
        sdk_files: manifest.sdk_files.len(),
        entrypoint: ENTRYPOINT.to_owned(),
    })
}

/// Atomically build, rebuild or upgrade a bundle. Run while the game is stopped.
/// Source and output may name the same file.
pub fn build_bundle(source: impl AsRef<Path>, output: impl AsRef<Path>) -> Result<ScriptBundle> {
    build_with_payload(source.as_ref(), output.as_ref(), &payload()?, SDK_VERSION)
}

fn build_with_payload(
    source: &Path,
    output: &Path,
    payload: &BTreeMap<String, Vec<u8>>,
    version: &str,
) -> Result<ScriptBundle> {
    BundleSource::open(source)?.write(output, None, payload, version)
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
        self.write(output, seed, &payload()?, SDK_VERSION)
    }

    fn write(
        &self,
        output: &Path,
        seed: Option<u32>,
        payload: &BTreeMap<String, Vec<u8>>,
        version: &str,
    ) -> Result<ScriptBundle> {
        validate_payload(payload)?;
        let original = &mut open_archive(&self.source)?;
        let worldgen = "scripts/worldgen_main.lua";
        let seeded = seed
            .map(|seed| -> Result<_> {
                let mut bytes = format!("SEED = {seed}\n").into_bytes();
                bytes.extend(read_entry(original, worldgen)?);
                Ok(bytes)
            })
            .transpose()?;
        let mut files = self.inspected.native.clone();
        if let Some(bytes) = &seeded {
            files.insert(worldgen.into(), digest(bytes));
        }
        let native_digest = source_digest(&files)?;
        files.insert(ENTRYPOINT.to_owned(), digest(BOOTSTRAP));
        files.extend(
            payload
                .iter()
                .map(|(name, bytes)| (name.clone(), digest(bytes))),
        );
        let manifest = Manifest {
            sdk_version: version.to_owned(),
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
                .filter(|name| name.as_str() != MANIFEST && !owned(name))
            {
                let file = original.by_name(name)?;
                let replacement = if name == ENTRYPOINT {
                    Some(BOOTSTRAP)
                } else {
                    seeded.as_deref().filter(|_| name == worldgen)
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
        let mut result = verify_with_payload(temporary.path(), None, payload, version)?;
        temporary.persist(output).map_err(|error| error.error)?;
        File::open(parent)?.sync_all()?;
        result.path = std::path::absolute(output)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
