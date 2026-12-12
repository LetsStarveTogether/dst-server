use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use anyhow::Context;
use serde_json::Value;

use super::*;
use crate::{Error, files, model};

fn read_text(path: &Path, limit: usize) -> anyhow::Result<String> {
    let name = path.file_name().context("expected a configuration file")?;
    let reader = files::RoomReader::open(path.parent().unwrap_or(Path::new(".")))?;
    let file = reader.open_regular(name)?;
    let bytes =
        files::read_bounded_file(&file, limit as u64, "configuration exceeds the byte limit")?;
    String::from_utf8(bytes).context("configuration is not UTF-8")
}

macro_rules! native_file {
    ($($name:ident),+ $(,)?) => {$(
        impl $name {
            pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
                Self::parse(&read_text(path.as_ref(), files::MAX_FILE_BYTES)?)
            }
        }
    )+};
}

native_file!(
    ClusterSettings,
    ShardSettings,
    ModOverrides,
    WorldgenOverride,
    LevelDataOverride,
    ModSettings,
    WorkshopDownloads,
);

impl WorldgenOverride {
    pub fn parse_with_kind(source: &str, kind: Option<&str>) -> Result<Self> {
        Ok(settings::WorldgenOverride::parse_with_kind(source, kind)?.into_data())
    }
}

impl LevelDataOverride {
    pub fn parse_with_kind(source: &str, kind: Option<&str>) -> Result<Self> {
        Ok(settings::LevelDataOverride::parse_with_kind(source, kind)?.into_data())
    }
}

impl ClusterConfig {
    pub fn parse(source: &str) -> Result<Self> {
        if source.len() > files::MAX_CONFIG_BYTES {
            return Err(Error::invalid(
                "cluster",
                "configuration exceeds the byte limit",
            ));
        }
        let value: Value = model::parse_unique_json(source.as_bytes()).map_err(|e| {
            Error::invalid(
                "cluster",
                format!(
                    "invalid configuration JSON at line {}, column {}",
                    e.line(),
                    e.column()
                ),
            )
        })?;
        Self::from_value(value)
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        Self::parse(&read_text(path.as_ref(), files::MAX_CONFIG_BYTES)?)
    }

    /// Read the active shards of a dedicated room or a client save slot.
    pub fn from_dir(directory: impl AsRef<Path>) -> Result<Self> {
        Self::from_reader(&files::RoomReader::open(directory)?)
    }

    pub(crate) fn from_reader(reader: &files::RoomReader) -> Result<Self> {
        Ok(settings::ClusterConfig::load(reader)?.into())
    }

    /// Read native configuration without copying snapshots or player data.
    pub fn from_files(files: &ConfigFiles) -> Result<Self> {
        for path in files.keys() {
            files::relative_components(path)?;
        }
        Ok(settings::ClusterConfig::from_files(files)?.into())
    }

    pub(crate) fn read_native(
        shards: BTreeSet<String>,
        read: impl FnMut(&Path) -> anyhow::Result<Option<Vec<u8>>>,
    ) -> Result<Self> {
        Ok(
            settings::ClusterConfig::read_native(shards, read, &BTreeMap::new(), &BTreeMap::new())?
                .into(),
        )
    }

    pub(crate) fn inherited(
        &self,
        room: &files::RoomReader,
    ) -> anyhow::Result<settings::ClusterConfig> {
        settings::ClusterConfig::from_inherited(self.data(), room)
    }

    /// Render only the supplied files. Missing values continue to inherit on application.
    pub fn to_files(&self) -> Result<ConfigFiles> {
        let files = self.validated()?.editable_files()?;
        Ok(files
            .into_iter()
            .map(|(path, text)| (path, text.into_bytes()))
            .collect())
    }

    /// Apply offline with the room lock held, preserving live permission lists.
    /// All game processes must already have stopped.
    pub fn save(&self, directory: impl AsRef<Path>) -> Result<Vec<PathBuf>> {
        self.save_with(directory, PermissionFiles::Preserve)
    }

    pub fn save_with(
        &self,
        directory: impl AsRef<Path>,
        permissions: PermissionFiles,
    ) -> Result<Vec<PathBuf>> {
        let directory = directory.as_ref();
        files::create_directory(directory)?;
        let mut lock = files::RoomLock::try_acquire(directory)?;
        let cluster = self.inherited(&lock)?;
        Ok(cluster.save_editable(&mut lock.while_stopped(), permissions)?)
    }
}
