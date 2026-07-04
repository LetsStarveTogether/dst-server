//! Cross-platform bounded file I/O, path validation, glob matching, and safe ZIP opening.

use std::{
    collections::{BTreeSet, HashSet},
    fs::{self, File},
    io::{Cursor, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

use tempfile::NamedTempFile;
use zip::{
    ZipArchive,
    read::{ArchiveOffset, Config},
    result::ZipError,
};

use crate::{Error, Result};

pub(crate) const MAX_ZIP_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ZIP_DIRECTORY_BYTES: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_ZIP_ENTRIES: usize = 100_000;
pub const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;
pub(crate) const MAX_EXTRACT_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
pub(crate) const MAX_DIR_DEPTH: usize = 32;

pub(crate) const WINDOWS_RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Validate a relative asset or texture path (forward slashes, no traversal or reserved names).
pub(crate) fn validate_relative_path(raw: &str, label: &str) -> Result<()> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains(['\\', '\0', '\r', '\n'])
    {
        return Err(Error::invalid_path(format!("invalid {label}: {raw:?}")));
    }
    for segment in raw.split('/') {
        validate_segment(segment)?;
    }
    Ok(())
}

/// Validate and normalize a logical asset path (forward slashes, relative, no traversal).
pub(crate) fn normalize_logical_path(raw: &str) -> Result<&str> {
    let trimmed = raw.trim_start_matches("./");
    validate_relative_path(trimmed, "asset path")?;
    Ok(trimmed)
}

/// Validate one path segment for cross-platform safety (POSIX + Windows).
fn validate_segment(segment: &str) -> Result<()> {
    if segment.is_empty()
        || matches!(segment, "." | "..")
        || segment.contains(['/', '\\', '\0', ':', '*', '?', '"', '<', '>', '|'])
        || segment.ends_with([' ', '.'])
    {
        return Err(Error::invalid_path(format!(
            "invalid path segment: {segment:?}"
        )));
    }
    let stem = segment.split('.').next().unwrap_or(segment);
    if WINDOWS_RESERVED
        .iter()
        .any(|reserved| reserved.eq_ignore_ascii_case(stem))
    {
        return Err(Error::invalid_path(format!(
            "reserved filename segment: {segment:?}"
        )));
    }
    Ok(())
}

/// Join a validated logical asset path onto a destination root directory.
pub fn safe_join(root: &Path, logical: &str) -> Result<PathBuf> {
    let clean = normalize_logical_path(logical)?;
    let path = root.join(clean);
    // An existing symlink inside the destination could redirect extraction outside it.
    for parent in path.ancestors().skip(1).take_while(|p| *p != root) {
        match parent.symlink_metadata() {
            Ok(meta) if !meta.is_dir() => {
                return Err(Error::invalid_path(format!(
                    "expected a directory: {}",
                    parent.display()
                )));
            }
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err.into()),
            _ => {}
        }
    }
    Ok(path)
}

/// An output cannot also be the parent directory of another output.
pub(crate) fn check_case_collisions<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let mut seen = HashSet::new();
    for path in paths {
        let lower = path.to_ascii_lowercase();
        if !seen.insert(lower) {
            return Err(Error::Conflict(format!(
                "case-insensitive path collision while extracting: {path}"
            )));
        }
    }
    for path in &seen {
        if path
            .match_indices('/')
            .any(|(i, _)| seen.contains(&path[..i]))
        {
            return Err(Error::Conflict(format!("output parent is a file: {path}")));
        }
    }
    Ok(())
}

/// Open a regular (non-symlink) file cross-platform and enforce a size limit.
fn open_regular_file(path: &Path, max_bytes: u64) -> Result<(File, u64)> {
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|error| map_open_error(path, error))?
    };
    #[cfg(not(unix))]
    let file = {
        let sym = fs::symlink_metadata(path).map_err(|error| map_open_error(path, error))?;
        if sym.file_type().is_symlink() || !sym.is_file() {
            return Err(Error::invalid_path(format!(
                "expected a regular non-symlink file: {}",
                path.display()
            )));
        }
        File::open(path).map_err(|error| map_open_error(path, error))?
    };

    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(Error::invalid_path(format!(
            "expected a regular file: {}",
            path.display()
        )));
    }
    let size = meta.len();
    if size > max_bytes {
        return Err(Error::limit("file", max_bytes, size));
    }
    Ok((file, size))
}

