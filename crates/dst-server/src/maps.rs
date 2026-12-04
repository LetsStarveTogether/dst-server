//! Read selected DST world snapshots on the host and keep the projection in memory.

use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;

use crate::{
    archive::{self, ImportedCluster},
    configuration::validate_configured_shard_name,
    files::{self, RoomReader},
    host::AGENT_SOCKET,
    model::{Envelope, Error, ErrorCode, Request, Target},
    rpc, saves,
};
pub use dst_worldgen::{
    GenerationDifference, GridLayer, ImageFormat, ImageOrigin, Layer, MapDifference, MapFields,
    MapOrigin, MapStage, MapView, PatchTiles, RenderOptions, TerrainRegion, TilePatch,
    compare_generated, decode, grid_bytes,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub shard: String,
    pub session: String,
    #[serde(rename = "snapshot_id")]
    pub snapshot: u64,
}

impl SnapshotRef {
    pub fn world_file(&self) -> Result<PathBuf> {
        validate_configured_shard_name(&self.shard)?;
        let file = format!("session/{}/{:010}", self.session, self.snapshot);
        Ok(saves::snapshot_file(&self.shard, &self.session, &file)?.1)
    }

    pub(crate) fn project_complete(
        &self,
        bytes: &[u8],
        fields: &MapFields,
    ) -> Result<Option<SavedMap>> {
        let start = bytes.trim_ascii_start();
        if b"local".starts_with(start)
            || b"return".starts_with(start)
            || (start.starts_with(b"local") && !has_native_footer(bytes))
        {
            return Ok(None);
        }
        match self.project(bytes, fields) {
            Err(error)
                if start.starts_with(b"return")
                    && has_io_kind(&error, ErrorKind::UnexpectedEof) =>
            {
                Ok(None)
            }
            result => result.map(Some),
        }
    }

    fn project(&self, bytes: &[u8], fields: &MapFields) -> Result<SavedMap> {
        let mut map = dst_worldgen::decode_world(bytes, fields).with_context(|| {
            format!(
                "decode {} session {} snapshot {:010}",
                self.shard, self.session, self.snapshot
            )
        })?;
        ensure!(
            map.origin
                .session
                .as_ref()
                .is_none_or(|stored| stored == &self.session),
            "world metadata disagrees with {} session {} snapshot {:010}",
            self.shard,
            self.session,
            self.snapshot
        );
        map.origin.shard = Some(self.shard.clone());
        map.origin.session = Some(self.session.clone());
        map.origin.snapshot_id = Some(self.snapshot);
        Ok(SavedMap {
            source: self.clone(),
            map,
        })
    }
}

fn has_io_kind(error: &anyhow::Error, kind: ErrorKind) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == kind)
}

fn has_native_footer(bytes: &[u8]) -> bool {
    let tail = bytes.strip_suffix(&[0]).unwrap_or(bytes).trim_ascii_end();
    let tail = tail.strip_suffix(b";").unwrap_or(tail).trim_ascii_end();
    tail.strip_suffix(b"savedata")
        .is_some_and(|before| before.trim_ascii_end().ends_with(b"return"))
}

#[derive(Debug, Serialize)]
pub struct SavedMap {
    pub source: SnapshotRef,
    pub map: MapView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveReceipt {
    pub snapshot_id: u64,
    pub sessions_by_shard: BTreeMap<String, String>,
}

fn world_bytes(file: File) -> Result<Vec<u8>> {
    let size = file.metadata()?.len();
    let limit = dst_worldgen::MAX_SAVE_BYTES;
    ensure!(size <= limit as u64, "world file exceeds {limit} bytes");
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "world file exceeds {limit} bytes");
    Ok(bytes)
}

fn open_map_file(path: &Path) -> Result<File> {
    let parent = RoomReader::open(
        path.parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new(".")),
    )?;
    let name = path.file_name().context("map path must name a file")?;
    parent.open_regular(Path::new(name))
}

pub fn read_world_bytes(path: &Path) -> Result<Vec<u8>> {
    open_map_file(path)
        .and_then(world_bytes)
        .with_context(|| format!("read world file {}", path.display()))
}

pub fn read_image_origin(path: &Path) -> Result<ImageOrigin> {
    ImageOrigin::from_reader(BufReader::new(open_map_file(path)?))
        .with_context(|| format!("read map image {}", path.display()))
}

pub fn read_file(path: &Path, fields: &MapFields) -> Result<MapView> {
    decode(&read_world_bytes(path)?, fields)
        .with_context(|| format!("decode map file {}", path.display()))
}

pub fn read_snapshot(
    room: &RoomReader,
    selected: &SnapshotRef,
    fields: &MapFields,
) -> Result<SavedMap> {
    let path = selected.world_file()?;
    let bytes = room
        .open_regular(&path)
        .and_then(world_bytes)
        .with_context(|| format!("read {}", room.directory().join(&path).display()))?;
    selected.project(&bytes, fields)
}

