//! Read-only native save inspection, player listing, and entity querying across room directories,
//! save archives, and standalone snapshot files.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{
    Save, SnapshotRef,
    player::{PlayerSummary, parse_player_inner},
    raw_player_id, snapshot,
    world::{
        EntityFilter, EntityQueryResult, WorldSummary, parse_world, parse_world_entities,
        parse_world_entities_inner, parse_world_inner,
    },
};
use crate::{archive, model::Error};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShardSummary {
    pub shard: String,
    pub session: Option<String>,
    /// Highest numbered file, even when the selected world is an older, complete snapshot.
    pub latest_snapshot_id: Option<u64>,
    pub snapshot_count: usize,
    pub player_count: usize,
    pub world: Option<WorldSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SaveInspection {
    pub root: Option<PathBuf>,
    pub shards: BTreeMap<String, ShardSummary>,
}

impl Save {
    pub async fn inspect(&self) -> crate::Result<SaveInspection> {
        Source::Save(self.clone())
            .inspect_selected(None, None)
            .await
    }

    pub async fn inspect_shard(
        &self,
        shard: &str,
        snapshot: Option<u64>,
    ) -> crate::Result<SaveInspection> {
        Source::Save(self.clone())
            .inspect_selected(Some(shard.to_owned()), snapshot)
            .await
    }

    pub async fn inspect_world(&self, shard: &str) -> crate::Result<WorldSummary> {
        self.inspect_world_with(shard, None).await
    }

    pub async fn inspect_world_with(
        &self,
        shard: &str,
        snapshot: Option<u64>,
    ) -> crate::Result<WorldSummary> {
        Source::Save(self.clone())
            .world(shard.to_owned(), snapshot, |bytes, selected| {
                parse_world_inner(bytes, Some(selected))
            })
            .await
    }

    /// Read the latest player snapshots across all shards.
    pub async fn list_players(&self) -> crate::Result<Vec<PlayerSummary>> {
        self.list_players_with(None, false).await
    }

    pub async fn list_players_with(
        &self,
        shard: Option<String>,
        include_raw: bool,
    ) -> crate::Result<Vec<PlayerSummary>> {
        Source::Save(self.clone())
            .players(shard, None, include_raw)
            .await
    }

    pub async fn query_entities(
        &self,
        shard: &str,
        filter: &EntityFilter,
    ) -> crate::Result<EntityQueryResult> {
        self.query_entities_with(shard, None, filter).await
    }

    pub async fn query_entities_with(
        &self,
        shard: &str,
        snapshot: Option<u64>,
        filter: &EntityFilter,
    ) -> crate::Result<EntityQueryResult> {
        let filter = filter.clone();
        Source::Save(self.clone())
            .world(shard.to_owned(), snapshot, move |bytes, selected| {
                parse_world_entities_inner(bytes, Some(selected), &filter)
            })
            .await
    }
}

pub(crate) enum Source {
    Save(Save),
    Archive(std::fs::File),
    File { path: PathBuf, file: std::fs::File },
}

impl Source {
    pub(crate) async fn open(
        path: PathBuf,
        shard: Option<&str>,
        snapshot: Option<u64>,
    ) -> crate::Result<Self> {
        if snapshot.is_some() && shard.is_none() {
            return Err(Error::invalid(
                "snapshot",
                "a snapshot number requires a shard",
            ));
        }
        let meta = tokio::fs::symlink_metadata(&path)
            .await
            .with_context(|| format!("inspect {}", path.display()))?;
        if meta.is_dir() {
            return Ok(Self::Save(Save::open(path).await?));
        }
        if !meta.is_file() {
            return Err(Error::invalid(
                "source",
                "expected a room directory or a regular file",
            ));
        }
        let selected = shard.is_some();
        tokio::task::spawn_blocking(move || {
            let file = crate::files::open_regular(&path)?;
            if archive::Format::identify(&file, &path)?.is_some() {
                Ok(Self::Archive(file))
            } else if selected {
                Err(Error::invalid(
                    "shard",
                    "a standalone snapshot has no shard selection",
                ))
            } else {
                Ok(Self::File { path, file })
            }
        })
        .await
        .context("archive detection stopped")?
    }

    async fn read<T: Send + 'static>(
        self,
        read: impl FnOnce(Reader<'_>) -> Result<T> + Send + 'static,
    ) -> crate::Result<T> {
        match self {
            Self::Save(save) => Ok(
                tokio::task::spawn_blocking(move || read(Reader::Save(&save)))
                    .await
                    .context("save reader stopped")??,
            ),
            Self::Archive(file) => {
                Ok(archive::RoomArchive::read(file, move |a| read(Reader::Archive(a))).await?)
            }
            Self::File { .. } => Err(Error::invalid(
                "source",
                "expected a room directory or a supported save archive",
            )),
        }
    }

    pub(crate) async fn inspect_selected(
        self,
        shard: Option<String>,
        snapshot: Option<u64>,
    ) -> crate::Result<SaveInspection> {
        self.read(move |mut reader| {
            let root = match &reader {
                Reader::Save(save) => save.directory().map(Path::to_owned),
                Reader::Archive(_) => None,
            };
            let shards = reader.inspect_shards(shard.as_deref(), snapshot)?;
            Ok(SaveInspection { root, shards })
        })
        .await
    }

    pub(crate) async fn world<T: Send + 'static>(
        self,
        shard: String,
        snapshot: Option<u64>,
        parse: impl Fn(&[u8], &SnapshotRef) -> Result<Option<T>> + Send + 'static,
    ) -> crate::Result<T> {
        self.read(move |mut reader| {
            let session = reader
                .sessions(Some(&shard))?
                .remove(&shard)
                .flatten()
                .ok_or_else(|| no_session(&shard))?;
            let ids = if snapshot.is_none() {
                reader.ids(&Path::new(&shard).join("save/session").join(&session))?
            } else {
                Vec::new()
            };
            reader.world(&shard, &session, snapshot, &ids, parse)
        })
        .await
    }

    pub(crate) async fn players(
        self,
        shard: Option<String>,
        userid: Option<String>,
        include_raw: bool,
    ) -> crate::Result<Vec<PlayerSummary>> {
        self.read(move |mut reader| {
            let mut paths = BTreeMap::new();
            for (name, session) in reader.sessions(shard.as_deref())? {
                let Some(session) = session else {
                    continue;
                };
                let dir = Path::new(&name).join("save/session").join(&session);
                for (directory, latest, count) in reader.player_snapshots(&dir)? {
                    let id = if directory.starts_with("A7") {
                        archive::decode_klei_id(&directory)?
                    } else {
                        raw_player_id(&directory).unwrap_or(&directory).to_owned()
                    };
                    if userid
                        .as_ref()
                        .is_some_and(|wanted| wanted != &id && wanted != &directory)
                    {
                        continue;
                    }
                    let path = dir.join(&directory).join(format!("{latest:010}"));
                    paths.insert(
                        path,
                        PlayerSummary {
                            userid: id,
                            directory,
                            shard: name.clone(),
                            session: session.clone(),
                            latest_snapshot_id: latest,
                            snapshot_count: count,
                            player: Default::default(),
                        },
                    );
                }
            }
            reader.read_snapshots(&mut paths, |path, summary, bytes| {
                let bytes =
                    bytes.with_context(|| format!("missing player snapshot {}", path.display()))?;
                summary.player = parse_player_inner(bytes, include_raw)
                    .with_context(|| format!("read player snapshot {}", path.display()))?;
                Ok(())
            })?;
            Ok(paths.into_values().collect())
        })
        .await
    }
}

