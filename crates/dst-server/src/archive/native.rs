//! The native files and transformations shared by import and export.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rustix::fs::FileType;
use serde_json::Value;

use crate::files::{self, IniDocument, RoomReader, render_ini};
use crate::saves::SnapshotRef;
use crate::settings::{ClusterConfig, event_game_mode, preset_kind, types::WorldgenOverride};
use crate::{configuration, lua};

pub(super) const MAX_ENTRIES: usize = 100_000;
pub(super) const MAX_BYTES: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Conversion<'a> {
    None,
    ToClient(&'a str),
    Import,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Directory,
    Configuration,
    Marker,
    Progress,
}

/// A whitelist also lets directory reads skip downloaded Mods and caches entirely.
pub(super) fn kind(path: &Path) -> Option<Kind> {
    let parts: Vec<_> = path
        .iter()
        .map(|name| name.to_str())
        .collect::<Option<_>>()?;
    if parts.iter().skip(1).any(|name| noise(name))
        || parts.first().is_some_and(|name| name.starts_with('.'))
    {
        return None;
    }
    use Kind::{Configuration, Directory, Progress};
    match parts.as_slice() {
        [] => Some(Directory),
        ["cluster.ini"] => Some(Configuration),
        [
            "mods",
            "modsettings.lua" | "dedicated_server_mods_setup.lua",
        ] => Some(Configuration),
        ["mods", ..] if parts.len() > 1 => None,
        [name] if !name.starts_with('.') && configuration::validate_shard_name(name).is_ok() => {
            Some(Directory)
        }
        ["mods"] => Some(Directory),
        [
            _,
            "server.ini" | "worldgenoverride.lua" | "leveldataoverride.lua" | "modoverrides.lua",
        ] => Some(Configuration),
        [_, "save"] | [_, "save", "session" | "mod_config_data"] => Some(Directory),
        [_, "save", "shardindex" | "saveindex"] => Some(Configuration),
        [_, "save", "shardindex_time"] => Some(Kind::Marker),
        [
            _,
            "save",
            "recipebook" | "reforged_achievements_server" | "reforged_exp_server",
        ] => Some(Progress),
        [_, "save", "session", ..] => Some(Progress),
        [_, "save", "mod_config_data", name] if name.starts_with("mod_worldjump_data_") => {
            Some(Progress)
        }
        _ => None,
    }
}

pub(super) fn noise(name: &str) -> bool {
    sdk_entry(name)
        || matches!(name, "__MACOSX" | ".DS_Store" | "Thumbs.db" | "desktop.ini")
        || name.starts_with("._")
}

pub(super) fn selected(path: &Path, shards: &BTreeSet<String>) -> bool {
    path.iter()
        .next()
        .and_then(|name| name.to_str())
        .is_some_and(|name| matches!(name, "cluster.ini" | "mods") || shards.contains(name))
}

// custompresets.lua resolves the two categories independently, even with the same ID.
fn preset_path(shard: &str, id: &str, ext: &str) -> Result<Option<PathBuf>> {
    let id = id.to_ascii_uppercase();
    if !id.starts_with("CUSTOM_") {
        return Ok(None);
    }
    ensure!(!id.contains('/'), "invalid world preset ID {id}");
    let path = Path::new(shard)
        .join("save/world_presets")
        .join(format!("{id}.{ext}"));
    // Sharing validates Windows names when inserting the file. Native readers use host paths.
    files::relative_components(&path)?;
    Ok(Some(path))
}

pub(crate) fn world_presets(shard: &str, world: &WorldgenOverride) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    if world.enabled() {
        for (id, ext) in [
            (world.settings_preset(), "wsp"),
            (world.worldgen_preset(), "wgp"),
        ] {
            if let Some(id) = id
                && let Some(path) = preset_path(shard, &id, ext)?
            {
                paths.push(path);
            }
        }
    }
    Ok(paths)
}

