//! Read the same native configuration from a room or an unpacked archive.

use super::*;
use crate::{archive, config::ConfigFiles};

type Kinds = BTreeMap<String, String>;
type Indexes = BTreeMap<String, Value>;

struct Source<R> {
    read: R,
    count: usize,
    bytes: usize,
}

fn memory<'a>(files: &'a ConfigFiles) -> impl Fn(&Path) -> Result<Option<&'a [u8]>> {
    |path| Ok(files.get(path).map(Vec::as_slice))
}

fn directory(room: &files::RoomReader) -> impl Fn(&Path) -> Result<Option<Vec<u8>>> {
    |path| {
        if path
            .extension()
            .is_some_and(|ext| ext == "wgp" || ext == "wsp")
        {
            archive::read_preset(room, path)
        } else {
            room.read_optional_bytes(path)
        }
    }
}

impl ClusterConfig {
    pub(crate) fn from_files(files: &ConfigFiles) -> Result<Self> {
        Self::read_native(
            archive::memory_shards(files)?,
            memory(files),
            &Kinds::new(),
            &Kinds::new(),
        )
    }

    pub(crate) fn from_files_with_indexes(files: &ConfigFiles, indexes: &Indexes) -> Result<Self> {
        let mut source = Source::new(memory(files));
        let base = source.base(&archive::memory_shards(files)?, Some(indexes))?;
        source.load(base, &Kinds::new(), &Kinds::new(), false)
    }

    pub(crate) fn read_access(
        files: &ConfigFiles,
        target: &mut types::ClusterConfig,
    ) -> Result<()> {
        Source::new(memory(files)).read_access(target)
    }

    pub fn load(room: &files::RoomReader) -> Result<Self> {
        Self::load_with_kinds(room, &Kinds::new(), &Kinds::new())
    }

    pub fn load_with_kinds(
        room: &files::RoomReader,
        world_kinds: &Kinds,
        level_kinds: &Kinds,
    ) -> Result<Self> {
        Self::read_native(
            archive::directory_shards(room)?,
            directory(room),
            world_kinds,
            level_kinds,
        )
    }

    pub(crate) fn read_native<B: AsRef<[u8]> + Into<Vec<u8>>>(
        names: BTreeSet<String>,
        read: impl FnMut(&Path) -> Result<Option<B>>,
        world_kinds: &Kinds,
        level_kinds: &Kinds,
    ) -> Result<Self> {
        let mut source = Source::new(read);
        let base = source.base(&names, None)?;
        if !base.shards.is_empty() {
            return source.load(base, world_kinds, level_kinds, false);
        }
        // Only client slots derive the playable world and Mods from shard indexes.
        let mut files = ConfigFiles::new();
        let mut add = |files: &mut ConfigFiles, path: PathBuf| -> Result<()> {
            if let Some(bytes) = source.bytes(&path)? {
                files.insert(path, bytes.into());
            }
            Ok(())
        };
        for name in [
            "cluster.ini",
            "cluster_token.txt",
            "adminlist.txt",
            "whitelist.txt",
            "blocklist.txt",
            "mods/modsettings.lua",
            crate::mods::SETUP,
        ] {
            add(&mut files, name.into())?;
        }
        for name in names {
            for file in [
                "worldgenoverride.lua",
                "leveldataoverride.lua",
                "modoverrides.lua",
                "save/shardindex",
            ] {
                add(&mut files, Path::new(&name).join(file))?;
            }
        }
        archive::read_config(files, world_kinds, level_kinds, add)
    }

    pub(crate) fn check_native_files(room: &files::RoomReader) -> Result<()> {
        let mut source = Source::new(directory(room));
        let base = source.base(&archive::directory_shards(room)?, None)?;
        source.load(base, &Kinds::new(), &Kinds::new(), true)?;
        Ok(())
    }

    // A full restore discards the old indexes, including any unreadable ones.
    pub(crate) fn load_base(
        room: &files::RoomReader,
        inherit_indexes: bool,
    ) -> Result<types::ClusterConfig> {
        Source::new(directory(room)).base(
            &archive::directory_shards(room)?,
            (!inherit_indexes).then_some(&Indexes::new()),
        )
    }

    pub(crate) fn from_inherited(
        mut data: types::ClusterConfig,
        room: &files::RoomReader,
    ) -> Result<Self> {
        let mut source = Source::new(directory(room));
        let mut settings = source
            .ini(Path::new("cluster.ini"), ClusterSettings::parse_fields)?
            .unwrap_or_default();
        settings.overlay(&data.settings());
        for (name, shard) in &mut data.shards {
            configuration::validate_configured_shard_name(name)?;
            let dir = Path::new(name);
            if let Some(mut previous) =
                source.ini(&dir.join("server.ini"), ShardSettings::parse_fields)?
            {
                previous.overlay(&shard.settings);
                shard.settings = previous;
            }
        }
        data.settings = Some(settings);
        source.inherit_indexes(&mut data, None)?;
        source.finish(data, None)
    }