fn no_session(shard: &str) -> Error {
    Error::new(
        crate::ErrorCode::NotFound,
        format!("shard {shard} has no saved session"),
    )
}

enum Reader<'a> {
    Save(&'a Save),
    Archive(&'a mut archive::RoomArchive),
}

impl Reader<'_> {
    fn sessions(&mut self, shard: Option<&str>) -> Result<BTreeMap<String, Option<String>>> {
        let names = match self {
            Self::Save(save) => save.shards(),
            Self::Archive(archive) => archive.shards(),
        };
        let mut sessions = if let Some(name) = shard {
            if !names.contains(name) {
                return Err(Error::new(
                    crate::ErrorCode::NotFound,
                    format!("unknown save shard {name}"),
                )
                .into());
            }
            BTreeMap::from([(name.to_owned(), None)])
        } else {
            names.iter().map(|name| (name.clone(), None)).collect()
        };
        match self {
            Self::Save(save) => {
                for (name, session) in &mut sessions {
                    *session = save.active_session(name)?;
                }
            }
            Self::Archive(archive) => {
                let mut indexes = BTreeMap::new();
                for (name, session) in &mut sessions {
                    let path = Path::new(name).join("save/shardindex");
                    if archive.has_file(&path)? {
                        indexes.insert(path, session);
                    }
                }
                archive.read_files(
                    &mut indexes,
                    crate::files::MAX_FILE_BYTES,
                    |_, session, bytes| {
                        **session = super::parse_shardindex_session(&bytes)?;
                        Ok(())
                    },
                )?;
            }
        }
        Ok(sessions)
    }

    fn ids(&self, dir: &Path) -> Result<Vec<u64>> {
        snapshot::ids(match self {
            Self::Save(save) => save.names(dir)?,
            Self::Archive(archive) => archive.names(dir, false),
        })
    }

    fn world<T>(
        &mut self,
        shard: &str,
        session: &str,
        snapshot: Option<u64>,
        ids: &[u64],
        parse: impl Fn(&[u8], &SnapshotRef) -> Result<Option<T>>,
    ) -> Result<T> {
        snapshot::select_from(shard, session, snapshot, ids, |selected| {
            let path = selected.world_file()?;
            let mut load = || {
                let bytes = match self {
                    Self::Save(save) => save.read_save_bytes(&path)?,
                    Self::Archive(archive) => archive
                        .member(&path, dst_worldgen::MAX_SAVE_BYTES)?
                        .map(Cow::Owned),
                };
                match bytes {
                    Some(bytes) => parse(&bytes, selected),
                    None => Ok(None),
                }
            };
            load().with_context(|| format!("read world snapshot {}", path.display()))
        })
    }

    fn read_snapshots<T>(
        &mut self,
        paths: &mut BTreeMap<PathBuf, T>,
        mut parse: impl FnMut(&Path, &mut T, Option<&[u8]>) -> Result<()>,
    ) -> Result<()> {
        match self {
            Self::Save(save) => {
                for (path, item) in paths {
                    parse(path, item, save.read_save_bytes(path)?.as_deref())?;
                }
                Ok(())
            }
            Self::Archive(archive) => {
                archive.read_files(paths, dst_worldgen::MAX_SAVE_BYTES, |path, item, bytes| {
                    parse(path, item, Some(&bytes))
                })
            }
        }
    }

    fn inspect_shards(
        &mut self,
        shard: Option<&str>,
        snapshot: Option<u64>,
    ) -> Result<BTreeMap<String, ShardSummary>> {
        let mut shards = BTreeMap::new();
        let mut latest = BTreeMap::new();
        let parse = |bytes: &[u8], selected: &SnapshotRef| parse_world_inner(bytes, Some(selected));
        for (name, session) in self.sessions(shard)? {
            let mut summary = ShardSummary {
                shard: name.clone(),
                session,
                latest_snapshot_id: None,
                snapshot_count: 0,
                player_count: 0,
                world: None,
            };
            if let Some(session) = &summary.session {
                let dir = Path::new(&name).join("save/session").join(session);
                let ids = self.ids(&dir)?;
                summary.latest_snapshot_id = ids.first().copied();
                summary.snapshot_count = ids.len();
                summary.player_count = self.player_snapshots(&dir)?.len();
                if snapshot.is_some() {
                    summary.world = Some(self.world(&name, session, snapshot, &ids, parse)?);
                } else if let Some(snapshot_id) = summary.latest_snapshot_id {
                    let selected = SnapshotRef {
                        shard: name,
                        session: session.clone(),
                        snapshot_id,
                    };
                    latest.insert(selected.world_file()?, (selected, ids, summary));
                    continue;
                }
            } else if snapshot.is_some() {
                return Err(no_session(&name).into());
            }
            shards.insert(name, summary);
        }

        // Decode the newest worlds in one pass. Only unfinished writes need older files.
        self.read_snapshots(&mut latest, |path, (selected, _, summary), bytes| {
            if let Some(bytes) = bytes {
                summary.world = parse(bytes, selected)
                    .with_context(|| format!("read world snapshot {}", path.display()))?;
            }
            Ok(())
        })?;
        for (selected, ids, mut summary) in latest.into_values() {
            if summary.world.is_none() {
                summary.world =
                    Some(self.world(&selected.shard, &selected.session, None, &ids[1..], parse)?);
            }
            shards.insert(selected.shard, summary);
        }
        Ok(shards)
    }

    fn player_snapshots(&self, dir: &Path) -> Result<Vec<(String, u64, usize)>> {
        let directories = match self {
            Self::Save(save) => save.child_dirs(dir)?,
            Self::Archive(archive) => archive.names(dir, true),
        };
        let mut players = Vec::new();
        for directory in directories {
            let ids = self.ids(&dir.join(&directory))?;
            if let Some(&latest) = ids.first() {
                players.push((directory, latest, ids.len()));
            }
        }
        Ok(players)
    }
}

