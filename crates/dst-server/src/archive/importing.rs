//! Decode one room into memory; publishing its files is a separate operation.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    compression_worker, configuration,
    native::{self, Kind, NativeFiles, Paths},
    reader::{ArchiveFormat, Reader},
};
use crate::{
    configuration::{reserved_game_storage, validate_shard_name},
    files::{self, RoomLock, RoomReader},
    lua,
    settings::{ClusterConfig, PERMISSION_FIELDS, event_game_mode},
};

/// Cumulative layers applied to an existing, stopped room.
#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    Eq,
    PartialEq,
    Ord,
    PartialOrd,
    Deserialize,
    Serialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum ImportLevel {
    /// World and player saves only.
    Data,
    /// Saves, Mods and world overrides.
    #[default]
    Runtime,
    /// Also replace cluster.ini and server.ini.
    All,
}

/// Validated configuration and native files, retained in memory until explicitly saved.
pub struct ImportedCluster {
    configuration: ClusterConfig,
    files: BTreeMap<PathBuf, Vec<u8>>,
}

impl ImportedCluster {
    pub fn configuration(&self) -> &ClusterConfig {
        &self.configuration
    }

    pub fn files(&self) -> &BTreeMap<PathBuf, Vec<u8>> {
        &self.files
    }

    /// Publish a new directory; existing destinations are never replaced.
    pub fn save(&self, destination: impl AsRef<Path>) -> Result<()> {
        ensure!(
            std::fs::symlink_metadata(destination.as_ref())
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            "import destination already exists or cannot be inspected"
        );
        files::write_new_directory(destination.as_ref(), &self.files)
    }

    /// Replace selected layers while preserving the destination's other files.
    pub fn apply(
        &self,
        destination: impl AsRef<Path>,
        level: ImportLevel,
    ) -> Result<ClusterConfig> {
        let room = RoomLock::try_acquire(destination)?;
        let current = if level == ImportLevel::Data {
            ClusterConfig::load(&room)?.as_value()
        } else {
            let paths = ["cluster.ini", "cluster_token.txt"]
                .map(PathBuf::from)
                .into_iter()
                .chain(PERMISSION_FIELDS.map(|name| PathBuf::from(format!("{name}.txt"))))
                .chain(
                    room.shard_directories()?
                        .into_iter()
                        .map(|name| Path::new(&name).join("server.ini")),
                );
            let mut retained = BTreeMap::new();
            for path in paths {
                if let Some(bytes) = room.read_optional_bytes(&path)? {
                    retained.insert(path, bytes);
                }
            }
            ClusterConfig::read_files(&retained)?
        };
        let source = self.configuration.resolved();
        if level != ImportLevel::All {
            let from = source["settings"]["game_mode"].as_str().unwrap();
            let to = current["settings"]["game_mode"]
                .as_str()
                .unwrap_or("survival");
            ensure!(
                event_game_mode(from) == event_game_mode(to),
                "cannot apply {from} saves while keeping destination game mode {to}. Use level all to import the source game mode"
            );
        }
        let shards = match_shards(&source, &current, level)?;
        let imported = self.configuration.as_value();
        let mut configuration = current;
        if level >= ImportLevel::Runtime {
            for field in ["mod_settings", "downloads"] {
                configuration[field] = imported[field].clone();
            }
        }
        if level == ImportLevel::All {
            configuration["settings"] = imported["settings"].clone();
        }
        let mut replaced = BTreeSet::new();
        for (from, to) in &shards {
            ensure!(
                native::has_session_files(&self.files, from),
                "shard {from} has no game saves to apply"
            );
            replaced.insert(Path::new(to).join("save"));
            if level >= ImportLevel::Runtime {
                for (field, file) in [
                    ("mods", "modoverrides.lua"),
                    ("world", "worldgenoverride.lua"),
                    ("level", "leveldataoverride.lua"),
                ] {
                    configuration["shards"][to][field] = imported["shards"][from][field].clone();
                    replaced.insert(Path::new(to).join(file));
                }
            }
            if level == ImportLevel::All {
                configuration["shards"][to]["settings"] =
                    imported["shards"][from]["settings"].clone();
                replaced.insert(Path::new(to).join("server.ini"));
            }
        }
        if level >= ImportLevel::Runtime {
            replaced.extend(
                [
                    "mods/modsettings.lua",
                    "mods/dedicated_server_mods_setup.lua",
                ]
                .map(PathBuf::from),
            );
        }
        if level == ImportLevel::All {
            replaced.insert(PathBuf::from("cluster.ini"));
        }
        let configuration = ClusterConfig::from_value(configuration)?;
        let effective = configuration.resolved();
        let mut changes = BTreeMap::new();
        let mut paths = Paths::default();
        for (path, bytes) in &self.files {
            let mut destination = path.clone();
            let mut contents = Cow::Borrowed(bytes.as_slice());
            if let Some(name) = path.iter().next().and_then(|part| part.to_str())
                && let Some(to) = shards.get(name)
            {
                let encoded = effective["shards"][to]["settings"]["encode_user_path"] == true;
                let converted = native::player_path(path, encoded)?;
                destination = Path::new(to).join(converted.iter().skip(1).collect::<PathBuf>());
                if path == &Path::new(name).join("save/shardindex") {
                    contents = Cow::Owned(native::sanitize_shard_index(
                        lua::parse_return_table(std::str::from_utf8(bytes)?)?,
                        encoded,
                        native::Conversion::Import,
                    )?);
                }
            }
            if replaced.iter().any(|root| destination.starts_with(root)) {
                native::validate_path(&destination)?;
                paths.insert(&destination, false)?;
                changes.insert(destination, contents);
            }
        }
        let mut state = room.read_state()?;
        let original = state.clone();
        for key in ["agent_run", "recovery", "policy_state"] {
            state.remove(key);
        }
        if state != original {
            replaced.insert(PathBuf::from(files::STATE_FILE));
            changes.insert(
                PathBuf::from(files::STATE_FILE),
                Cow::Owned(serde_json::to_vec(&state)?),
            );
        }
        room.replace_import(&changes, &replaced)?;
        Ok(configuration)
    }
}

