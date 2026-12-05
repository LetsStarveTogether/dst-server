//! Decode one room into memory; publishing its files is a separate operation.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::FileType;
use serde::{Deserialize, Serialize};

use super::{
    compression_worker, configuration,
    native::{self, Kind, NativeFiles, Paths},
    reader::{Action, Reader},
};
use crate::{
    configuration::{reserved_game_storage, validate_shard_name},
    files::{self, RoomLock, RoomReader},
    lua,
    saves::SnapshotRef,
    settings::{ClusterConfig, PERMISSION_FIELDS, event_game_mode, types},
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
        for key in ["recovery", "policy_state"] {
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
            ImportSource::Path(path) => RoomArchive::open(files::open_regular(&path)?)?.import()?,
            ImportSource::Archive(file) => RoomArchive::open(file)?.import()?,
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
    mut entry_type: impl FnMut(&Path) -> Result<Option<FileType>>,
) -> Result<bool> {
    if let Some(kind) = entry_type(Path::new("cluster.ini"))? {
        ensure!(
            kind == FileType::RegularFile,
            "cluster.ini must be a regular file"
        );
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

/// One indexed room, scoped to a single blocking operation.
pub(crate) struct RoomArchive {
    reader: Reader,
    paths: Paths,
    root: PathBuf,
    shards: BTreeSet<String>,
}

impl RoomArchive {
    pub(crate) async fn read<T: Send + 'static>(
        file: File,
        read: impl FnOnce(&mut Self) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        compression_worker(move || read(&mut Self::open(file)?)).await
    }

    fn open(file: File) -> Result<Self> {
        let reader = Reader::open(file)?;
        let mut paths = Paths::default();
        for entry in &reader.entries {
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

        Ok(Self {
            reader,
            paths,
            root,
            shards,
        })
    }

    fn entries(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.paths.entries().filter_map(|(path, directory)| {
            let path = path.strip_prefix(&self.root).ok()?;
            native::selected(path, &self.shards).then_some((path, directory))
        })
    }

    fn import(mut self) -> Result<NativeFiles> {
        let mut files = NativeFiles::default();
        for (path, directory) in self.entries() {
            files.observe(path, directory)?;
        }
        let plan = self.reader.select(|entry| {
            Ok(
                if let Ok(path) = entry.path.strip_prefix(&self.root)
                    && native::selected(path, &self.shards)
                    && matches!(
                        native::kind(path),
                        Some(Kind::Configuration | Kind::Progress)
                    )
                {
                    Action::Read
                } else {
                    Action::Verify
                },
            )
        })?;
        self.reader.read(&plan, |entry, bytes| {
            files.add_file(entry.path.strip_prefix(&self.root)?, bytes)
        })?;
        // Presets may precede their references in a solid archive.
        configuration::import(files, &self.shards, None, |files, presets| {
            self.reader
                .read_config_files(&self.root, &presets, |path, bytes| {
                    files.add_file(path, bytes)
                })
        })
    }

    pub(crate) fn shards(&self) -> &BTreeSet<String> {
        &self.shards
    }

    pub(crate) fn names(&self, dir: &Path, directories_only: bool) -> Vec<String> {
        self.paths
            .children(&self.root.join(dir))
            .filter(|(_, directory)| !directories_only || *directory)
            .filter_map(|(path, _)| path.file_name()?.to_str())
            .filter(|name| !native::noise(name))
            .map(str::to_owned)
            .collect()
    }

    /// Decode only generation settings and the custom presets they reference.
    pub(crate) fn config(&mut self) -> Result<crate::config::ConfigFiles> {
        let mut paths = BTreeSet::new();
        for (path, directory) in self.entries() {
            if native::kind(path) == Some(Kind::Configuration) && !path.ends_with("save/saveindex")
            {
                ensure!(!directory, "{} must be a regular file", path.display());
                paths.insert(path.to_owned());
            }
        }
        let mut files = BTreeMap::new();
        let mut size = 0;
        let mut add = |path: &Path, bytes: Vec<u8>| {
            size += bytes.len();
            ensure!(
                files.len() < files::MAX_CONFIG_FILES && size <= files::MAX_CONFIG_BYTES,
                "configuration exceeds the file count or byte limit"
            );
            files.insert(path.to_owned(), bytes);
            Ok(())
        };
        let mut presets = BTreeSet::new();
        self.reader
            .read_config_files(&self.root, &paths, |path, bytes| {
                if path.ends_with("worldgenoverride.lua") {
                    let shard = path.iter().next().unwrap().to_str().unwrap();
                    configuration::world_override(
                        shard,
                        str::from_utf8(&bytes)?,
                        None,
                        &mut presets,
                    )?;
                }
                add(path, bytes)
            })?;
        self.reader.read_config_files(&self.root, &presets, add)?;
        Ok(files)
    }

    /// Decode selected files together, preserving solid block history across members.
    pub(crate) fn read_files<T>(
        &mut self,
        paths: &mut BTreeMap<PathBuf, T>,
        limit: usize,
        mut parse: impl FnMut(&Path, &mut T, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let plan = self
            .reader
            .select_files(&self.root, limit, |path| paths.contains_key(path))?;
        let mut count = 0;
        self.reader.read(&plan, |entry, bytes| {
            let path = entry.path.strip_prefix(&self.root)?;
            parse(
                path,
                paths.get_mut(path).context("unexpected archive member")?,
                bytes,
            )?;
            count += 1;
            Ok(())
        })?;
        if count != paths.len() {
            for path in paths.keys() {
                ensure!(self.has_file(path)?, "missing snapshot {}", path.display());
            }
            bail!("archive changed during read");
        }
        Ok(())
    }

    pub(crate) fn has_file(&self, path: &Path) -> Result<bool> {
        match self.paths.entry_type(&self.root.join(path)) {
            None => Ok(false),
            Some(FileType::RegularFile) => Ok(true),
            _ => bail!("{} must be a regular archive file", path.display()),
        }
    }

    pub(crate) fn member(&mut self, path: &Path, limit: usize) -> Result<Option<Vec<u8>>> {
        if !self.has_file(path)? {
            return Ok(None);
        }
        let plan = self.reader.select_files(&self.root, limit, |p| p == path)?;
        let mut result = None;
        self.reader.read(&plan, |_, bytes| {
            result = Some(bytes);
            Ok(())
        })?;
        Ok(result)
    }
}

impl Reader {
    fn select_files(
        &self,
        root: &Path,
        limit: usize,
        select: impl Fn(&Path) -> bool,
    ) -> Result<Vec<Action>> {
        self.select(|entry| {
            if let Ok(path) = entry.path.strip_prefix(root)
                && select(path)
            {
                entry.check_size(limit)?;
                return Ok(Action::Read);
            }
            Ok(Action::Skip)
        })
    }

    fn read_config_files(
        &mut self,
        root: &Path,
        paths: &BTreeSet<PathBuf>,
        mut add: impl FnMut(&Path, Vec<u8>) -> Result<()>,
    ) -> Result<()> {
        if paths.is_empty() {
            return Ok(());
        }
        let plan = self.select_files(root, files::MAX_FILE_BYTES, |path| paths.contains(path))?;
        self.read(&plan, |entry, bytes| {
            add(entry.path.strip_prefix(root)?, bytes)
        })
    }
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
