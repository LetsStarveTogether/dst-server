//! Read the same native configuration from a room or an unpacked archive.

use std::borrow::Cow;

use super::*;

enum Source<'a> {
    Room(&'a files::RoomReader),
    Archive(&'a BTreeMap<PathBuf, Vec<u8>>),
}

enum Workshop {
    CheckScript,
    DownloadList,
}

impl ClusterConfig {
    pub(crate) fn from_files(files: &BTreeMap<PathBuf, Vec<u8>>) -> Result<Self> {
        Source::Archive(files).load(&BTreeMap::new(), &BTreeMap::new(), Workshop::DownloadList)
    }

    pub fn load(room: &files::RoomReader) -> Result<Self> {
        Self::load_with_kinds(room, &BTreeMap::new(), &BTreeMap::new())
    }

    pub fn load_with_kinds(
        room: &files::RoomReader,
        world_kinds: &BTreeMap<String, String>,
        level_kinds: &BTreeMap<String, String>,
    ) -> Result<Self> {
        Source::Room(room).load(world_kinds, level_kinds, Workshop::DownloadList)
    }

    pub(crate) fn check_native_files(room: &files::RoomReader) -> Result<()> {
        Source::Room(room).load(&BTreeMap::new(), &BTreeMap::new(), Workshop::CheckScript)?;
        Ok(())
    }

    // Archive imports replace Lua files before checking cross-shard and game-mode constraints.
    pub(crate) fn load_base(room: &files::RoomReader) -> Result<types::ClusterConfig> {
        Source::Room(room).base()
    }
}

impl Source<'_> {
    fn shards(&self) -> Result<Vec<String>> {
        match self {
            Self::Room(room) => room.shard_directories(),
            Self::Archive(files) => Ok(files
                .keys()
                .filter(|path| path.components().count() == 2 && path.ends_with("server.ini"))
                .map(|path| path.iter().next().unwrap().to_string_lossy().into_owned())
                .collect()),
        }
    }

    fn bytes(&self, path: &Path) -> Result<Option<Cow<'_, [u8]>>> {
        match self {
            Self::Room(room) => Ok(room.read_optional_bytes(path)?.map(Cow::Owned)),
            Self::Archive(files) => files
                .get(path)
                .map(|bytes| {
                    ensure!(
                        bytes.len() <= files::MAX_FILE_BYTES,
                        "configuration file exceeds the byte limit"
                    );
                    Ok(Cow::Borrowed(bytes.as_slice()))
                })
                .transpose(),
        }
    }

    fn read<T>(&self, path: &Path, parse: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
        let issue = || NativeFileIssue::new(path, "cannot read native settings");
        let Some(bytes) = self.bytes(path).with_context(issue)? else {
            return Ok(None);
        };
        let text = std::str::from_utf8(&bytes)
            .context("read UTF-8 configuration text")
            .with_context(issue)?;
        parse(text).map(Some)
    }

    fn ini<T>(&self, path: &Path, parse: impl FnOnce(&str) -> Result<T>) -> Result<Option<T>> {
        // INI errors include field names and line numbers without echoing values.
        self.read(path, |s| {
            parse(s).map_err(|error| {
                let issue = NativeFileIssue::new(path, error.to_string());
                error.context(issue)
            })
        })
    }

    fn users(&self, field: &str) -> Result<Option<String>> {
        let path = PathBuf::from(format!("{field}.txt"));
        let bytes = self
            .bytes(&path)
            .with_context(|| NativeFileIssue::new(&path, "cannot read native list"))?;
        Ok(bytes.map(|bytes| {
            let users = files::permission_users(&bytes);
            if users.is_empty() {
                String::new()
            } else {
                users.join("\n") + "\n"
            }
        }))
    }

    fn base(&self) -> Result<types::ClusterConfig> {
        let path = Path::new("cluster.ini");
        let settings = self
            .ini(path, ClusterSettings::parse)?
            .with_context(|| NativeFileIssue::new(path, "missing native configuration"))?;
        let token = self
            .read(Path::new("cluster_token.txt"), |s| {
                Ok(s.strip_suffix("\r\n")
                    .or_else(|| s.strip_suffix('\n'))
                    .unwrap_or(s)
                    .to_owned())
            })?
            .unwrap_or_default();
        let mut shards = BTreeMap::new();
        for name in self.shards()? {
            let path = Path::new(&name).join("server.ini");
            if let Some(settings) = self.ini(&path, ShardSettings::parse)? {
                shards.insert(
                    name,
                    types::ShardConfig {
                        settings: settings.0,
                        mods: None,
                        world: None,
                        level: None,
                    },
                );
            }
        }
        configuration::check_native_roles(
            settings.0.shard_enabled(),
            shards.values().map(|shard| shard.settings.is_master),
        )?;
        Ok(types::ClusterConfig {
            settings: Some(settings.0),
            token: Some(token),
            shards,
            adminlist: self.users("adminlist")?,
            whitelist: self.users("whitelist")?,
            blocklist: self.users("blocklist")?,
            mod_settings: None,
            downloads: None,
        })
    }

    fn lua<T>(
        &self,
        path: &Path,
        message: &str,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Result<Option<T>> {
        self.read(path, |s| {
            parse(s).with_context(|| NativeFileIssue::new(path, message))
        })
    }

    fn load(
        &self,
        world_kinds: &BTreeMap<String, String>,
        level_kinds: &BTreeMap<String, String>,
        workshop: Workshop,
    ) -> Result<ClusterConfig> {
        let mut cluster = self.base()?;
        for (name, shard) in &mut cluster.shards {
            let dir = Path::new(name);
            shard.mods = self.lua(
                &dir.join("modoverrides.lua"),
                "invalid shard mods configuration",
                |s| Ok(ModOverrides::parse(s)?.0),
            )?;
            let world = world_kinds.get(name).map(String::as_str);
            shard.world = self.lua(
                &dir.join("worldgenoverride.lua"),
                "invalid shard world configuration",
                |s| Ok(Some(WorldgenOverride::parse_with_kind(s, world)?.0)),
            )?;
            let level = level_kinds.get(name).map(String::as_str);
            shard.level = self.lua(
                &dir.join("leveldataoverride.lua"),
                "invalid shard level configuration",
                |s| Ok(Some(LevelDataOverride::parse_with_kind(s, level)?.0)),
            )?;
        }
        cluster.mod_settings = self.lua(
            Path::new("mods/modsettings.lua"),
            "invalid Mod settings",
            |s| Ok(ModSettings::parse(s)?.0),
        )?;
        let setup = Path::new(crate::mods::SETUP);
        match workshop {
            Workshop::CheckScript => {
                self.lua(setup, "invalid Workshop downloads", |s| {
                    crate::mods::scan_setup(s).map_err(Into::into)
                })?;
            }
            Workshop::DownloadList => {
                if let Some(mut downloads) = self.lua(
                    setup,
                    "cannot read Workshop setup as a download list. Edit this file directly",
                    WorkshopDownloads::parse,
                )? {
                    downloads.exclude_enabled(&cluster.enabled_items());
                    cluster.downloads = Some(downloads.0);
                }
            }
        }
        ClusterConfig::from_data(cluster)
    }
}