fn match_shards(
    source: &Value,
    target: &Value,
    level: ImportLevel,
) -> Result<BTreeMap<String, String>> {
    #[derive(Clone, Copy)]
    enum Match {
        Id,
        Name,
        Role,
    }
    let source = source["shards"].as_object().unwrap();
    let target = target["shards"].as_object().unwrap();
    let master = |shard: &Value| shard["settings"]["is_master"].as_bool().unwrap_or(true);
    // DST always uses ID 1 for the master. An unconfigured secondary gets its ID in game.
    let id = |shard: &Value| {
        if master(shard) {
            Some(1)
        } else {
            shard["settings"]["id"].as_u64()
        }
    };
    ensure!(
        source.len() == target.len(),
        "import and destination must have the same number of shards"
    );
    let order = if level == ImportLevel::All {
        [Match::Name, Match::Id, Match::Role]
    } else {
        [Match::Id, Match::Name, Match::Role]
    };
    let mut matched = BTreeMap::new();
    for by in order {
        for (name, shard) in source {
            if matched.contains_key(name) {
                continue;
            }
            let source_id = id(shard);
            if matches!(by, Match::Id) && source_id.is_none() {
                continue;
            }
            if matches!(by, Match::Name)
                && target
                    .get(name)
                    .is_some_and(|existing| master(shard) != master(existing))
            {
                bail!("shard {name} has a different master role in the destination");
            }
            let mut candidates = target.iter().filter(|(candidate, existing)| {
                !matched.values().any(|used| used == *candidate)
                    && master(shard) == master(existing)
                    && match by {
                        Match::Name => name == *candidate,
                        Match::Id => source_id == id(existing),
                        Match::Role => true,
                    }
            });
            let candidate = candidates.next();
            ensure!(
                candidates.next().is_none(),
                "cannot match imported shard {name}; use matching shard names or explicit IDs"
            );
            if let Some((candidate, _)) = candidate {
                matched.insert(name.clone(), candidate.clone());
            } else if let (Match::Id, Some(id)) = (by, source_id)
                && level != ImportLevel::All
            {
                bail!(
                    "shard {name} requires SHARD.id = {id}; set that ID on the destination shard or use level all to import the source settings"
                );
            } else if matches!(by, Match::Role) {
                bail!(
                    "cannot match imported shard {name} to a destination with the same master role"
                );
            }
        }
    }
    Ok(matched)
}