fn map_open_error(path: &Path, error: std::io::Error) -> Error {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return Error::invalid_path(format!(
            "expected a regular non-symlink file: {}",
            path.display()
        ));
    }
    if error.kind() == std::io::ErrorKind::NotFound {
        Error::not_found(path.display().to_string())
    } else {
        Error::Io(error)
    }
}

/// Read a bounded regular file completely into memory.
pub fn read_bounded_file(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let (file, size) = open_regular_file(path, max_bytes)?;
    let mut out = Vec::with_capacity(size.min(1024 * 1024) as usize);
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut out)?;
    if out.len() as u64 > max_bytes {
        return Err(Error::limit("file", max_bytes, out.len() as u64));
    }
    Ok(out)
}

/// Reject existing destinations before starting a multi-file export.
pub fn check_output(dest: &Path, overwrite: bool) -> Result<()> {
    match dest.symlink_metadata() {
        Ok(meta) if !overwrite || meta.is_dir() => Err(Error::Conflict(format!(
            "output already exists: {}",
            dest.display()
        ))),
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err.into()),
        _ => Ok(()),
    }
}

/// Atomically write bytes to `dest`, creating parent directories when needed.
pub fn write_atomic(dest: &Path, bytes: &[u8], overwrite: bool) -> Result<()> {
    check_output(dest, overwrite)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut temp = NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    if overwrite {
        temp.persist(dest).map_err(|err| Error::Io(err.error))?;
    } else {
        temp.persist_noclobber(dest).map_err(|err| {
            if err.error.kind() == std::io::ErrorKind::AlreadyExists {
                Error::Conflict(format!("output already exists: {}", dest.display()))
            } else {
                Error::Io(err.error)
            }
        })?;
    }
    Ok(())
}

/// Lightweight cross-platform `*` and `?` wildcard matcher (case-insensitive ASCII).
pub(crate) fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t) = (pattern.as_bytes(), text.as_bytes());
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi].eq_ignore_ascii_case(&t[ti])) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

pub(crate) fn take_array<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    input.split_off(..N)?.as_array().copied()
}

fn le16(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
}

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn le64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn read_zip64_end_record<R: Read + Seek>(
    reader: &mut R,
    eocd_pos: u64,
) -> Result<Option<(u64, u64, u64, u64)>> {
    if eocd_pos < 20 {
        return Ok(None);
    }
    reader.seek(SeekFrom::Start(eocd_pos - 20))?;
    let mut locator = [0u8; 20];
    reader.read_exact(&mut locator)?;
    if &locator[..4] != b"PK\x06\x07" {
        return Ok(None);
    }
    if le32(&locator, 4) != 0 || le32(&locator, 16) != 1 {
        return Err(Error::unsupported("split ZIP64 archives are unsupported"));
    }
    let offset = le64(&locator, 8);
    if !offset
        .checked_add(56)
        .is_some_and(|end_pos| end_pos <= eocd_pos - 20)
    {
        return Err(Error::invalid_format("invalid ZIP64 end record"));
    }
    reader.seek(SeekFrom::Start(offset))?;
    let mut record = [0u8; 56];
    reader.read_exact(&mut record)?;
    if &record[..4] != b"PK\x06\x06" || le64(&record, 4) < 44 {
        return Err(Error::invalid_format("invalid ZIP64 end record"));
    }
    if offset
        .checked_add(12)
        .and_then(|start| start.checked_add(le64(&record, 4)))
        != Some(eocd_pos - 20)
    {
        return Err(Error::invalid_format("invalid ZIP64 end record size"));
    }
    if le32(&record, 16) != 0 || le32(&record, 20) != 0 || le64(&record, 24) != le64(&record, 32) {
        return Err(Error::invalid_format("split or inconsistent ZIP64 archive"));
    }
    Ok(Some((
        le64(&record, 32),
        le64(&record, 40),
        le64(&record, 48),
        offset,
    )))
}