pub(crate) fn read_preset(room: &RoomReader, path: &Path) -> Result<Option<Vec<u8>>> {
    let parent = path.parent().unwrap();
    if room.entry_type(parent)?.is_some() {
        let name = path.file_name().unwrap().to_str().unwrap();
        let folded = name.to_lowercase();
        for (other, _) in room.list_directory(parent)? {
            ensure!(
                name == other || folded != other.to_lowercase(),
                "world preset paths collide at {}",
                path.display()
            );
        }
    }
    room.read_optional_bytes(path)
        .with_context(|| format!("read {}", path.display()))
}

pub(crate) fn require_preset(room: &RoomReader, path: &Path) -> Result<Vec<u8>> {
    read_preset(room, path)?.with_context(|| format!("missing world preset {}", path.display()))
}

fn custom_kind(text: &str) -> Result<Option<&'static str>> {
    let preset = lua::parse_return_table(text)?;
    ensure!(
        preset["baseid"].as_str().is_some_and(
            |base| !base.is_empty() && !base.to_ascii_uppercase().starts_with("CUSTOM_")
        ) && preset["name"].is_string()
            && preset["desc"].is_string()
            && preset["overrides"].is_object(),
        "invalid custom world preset"
    );
    Ok(preset_kind(preset["baseid"].as_str().unwrap()))
}

pub(super) fn select_shards<'a>(
    allow_client: bool,
    directories: impl Iterator<Item = &'a str> + Clone,
    mut entry_type: impl FnMut(&Path) -> Result<Option<FileType>>,
) -> Result<BTreeSet<String>> {
    let mut shards = BTreeSet::new();
    // Dedicated rooms retain saves after a shard is removed. Client slots can have only indexes.
    for marker in ["server.ini", "save/shardindex"] {
        for name in directories
            .clone()
            .filter(|name| !name.starts_with('.') && *name != "mods")
        {
            let path = Path::new(name).join(marker);
            if let Some(kind) = entry_type(&path)? {
                configuration::validate_configured_shard_name(name)?;
                ensure!(
                    kind == FileType::RegularFile,
                    "{} must be a regular file",
                    path.display()
                );
                shards.insert(name.to_owned());
            }
        }
        if !shards.is_empty() || !allow_client {
            break;
        }
    }
    Ok(shards)
}

pub(crate) fn directory_shards(room: &RoomReader) -> Result<BTreeSet<String>> {
    let directories = room.shard_directories()?;
    select_shards(true, directories.iter().map(String::as_str), |path| {
        room.entry_type(path)
    })
}