pub fn read_room(
    room: &RoomReader,
    shard: &str,
    snapshot: Option<u64>,
    fields: &MapFields,
) -> Result<SavedMap> {
    validate_configured_shard_name(shard)?;
    ensure!(
        room.has_file(&Path::new(shard).join("server.ini"))?,
        "unknown room shard {shard}"
    );
    let session = saves::read_indexed_session(room, shard)?
        .with_context(|| format!("shard {shard} has no saved session"))?;
    select_snapshot(
        shard,
        session,
        snapshot,
        |directory| {
            Ok(room
                .list_directory(directory)?
                .into_iter()
                .map(|(name, _)| name)
                .collect())
        },
        |source| completed_world(room, source, fields),
    )
}

pub fn read_imported(
    room: &ImportedCluster,
    shard: &str,
    snapshot: Option<u64>,
    fields: &MapFields,
) -> Result<SavedMap> {
    validate_configured_shard_name(shard)?;
    let files = room.files();
    ensure!(
        files.contains_key(&Path::new(shard).join("server.ini")),
        "unknown imported shard {shard}"
    );
    let index = Path::new(shard).join("save/shardindex");
    let bytes = files
        .get(&index)
        .with_context(|| format!("missing {}", index.display()))?;
    let session = crate::lua::shard_session_id(std::str::from_utf8(bytes)?)?
        .with_context(|| format!("shard {shard} has no saved session"))?;
    select_snapshot(
        shard,
        session,
        snapshot,
        |directory| {
            Ok(files
                .keys()
                .filter(|path| path.parent() == Some(directory))
                .filter_map(|path| path.file_name()?.to_str().map(str::to_owned))
                .collect())
        },
        |source| match files.get(&source.world_file()?) {
            Some(bytes) => source.project_complete(bytes, fields),
            None => Ok(None),
        },
    )
}