    // An INI edit normally needs no world or Mod scripts, which may be dynamic.
    pub(crate) fn edit_settings(
        room: &mut StoppedRoom<'_>,
        changes: &[(String, Value)],
        unset: &[String],
    ) -> Result<Vec<PathBuf>> {
        if changes.is_empty() && unset.is_empty() {
            return Ok(Vec::new());
        }
        let path = Path::new("cluster.ini");
        let previous = ClusterSettings::parse_fields(&room.read_text(path)?)?;
        let data = json!({"cluster": {"settings": previous.to_value()}});
        let mut edited = crate::rooms::edit_fields(data, Value::Null, changes, unset)?;
        let settings = types::ClusterSettings::from_value(edited["cluster"]["settings"].take())?;
        if settings == previous {
            return Ok(Vec::new());
        }
        let text = settings.render()?;
        {
            let mut source = Source::new(directory(room));
            let mut data = source.inis(&archive::directory_shards(room)?)?;
            let roles = data.shards.values().map(|shard| shard.settings.is_master);
            configuration::check_native_roles(settings.shard_enabled(), roles)?;
            for shard in data.shards.values() {
                shard.settings.check()?;
            }
            settings.check_topology(
                data.shards
                    .iter()
                    .map(|(name, shard)| (name, &shard.settings)),
                configuration::ClusterKey::Required,
            )?;
            data.settings = Some(settings);
            source.inherit_indexes(&mut data, None)?;
            if data.settings().game_mode != previous.game_mode {
                source.finish(data, None)?;
            } else {
                data.settings().validate()?;
            }
        }
        room.write_files(
            FileChanges::from([(path.to_owned(), text)]),
            Vec::new(),
            files::PermissionFiles::Preserve,
        )
    }
}

impl<B: AsRef<[u8]>, R: FnMut(&Path) -> Result<Option<B>>> Source<R> {
    fn new(read: R) -> Self {
        Self {
            read,
            count: 0,
            bytes: 0,
        }
    }

    fn bytes(&mut self, path: &Path) -> Result<Option<B>> {
        let bytes = (self.read)(path)
            .with_context(|| NativeFileIssue::new(path, "cannot read native settings"))?;
        if let Some(bytes) = &bytes {
            let bytes = bytes.as_ref();
            self.count += 1;
            self.bytes += bytes.len();
            ensure!(
                bytes.len() <= files::MAX_FILE_BYTES
                    && self.count <= files::MAX_CONFIG_FILES
                    && self.bytes <= files::MAX_CONFIG_BYTES,
                "configuration exceeds the file count or byte limit"
            );
        }
        Ok(bytes)
    }

    fn read<T>(&mut self, path: &Path, parse: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
        let Some(bytes) = self.bytes(path)? else {
            return Ok(None);
        };
        let text = std::str::from_utf8(bytes.as_ref())
            .with_context(|| NativeFileIssue::new(path, "cannot read UTF-8 configuration text"))?;
        parse(text).map(Some)
    }

    fn ini<T>(&mut self, path: &Path, parse: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
        // INI errors include field names and line numbers without echoing values.
        self.read(path, |s| {
            parse(s).map_err(|error| {
                let issue = NativeFileIssue::new(path, error.to_string());
                error.context(issue)
            })
        })
    }

    fn users(&mut self, field: &str) -> Result<Option<String>> {
        Ok(self
            .bytes(&PathBuf::from(format!("{field}.txt")))?
            .map(|bytes| {
                files::permission_users(bytes.as_ref())
                    .into_iter()
                    .map(|user| user + "\n")
                    .collect()
            }))
    }

    fn read_access(&mut self, target: &mut types::ClusterConfig) -> Result<()> {
        target.token = self.read(Path::new("cluster_token.txt"), |s| {
            Ok(s.strip_suffix("\r\n")
                .or_else(|| s.strip_suffix('\n'))
                .unwrap_or(s)
                .to_owned())
        })?;
        target.adminlist = self.users("adminlist")?;
        target.whitelist = self.users("whitelist")?;
        target.blocklist = self.users("blocklist")?;
        Ok(())
    }