pub(crate) fn memory_shards(files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<BTreeSet<String>> {
    let directories = files
        .keys()
        .filter_map(|path| path.iter().next()?.to_str())
        .collect::<BTreeSet<_>>();
    select_shards(true, directories.iter().copied(), |path| {
        Ok(files.contains_key(path).then_some(FileType::RegularFile))
    })
}

pub(crate) fn validate_files(files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<()> {
    ensure!(files.len() <= MAX_ENTRIES, "native save has too many files");
    let mut paths = Paths::default();
    let mut remaining = MAX_BYTES;
    for (path, contents) in files {
        files::relative_components(path)?;
        paths.insert(path, false)?;
        remaining = remaining
            .checked_sub(contents.len() as u64)
            .context("native save exceeds the byte limit")?;
    }
    Ok(())
}

/// Include directory prefixes; raw Klei player IDs retain their significant case.
#[derive(Default)]
pub(super) struct Paths(BTreeMap<PathBuf, (PathBuf, bool)>);

impl Paths {
    fn push_key(key: &mut PathBuf, name: &str) {
        if crate::saves::raw_player_id(name).is_some()
            && key
                .parent()
                .is_some_and(|dir| dir.ends_with("save/session"))
        {
            key.push(name);
        } else {
            key.push(name.to_lowercase());
        }
    }

    fn key(path: &Path) -> Option<PathBuf> {
        let mut key = PathBuf::new();
        for part in path {
            Self::push_key(&mut key, part.to_str()?);
        }
        Some(key)
    }

    pub(super) fn entries(&self) -> impl Iterator<Item = (&Path, bool)> {
        self.0
            .values()
            .map(|(path, directory)| (path.as_path(), *directory))
    }

    // Room, shard and session paths are indexed by their folded names. Their children
    // retain the original spelling, including case-sensitive Klei player IDs.
    pub(super) fn children<'a>(
        &'a self,
        directory: &'a Path,
    ) -> impl Iterator<Item = (&'a Path, bool)> {
        let key = Self::key(directory).expect("validated directory");
        self.0
            .range(key.clone()..)
            .take_while(move |(path, _)| path.starts_with(&key))
            .map(|(_, (path, directory))| (path.as_path(), *directory))
            .filter(move |(path, _)| path.parent() == Some(directory))
    }

    pub(super) fn entry_type(&self, path: &Path) -> Option<FileType> {
        let key = Self::key(path)?;
        let (actual, directory) = self.0.get(&key)?;
        (actual == path).then_some(if *directory {
            FileType::Directory
        } else {
            FileType::RegularFile
        })
    }

    pub(super) fn insert(&mut self, path: &Path, directory: bool) -> Result<()> {
        let mut prefix = PathBuf::new();
        let mut folded = PathBuf::new();
        for part in path.iter() {
            prefix.push(part);
            let is_directory = prefix != path || directory;
            let name = part.to_str().context("archive path is not UTF-8")?;
            Self::push_key(&mut folded, name);
            if let Some((previous, was_directory)) = self.0.get(&folded) {
                ensure!(
                    previous == &prefix && *was_directory && is_directory,
                    "archive paths collide"
                );
            } else {
                self.0
                    .insert(folded.clone(), (prefix.clone(), is_directory));
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct NativeFiles {
    pub(super) entries: BTreeMap<PathBuf, Vec<u8>>,
    pub(super) indexes: BTreeMap<String, Value>,
    pub(super) worlds: BTreeMap<String, SnapshotRef>,
    paths: Paths,
    bytes: u64,
}

impl NativeFiles {
    /// Configuration reads already bounded these files relative to the native save root.
    pub(super) fn from_config(
        entries: crate::config::ConfigFiles,
        names: &BTreeSet<String>,
    ) -> Result<Self> {
        let mut files = Self {
            entries,
            ..Default::default()
        };
        for name in names {
            let index = Path::new(name).join("save/shardindex");
            if files.entries.contains_key(&index) {
                files.read_index(name, &index)?;
            }
        }
        Ok(files)
    }

    pub(super) fn read_directory(
        room: &RoomReader,
        conversion: Conversion<'_>,
    ) -> Result<(Self, BTreeSet<String>)> {
        let entries = room.list_directory("")?;
        let directories = entries
            .iter()
            .filter(|(_, kind)| kind.is_dir())
            .map(|(name, _)| name.as_str());
        let shards = select_shards(conversion == Conversion::Import, directories, |path| {
            room.entry_type(path)
        })?;
        let mut files = Self::default();
        for (name, entry) in entries {
            if selected(Path::new(&name), &shards) || !(entry.is_file() || entry.is_dir()) {
                files.visit(room, Path::new(&name), entry)?;
            }
        }
        Ok((files, shards))
    }

    pub(super) fn read_presets(
        &mut self,
        room: &RoomReader,
        paths: impl IntoIterator<Item = PathBuf>,
    ) -> Result<()> {
        for path in paths {
            let bytes = require_preset(room, &path)?;
            self.insert(path, bytes)?;
        }
        Ok(())
    }

    pub(super) fn preset_kinds(
        &self,
        shard: &str,
        world: &WorldgenOverride,
    ) -> Result<[Option<&'static str>; 2]> {
        let resolve = |id: Option<String>, ext: &str| -> Result<_> {
            let Some(id) = id else { return Ok(None) };
            if world.enabled()
                && let Some(path) = preset_path(shard, &id, ext)?
            {
                return custom_kind(self.text(&path)?)
                    .with_context(|| format!("read {}", path.display()));
            }
            Ok(preset_kind(&id))
        };
        let kinds = [
            resolve(world.worldgen_preset(), "wgp")?,
            resolve(world.settings_preset(), "wsp")?,
        ];
        if let [Some(a), Some(b)] = kinds {
            ensure!(
                a == b,
                "different world types cannot be combined on shard {shard}"
            );
        }
        Ok(kinds)
    }

    pub(super) fn observe(&mut self, path: &Path, directory: bool) -> Result<Option<Kind>> {
        let Some(kind) = kind(path) else {
            // Even an ignored child proves an unindexed session directory was in use.
            if path
                .parent()
                .is_some_and(|parent| parent.ends_with("save/session"))
            {
                self.paths.insert(path, directory)?;
            }
            return Ok(None);
        };
        ensure!(
            kind != Kind::Configuration || !directory,
            "{} must be a regular file",
            path.display()
        );
        ensure!(
            kind != Kind::Directory || directory,
            "{} must be a directory",
            path.display()
        );
        if directory || kind == Kind::Marker {
            self.paths.insert(path, directory)?;
        }
        Ok(Some(kind))
    }

    fn visit(&mut self, room: &RoomReader, path: &Path, entry: std::fs::FileType) -> Result<()> {
        let Some(kind) = self.observe(path, entry.is_dir())? else {
            return Ok(());
        };
        validate_path(path)?;
        ensure!(
            !entry.is_symlink() && (entry.is_dir() || entry.is_file()),
            "save entry {} must be a regular file or directory",
            path.display()
        );
        if kind == Kind::Marker {
            return Ok(());
        }
        if entry.is_dir() {
            for (name, child) in room.list_directory(path)? {
                self.visit(room, &path.join(name), child)?;
            }
        } else {
            let mut file = room.open_regular(path)?;
            self.read(path, file.metadata()?.len(), &mut file)?;
        }
        Ok(())
    }

    fn check_capacity(&self, size: u64) -> Result<()> {
        ensure!(
            self.entries.len() < MAX_ENTRIES,
            "native save has too many files"
        );
        ensure!(
            size <= MAX_BYTES - self.bytes,
            "native save exceeds the byte limit"
        );
        Ok(())
    }

    pub(super) fn read(&mut self, path: &Path, size: u64, source: &mut dyn Read) -> Result<()> {
        self.check_capacity(size)?;
        let mut limit = MAX_BYTES - self.bytes;
        if kind(path) == Some(Kind::Configuration) {
            limit = limit.min(files::MAX_FILE_BYTES as u64);
            ensure!(size <= limit, "configuration file exceeds the byte limit");
        }
        let bytes = files::read_bounded(source, limit, "native save exceeds the byte limit")?;
        self.add_file(path, bytes)
    }

    pub(super) fn add_file(&mut self, path: &Path, bytes: Vec<u8>) -> Result<()> {
        self.insert(path.to_owned(), bytes)?;
        let mut parts = path.iter();
        let shard = parts.next().unwrap();
        if parts.as_path() == Path::new("save/shardindex") {
            self.read_index(shard.to_str().unwrap(), path)?;
        }
        Ok(())
    }

    fn read_index(&mut self, name: &str, path: &Path) -> Result<()> {
        let index = lua::parse_return_table(self.text(path)?)
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            index["server"].is_object(),
            "{} must contain a server table",
            path.display()
        );
        self.indexes.insert(name.to_owned(), index);
        Ok(())
    }

    fn insert(&mut self, path: PathBuf, bytes: Vec<u8>) -> Result<()> {
        self.check_capacity(bytes.len() as u64)?;
        validate_path(&path)?;
        self.paths.insert(&path, false)?;
        self.bytes += bytes.len() as u64;
        self.entries.insert(path, bytes);
        Ok(())
    }

    pub(super) fn text(&self, path: &Path) -> Result<&str> {
        let bytes = self
            .entries
            .get(path)
            .with_context(|| format!("missing native file: {}", path.display()))?;
        ensure!(
            bytes.len() <= files::MAX_FILE_BYTES,
            "configuration file exceeds the byte limit"
        );
        std::str::from_utf8(bytes).context("native configuration is not UTF-8")
    }

    fn snapshot(
        &self,
        shard: &str,
        history: &crate::saves::WorldHistory,
    ) -> Result<Option<SnapshotRef>> {
        let session = self
            .indexes
            .get(shard)
            .map(crate::saves::indexed_session)
            .transpose()
            .with_context(|| format!("read {shard}/save/shardindex"))?
            .flatten();
        let head = history.check_shard(
            shard,
            session,
            |directory| {
                let names = self
                    .paths
                    .children(directory)
                    .map(|(path, _)| path.file_name().unwrap().to_str().unwrap());
                crate::saves::latest_snapshot(directory, names, |name| {
                    let bytes = self
                        .entries
                        .get(&directory.join(name))
                        .context("world snapshot must be a regular file")?;
                    Ok(bytes.len() as u64)
                })
            },
            |directory| Ok(self.paths.children(directory).next().is_some()),
            |path| Ok(self.paths.entry_type(path).is_some()),
        )?;
        Ok(session.zip(head).map(|(session, snapshot)| SnapshotRef {
            shard: shard.to_owned(),
            session: session.to_owned(),
            snapshot_id: snapshot,
        }))
    }

    pub(super) fn normalize(
        mut self,
        source: ClusterConfig,
        replacement: Option<&ClusterConfig>,
        conversion: Conversion<'_>,
        local: Option<&RoomReader>,
    ) -> Result<Self> {
        let configuration = replacement.unwrap_or(&source);
        let shards = &source.data().shards;
        let history = if let Some(room) = local {
            crate::saves::WorldHistory::read(room, shards.keys().map(String::as_str), |path| {
                self.entries
                    .get(path)
                    .is_some_and(|bytes| !bytes.is_empty())
            })?
        } else {
            crate::saves::WorldHistory::default()
        };
        let configured = &configuration.data().shards;
        ensure!(
            shards.len() == configured.len()
                && shards.iter().all(|(name, shard)| configured
                    .get(name)
                    .is_some_and(|other| shard.settings.is_master() == other.settings.is_master())),
            "archive configuration must match source shard topology"
        );
        ensure!(
            !matches!(conversion, Conversion::ToClient(_)) || shards.len() == 2,
            "client export requires exactly two shards: one master and one secondary"
        );
        if replacement.is_some() {
            let from = source.data().settings().game_mode();
            let to = configuration.data().settings().game_mode();
            ensure!(
                event_game_mode(&from) == event_game_mode(&to)
                    || !shards
                        .keys()
                        .any(|name| has_session_files(&self.entries, name)),
                "cannot export {from} saves with replacement game mode {to}"
            );
        }
        if conversion != Conversion::Import
            && let Some(room) = local
        {
            let game_mode = configuration.data().settings().game_mode();
            for (name, shard) in configured {
                if let Some(Some(world)) = &shard.world
                    && world.enabled()
                {
                    self.read_presets(room, world_presets(name, world)?)?;
                    let kinds = self.preset_kinds(name, world)?;
                    if let Some(event) = event_game_mode(&game_mode) {
                        ensure!(
                            kinds.into_iter().flatten().all(|k| k == event),
                            "world preset conflicts with {event} on shard {name}"
                        );
                    }
                }
            }
        }
        let mut targets = BTreeMap::new();
        let mut output = Self::default();
        for (name, shard) in shards {
            let encoded = shard.settings.encode_user_path();
            ensure!(
                shard.settings.is_master()
                    || shard.settings.id() == configured[name].settings.id()
                    || !has_session_files(&self.entries, name),
                "archive configuration must preserve the source shard ID for saved world {name}"
            );
            ensure!(
                conversion != Conversion::None
                    || encoded == configured[name].settings.encode_user_path(),
                "archive configuration must preserve source player path encoding"
            );
            let snapshot = self.snapshot(name, &history)?;
            let target = match conversion {
                Conversion::None => (name.as_str(), encoded),
                Conversion::ToClient(_) => {
                    let master = shard.settings.is_master();
                    ensure!(
                        !master || snapshot.is_some(),
                        "client export requires a saved master session"
                    );
                    if let Some(snapshot) = &snapshot {
                        validate_world(&self.entries, snapshot)?;
                    }
                    (if master { "Master" } else { "Caves" }, true)
                }
                Conversion::Import => {
                    if let Some(snapshot) = snapshot {
                        output.worlds.insert(name.clone(), snapshot);
                    }
                    (name.as_str(), false)
                }
            };
            if let Some(mut index) = self.indexes.remove(name) {
                if conversion != Conversion::None {
                    // ShardIndex:GetGenOptions reads world.options even on old slots without options.
                    let world = &mut index["world"];
                    if world.is_null() {
                        *world = Value::Object(Default::default());
                    }
                    ensure!(world.is_object(), "invalid world table on {name}");
                }
                if let Conversion::ToClient(slot) = conversion {
                    prepare_slot(&mut index, configuration, name, slot)?;
                }
                let bytes = sanitize_shard_index(index, target.1)
                    .with_context(|| format!("convert {name}/save/shardindex"))?;
                output.insert(Path::new(target.0).join("save/shardindex"), bytes)?;
            }
            targets.insert(name.as_str(), target);
        }
        let remap = |path: &Path| {
            let mut parts = path.iter();
            let first = parts.next().unwrap().to_str().unwrap();
            targets.get(first).map_or_else(
                || path.to_owned(),
                |(name, _)| Path::new(name).join(parts.as_path()),
            )
        };
        for (path, mut contents) in configuration.files()? {
            if kind(&path) != Some(Kind::Configuration) {
                continue;
            }
            if path.extension().is_some_and(|extension| extension == "ini") {
                let mut ini = configuration::parse_ini(&path, &contents, None)?;
                sanitize_ini(&mut ini);
                if path == Path::new("cluster.ini") {
                    ini.entry("shard".into())
                        .or_default()
                        .insert("cluster_key".into(), crate::settings::new_cluster_key()?);
                } else if path.file_name().is_some_and(|name| name == "server.ini") {
                    let (_, encoded) = targets[path.iter().next().unwrap().to_str().unwrap()];
                    ini.entry("account".into())
                        .or_default()
                        .insert("encode_user_path".into(), encoded.to_string());
                }
                contents = render_ini(&ini)?;
            }
            output.insert(remap(&path), contents.into_bytes())?;
        }
        let mut players = BTreeMap::new();
        for (mut path, bytes) in self.entries {
            let mut parts = path.iter();
            let name = parts.next().unwrap().to_str().unwrap();
            let Ok(save_path) = parts.as_path().strip_prefix("save") else {
                continue;
            };
            if save_path == Path::new("saveindex") || save_path == Path::new("shardindex") {
                continue;
            }
            let &(_, target_encoded) = targets
                .get(name)
                .context("save files have no matching shard configuration")?;
            if save_path.starts_with("session") && save_path.iter().count() >= 4 {
                // A shard can contain both spellings even when its encoding setting hasn't changed.
                let renamed = player_path(&path, target_encoded)?;
                let player: PathBuf = renamed.iter().take(5).collect();
                let original: PathBuf = path.iter().take(5).collect();
                if let Some(previous) = players.insert(player, original.clone()) {
                    ensure!(
                        previous == original,
                        "player save directories collide after conversion"
                    );
                }
                if conversion != Conversion::None {
                    path = renamed;
                }
            }
            output.insert(remap(&path), bytes)?;
        }
        Ok(output)
    }
}

pub(super) fn validate_world(
    files: &BTreeMap<PathBuf, Vec<u8>>,
    snapshot: &SnapshotRef,
) -> Result<()> {
    let path = snapshot.world_file()?;
    let bytes = files
        .get(&path)
        .with_context(|| format!("missing {}", path.display()))?;
    snapshot
        .validate_world(bytes)
        .with_context(|| format!("validate {}", path.display()))?;
    Ok(())
}

// ShardIndex:LoadEnabledServerMods prefers even an empty legacy table and skips false.
pub(super) fn mod_options_key(entry: &serde_json::Map<String, Value>) -> Option<&'static str> {
    ["config_data", "configuration_options"]
        .into_iter()
        .find(|key| entry.get(*key).is_some_and(|options| options != false))
}

fn prepare_slot(index: &mut Value, config: &ClusterConfig, name: &str, slot: &str) -> Result<()> {
    let shard = &config.data().shards[name];
    if !shard.settings.is_master() {
        return Ok(());
    }
    if index["enabled_mods"].is_null() {
        index["enabled_mods"] = match shard.mods.as_ref().and_then(|mods| mods.entries.as_ref()) {
            Some(entries) => serde_json::to_value(entries)?,
            None => Value::Object(Default::default()),
        };
    }
    let mods = index["enabled_mods"]
        .as_object_mut()
        .context("invalid enabled_mods table")?;
    // ShardIndex:LoadEnabledServerMods treats every key as a Mod, unlike modoverrides.lua.
    ensure!(
        mods.remove("client_mods_disabled")
            .is_none_or(|flag| flag.is_boolean()),
        "invalid client_mods_disabled flag"
    );
    for (name, entry) in mods {
        let entry = entry
            .as_object()
            .context("invalid client Mod configuration")?;
        if let Some(key) = mod_options_key(entry) {
            ensure!(entry[key].is_object(), "invalid {key} table for Mod {name}");
        }
    }
    // savefilterbar.lua calls string.upper on both fields in the master index.
    let server = &mut index["server"];
    let settings = config.data().settings();
    if !server["name"].is_string() {
        server["name"] = settings
            .cluster_name()
            .unwrap_or_else(|| slot.to_owned())
            .into();
    }
    if !server["description"].is_string() {
        server["description"] = settings.cluster_description().into();
    }
    Ok(())
}

pub(super) fn has_session_files(entries: &BTreeMap<PathBuf, Vec<u8>>, shard: &str) -> bool {
    let sessions = Path::new(shard).join("save/session");
    entries
        .range(sessions.clone()..)
        .next()
        .is_some_and(|(path, _)| path.starts_with(&sessions))
}

pub(crate) fn sanitize_ini(ini: &mut IniDocument) {
    for fields in ini.values_mut() {
        fields.retain(|key, _| {
            ![
                "password",
                "cluster_password",
                "cluster_key",
                "cluster_token",
                "token",
                "steam_group_id",
                "steam_group_only",
                "steam_group_admins",
            ]
            .contains(&key.as_str())
        });
    }
    ini.retain(|_, fields| !fields.is_empty());
}

pub(super) fn sanitize_shard_index(mut index: Value, encode: bool) -> Result<Vec<u8>> {
    let server = index
        .get_mut("server")
        .and_then(serde_json::Value::as_object_mut)
        .context("shard index must contain a server table")?;
    ensure!(
        server.get("use_legacy_session_path") != Some(&Value::Bool(true)),
        "legacy client sessions must be migrated by the game before transfer"
    );
    for key in [
        "password",
        "cluster_password",
        "cluster_key",
        "cluster_token",
        "token",
        "clan",
        "steam_group_id",
        "steam_group_only",
        "steam_group_admins",
    ] {
        server.remove(key);
    }
    if server
        .get("privacy_type")
        .and_then(serde_json::Value::as_u64)
        == Some(3)
    {
        server.insert("privacy_type".into(), 0.into());
    }
    server.insert("encode_user_path".into(), encode.into());
    let bytes = format!("KLEI     1 return {}\n", lua::render_literal(&index)?).into_bytes();
    ensure!(
        bytes.len() <= files::MAX_FILE_BYTES,
        "shard index exceeds the byte limit"
    );
    Ok(bytes)
}

pub(super) fn player_path(path: &Path, encoded: bool) -> Result<PathBuf> {
    let mut parts: Vec<_> = path
        .iter()
        .map(|part| part.to_str().unwrap().to_owned())
        .collect();
    if parts.len() >= 6 && parts[1] == "save" && parts[2] == "session" {
        if let Some(userid) = crate::saves::raw_player_id(&parts[4]) {
            let name = encode_klei_id(userid)?;
            parts[4] = if encoded { name } else { format!("{userid}_") };
        } else if parts[4].starts_with("A7") {
            let userid = decode_klei_id(&parts[4])?;
            if !encoded {
                parts[4] = format!("{userid}_");
            }
        }
    }
    Ok(parts.iter().collect())
}

pub(crate) fn sdk_entry(name: &str) -> bool {
    matches!(name, ".last_login" | "dst_server_driver.json")
        || [
            ".dst-",
            ".dst.",
            "..dst-",
            "..last_login.",
            ".dst_server_driver.json.",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

pub(super) fn validate_path(path: &Path) -> Result<()> {
    for name in files::relative_components(path)? {
        ensure!(
            !name.ends_with(['.', ' '])
                && !name
                    .chars()
                    .any(|c| c.is_control() || "\\:*?\"<>|".contains(c)),
            "save path is unsafe on Windows"
        );
        let base = name
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end_matches(' ')
            .to_uppercase();
        let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&base.as_str())
            || ["COM", "LPT"].iter().any(|prefix| {
                base.strip_prefix(prefix).is_some_and(|suffix| {
                    ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"].contains(&suffix)
                })
            });
        ensure!(!reserved, "save path is unsafe on Windows");
    }
    Ok(())
}

const ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz-_";
const PATH_ALPHABET: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUV";

pub fn encode_klei_id(userid: &str) -> Result<String> {
    ensure!(
        userid.len() == 11 && userid.starts_with("KU_"),
        "Klei ID must match KU_[0-9A-Za-z_-] with eight ID characters"
    );
    let mut bits = 0_u64;
    for (index, byte) in userid.bytes().enumerate() {
        if index == 2 {
            continue;
        }
        let value = ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .context("invalid Klei ID character")?;
        bits = (bits << 6) | value as u64;
    }
    Ok((0..12)
        .rev()
        .map(|index| PATH_ALPHABET[((bits >> (index * 5)) & 31) as usize] as char)
        .collect())
}

pub(crate) fn decode_klei_id(encoded: &str) -> Result<String> {
    ensure!(
        encoded.len() == 12,
        "encoded Klei ID must contain 12 characters from 0-9 and A-V"
    );
    let mut bits = 0_u64;
    for byte in encoded.bytes() {
        let value = PATH_ALPHABET
            .iter()
            .position(|candidate| *candidate == byte)
            .context("encoded Klei ID must contain 12 characters from 0-9 and A-V")?;
        bits = (bits << 5) | value as u64;
    }
    let mut userid: String = (0..10)
        .rev()
        .map(|index| ALPHABET[((bits >> (index * 6)) & 63) as usize] as char)
        .collect();
    ensure!(
        userid.starts_with("KU"),
        "encoded path does not contain a Klei ID"
    );
    userid.insert(2, '_');
    Ok(userid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_files_share_the_entry_limit_with_read_files() -> Result<()> {
        let mut files = NativeFiles::default();
        for id in 1..MAX_ENTRIES {
            let path = PathBuf::from(format!("Master/save/session/{id}"));
            files.entries.insert(path, Vec::new());
        }
        files.insert("cluster.ini".into(), Vec::new())?;
        assert_eq!(files.entries.len(), MAX_ENTRIES);
        let path = Path::new("Master/server.ini");
        let mut source = b"x".as_slice();
        assert!(files.read(path, 1, &mut source).is_err());
        assert_eq!(source, b"x");
        assert!(files.insert(path.into(), Vec::new()).is_err());
        Ok(())
    }

    #[test]
    fn native_byte_limit_applies_before_reading_and_inserting() -> Result<()> {
        let mut files = NativeFiles {
            bytes: MAX_BYTES - 1,
            ..NativeFiles::default()
        };
        let path = Path::new("cluster.ini");
        let mut source = b"xx".as_slice();
        assert!(files.read(path, 2, &mut source).is_err());
        assert_eq!(source, b"xx");
        assert!(files.insert(path.into(), source.to_vec()).is_err());
        files.insert(path.into(), vec![b'x'])?;
        assert_eq!(files.bytes, MAX_BYTES);
        Ok(())
    }

    #[test]
    fn shard_index_limit_includes_the_klei_header() -> Result<()> {
        let render = |length| {
            let index = serde_json::json!({"server": {}, "data": "a".repeat(length)});
            sanitize_shard_index(index, false)
        };
        let length = files::MAX_FILE_BYTES - render(0)?.len();
        assert_eq!(render(length)?.len(), files::MAX_FILE_BYTES);
        assert!(render(length + 1).is_err());
        Ok(())
    }
}