/// The shard index identifies one session. Only an implicit snapshot may fall back while DST writes.
pub(crate) fn select_snapshot(
    shard: &str,
    session: String,
    snapshot: Option<u64>,
    list: impl FnOnce(&Path) -> Result<Vec<String>>,
    mut load: impl FnMut(&SnapshotRef) -> Result<Option<SavedMap>>,
) -> Result<SavedMap> {
    validate_configured_shard_name(shard)?;
    let session = saves::checked_session(Some(session))?.context("missing world session")?;
    let directory = Path::new(shard).join("save/session").join(&session);
    let mut read = |id| {
        load(&SnapshotRef {
            shard: shard.into(),
            session: session.clone(),
            snapshot: id,
        })
    };
    if let Some(id) = snapshot {
        let name = format!("{id:010}");
        ensure!(
            saves::checked_snapshot_id(&name)?.is_some(),
            "invalid world snapshot number {id}"
        );
        return read(id)?.with_context(|| {
            format!(
                "missing or incomplete world snapshot {}",
                directory.join(name).display()
            )
        });
    }

    let mut ids = Vec::new();
    for name in list(&directory)
        .with_context(|| format!("list world snapshots in {}", directory.display()))?
    {
        if let Some(id) = saves::checked_snapshot_id(&name)? {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    for id in ids.into_iter().rev() {
        if let Some(saved) = read(id)? {
            return Ok(saved);
        }
    }
    bail!("no complete world snapshot in {}", directory.display())
}

/// Read a standalone map file, or select a shard from a room or cluster archive.
pub async fn read_path(
    source: PathBuf,
    shard: Option<String>,
    snapshot: Option<u64>,
    fields: MapFields,
) -> Result<MapView> {
    if let Some(shard) = shard {
        if tokio::fs::symlink_metadata(&source).await?.is_dir() {
            return tokio::task::spawn_blocking(move || {
                Ok(read_room(&RoomReader::open(source)?, &shard, snapshot, &fields)?.map)
            })
            .await?;
        }
        return archive::read_map_archive(source, shard, snapshot, fields).await;
    }
    ensure!(snapshot.is_none(), "a snapshot number requires a shard");
    ensure!(
        !tokio::fs::symlink_metadata(&source).await?.is_dir(),
        "reading a room requires a shard"
    );
    tokio::task::spawn_blocking(move || read_file(&source, &fields)).await?
}

/// Publish exact world files and any same-number metadata into a new directory.
pub fn export_snapshots(
    room: &RoomReader,
    selected: &[SnapshotRef],
    destination: &Path,
) -> Result<()> {
    ensure!(
        !selected.is_empty(),
        "select at least one snapshot to export"
    );
    let mut files = BTreeMap::new();
    for snapshot in selected {
        let path = snapshot.world_file()?;
        let world = world_bytes(room.open_regular(&path)?)?;
        snapshot
            .project_complete(&world, &MapFields::default())?
            .with_context(|| format!("incomplete world snapshot {}", path.display()))?;
        files.insert(path.clone(), world);
        let meta = path.with_extension("meta");
        if let Some(bytes) = room.read_optional_bytes(&meta)? {
            files.insert(meta, bytes);
        }
    }
    files::write_new_directory(destination, &files)
}

// DST's writer creates the file first. Check the short native footer before reading megabytes.
fn completed_world(
    room: &RoomReader,
    source: &SnapshotRef,
    fields: &MapFields,
) -> Result<Option<SavedMap>> {
    let path = source.world_file()?;
    let mut file = match room.open_regular(&path) {
        Err(error) if has_io_kind(&error, ErrorKind::NotFound) => return Ok(None),
        result => result.with_context(|| format!("open {}", path.display()))?,
    };
    let size = file.metadata()?.len();
    ensure!(
        size <= dst_worldgen::MAX_SAVE_BYTES as u64,
        "{} exceeds the world file limit",
        path.display()
    );
    let mut sample = [0; 64];
    if size > sample.len() as u64 {
        file.read_exact(&mut sample)?;
        if sample.trim_ascii_start().starts_with(b"local") {
            file.seek(SeekFrom::Start(size - sample.len() as u64))?;
            file.read_exact(&mut sample)?;
            if !has_native_footer(&sample) {
                return Ok(None);
            }
        }
        file.rewind()?;
    }
    source.project_complete(&world_bytes(file)?, fields)
}

/// Wait for every file named in a single save receipt; a later autosave cannot satisfy it.
pub async fn wait_for_snapshots(
    room: &RoomReader,
    receipt: &SaveReceipt,
    timeout: Duration,
    fields: &MapFields,
) -> Result<BTreeMap<String, SavedMap>> {
    ensure!(
        !receipt.sessions_by_shard.is_empty(),
        "save receipt has no shards"
    );
    let targets: Arc<Vec<_>> = Arc::new(
        receipt
            .sessions_by_shard
            .iter()
            .map(|(name, session)| {
                let source = SnapshotRef {
                    shard: name.clone(),
                    session: session.clone(),
                    snapshot: receipt.snapshot_id,
                };
                source.world_file()?;
                Ok(source)
            })
            .collect::<Result<_>>()?,
    );
    let room = Arc::new(room.try_clone()?);
    let fields = Arc::new(fields.clone());
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("save timeout is too large")?;
    let mut complete = BTreeMap::new();
    loop {
        let room = room.clone();
        let fields = fields.clone();
        let targets = targets.clone();
        let (maps, changed) = tokio::task::spawn_blocking(move || -> Result<_> {
            for target in targets.iter() {
                let session = saves::read_indexed_session(&room, &target.shard)?;
                if session.as_deref() != Some(target.session.as_str()) {
                    return Ok((complete, Some(target.shard.clone())));
                }
                if !complete.contains_key(&target.shard)
                    && let Some(map) = completed_world(&room, target, &fields)?
                {
                    complete.insert(target.shard.clone(), map);
                }
            }
            Ok((complete, None))
        })
        .await??;
        complete = maps;
        let failure = if let Some(shard) = changed {
            Error::new(
                ErrorCode::StaleReference,
                format!("world session changed on {shard} during save"),
            )
        } else if complete.len() == receipt.sessions_by_shard.len() {
            return Ok(complete);
        } else if Instant::now() >= deadline {
            Error::new(
                ErrorCode::Timeout,
                "timed out waiting for the selected world files",
            )
        } else {
            tokio::time::sleep_until(deadline.min(Instant::now() + Duration::from_millis(200)))
                .await;
            continue;
        };
        return Err(failure
            .with_details(
                json!({"target": receipt, "completed":complete.keys().collect::<Vec<_>>()}),
            )
            .into());
    }
}

pub async fn refresh_room(
    directory: PathBuf,
    fields: MapFields,
    timeout: Duration,
) -> Result<BTreeMap<String, SavedMap>> {
    ensure!(!timeout.is_zero(), "save timeout must be positive");
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("save timeout is too large")?;
    let room = RoomReader::open(&directory)?;
    let client = rpc::Client::connect(directory.join(AGENT_SOCKET)).await?;
    let mut request = Envelope::new(Target::Room, Request::SaveMapSnapshot {})?;
    request.timeout = Some(timeout.as_secs_f64());
    let reply = client.call(request).await;
    client.close().await?;
    let receipt = serde_json::from_value(reply?).context("invalid save receipt from room Agent")?;
    wait_for_snapshots(
        &room,
        &receipt,
        deadline.saturating_duration_since(Instant::now()),
        &fields,
    )
    .await
}
