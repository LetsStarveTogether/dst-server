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
        "require\n'globalvariableoverrides'",
        "(require\n)(\n'globalvariableoverrides'\n)",
        "do local require end; (require)('globalvariableoverrides'); local require",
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
fn startup_requires_a_direct_unshadowed_call_statement() {
    for source in [
        "local function require() end; (require)('globalvariableoverrides')",
        "require = other; require 'globalvariableoverrides'",
        "require\n('globalvariableoverrides')",
        "return require('globalvariableoverrides')",
    ] {
        assert!(check_startup(source.as_bytes()).is_err(), "{source:?}");
    }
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
fn invalid_receipt_path_preserves_the_previous_bundle() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let directory = tempfile::tempdir()?;
    let source = native(directory.path());
    let output = directory
        .path()
        .join(OsStr::from_bytes(b"managed-\xff.zip"));
    fs::write(&output, b"existing output")?;
    assert!(build_bundle(source, &output).is_err());
    assert_eq!(fs::read(output)?, b"existing output");
    Ok(())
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
