//! Bounded archive indexing and selected reads. Only TAR needs a second header scan.

use std::fs::File;
use std::io::{self, BufReader, Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use lzma_rust2::XzReader;
use mzstd::{FrameFormat, decompressor::FrameHeaderInfo};
use rustix::fs::FileType;
use sevenz_turbo::{ArchiveLimits, ArchiveReader, EncoderMethod, Password};
use zip::{CompressionMethod, ZipArchive};

use super::native::{self, Kind, MAX_BYTES, MAX_ENTRIES};
use crate::files;

const DICTIONARY_BYTES: u64 = 128 << 20;
const DICTIONARY_KIB: u32 = (DICTIONARY_BYTES >> 10) as u32;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Action {
    Skip,
    Verify,
    Read,
}

#[derive(PartialEq, Eq)]
pub(super) struct Entry {
    pub path: PathBuf,
    pub directory: bool,
    pub size: u64,
}

impl Entry {
    fn new(name: &str, directory: bool, size: u64, mode: Option<u32>) -> Result<Self> {
        ensure!(
            size <= native::MAX_BYTES,
            "archive entry exceeds the byte limit"
        );
        ensure!(
            !directory || size == 0,
            "archive directories cannot contain file data"
        );
        if let Some(mode) = mode
            && mode & libc::S_IFMT != 0
        {
            let expected = if directory {
                FileType::Directory
            } else {
                FileType::RegularFile
            };
            ensure!(
                FileType::from_raw_mode(mode) == expected,
                "archive entries must be regular files or directories"
            );
        }
        let name = name.trim_start_matches("./");
        if directory && name.is_empty() {
            return Ok(Self {
                path: PathBuf::new(),
                directory,
                size,
            });
        }
        let name = if directory {
            name.strip_suffix('/').unwrap_or(name)
        } else {
            name
        };
        ensure!(
            !name
                .split('/')
                .any(|part| part.is_empty() || matches!(part, "." | "..")),
            "archive path must be relative without traversal"
        );
        let path = PathBuf::from(name);
        // Allow one outer directory; validate the saved path after finding the root.
        native::validate_path(Path::new(path.iter().next().unwrap()))?;
        let unwrapped = path.iter().skip(1).collect::<PathBuf>();
        if !unwrapped.as_os_str().is_empty() {
            native::validate_path(&unwrapped)?;
        }
        if !directory
            && [path.as_path(), unwrapped.as_path()]
                .into_iter()
                .any(|path| native::kind(path) == Some(Kind::Configuration))
        {
            ensure!(
                size <= files::MAX_FILE_BYTES as u64,
                "configuration file exceeds the byte limit"
            );
        }
        Ok(Self {
            path,
            directory,
            size,
        })
    }

    fn decode(&self, action: Action, data: &mut dyn Read) -> io::Result<Option<Vec<u8>>> {
        let mut data = data.take(self.size + 1);
        let mut bytes = Vec::new();
        let size = match action {
            Action::Skip => return Ok(None),
            Action::Verify => io::copy(&mut data, &mut io::sink())?,
            Action::Read => data.read_to_end(&mut bytes)? as u64,
        };
        if size != self.size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "archive entry length is inconsistent",
            ));
        }
        Ok((action == Action::Read).then_some(bytes))
    }

    pub(super) fn check_size(&self, limit: usize) -> Result<()> {
        ensure!(
            self.size <= limit as u64,
            "{} exceeds {limit} bytes",
            self.path.display()
        );
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Compression {
    None,
    Gzip,
    Bzip2,
    Xz,
    Zstd,
}

pub(crate) enum Format {
    Zip,
    SevenZ,
    Rar,
    Tar(Compression),
}

impl Format {
    pub(crate) fn identify(file: &File, path: &Path) -> Result<Option<Self>> {
        Ok(Self::detect(file)?.or_else(|| Self::from_name(path)))
    }

    fn detect(file: &File) -> io::Result<Option<Self>> {
        use std::os::unix::fs::FileExt;

        let mut header = [0; 262];
        let n = file.read_at(&mut header, 0)?;
        let bytes = &header[..n];
        Ok(Some(match bytes {
            [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c, ..] => Self::SevenZ,
            [b'R', b'a', b'r', b'!', 0x1a, 7, ..] => Self::Rar,
            [b'P', b'K', 3, 4, ..] | [b'P', b'K', 5, 6, ..] => Self::Zip,
            [0x1f, 0x8b, ..] => Self::Tar(Compression::Gzip),
            [b'B', b'Z', b'h', ..] => Self::Tar(Compression::Bzip2),
            [0xfd, b'7', b'z', b'X', b'Z', 0, ..] => Self::Tar(Compression::Xz),
            _ if FrameHeaderInfo::parse(bytes, FrameFormat::Standard).is_ok() => {
                Self::Tar(Compression::Zstd)
            }
            _ if bytes.get(257..) == Some(b"ustar") => Self::Tar(Compression::None),
            _ => return Ok(None),
        }))
    }

    fn from_name(path: &Path) -> Option<Self> {
        Some(
            match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
                "zip" => Self::Zip,
                "7z" => Self::SevenZ,
                "rar" => Self::Rar,
                "tar" => Self::Tar(Compression::None),
                "gz" | "tgz" => Self::Tar(Compression::Gzip),
                "bz2" | "tbz2" => Self::Tar(Compression::Bzip2),
                "xz" | "txz" => Self::Tar(Compression::Xz),
                "zst" | "tzst" => Self::Tar(Compression::Zstd),
                _ => return None,
            },
        )
    }

    pub(super) fn media_type(self) -> &'static str {
        match self {
            Self::Zip => "application/zip",
            Self::SevenZ => "application/x-7z-compressed",
            Self::Rar => "application/vnd.rar",
            Self::Tar(Compression::None) => "application/x-tar",
            Self::Tar(Compression::Gzip) => "application/gzip",
            Self::Tar(Compression::Bzip2) => "application/x-bzip2",
            Self::Tar(Compression::Xz) => "application/x-xz",
            Self::Tar(Compression::Zstd) => "application/zstd",
        }
    }
}