pub(crate) async fn read_file<T: Send + 'static>(
    file: std::fs::File,
    parse: impl FnOnce(&[u8]) -> crate::Result<T> + Send + 'static,
) -> crate::Result<T> {
    tokio::task::spawn_blocking(move || parse(&snapshot::world_bytes(&file)?))
        .await
        .context("snapshot reader stopped")?
}

fn required_shard(shard: Option<String>) -> crate::Result<String> {
    shard.ok_or_else(|| Error::invalid("shard", "a room or archive requires a shard"))
}

pub async fn inspect(source: impl Into<PathBuf>) -> crate::Result<SaveInspection> {
    Source::open(source.into(), None, None)
        .await?
        .inspect_selected(None, None)
        .await
}

pub async fn inspect_world(
    source: impl Into<PathBuf>,
    shard: Option<String>,
    snapshot: Option<u64>,
) -> crate::Result<WorldSummary> {
    match Source::open(source.into(), shard.as_deref(), snapshot).await? {
        Source::File { file, .. } => read_file(file, parse_world).await,
        source => {
            source
                .world(required_shard(shard)?, snapshot, |bytes, selected| {
                    parse_world_inner(bytes, Some(selected))
                })
                .await
        }
    }
}

pub async fn list_players(
    source: impl Into<PathBuf>,
    shard: Option<String>,
    include_raw: bool,
) -> crate::Result<Vec<PlayerSummary>> {
    Source::open(source.into(), shard.as_deref(), None)
        .await?
        .players(shard, None, include_raw)
        .await
}

pub async fn query_entities(
    source: impl Into<PathBuf>,
    shard: Option<String>,
    snapshot: Option<u64>,
    filter: EntityFilter,
) -> crate::Result<EntityQueryResult> {
    match Source::open(source.into(), shard.as_deref(), snapshot).await? {
        Source::File { file, .. } => {
            read_file(file, move |bytes| parse_world_entities(bytes, &filter)).await
        }
        source => {
            source
                .world(required_shard(shard)?, snapshot, move |bytes, selected| {
                    parse_world_entities_inner(bytes, Some(selected), &filter)
                })
                .await
        }
    }
}
