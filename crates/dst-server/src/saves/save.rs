use std::{borrow::Cow, collections::BTreeSet, fmt, path::Path, sync::Arc};

use anyhow::{Context, Result, ensure};
use tokio_util::sync::CancellationToken;

use super::{SnapshotRef, read_indexed_session, snapshot};
use crate::{
    archive,
    config::{ClusterConfig, ConfigFiles},
    files::{self, RoomReader, StagedDirectory},
    maps::{self, MapFields, MapView, RawMapView},
};

enum Source {
    Directory(RoomReader),
    Memory(ConfigFiles),
}

/// A native save. Directory reads use the opened directory handle and fetch worlds on demand.
#[derive(Clone)]
pub struct Save {
    source: Arc<Source>,
    shards: BTreeSet<String>,
}

impl fmt::Debug for Save {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Save")
            .field("shards", &self.shards)
            .finish_non_exhaustive()
    }
}

impl Save {
    pub fn shards(&self) -> &BTreeSet<String> {
        &self.shards
    }

    /// A generation source, limited to configuration, shard indexes and custom world presets.
    pub(crate) async fn from_archive_config(file: std::fs::File) -> crate::Result<Self> {
        let files = archive::RoomArchive::read(file, archive::RoomArchive::config).await?;
        Self::from_files(files)
    }

    /// Open a dedicated room or a client slot without normalizing it or reading any snapshots.
    pub async fn open(source: impl AsRef<Path>) -> crate::Result<Self> {
        let path = source.as_ref().to_owned();
        tokio::task::spawn_blocking(move || {
            let room = RoomReader::open(path)?;
            let shards = archive::directory_shards(&room)?;
            Ok(Self {
                source: Arc::new(Source::Directory(room)),
                shards,
            })
        })
        .await
        .context("save reader stopped")?
    }

    /// Take ownership of an unpacked collection of native files, keyed relative to the save root.
    pub fn from_files(files: ConfigFiles) -> crate::Result<Self> {
        archive::validate_files(&files)?;
        let shards = archive::memory_shards(&files)?;
        Ok(Self {
            source: Arc::new(Source::Memory(files)),
            shards,
        })
    }