enum Source {
    Zip(ZipArchive<File>),
    SevenZ(Box<ArchiveReader<File>>),
    Rar(Box<rars::Archive>),
    Tar(File, Compression),
}

pub(super) struct Reader {
    source: Source,
    pub entries: Vec<Entry>,
}

impl Reader {
    pub(super) fn open(mut file: File) -> Result<Self> {
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "archive must be a regular file");
        ensure!(meta.len() <= MAX_BYTES, "archive exceeds the byte limit");
        file.rewind()?;
        let mut entries = Vec::new();
        let mut total = 0;
        let mut push = |entry: Entry| -> Result<()> {
            total += entry.size;
            ensure!(
                total <= MAX_BYTES,
                "archive exceeds the unpacked byte limit"
            );
            ensure!(entries.len() < MAX_ENTRIES, "archive has too many entries");
            entries.push(entry);
            Ok(())
        };
        let source = match Format::detect(&file)?.unwrap_or(Format::Tar(Compression::None)) {
            Format::Zip => {
                let mut zip =
                    dst_assets::io::open_zip_reader(file, meta.len(), MAX_BYTES, MAX_ENTRIES)?;
                zip.validate_header_consistency()?;
                for index in 0..zip.len() {
                    let item = zip.by_index_data(index)?;
                    ensure!(!item.encrypted(), "encrypted archives are unsupported");
                    ensure!(!item.is_symlink(), "archive links are unsupported");
                    push(Entry::new(
                        &item.name()?,
                        item.is_dir(),
                        item.size(),
                        item.unix_mode(),
                    )?)?;
                }
                Source::Zip(zip)
            }
            Format::SevenZ => {
                // Zstd reserves 160 MiB plus input buffers. Keep the header budget independent.
                let limits = ArchiveLimits {
                    memory_limit_bytes: 192 << 20,
                    max_end_header_bytes: 128 << 20,
                    max_entries: MAX_ENTRIES as u64,
                    max_unpack_bytes: MAX_BYTES,
                    ..Default::default()
                };
                let mut reader = ArchiveReader::with_limits(file, Password::empty(), limits)?;
                reader.set_input_complete(true);
                let archive = reader.archive();
                ensure!(
                    !archive
                        .blocks
                        .iter()
                        .flat_map(|b| &b.coders)
                        .any(|c| c.encoder_method_id() == EncoderMethod::ID_AES256_SHA256),
                    "encrypted archives are unsupported"
                );
                for item in &archive.files {
                    ensure!(
                        !item.is_anti_item() && !item.is_symlink(),
                        "archive links and deletion entries are unsupported"
                    );
                    push(Entry::new(
                        item.name(),
                        item.is_directory(),
                        item.size(),
                        item.unix_mode(),
                    )?)?;
                }
                Source::SevenZ(Box::new(reader))
            }
            Format::Rar => {
                let archive = rars::ArchiveReader::read_reader_with_options(file, rar_options())?;
                ensure!(
                    !archive.is_volume(),
                    "multipart RAR archives are unsupported"
                );
                for item in archive.members() {
                    let meta = &item.meta;
                    ensure!(
                        !meta.is_split_before && !meta.is_split_after,
                        "multipart RAR archives are unsupported"
                    );
                    ensure!(!meta.is_encrypted, "encrypted archives are unsupported");
                    ensure!(!meta.is_redirection, "archive links are unsupported");
                    let mode = (meta.attr_source() == rars::AttrSource::Unix)
                        .then_some(meta.file_attr as u32);
                    let name = str::from_utf8(meta.name_bytes())?.replace('\\', "/");
                    push(Entry::new(
                        &name,
                        meta.is_directory,
                        meta.unpacked_size,
                        mode,
                    )?)?;
                }
                Source::Rar(Box::new(archive))
            }
            Format::Tar(compression) => {
                compression.visit(&mut file, |entry, _| push(entry))?;
                Source::Tar(file, compression)
            }
        };
        Ok(Self { entries, source })
    }

    /// Plan the whole batch before decoding, including per-file size checks.
    pub(super) fn select(
        &self,
        mut select: impl FnMut(&Entry) -> Result<Action>,
    ) -> Result<Vec<Action>> {
        self.entries
            .iter()
            .map(|entry| {
                if entry.directory {
                    Ok(Action::Skip)
                } else {
                    select(entry)
                }
            })
            .collect()
    }

    pub(super) fn read(
        &mut self,
        plan: &[Action],
        mut accept: impl FnMut(&Entry, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        let entries = &self.entries;
        let indices = plan
            .iter()
            .enumerate()
            .filter_map(|(i, action)| (*action != Action::Skip).then_some(i));
        match &mut self.source {
            Source::Zip(zip) => {
                for i in indices {
                    if let Some(bytes) = read_zip(zip, i, &entries[i], plan[i])? {
                        accept(&entries[i], bytes)?;
                    }
                }
            }
            Source::Rar(archive) => {
                let indices: Vec<_> = indices.collect();
                for member in archive.read_members_iter(&indices, rar_options())? {
                    let (i, bytes) = member?;
                    ensure!(
                        bytes.len() as u64 == entries[i].size,
                        "archive entry length is inconsistent"
                    );
                    if plan[i] == Action::Read {
                        accept(&entries[i], bytes)?;
                    }
                }
            }
            Source::SevenZ(reader) => {
                // Only open blocks with requested files. A solid block is decoded once.
                let mut previous = None;
                for i in indices {
                    let map = &reader.archive().stream_map;
                    let Some(block) = map.file_block_index[i] else {
                        if let Some(bytes) = entries[i].decode(plan[i], &mut io::empty())? {
                            accept(&entries[i], bytes)?;
                        }
                        continue;
                    };
                    if previous == Some(block) {
                        continue;
                    }
                    previous = Some(block);
                    let mut index = map.block_first_file_index[block];
                    let decoder = reader.block_decoder(block)?;
                    let last = plan[index..index + decoder.entry_count()]
                        .iter()
                        .rposition(|action| *action != Action::Skip)
                        .context("requested file outside its 7z block")?
                        + index;
                    // Keep application errors separate from the decoder's I/O and CRC errors.
                    let mut result = Ok(());
                    decoder.for_each_entries(&mut |_, data| {
                        let entry = &entries[index];
                        if let Some(bytes) = entry.decode(plan[index], data)? {
                            result = accept(entry, bytes);
                        }
                        index += 1;
                        Ok(result.is_ok() && index <= last)
                    })?;
                    result?;
                }
            }
            Source::Tar(file, compression) => {
                file.rewind()?;
                let mut index = 0;
                compression.visit(file, |entry, data| {
                    ensure!(
                        entries.get(index) == Some(&entry),
                        "archive changed during read"
                    );
                    if let Some(bytes) = entry.decode(plan[index], data)? {
                        accept(&entry, bytes)?;
                    }
                    index += 1;
                    Ok(())
                })?;
                ensure!(index == entries.len(), "archive changed during read");
            }
        }
        Ok(())
    }
}

