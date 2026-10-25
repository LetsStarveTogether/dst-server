//! Decode one room into memory; publishing its files is a separate operation.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{
    compression_worker, configuration,
    native::{self, Kind, NativeFiles, Paths},
    reader::{ArchiveFormat, Reader},
};
use crate::{
    configuration::{reserved_game_storage, validate_shard_name},
    files::{self, RoomLock, RoomReader},
    lua,
    maps::{MapFields, SnapshotRef},
    saves,
    settings::{ClusterConfig, PERMISSION_FIELDS, event_game_mode, types},
};
use dst_worldgen::MapView;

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
    /// Replace world and player saves while keeping the destination configuration.
    Data,
    /// Also replace Mod settings and world overrides.
    #[default]
    Runtime,
    /// Also restore network settings and ports, retaining local password and Steam restrictions.
    All,
}

/// Validated configuration and native files, retained in memory until explicitly saved.
pub struct ImportedCluster {
    configuration: ClusterConfig,
    files: BTreeMap<PathBuf, Vec<u8>>,
    worlds: BTreeMap<String, SnapshotRef>,
}

impl ImportedCluster {
    #[cfg(test)]
    pub(crate) fn configuration(&self) -> &ClusterConfig {
        &self.configuration
    }

    pub fn config(&self) -> crate::config::ClusterConfig {
        self.configuration.clone().into()
    }

    pub fn files(&self) -> &BTreeMap<PathBuf, Vec<u8>> {
        &self.files
    }

    /// Publish a new directory; existing destinations are never replaced.
    pub fn save(&self, destination: impl AsRef<Path>) -> crate::Result<()> {
        match std::fs::symlink_metadata(destination.as_ref()) {
            Ok(_) => {
                return Err(crate::Error::new(
                    crate::ErrorCode::Conflict,
                    "import destination already exists",
                ));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(anyhow::Error::new(error)
                    .context("inspect import destination")
                    .into());
            }
        }
        Ok(files::write_new_directory(
            destination.as_ref(),
            &self.files,
        )?)
    }

    /// Restore progress and runtime settings. Stop the destination Agent and games first.
    pub fn restore(
        &self,
        destination: impl AsRef<Path>,
    ) -> crate::Result<crate::config::ClusterConfig> {
        self.restore_with(destination, ImportLevel::default())
    }

    /// Every level retains the destination password, Steam group, token and permission lists.
    pub fn restore_with(
        &self,
        destination: impl AsRef<Path>,
        level: ImportLevel,
    ) -> crate::Result<crate::config::ClusterConfig> {
        Ok(self.apply(destination, level)?.into())
    }

