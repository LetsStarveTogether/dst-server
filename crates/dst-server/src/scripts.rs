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
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};
    use zip::DateTime;

    fn native(directory: &Path) -> PathBuf {
        let path = directory.join("native.zip");
        let mut writer = ZipWriter::new(File::create(&path).unwrap());
        writer.set_comment("native archive comment").unwrap();
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .unix_permissions(0o640)
            .last_modified_time(DateTime::from_date_and_time(2026, 9, 16, 1, 2, 4).unwrap())
            .into_full_options()
            .with_file_comment("native member comment");
        for (name, content) in [
            (MAIN, b"require(\"globalvariableoverrides\")\r\n".as_slice()),
            (ENTRYPOINT, ORIGINAL_ENTRYPOINT),
            (
                "scripts/components/native.lua",
                b"-- native\r\nreturn '\xff'\0\n",
            ),
        ] {
            writer.start_file(name, options.clone()).unwrap();
            writer.write_all(content).unwrap();
        }
        writer.finish().unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        path
    }

    fn rewrite(path: &Path, changes: &[(&str, &[u8])]) {
        let mut original = ZipArchive::new(File::open(path).unwrap()).unwrap();
        let mut temporary = tempfile::NamedTempFile::new_in(path.parent().unwrap()).unwrap();
        {
            let mut writer = ZipWriter::new(temporary.as_file_mut());
            writer.set_raw_comment(original.comment().into()).unwrap();
            let mut remaining: BTreeMap<_, _> = changes.iter().copied().collect();
            for index in 0..original.len() {
                let file = original.by_index(index).unwrap();
                let name = file.name().unwrap().into_owned();
                if let Some(bytes) = remaining.remove(name.as_str()) {
                    let options = file
                        .options()
                        .into_full_options()
                        .with_file_comment(file.comment());
                    writer.start_file(name, options).unwrap();
                    writer.write_all(bytes).unwrap();
                } else {
                    writer.raw_copy_file(file).unwrap();
                }
            }
            for (name, bytes) in remaining {
                writer
                    .start_file(name, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(bytes).unwrap();
            }
            writer.finish().unwrap();
        }
        temporary.persist(path).unwrap();
    }

    #[test]
    fn per_shard_seed_precedes_native_seeding_and_leaves_source_reusable() -> Result<()> {
        let root = tempfile::tempdir()?;
        let native = native(root.path());
        let entry = "scripts/worldgen_main.lua";
        let original = b"SEED = SetWorldGenSeed(SEED)\n";
        rewrite(&native, &[(entry, original)]);
        let scripts = BundleSource::open(&native)?;
        let base = source_digest(&scripts.inspected.native)?;
        for seed in [Some(12346), Some(12347), None] {
            let output = root.path().join("out.zip");
            let built = scripts.for_seed(&output, seed)?;
            let mut expected = seed.map_or_else(Vec::new, |s| format!("SEED = {s}\n").into_bytes());
            expected.extend(original);
            assert_eq!(read_entry(&mut open_archive(&output)?, entry)?, expected);
            assert_eq!(base == built.source_digest, seed.is_none());
        }
        assert_eq!(read_entry(&mut open_archive(&native)?, entry)?, original);
        Ok(())
    }

    #[test]
    fn startup_validation_accepts_native_string_forms() {
        for source in [
            "require 'globalvariableoverrides'",
            "require[[globalvariableoverrides]]",
            "require[=[\nglobalvariableoverrides]=]",
            "require(('globalvariableoverrides'))",
            "local value = 'a\\\r\nb'; require('globalvariableoverrides')",
        ] {
            check_startup(source.as_bytes()).unwrap();
        }
        let source = format!(
            "require('globalvariableoverrides')\n{}",
            "local x = 1 + 2\n".repeat(1000)
        );
        check_startup(source.as_bytes()).unwrap();
        let nested = format!(
            "local x = {}1{}\nrequire('globalvariableoverrides')",
            "(".repeat(1000),
            ")".repeat(1000)
        );
        assert!(check_startup(nested.as_bytes()).is_err());
    }

    #[test]
    fn native_bytes_metadata_provenance_and_repeatability_survive() {
        assert_eq!(
            digest(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let directory = tempfile::tempdir().unwrap();
        let source = native(directory.path());
        let original = fs::read(&source).unwrap();
        let output = directory.path().join("managed.zip");
        let result = build_bundle(&source, &output).unwrap();
        assert_eq!(fs::read(&source).unwrap(), original);
        assert_eq!(
            fs::metadata(&output).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(verify_bundle(&output, Some(&source)).unwrap(), result);
        let mut native = open_archive(&source).unwrap();
        let mut bundled = open_archive(&output).unwrap();
        assert_eq!(native.comment(), bundled.comment());
        assert_eq!(result.native_files, native.len());
        for index in 0..native.len() {
            let old = native.by_index(index).unwrap();
            let name = old.name().unwrap().into_owned();
            let new = bundled.by_name(&name).unwrap();
            assert_eq!(
                (old.last_modified(), old.comment(), old.unix_mode()),
                (new.last_modified(), new.comment(), new.unix_mode())
            );
            drop(old);
            drop(new);
            let expected = if name == ENTRYPOINT {
                BOOTSTRAP.to_vec()
            } else {
                read_entry(&mut native, &name).unwrap()
            };
            assert_eq!(read_entry(&mut bundled, &name).unwrap(), expected);
        }
        let before = fs::read(&output).unwrap();
        assert_eq!(build_bundle(&output, &output).unwrap(), result);
        assert_eq!(fs::read(&output).unwrap(), before);
    }

    #[test]
    fn managed_upgrade_removes_obsolete_resources() {
        let directory = tempfile::tempdir().unwrap();
        let source = native(directory.path());
        let output = directory.path().join("managed.zip");
        let mut old = payload().unwrap();
        old.insert(
            "scripts/dst_server/obsolete.lua".to_owned(),
            b"return {}\n".to_vec(),
        );
        let before = build_with_payload(&source, &output, &old, "old").unwrap();
        assert!(verify_bundle(&output, None).is_err());
        let after = build_bundle(&output, &output).unwrap();
        assert_eq!(after.source_digest, before.source_digest);
        assert_eq!(after.sdk_version, SDK_VERSION);
        assert_eq!(verify_bundle(&output, Some(&source)).unwrap(), after);
        assert!(
            open_archive(&output)
                .unwrap()
                .by_name("scripts/dst_server/obsolete.lua")
                .is_err()
        );
    }

    #[test]
    fn unsafe_or_changed_sources_leave_output_untouched() {
        for (name, content) in [
            (ENTRYPOINT, b"-- upstream changed\n".as_slice()),
            (MAIN, b"return {}\n"),
            (MAIN, b"-- require('globalvariableoverrides')\n"),
            (
                MAIN,
                b"if false then require('globalvariableoverrides') end\n",
            ),
            (
                MAIN,
                b"function helper() require('globalvariableoverrides') end\n",
            ),
            ("scripts/dst_server/custom.lua", b"return {}\n"),
            ("scripts/../outside.lua", b"return {}\n"),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let source = native(directory.path());
            rewrite(&source, &[(name, content)]);
            let output = directory.path().join("managed.zip");
            fs::write(&output, b"existing output").unwrap();
            assert!(build_bundle(&source, &output).is_err(), "accepted {name}");
            assert_eq!(fs::read(output).unwrap(), b"existing output");
            assert_eq!(fs::read_dir(directory.path()).unwrap().count(), 2);
        }
    }

    #[test]
    fn corruption_and_wrong_native_source_are_rejected() {
        for name in [
            "scripts/components/native.lua",
            "scripts/dst_server/bootstrap.lua",
            ENTRYPOINT,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let source = native(directory.path());
            let output = directory.path().join("managed.zip");
            build_bundle(&source, &output).unwrap();
            rewrite(&output, &[(name, b"tampered\n")]);
            let before = fs::read(&output).unwrap();
            assert!(verify_bundle(&output, None).is_err());
            assert!(build_bundle(&output, &output).is_err());
            assert_eq!(fs::read(&output).unwrap(), before);
        }
        let directory = tempfile::tempdir().unwrap();
        let source = native(directory.path());
        let output = directory.path().join("managed.zip");
        build_bundle(&source, &output).unwrap();
        rewrite(
            &source,
            &[("scripts/components/native.lua", b"different native version")],
        );
        assert!(verify_bundle(output, Some(&source)).is_err());
    }

    #[test]
    fn directory_limits_and_duplicate_records_are_checked_before_zip_indexing() {
        let le16 = |bytes: &[u8], offset: usize| {
            u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
        };
        let le32 = |bytes: &[u8], offset: usize| {
            u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
        };
        let directory = tempfile::tempdir().unwrap();
        let source = native(directory.path());
        let bytes = fs::read(&source).unwrap();
        let end = bytes
            .windows(4)
            .rposition(|part| part == b"PK\x05\x06")
            .unwrap();
        let start = le32(&bytes, end + 16) as usize;
        let length = 46
            + usize::from(le16(&bytes, start + 28))
            + usize::from(le16(&bytes, start + 30))
            + usize::from(le16(&bytes, start + 32));
        let mut duplicate = bytes[..end].to_vec();
        duplicate.extend_from_slice(&bytes[start..start + length]);
        let mut end_record = bytes[end..].to_vec();
        let count = le16(&end_record, 10) + 1;
        end_record[8..10].copy_from_slice(&count.to_le_bytes());
        end_record[10..12].copy_from_slice(&count.to_le_bytes());
        let size = le32(&end_record, 12) + length as u32;
        end_record[12..16].copy_from_slice(&size.to_le_bytes());
        duplicate.extend_from_slice(&end_record);
        fs::write(&source, duplicate).unwrap();
        assert!(
            open_archive(&source)
                .unwrap_err()
                .to_string()
                .contains("duplicate")
        );
        let mut excessive = bytes.clone();
        let count = (MAX_ENTRIES as u16 + 1).to_le_bytes();
        excessive[end + 8..end + 10].copy_from_slice(&count);
        excessive[end + 10..end + 12].copy_from_slice(&count);
        fs::write(&source, excessive).unwrap();
        assert!(
            open_archive(&source)
                .unwrap_err()
                .to_string()
                .contains("too many")
        );
    }
}