fn rar_options() -> rars::ArchiveReadOptions<'static> {
    rars::ArchiveReadOptions::new()
        .with_max_header_count(2 * MAX_ENTRIES as u64 + 2)
        .with_max_header_bytes(128 << 20)
        .with_max_reader_workspace_bytes(256 << 20)
        .with_max_rar50_dictionary_bytes(DICTIONARY_BYTES)
        .with_max_total_output_bytes(MAX_BYTES)
        .with_strict_member_sizes(true)
}

impl Compression {
    fn visit(
        &self,
        file: &mut File,
        mut visit: impl FnMut(Entry, &mut dyn Read) -> Result<()>,
    ) -> Result<()> {
        let input = BufReader::new(file);
        let mut zstd = mzstd::Decompressor::default();
        let decoder: Box<dyn Read + '_> = match self {
            Self::None => Box::new(input),
            Self::Gzip => Box::new(flate2::bufread::MultiGzDecoder::new(input)),
            Self::Bzip2 => Box::new(bzip2::bufread::MultiBzDecoder::new(input)),
            Self::Xz => Box::new(XzReader::new_mem_limit(input, true, DICTIONARY_KIB)),
            Self::Zstd => Box::new(zstd.reader(input)),
        };
        let mut tar = tar::Archive::new(decoder.take(MAX_BYTES + 1));
        // Read past TAR padding to validate the compression trailer.
        tar.set_ignore_zeros(true);
        for item in tar.entries()? {
            let mut item = item?;
            let kind = item.header().entry_type();
            ensure!(
                !kind.is_symlink() && !kind.is_hard_link(),
                "archive links are unsupported"
            );
            ensure!(
                kind.is_dir() || kind.is_file(),
                "archive entries must be regular files or directories"
            );
            let entry = Entry::new(
                str::from_utf8(&item.path_bytes())?,
                kind.is_dir(),
                item.size(),
                None,
            )?;
            visit(entry, &mut item)?;
        }
        ensure!(
            tar.into_inner().limit() != 0,
            "archive exceeds the unpacked byte limit"
        );
        Ok(())
    }
}