    pub(super) fn apply(
        &self,
        destination: impl AsRef<Path>,
        level: ImportLevel,
    ) -> Result<ClusterConfig> {
        let room = RoomLock::try_acquire(destination)?;
        let source = self.configuration.data();
        let target = ClusterConfig::load_base(&room, level != ImportLevel::All)?;
        let shards = match_shards(source, &target, level)?;
        let local = target.settings.unwrap_or_default();
        let mut replaced = BTreeSet::new();
        if level == ImportLevel::All {
            replaced.insert(PathBuf::from("cluster.ini"));
        } else {
            let from = source.settings().game_mode();
            let to = local.game_mode();
            ensure!(
                event_game_mode(&from) == event_game_mode(&to),
                "cannot apply {from} saves while keeping destination game mode {to}. Use level all to import the source game mode"
            );
        }
        if level >= ImportLevel::Runtime {
            replaced.extend(["mods/modsettings.lua", crate::mods::SETUP].map(PathBuf::from));
        }
        for (from, to) in &shards {
            let snapshot = self
                .worlds
                .get(from)
                .with_context(|| format!("shard {from} has no game saves to apply"))?;
            native::validate_world(&self.files, snapshot)?;
            let directory = Path::new(to);
            replaced.insert(directory.join("save"));
            if level >= ImportLevel::Runtime {
                replaced.extend(
                    [
                        "modoverrides.lua",
                        "worldgenoverride.lua",
                        "leveldataoverride.lua",
                    ]
                    .map(|file| directory.join(file)),
                );
            }
            if level == ImportLevel::All {
                replaced.insert(directory.join("server.ini"));
            }
        }
        let mut changes = BTreeMap::new();
        let mut paths = Paths::default();
        for (path, bytes) in &self.files {
            let mut destination = path.clone();
            let mut contents = Cow::Borrowed(bytes.as_slice());
            if level == ImportLevel::All && path == Path::new("cluster.ini") {
                let settings = types::ClusterSettings {
                    cluster_password: local.cluster_password.clone(),
                    steam_group_id: local.steam_group_id,
                    steam_group_only: local.steam_group_only,
                    steam_group_admins: local.steam_group_admins,
                    ..source.settings()
                };
                contents = Cow::Owned(settings.render()?.into_bytes());
            } else if let Some(name) = path.iter().next().and_then(|part| part.to_str())
                && let Some(to) = shards.get(name)
            {
                let relative = path.strip_prefix(name)?;
                destination = Path::new(to).join(relative);
                if relative.starts_with("save/world_presets") {
                    if level == ImportLevel::Data {
                        continue;
                    }
                    if let Some(current) = native::read_preset(&room, &destination)? {
                        ensure!(
                            current == *bytes,
                            "different world preset already exists at {}",
                            destination.display()
                        );
                        continue;
                    }
                }
                if level != ImportLevel::All {
                    let encoded = target.shards[to].settings.encode_user_path();
                    if relative == Path::new("save/shardindex") {
                        let mut index = lua::parse_return_table(std::str::from_utf8(bytes)?)?;
                        index["server"] = configuration::retained_server(&local);
                        contents = Cow::Owned(native::sanitize_shard_index(index, encoded)?);
                    } else if encoded && relative.starts_with("save/session") {
                        destination = native::player_path(&destination, true)?;
                    }
                }
            }
            if destination.ancestors().any(|path| replaced.contains(path)) {
                native::validate_path(&destination)?;
                paths.insert(&destination, false)?;
                changes.insert(destination, contents);
            }
        }
        let mut state = room.read_state()?;
        let original_len = state.len();
        for key in ["agent_run", "recovery", "policy_state"] {
            state.remove(key);
        }
        if state.len() != original_len {
            replaced.insert(PathBuf::from(files::STATE_FILE));
            if !state.is_empty() {
                changes.insert(
                    PathBuf::from(files::STATE_FILE),
                    Cow::Owned(files::encode_state(&state)?),
                );
            }
        }
        room.replace_import(&changes, &replaced, ClusterConfig::load)
    }
}