pub enum ImportSource {
    /// A room directory, a directory containing one room, or a supported archive file.
    Path(PathBuf),
    /// An already opened, seekable supported archive stream, including an export in RAM.
    Archive(File),
}

/// Detect the layout, rebuild configuration and normalize saves entirely in memory.
pub async fn import_cluster(source: ImportSource) -> Result<ImportedCluster> {
    compression_worker(move || {
        let directory;
        let (files, local) = match source {
            ImportSource::Path(path) if std::fs::symlink_metadata(&path)?.is_dir() => {
                let root = directory_root(&path)?;
                directory = RoomReader::open(root)?;
                (
                    NativeFiles::read_directory(&directory, native::Conversion::Import)?,
                    Some(&directory),
                )
            }
            ImportSource::Path(path) => (read_archive(open_archive_path(&path)?)?, None),
            ImportSource::Archive(file) => (read_archive(file)?, None),
        };
        let configuration = configuration::configuration(&files)?;
        let mut files = files.normalize(configuration, None, native::Conversion::Import, local)?;
        let configuration = files.configuration()?;
        files.entries.extend(
            configuration
                .files()?
                .into_iter()
                .map(|(path, text)| (path, text.into_bytes())),
        );
        Ok(ImportedCluster {
            configuration,
            files: files.entries,
        })
    })
    .await
}

fn wrapper_directory(name: &str) -> bool {
    !name.starts_with('.') && !native::noise(name)
}

fn room_root(
    directories: &[String],
    mut is_room: impl FnMut(&Path, bool) -> Result<bool>,
) -> Result<PathBuf> {
    let root = Path::new("");
    let direct = is_room(root, false)?;
    let mut roots = Vec::new();
    if direct {
        roots.push(root.to_owned());
    }
    for name in directories {
        if wrapper_directory(name)
            && !(direct && (name == "mods" || reserved_game_storage(name)))
            && is_room(Path::new(name), direct && validate_shard_name(name).is_ok())?
        {
            roots.push(PathBuf::from(name));
        }
    }
    ensure!(
        roots.len() == 1,
        "import requires exactly one room at the root or one directory below it"
    );
    Ok(roots.pop().unwrap())
}

fn is_room(
    directories: &[String],
    inside_shard: bool,
    mut entry_type: impl FnMut(&Path) -> Result<Option<libc::mode_t>>,
) -> Result<bool> {
    if let Some(mode) = entry_type(Path::new("cluster.ini"))? {
        ensure!(mode == libc::S_IFREG, "cluster.ini must be a regular file");
        return Ok(true);
    }
    // A shard's save tree holds game and Mod data, including after retirement.
    let children = directories
        .iter()
        .map(String::as_str)
        .filter(|name| !inside_shard || *name != "save");
    Ok(!native::select_shards(native::Conversion::Import, children, entry_type)?.is_empty())
}

fn directory_root(path: &Path) -> Result<PathBuf> {
    fn directories(room: &RoomReader) -> Result<Vec<String>> {
        Ok(room
            .list_directory("")?
            .into_iter()
            .filter(|(_, kind)| kind.is_dir())
            .map(|(name, _)| name)
            .collect())
    }
    let room = RoomReader::open(path)?;
    let children = directories(&room)?;
    let root = room_root(&children, |relative, inside_shard| {
        if relative.as_os_str().is_empty() {
            return is_room(&children, false, |marker| room.entry_type(marker));
        }
        let child = RoomReader::open(path.join(relative))?;
        is_room(&directories(&child)?, inside_shard, |marker| {
            child.entry_type(marker)
        })
    })?;
    Ok(path.join(root))
}