fn read_zip(
    zip: &mut ZipArchive<File>,
    index: usize,
    entry: &Entry,
    action: Action,
) -> Result<Option<Vec<u8>>> {
    let item = zip.by_index_data(index)?;
    let method = item.compression();
    let size = item.size();
    let crc = item.crc32();
    let mut zstd = mzstd::Decompressor::default();
    // ZIP's built-in Zstd backend requires libzstd. Limit XZ/LZMA dictionaries before allocation.
    let decoder: Box<dyn Read + '_> = match method {
        CompressionMethod::ZSTD | CompressionMethod::ZSTD_DEPRECATED => {
            Box::new(zstd.reader(zip.by_index_raw(index)?))
        }
        CompressionMethod::XZ => Box::new(XzReader::new_mem_limit(
            BufReader::new(zip.by_index_raw(index)?),
            false,
            DICTIONARY_KIB,
        )),
        CompressionMethod::LZMA => {
            let mut raw = BufReader::new(zip.by_index_raw(index)?);
            let mut header = [0; 9];
            raw.read_exact(&mut header)?;
            ensure!(header[2..4] == [5, 0], "invalid ZIP LZMA properties");
            let dict = u32::from_le_bytes(header[5..].try_into()?);
            ensure!(
                lzma_rust2::lzma_get_memory_usage_by_props(dict, header[4])? <= DICTIONARY_KIB,
                "ZIP LZMA dictionary exceeds the memory limit"
            );
            Box::new(lzma_rust2::LzmaReader::new_with_props(
                raw, size, header[4], dict, None,
            )?)
        }
        _ => {
            return entry
                .decode(action, &mut zip.by_index(index)?)
                .context("verify ZIP entry length and CRC");
        }
    };
    let mut checked = flate2::CrcReader::new(decoder);
    let bytes = entry.decode(action, &mut checked)?;
    ensure!(checked.crc().sum() == crc, "ZIP entry CRC mismatch");
    Ok(bytes)
}