    pub(crate) fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.source, &other.source)
    }

    pub(crate) fn reader(&self) -> Option<&RoomReader> {
        match self.source.as_ref() {
            Source::Directory(room) => Some(room),
            Source::Memory(_) => None,
        }
    }

    pub fn directory(&self) -> Option<&Path> {
        self.reader().map(RoomReader::directory)
    }

    /// The original files for an in-memory save. These can include credentials.
    pub fn files(&self) -> Option<&ConfigFiles> {
        match self.source.as_ref() {
            Source::Directory(_) => None,
            Source::Memory(files) => Some(files),
        }
    }

    pub fn config(&self) -> crate::Result<ClusterConfig> {
        match self.source.as_ref() {
            Source::Directory(room) => ClusterConfig::from_reader(room),
            Source::Memory(files) => ClusterConfig::from_files(files),
        }
    }

    pub fn has_worlds(&self) -> crate::Result<bool> {
        for shard in &self.shards {
            if self.active_session(shard)?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The active session selected by the shard index, if a world has been saved.
    pub fn active_session(&self, shard: &str) -> crate::Result<Option<String>> {
        if !self.shards.contains(shard) {
            return Err(crate::Error::new(
                crate::ErrorCode::NotFound,
                format!("unknown save shard {shard}"),
            ));
        }
        match self.source.as_ref() {
            Source::Directory(room) => Ok(read_indexed_session(room, shard)?),
            Source::Memory(files) => {
                let path = Path::new(shard).join("save/shardindex");
                let Some(bytes) = files.get(&path) else {
                    return Ok(None);
                };
                if bytes.len() > files::MAX_FILE_BYTES {
                    return Err(anyhow::anyhow!(
                        "{} exceeds the configuration byte limit",
                        path.display()
                    )
                    .into());
                }
                Ok(super::parse_shardindex_session(bytes)?)
            }
        }
    }

    pub(super) fn require_session(&self, shard: &str) -> crate::Result<String> {
        self.active_session(shard)?.ok_or_else(|| {
            crate::Error::new(
                crate::ErrorCode::NotFound,
                format!("shard {shard} has no saved session"),
            )
        })
    }

    pub(crate) fn file_names(files: &ConfigFiles, directory: &Path) -> Vec<String> {
        files
            .range(directory.to_owned()..)
            .take_while(|(path, _)| path.starts_with(directory))
            .filter(|(path, _)| path.parent() == Some(directory))
            .filter_map(|(path, _)| path.file_name()?.to_str().map(str::to_owned))
            .collect()
    }

    pub(super) fn names(&self, directory: &Path) -> Result<Vec<String>> {
        match self.source.as_ref() {
            Source::Directory(room) => Ok(files::optional(room.list_directory(directory))?
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
                .collect()),
            Source::Memory(files) => Ok(Self::file_names(files, directory)),
        }
    }

    pub(super) fn child_dirs(&self, directory: &Path) -> Result<Vec<String>> {
        match self.source.as_ref() {
            Source::Directory(room) => Ok(files::optional(room.list_directory(directory))?
                .unwrap_or_default()
                .into_iter()
                .filter(|(_, kind)| kind.is_dir())
                .map(|(name, _)| name)
                .collect()),
            Source::Memory(files) => {
                let mut dirs = BTreeSet::new();
                for (path, _) in files.range(directory.to_owned()..) {
                    let Ok(relative) = path.strip_prefix(directory) else {
                        break;
                    };
                    let mut parts = relative.iter();
                    if let Some(name) = parts.next().and_then(|name| name.to_str())
                        && parts.next().is_some()
                    {
                        dirs.insert(name.to_owned());
                    }
                }
                Ok(dirs.into_iter().collect())
            }
        }
    }

    pub(super) fn read_save_bytes(&self, relative: &Path) -> Result<Option<Cow<'_, [u8]>>> {
        let limit = dst_worldgen::MAX_SAVE_BYTES;
        match self.source.as_ref() {
            Source::Directory(room) => {
                let Some(file) = files::optional(room.open_regular(relative))? else {
                    return Ok(None);
                };
                Ok(Some(Cow::Owned(files::read_bounded_file(
                    &file,
                    limit as u64,
                    "save file exceeds the byte limit",
                )?)))
            }
            Source::Memory(files) => {
                let Some(bytes) = files.get(relative) else {
                    return Ok(None);
                };
                ensure!(
                    bytes.len() <= limit,
                    "{} exceeds the byte limit",
                    relative.display()
                );
                Ok(Some(Cow::Borrowed(bytes)))
            }
        }
    }

    /// List world file numbers, newest first. The newest file may still be in progress.
    pub fn list_snapshots(&self, shard: &str) -> crate::Result<Vec<SnapshotRef>> {
        let Some(session) = self.active_session(shard)? else {
            return Ok(Vec::new());
        };
        let directory = Path::new(shard).join("save/session").join(&session);
        Ok(snapshot::ids(self.names(&directory)?)?
            .into_iter()
            .map(|snapshot_id| SnapshotRef {
                shard: shard.into(),
                session: session.clone(),
                snapshot_id,
            })
            .collect())
    }

    fn completed_world(
        &self,
        selected: &SnapshotRef,
        fields: &MapFields,
        output: Option<&StagedDirectory>,
    ) -> Result<Option<RawMapView>> {
        match self.source.as_ref() {
            Source::Directory(room) => maps::completed_world(room, selected, fields, output),
            Source::Memory(files) => {
                let path = selected.world_file()?;
                let Some(bytes) = files.get(&path) else {
                    return Ok(None);
                };
                ensure!(
                    bytes.len() <= dst_worldgen::MAX_SAVE_BYTES,
                    "{} exceeds the world file limit",
                    path.display()
                );
                let map = selected.project_complete(bytes, fields)?;
                if map.is_some()
                    && let Some(output) = output
                {
                    output.write(&path, bytes.as_slice())?;
                    let meta = path.with_extension("meta");
                    if let Some(bytes) = files.get(&meta) {
                        ensure!(
                            bytes.len() <= files::MAX_FILE_BYTES,
                            "snapshot metadata exceeds the byte limit"
                        );
                        output.write(&meta, bytes.as_slice())?;
                    }
                }
                Ok(map)
            }
        }
    }

    /// Read the latest complete world in this shard's active session.
    pub async fn read_map(&self, shard: &str) -> crate::Result<MapView> {
        self.read_map_with(shard, None, MapFields::default()).await
    }

    /// An explicit snapshot number never falls back to an older file.
    pub async fn read_map_with(
        &self,
        shard: &str,
        snapshot: Option<u64>,
        fields: MapFields,
    ) -> crate::Result<MapView> {
        let save = self.clone();
        let shard = shard.to_owned();
        let map = tokio::task::spawn_blocking(move || {
            snapshot::select(
                &shard,
                save.require_session(&shard)?,
                snapshot,
                |directory| save.names(directory),
                |selected| save.completed_world(selected, &fields, None),
            )
        })
        .await
        .context("save reader stopped")??;
        Ok(map.into())
    }

    /// Read a specific session and snapshot, even after the active session changes.
    pub async fn read_snapshot(&self, selected: &SnapshotRef) -> crate::Result<MapView> {
        self.read_snapshot_with(selected, MapFields::default())
            .await
    }

    pub async fn read_snapshot_with(
        &self,
        selected: &SnapshotRef,
        fields: MapFields,
    ) -> crate::Result<MapView> {
        let save = self.clone();
        let selected = selected.clone();
        let map = tokio::task::spawn_blocking(move || {
            let path = selected.world_file()?;
            save.completed_world(&selected, &fields, None)?
                .with_context(|| format!("missing or incomplete world snapshot {}", path.display()))
        })
        .await
        .context("save reader stopped")??;
        Ok(map.into())
    }

    pub fn export_snapshots(
        &self,
        selected: &[SnapshotRef],
        destination: impl AsRef<Path>,
    ) -> crate::Result<()> {
        self.export_snapshots_with(selected, destination.as_ref(), &CancellationToken::new())
    }

    /// Publish the selected world files and companion metadata together into a new directory.
    pub fn export_snapshots_with(
        &self,
        selected: &[SnapshotRef],
        destination: &Path,
        cancel: &CancellationToken,
    ) -> crate::Result<()> {
        if selected.is_empty() {
            return Err(crate::Error::invalid(
                "selected",
                "select at least one snapshot to export",
            ));
        }
        let check = || -> Result<()> {
            ensure!(!cancel.is_cancelled(), "snapshot export cancelled");
            Ok(())
        };
        check()?;
        let output = StagedDirectory::new(destination)?;
        let fields = MapFields::terrain();
        let mut written = BTreeSet::new();
        for snapshot in selected {
            check()?;
            let path = snapshot.world_file()?;
            if written.insert(path.clone()) {
                self.completed_world(snapshot, &fields, Some(&output))?
                    .with_context(|| format!("incomplete world snapshot {}", path.display()))?;
            }
        }
        check()?;
        Ok(output.publish()?)
    }
}