/// Validate a ZIP's central directory before `zip` builds its name index.
/// Rejects split archives, duplicate entry names, NUL bytes, and oversized directories.
pub fn preflight_zip_directory<R: Read + Seek>(
    reader: &mut R,
    size: u64,
    max_bytes: u64,
    max_entries: usize,
) -> Result<usize> {
    if !(22..=max_bytes).contains(&size) {
        return Err(Error::invalid_format(
            "ZIP archive exceeds the size limit or is truncated",
        ));
    }
    let tail_size = size.min(65_535 + 22);
    reader.seek(SeekFrom::End(-(tail_size as i64)))?;
    let mut tail = vec![0u8; tail_size as usize];
    reader.read_exact(&mut tail)?;
    let end = (0..=tail.len() - 22)
        .rev()
        .find(|offset| {
            &tail[*offset..*offset + 4] == b"PK\x05\x06"
                && *offset + 22 + usize::from(le16(&tail, *offset + 20)) == tail.len()
        })
        .ok_or_else(|| Error::invalid_format("ZIP archive has no complete end record"))?;
    let end_record = &tail[end..end + 22];
    let eocd_pos = size - tail_size + end as u64;
    let (count, directory_size, directory_start, trailer_start) = if let Some(zip64) =
        read_zip64_end_record(reader, eocd_pos)?
    {
        // Standard ZIP64 writers may place 0xFFFF sentinels in the 16-bit EOCD disk fields.
        if !matches!(le16(end_record, 4), 0 | 0xFFFF) || !matches!(le16(end_record, 6), 0 | 0xFFFF)
        {
            return Err(Error::unsupported("split ZIP archives are unsupported"));
        }
        zip64
    } else {
        if le16(end_record, 4) != 0 || le16(end_record, 6) != 0 {
            return Err(Error::unsupported("split ZIP archives are unsupported"));
        }
        if le16(end_record, 8) != le16(end_record, 10) {
            return Err(Error::invalid_format(
                "inconsistent ZIP archive entry count",
            ));
        }
        (
            u64::from(le16(end_record, 10)),
            u64::from(le32(end_record, 12)),
            u64::from(le32(end_record, 16)),
            eocd_pos,
        )
    };
    if count > max_entries as u64 {
        return Err(Error::limit("zip entries", max_entries as u64, count));
    }
    if directory_size > MAX_ZIP_DIRECTORY_BYTES
        || directory_start.checked_add(directory_size) != Some(trailer_start)
    {
        return Err(Error::invalid_format(
            "invalid or oversized ZIP central directory",
        ));
    }
    reader.seek(SeekFrom::Start(directory_start))?;
    let mut directory = vec![0u8; directory_size as usize];
    reader.read_exact(&mut directory)?;
    let mut position = 0usize;
    let mut names = BTreeSet::new();
    while position < directory.len() {
        if directory.len() - position < 46 {
            return Err(Error::invalid_format("truncated ZIP directory entry"));
        }
        let entry = &directory[position..];
        if &entry[..4] != b"PK\x01\x02" {
            return Err(Error::invalid_format("invalid ZIP directory entry"));
        }
        let name_length = usize::from(le16(entry, 28));
        let record_length =
            46 + name_length + usize::from(le16(entry, 30)) + usize::from(le16(entry, 32));
        if record_length > entry.len() || le16(entry, 34) != 0 {
            return Err(Error::invalid_format(
                "truncated or split ZIP directory entry",
            ));
        }
        let name = &entry[46..46 + name_length];
        if name.contains(&0) {
            return Err(Error::invalid_format("ZIP archive name contains NUL"));
        }
        if !names.insert(name) {
            return Err(Error::invalid_format(
                "unsupported or duplicate ZIP archive entry",
            ));
        }
        if names.len() > max_entries {
            return Err(Error::limit(
                "zip entries",
                max_entries as u64,
                names.len() as u64,
            ));
        }
        position += record_length;
    }
    if names.len() as u64 != count {
        return Err(Error::invalid_format(
            "inconsistent ZIP archive entry count",
        ));
    }
    reader.rewind()?;
    Ok(names.len())
}

/// Validate the central directory before opening an already acquired ZIP source.
pub fn open_zip_reader<R: Read + Seek>(
    mut reader: R,
    size: u64,
    max_bytes: u64,
    max_entries: usize,
) -> Result<ZipArchive<R>> {
    let count = preflight_zip_directory(&mut reader, size, max_bytes, max_entries)?;
    let archive = ZipArchive::with_config(
        Config {
            archive_offset: ArchiveOffset::Known(0),
        },
        reader,
    )
    .map_err(|err| Error::invalid_format(format!("open ZIP archive: {err}")))?;
    if archive.len() != count {
        return Err(Error::invalid_format("duplicate ZIP archive entries"));
    }
    Ok(archive)
}