fn match_shards(
    source: &types::ClusterConfig,
    target: &types::ClusterConfig,
    level: ImportLevel,
) -> Result<BTreeMap<String, String>> {
    #[derive(Clone, Copy)]
    enum Match {
        Id,
        Name,
        Role,
    }
    let source = &source.shards;
    let target = &target.shards;
    // DST always uses ID 1 for the master. An unconfigured secondary gets its ID in game.
    let id = |shard: &types::ShardConfig| {
        if shard.settings.is_master() {
            Some(1)
        } else {
            shard.settings.id()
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
            let master = shard.settings.is_master();
            if matches!(by, Match::Name)
                && target
                    .get(name)
                    .is_some_and(|existing| master != existing.settings.is_master())
            {
                bail!("shard {name} has a different master role in the destination");
            }
            let mut candidates = target.iter().filter(|(candidate, existing)| {
                !matched.values().any(|used| used == *candidate)
                    && master == existing.settings.is_master()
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

impl<P: AsRef<Path>> From<P> for ImportSource {
    fn from(path: P) -> Self {
        Self::Path(path.as_ref().to_owned())
    }
}

impl From<super::ClusterArchive> for ImportSource {
    fn from(archive: super::ClusterArchive) -> Self {
        Self::Archive(archive.into_file())
    }
}

/// Detect the layout, rebuild configuration and normalize saves entirely in memory.
pub async fn import_cluster(source: ImportSource) -> Result<ImportedCluster> {
    compression_worker(move || {
        let files = match source {
            ImportSource::Path(path) if std::fs::symlink_metadata(&path)?.is_dir() => {
                let root = directory_root(&path)?;
                let directory = RoomReader::open(root)?;
                let (files, shards) =
                    NativeFiles::read_directory(&directory, native::Conversion::Import)?;
                configuration::import(files, &shards, Some(&directory), |files, paths| {
                    files.read_presets(&directory, paths)
                })?
            }
            ImportSource::Path(path) => read_archive(open_archive_path(&path)?)?,
            ImportSource::Archive(file) => read_archive(file)?,
        };
        let worlds = files.worlds;
        let mut files = files.entries;
        // The destination's empty credentials and permission lists are never archive members.
        for field in std::iter::once("cluster_token").chain(PERMISSION_FIELDS) {
            files.insert(PathBuf::from(format!("{field}.txt")), Vec::new());
        }
        let configuration = ClusterConfig::from_files(&files)?;
        Ok(ImportedCluster {
            configuration,
            files,
            worlds,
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
    Ok(!native::select_shards(true, children, entry_type)?.is_empty())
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

    fn verify_header(&self, reader: &mut Reader<'_>) -> Result<()> {
        ensure!(
            reader.next()?.as_ref() == Some(self),
            "archive changed during read"
        );
        Ok(())
    }

    fn check_size(&self, relative: &Path, limit: usize) -> Result<()> {
        ensure!(
            self.size <= limit as u64,
            "{} exceeds {limit} bytes",
            relative.display()
        );
        Ok(())
    }

    fn read_bytes(&self, reader: &mut Reader<'_>) -> Result<Vec<u8>> {
        let mut bytes = Vec::with_capacity(self.size as usize);
        reader.take(self.size + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == self.size,
            "archive entry length is inconsistent"
        );
        Ok(bytes)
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
            let archive = sevenz_rust2::Archive::read_with_memory_limit(
                file,
                &sevenz_rust2::Password::empty(),
                128 * 1024, // KiB each for header buffers and decoder dictionaries.
            )?;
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
    let shards = native::select_shards(true, children.iter().map(String::as_str), |marker| {
        Ok(paths.entry_type(&root.join(marker)))
    })?;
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
    for entry in &entries {
        entry.verify_header(&mut reader)?;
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
    drop(reader);
    // A solid archive may store presets before their references.
    configuration::import(files, &shards, None, |files, mut presets| {
        if presets.is_empty() {
            return Ok(());
        }
        file.rewind()?;
        let mut reader = Reader::open(&mut file, format)?;
        for entry in entries {
            entry.verify_header(&mut reader)?;
            if let Ok(path) = entry.path.strip_prefix(&root)
                && presets.remove(path)
            {
                ensure!(
                    !entry.directory && entry.size <= files::MAX_FILE_BYTES as u64,
                    "invalid world preset file {}",
                    path.display()
                );
                read_file(files, path, entry.size, &mut reader)?;
                if presets.is_empty() {
                    break;
                }
            }
        }
        Ok(())
    })
}

/// Read static generation settings from a share archive without materializing progress.
pub(crate) async fn read_config_archive(path: PathBuf) -> Result<crate::config::ConfigFiles> {
    compression_worker(move || {
        let mut file = open_archive_path(&path)?;
        let archive = inspect_archive(&mut file)?;
        let mut entries = BTreeMap::new();
        let mut size = 0;
        file.rewind()?;
        let mut reader = Reader::open(&mut file, archive.format)?;
        for entry in &archive.entries {
            entry.verify_header(&mut reader)?;
            let Ok(relative) = entry.path.strip_prefix(&archive.root) else {
                continue;
            };
            if entry.directory || !native::selected(relative, &archive.shards) {
                continue;
            }
            let preset = relative.components().count() == 4
                && relative
                    .parent()
                    .is_some_and(|p| p.ends_with("save/world_presets"))
                && relative
                    .extension()
                    .is_some_and(|ext| ext == "wgp" || ext == "wsp");
            if !preset
                && (native::kind(relative) != Some(Kind::Configuration)
                    || relative.ends_with("save/saveindex"))
            {
                continue;
            }
            entry.check_size(relative, files::MAX_FILE_BYTES)?;
            size += entry.size;
            ensure!(
                entries.len() < files::MAX_CONFIG_FILES && size <= files::MAX_CONFIG_BYTES as u64,
                "configuration exceeds the file count or byte limit"
            );
            entries.insert(relative.to_owned(), entry.read_bytes(&mut reader)?);
        }
        ensure!(
            reader.next()?.is_none(),
            "archive changed during configuration read"
        );
        Ok(entries)
    })
    .await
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
        entry.verify_header(&mut reader)?;
        if entry.path == path {
            entry.check_size(relative, limit)?;
            return entry.read_bytes(&mut reader).map(Some);
        }
    }
    bail!("archive changed during map read");
}

fn scan_latest(
    file: &mut File,
    archive: &ArchiveDirectory,
    start: &SnapshotRef,
    fields: &MapFields,
) -> Result<MapView> {
    let mut directory = start.world_file()?;
    directory.pop();
    let session = archive.root.join(&directory);
    let mut selected = start.clone();
    let mut latest: Option<(u64, Result<MapView>)> = None;
    file.rewind()?;
    let mut reader = Reader::open(file, archive.format)?;
    for entry in &archive.entries {
        entry.verify_header(&mut reader)?;
        let Ok(path) = entry.path.strip_prefix(&session) else {
            continue;
        };
        let mut parts = path.iter();
        let Some(name) = parts.next().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(id) = saves::checked_snapshot_id(name)? else {
            continue;
        };
        if id > start.snapshot || latest.as_ref().is_some_and(|(best, _)| id <= *best) {
            continue;
        }
        // Archive order is arbitrary. Only a newer complete snapshot can supersede a bad one.
        let relative = directory.join(name);
        let result = if entry.directory || parts.next().is_some() {
            Err(anyhow::anyhow!(
                "{} must be a regular archive file",
                relative.display()
            ))
        } else if let Err(error) = entry.check_size(&relative, dst_worldgen::MAX_SAVE_BYTES) {
            Err(error)
        } else {
            selected.snapshot = id;
            entry
                .read_bytes(&mut reader)
                .and_then(|bytes| selected.project_complete(&bytes, fields))
        };
        if let Some(result) = result.transpose() {
            latest = Some((id, result));
        }
    }
    ensure!(reader.next()?.is_none(), "archive changed during map read");
    latest
        .with_context(|| format!("no complete world snapshot in {}", directory.display()))?
        .1
}

pub(crate) async fn read_map_archive(
    path: PathBuf,
    shard: String,
    snapshot: Option<u64>,
    fields: MapFields,
) -> Result<MapView> {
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
        let mut incomplete = 0;
        crate::maps::select_snapshot(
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
                // One in-progress save is common. Avoid rewinding solid archives for every older save.
                if incomplete == 2 {
                    return scan_latest(&mut file, &archive, selected, &fields).map(Some);
                }
                let Some(world) = read_member(
                    &mut file,
                    &archive,
                    &selected.world_file()?,
                    dst_worldgen::MAX_SAVE_BYTES,
                )?
                else {
                    return Ok(None);
                };
                let map = selected.project_complete(&world, &fields)?;
                if map.is_none() {
                    incomplete += 1;
                }
                Ok(map)
            },
        )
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
        let cluster = |master: &str, second: &str, third: &str| {
            serde_json::from_value::<types::ClusterConfig>(json!({"shards": {
                (master): {"settings": {}},
                (second): {"settings": {"is_master": false, "id": 2}},
                (third): {"settings": {"is_master": false, "id": 3}},
            }}))
            .unwrap()
        };
        let mut source = cluster("Master", "Caves", "Extra");
        let target = cluster("Surface", "Under", "Below");
        assert_eq!(
            match_shards(&source, &target, ImportLevel::Runtime).unwrap(),
            BTreeMap::from([
                ("Master".into(), "Surface".into()),
                ("Caves".into(), "Under".into()),
                ("Extra".into(), "Below".into()),
            ])
        );
        let swapped = cluster("Surface", "Extra", "Caves");
        assert_eq!(
            match_shards(&source, &swapped, ImportLevel::All).unwrap()["Caves"],
            "Caves"
        );
        for shard in source.shards.values_mut() {
            shard.settings.id = None;
        }
        assert!(match_shards(&source, &target, ImportLevel::Runtime).is_err());
        let target = cluster("Caves", "Under", "Below");
        assert!(
            match_shards(&source, &target, ImportLevel::All)
                .unwrap_err()
                .to_string()
                .contains("different master role")
        );
    }
}