#[derive(PartialEq, Eq)]
pub(super) struct Entry {
    path: PathBuf,
    directory: bool,
    size: u64,
}

impl Entry {
    pub(super) fn new(name: &str, directory: bool, size: u64, mode: Option<u32>) -> Result<Self> {
        ensure!(
            size <= native::MAX_BYTES,
            "archive entry exceeds the byte limit"
        );
        ensure!(
            !directory || size == 0,
            "archive directories cannot contain file data"
        );
        if let Some(mode) = mode {
            let kind = mode & libc::S_IFMT;
            ensure!(
                kind == 0
                    || kind
                        == if directory {
                            libc::S_IFDIR
                        } else {
                            libc::S_IFREG
                        },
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
}

fn open_archive_path(path: &Path) -> Result<File> {
    let parent = RoomReader::open(
        path.parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    parent.open_regular(Path::new(
        path.file_name().context("archive path has no filename")?,
    ))
}

struct ArchiveDirectory {
    format: ArchiveFormat,
    entries: Vec<Entry>,
    paths: Paths,
    root: PathBuf,
    shards: BTreeSet<String>,
}

fn inspect_archive(file: &mut File) -> Result<ArchiveDirectory> {
    ensure!(
        file.metadata()?.is_file(),
        "archive stream must be a regular file"
    );
    ensure!(
        file.metadata()?.len() <= native::MAX_BYTES,
        "archive exceeds the byte limit"
    );
    file.rewind()?;
    let mut magic = [0; 6];
    file.read_exact(&mut magic)
        .context("read archive signature")?;
    file.rewind()?;
    let format = ArchiveFormat::detect(&magic);
    match format {
        ArchiveFormat::SevenZ => {
            // libarchive does not expose 7z deletion entries or Windows reparse points.
            let archive = sevenz_rust2::Archive::read(file, &sevenz_rust2::Password::empty())?;
            ensure!(
                archive.files.len() <= native::MAX_ENTRIES,
                "archive has too many entries"
            );
            for entry in archive.files {
                ensure!(
                    !entry.is_anti_item
                        && (!entry.has_windows_attributes || entry.windows_attributes & 0x400 == 0),
                    "archive links and deletion entries are unsupported"
                );
                Entry::new(
                    &entry.name,
                    entry.is_directory,
                    entry.size,
                    entry
                        .has_windows_attributes
                        .then_some(entry.windows_attributes >> 16),
                )?;
            }
        }
        ArchiveFormat::Zip => {
            super::zip::preflight_directory(file, native::MAX_BYTES, native::MAX_ENTRIES)?;
        }
        ArchiveFormat::Rar => {
            check_rar(file)?;
        }
        ArchiveFormat::GzipTar => {
            // libarchive's gzip filter does not validate the CRC or uncompressed size.
            let decoder = flate2::read::MultiGzDecoder::new(&mut *file);
            ensure!(
                std::io::copy(
                    &mut decoder.take(native::MAX_BYTES + 1),
                    &mut std::io::sink()
                )? <= native::MAX_BYTES,
                "archive exceeds the unpacked byte limit"
            );
        }
        ArchiveFormat::Tar => {}
    }
    file.rewind()?;
    let mut entries = Vec::new();
    {
        let mut reader = Reader::open(file, format)?;
        let mut bytes = 0;
        while let Some(entry) = reader.next()? {
            bytes += entry.size;
            ensure!(
                bytes <= native::MAX_BYTES,
                "archive exceeds the unpacked byte limit"
            );
            ensure!(
                entries.len() < native::MAX_ENTRIES,
                "archive has too many entries"
            );
            entries.push(entry);
        }
    }
    let mut paths = Paths::default();
    for entry in &entries {
        paths.insert(&entry.path, entry.directory)?;
    }
    let directories = |directory: &Path| -> Vec<String> {
        paths
            .children(directory)
            .filter(|(_, is_directory)| *is_directory)
            .map(|(path, _)| path.file_name().unwrap().to_str().unwrap().to_owned())
            .collect()
    };
    let root = room_root(&directories(Path::new("")), |base, inside_shard| {
        is_room(&directories(base), inside_shard, |marker| {
            Ok(paths.entry_type(&base.join(marker)))
        })
    })?;
    let children = directories(&root);
    let shards = native::select_shards(
        native::Conversion::Import,
        children.iter().map(String::as_str),
        |marker| Ok(paths.entry_type(&root.join(marker))),
    )?;
    for (path, _) in paths.entries() {
        if let Ok(relative) = path.strip_prefix(&root)
            && !relative.as_os_str().is_empty()
        {
            native::validate_path(relative)?;
        }
    }
    Ok(ArchiveDirectory {
        format,
        entries,
        paths,
        root,
        shards,
    })
}

fn read_archive(mut file: File) -> Result<NativeFiles> {
    let ArchiveDirectory {
        format,
        entries,
        paths,
        root,
        shards,
    } = inspect_archive(&mut file)?;
    let mut files = NativeFiles::default();
    for (path, directory) in paths.entries() {
        if let Ok(relative) = path.strip_prefix(&root)
            && native::selected(relative, &shards)
        {
            files.observe(relative, directory)?;
        }
    }
    drop(paths);
    file.rewind()?;
    let mut reader = Reader::open(&mut file, format)?;
    for entry in entries {
        ensure!(
            reader.next()?.as_ref() == Some(&entry),
            "archive changed during import"
        );
        if entry.directory {
            continue;
        }
        if let Ok(path) = entry.path.strip_prefix(&root)
            && native::selected(path, &shards)
            && matches!(
                native::kind(path),
                Some(Kind::Configuration | Kind::Progress)
            )
        {
            read_file(&mut files, path, entry.size, &mut reader)?;
        } else {
            ensure!(
                std::io::copy(
                    &mut (&mut reader).take(entry.size + 1),
                    &mut std::io::sink()
                )? == entry.size,
                "archive entry length is inconsistent"
            );
        }
    }
    ensure!(reader.next()?.is_none(), "archive changed during import");
    Ok(files)
}

/// Read a single verified archive member. Solid archives may need to traverse earlier members.
fn read_member(
    file: &mut File,
    archive: &ArchiveDirectory,
    relative: &Path,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let path = archive.root.join(relative);
    let Some(mode) = archive.paths.entry_type(&path) else {
        return Ok(None);
    };
    ensure!(
        mode == libc::S_IFREG,
        "{} must be a regular archive file",
        relative.display()
    );
    file.rewind()?;
    let mut reader = Reader::open(file, archive.format)?;
    for entry in &archive.entries {
        ensure!(
            reader.next()?.as_ref() == Some(entry),
            "archive changed during map read"
        );
        if entry.path == path {
            ensure!(
                entry.size <= limit as u64,
                "{} exceeds {limit} bytes",
                relative.display()
            );
            let mut bytes = Vec::with_capacity(entry.size as usize);
            reader.take(entry.size + 1).read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 == entry.size,
                "archive entry length is inconsistent"
            );
            return Ok(Some(bytes));
        }
    }
    bail!("archive changed during map read");
}

pub(crate) async fn read_map_archive(
    path: PathBuf,
    shard: String,
    snapshot: Option<u64>,
    fields: crate::maps::MapFields,
) -> Result<crate::maps::MapView> {
    compression_worker(move || {
        crate::configuration::validate_configured_shard_name(&shard)?;
        let mut file = open_archive_path(&path)?;
        let archive = inspect_archive(&mut file)?;
        ensure!(
            archive.shards.contains(&shard),
            "unknown archive shard {shard}"
        );
        let index = Path::new(&shard).join("save/shardindex");
        let index = read_member(&mut file, &archive, &index, files::MAX_FILE_BYTES)?
            .with_context(|| format!("missing {}", index.display()))?;
        let session = lua::shard_session_id(std::str::from_utf8(&index)?)?
            .with_context(|| format!("shard {shard} has no saved session"))?;
        let map = crate::maps::select_snapshot(
            &shard,
            session,
            snapshot,
            |directory| {
                Ok(archive
                    .paths
                    .children(&archive.root.join(directory))
                    .map(|(path, _)| path.file_name().unwrap().to_str().unwrap().to_owned())
                    .collect())
            },
            |selected| {
                let Some(world) = read_member(
                    &mut file,
                    &archive,
                    &selected.world_file()?,
                    dst_worldgen::MAX_SAVE_BYTES,
                )?
                else {
                    return Ok(None);
                };
                selected.project_complete(&world, &fields)
            },
        )?;
        Ok(map.map)
    })
    .await
}

fn read_file(files: &mut NativeFiles, path: &Path, size: u64, reader: &mut dyn Read) -> Result<()> {
    files.read(path, size, &mut reader.take(size + 1))?;
    ensure!(
        files.entries[path].len() as u64 == size,
        "archive entry length is inconsistent"
    );
    Ok(())
}

fn check_rar(file: &mut File) -> Result<()> {
    // libarchive can accept the last volume alone, losing earlier files.
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    if header[6] == 0 {
        ensure!(header[9] == 0x73, "invalid RAR4 main header");
        let flags = u16::from_le_bytes([header[10], header[11]]);
        ensure!(
            flags & 0x81 == 0,
            "encrypted and multipart RAR archives are unsupported"
        );
        ensure!(flags & 0x08 == 0, "solid RAR4 archives are unsupported");
    } else {
        ensure!(
            &header[..8] == b"Rar!\x1a\x07\x01\x00",
            "invalid RAR signature"
        );
        let size = rar_integer(file)?;
        ensure!(size <= 2 * 1024 * 1024, "RAR header exceeds the byte limit");
        let mut header = file.take(size);
        ensure!(
            rar_integer(&mut header)? == 1,
            "RAR archive must start with an unencrypted main header"
        );
        let flags = rar_integer(&mut header)?;
        ensure!(flags & 2 == 0, "invalid RAR5 main header");
        if flags & 1 != 0 {
            rar_integer(&mut header)?;
        }
        ensure!(
            rar_integer(&mut header)? & 1 == 0,
            "multipart RAR archives are unsupported"
        );
    }
    Ok(())
}

fn rar_integer(reader: &mut impl Read) -> Result<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let mut byte = [0];
        reader.read_exact(&mut byte)?;
        ensure!(shift != 63 || byte[0] <= 1, "RAR integer overflow");
        value |= u64::from(byte[0] & 0x7f) << shift;
        if byte[0] & 0x80 == 0 {
            return Ok(value);
        }
    }
    bail!("RAR integer overflow")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn shard_matching_uses_ids_for_multiple_secondaries_and_rejects_ambiguity() {
        let shard = |master, id| json!({"settings":{"is_master":master,"id":id}});
        let mut source = json!({"shards":{"Master":shard(true, 1),"Caves":shard(false, 2),"Extra":shard(false, 3)}});
        let mut target = json!({"shards":{"Surface":shard(true, 1),"Below":shard(false, 3),"Under":shard(false, 2)}});
        assert_eq!(
            match_shards(&source, &target, ImportLevel::Runtime).unwrap(),
            BTreeMap::from([
                ("Master".into(), "Surface".into()),
                ("Caves".into(), "Under".into()),
                ("Extra".into(), "Below".into()),
            ])
        );
        source["shards"]["Caves"]["settings"]["id"] = Value::Null;
        source["shards"]["Extra"]["settings"]["id"] = Value::Null;
        assert!(match_shards(&source, &target, ImportLevel::Runtime).is_err());
        let master = target["shards"]
            .as_object_mut()
            .unwrap()
            .remove("Surface")
            .unwrap();
        target["shards"]["Caves"] = master;
        assert!(
            match_shards(&source, &target, ImportLevel::All)
                .unwrap_err()
                .to_string()
                .contains("different master role")
        );
    }
}