/// Open a regular ZIP file with full bounded central-directory preflight.
pub fn open_zip_file(path: &Path, max_bytes: u64, max_entries: usize) -> Result<ZipArchive<File>> {
    let (file, size) = open_regular_file(path, max_bytes)?;
    open_zip_reader(file, size, max_bytes, max_entries)
}

/// Open an in-memory ZIP buffer with bounded central-directory preflight.
pub(crate) fn open_zip_bytes<T: AsRef<[u8]>>(
    bytes: T,
    max_entries: usize,
) -> Result<ZipArchive<Cursor<T>>> {
    let size = bytes.as_ref().len() as u64;
    open_zip_reader(Cursor::new(bytes), size, MAX_ZIP_BYTES, max_entries)
}

fn map_zip_io_error(name: &str, err: std::io::Error) -> Error {
    match err.kind() {
        std::io::ErrorKind::InvalidData
        | std::io::ErrorKind::InvalidInput
        | std::io::ErrorKind::UnexpectedEof => {
            Error::invalid_format(format!("read ZIP entry {name:?}: {err}"))
        }
        _ => Error::Io(err),
    }
}

/// Read one named entry from a ZIP archive with strict decompression size enforcement.
pub fn read_zip_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    max_bytes: u64,
) -> Result<Vec<u8>> {
    let mut entry = archive.by_name(name).map_err(|err| match err {
        ZipError::FileNotFound => Error::not_found(name),
        ZipError::UnsupportedArchive(_) | ZipError::CompressionMethodNotSupported(_) => {
            Error::unsupported(format!("read ZIP entry {name:?}: {err}"))
        }
        ZipError::Io(io_err) => map_zip_io_error(name, io_err),
        other => Error::invalid_format(format!("read ZIP entry {name:?}: {other}")),
    })?;
    if entry.is_symlink() {
        return Err(Error::invalid_path(format!(
            "ZIP entry is a symlink: {name:?}"
        )));
    }
    let declared = entry.size();
    if declared > max_bytes {
        return Err(Error::limit("zip entry", max_bytes, declared));
    }
    let mut content = Vec::with_capacity(declared.min(1024 * 1024) as usize);
    (&mut entry)
        .take(declared.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(|err| map_zip_io_error(name, err))?;
    if content.len() as u64 != declared {
        return Err(Error::invalid_format(format!(
            "ZIP entry {name:?} length is inconsistent"
        )));
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_paths_cross_platform() {
        assert_eq!(
            normalize_logical_path("./images/a.tex").unwrap(),
            "images/a.tex"
        );
        assert!(normalize_logical_path("../secret").is_err());
        assert!(normalize_logical_path("/abs/path").is_err());
        assert!(normalize_logical_path("a\\b.tex").is_err());
        assert!(normalize_logical_path("dir/CON.txt").is_err());
        assert!(normalize_logical_path("dir/trailing.").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn extraction_refuses_symlinked_subdirectories() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), root.path().join("images")).unwrap();
        assert!(safe_join(root.path(), "images/sprites/a.png").is_err());
    }

    #[test]
    fn glob_matches_case_insensitively() {
        assert!(glob_match(
            "images/inventoryimages*.xml",
            "IMAGES/inventoryimages2.XML"
        ));
        assert!(glob_match("*.tex", "bigportraits/wendy.tex"));
        assert!(!glob_match("*.xml", "bigportraits/wendy.tex"));
        assert!(glob_match("a?c", "AbC"));
    }

    #[test]
    fn detects_case_collisions() {
        assert!(check_case_collisions(["a/Foo.lua", "a/bar.lua"]).is_ok());
        assert!(check_case_collisions(["a/Foo.lua", "a/foo.lua"]).is_err());
        assert!(check_case_collisions(["a/foo/x.png", "a/Foo"]).is_err());
    }

    #[test]
    fn maps_corrupt_deflated_zip_stream_to_invalid_format() {
        use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        writer.start_file("payload.bin", opts).unwrap();
        writer.write_all(&[0x5a; 256]).unwrap();
        let mut bytes = writer.finish().unwrap().into_inner();
        // Flip compressed bytes immediately after the 30-byte local header + 11-byte filename.
        bytes[41] ^= 0xff;
        bytes[42] ^= 0xff;
        let mut archive = open_zip_bytes(bytes, MAX_ZIP_ENTRIES).unwrap();
        assert!(matches!(
            read_zip_entry(&mut archive, "payload.bin", MAX_ENTRY_BYTES),
            Err(Error::InvalidFormat(_))
        ));
    }
}