    fn inherit_indexes(
        &mut self,
        cluster: &mut types::ClusterConfig,
        indexes: Option<&Indexes>,
    ) -> Result<()> {
        let settings = cluster.settings.get_or_insert_default();
        for (name, shard) in &mut cluster.shards {
            let shard = &mut shard.settings;
            if !shard.is_master() && shard.encode_user_path.is_some() {
                continue;
            }
            let loaded;
            let index = if let Some(indexes) = indexes {
                indexes.get(name)
            } else {
                loaded = self.lua(
                    &Path::new(name).join("save/shardindex"),
                    "invalid shard index",
                    lua::shard_server_settings,
                )?;
                loaded.as_ref()
            };
            let Some(index) = index else { continue };
            if shard.is_master() {
                archive::inherit_server(settings, index, false)?;
            }
            if shard.encode_user_path.is_none()
                && let Some(value) = index["server"].get("encode_user_path")
            {
                shard.encode_user_path = Some(
                    value
                        .as_bool()
                        .context("invalid shard server.encode_user_path")?,
                );
            }
        }
        Ok(())
    }

    fn inis(&mut self, names: &BTreeSet<String>) -> Result<types::ClusterConfig> {
        let mut cluster = types::ClusterConfig::default();
        for name in names {
            let path = Path::new(name).join("server.ini");
            if let Some(settings) = self.ini(&path, ShardSettings::parse_fields)? {
                cluster.shards.entry(name.clone()).or_default().settings = settings;
            }
        }
        Ok(cluster)
    }

    fn base(
        &mut self,
        names: &BTreeSet<String>,
        indexes: Option<&Indexes>,
    ) -> Result<types::ClusterConfig> {
        let mut cluster = self.inis(names)?;
        if cluster.shards.is_empty() {
            return Ok(cluster);
        }
        let settings = self
            .ini(Path::new("cluster.ini"), ClusterSettings::parse_fields)?
            .unwrap_or_default();
        configuration::check_native_roles(
            settings.shard_enabled(),
            cluster
                .shards
                .values()
                .map(|shard| shard.settings.is_master),
        )?;
        cluster.settings = Some(settings);
        self.inherit_indexes(&mut cluster, indexes)?;
        self.read_access(&mut cluster)?;
        Ok(cluster)
    }

    fn lua<T>(
        &mut self,
        path: &Path,
        message: &str,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Result<Option<T>> {
        self.read(path, |s| {
            parse(s).with_context(|| NativeFileIssue::new(path, message))
        })
    }

    fn read_override<T>(
        &mut self,
        path: PathBuf,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Result<Option<Option<T>>> {
        self.lua(&path, "invalid shard override", |s| {
            (!is_clear_override(s)).then(|| parse(s)).transpose()
        })
    }

    fn finish(
        &mut self,
        mut cluster: types::ClusterConfig,
        hints: Option<(&Kinds, &Kinds)>,
    ) -> Result<ClusterConfig> {
        // When applying a patch, only event modes depend on the retained world scripts.
        if hints.is_some() || event_game_mode(&cluster.settings().game_mode()).is_some() {
            let empty = &Kinds::new();
            let (worlds, levels) = hints.unwrap_or((empty, empty));
            for (name, shard) in &mut cluster.shards {
                let dir = Path::new(name);
                if shard.world.is_none() {
                    let kind = worlds.get(name).map(String::as_str);
                    shard.world = self.read_override(dir.join("worldgenoverride.lua"), |s| {
                        Ok(WorldgenOverride::parse_with_kind(s, kind)?.0)
                    })?;
                }
                if shard.level.is_none() {
                    let kind = levels.get(name).map(String::as_str);
                    shard.level = self.read_override(dir.join("leveldataoverride.lua"), |s| {
                        Ok(LevelDataOverride::parse_with_kind(s, kind)?.0)
                    })?;
                }
            }
        }
        ClusterConfig::from_data(cluster)
    }

    fn load(
        &mut self,
        mut cluster: types::ClusterConfig,
        world_kinds: &Kinds,
        level_kinds: &Kinds,
        check_script: bool,
    ) -> Result<ClusterConfig> {
        for (name, shard) in &mut cluster.shards {
            shard.mods = self.lua(
                &Path::new(name).join("modoverrides.lua"),
                "invalid shard mods configuration",
                |s| Ok(ModOverrides::parse(s)?.0),
            )?;
        }
        cluster.mod_settings = self.lua(
            Path::new("mods/modsettings.lua"),
            "invalid Mod settings",
            |s| Ok(ModSettings::parse(s)?.0),
        )?;
        let setup = Path::new(crate::mods::SETUP);
        if check_script {
            self.lua(setup, "invalid Workshop downloads", |s| {
                crate::mods::scan_setup(s).map_err(Into::into)
            })?;
        } else {
            cluster.downloads = self
                .read(setup, |s| WorkshopDownloads::read_extras(s, &cluster))?
                .flatten();
        }
        self.finish(cluster, Some((world_kinds, level_kinds)))
    }
}
