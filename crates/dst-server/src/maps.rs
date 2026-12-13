//! Read selected DST world snapshots on the host and keep the projection in memory.

mod generate;
pub mod seeds;
mod view;

pub use generate::*;
pub use view::{MapView, ReadOptions, decode, decode_with, read, read_with};

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{File, Metadata},
    io::{BufReader, ErrorKind, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::time::Instant;
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use crate::{
    archive::{self, ImportedCluster},
    configuration::validate_configured_shard_name,
    files::{RoomReader, StagedDirectory},
    model::{Envelope, Error, ErrorCode, Request, Target},
    room::RoomReply,
    saves,
};
pub use dst_worldgen::{
    CellDifference, FieldDifference, GenerationDifference, GridLayer, ImageFormat, ImageOrigin,
    Layer, MapDifference, MapEntity, MapFields, MapLayer, MapOrigin, MapStage,
    MapView as RawMapView, PatchTiles, RenderOptions, Road, TerrainRegion, TilePatch,
    decode as decode_raw, grid_bytes,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub shard: String,
    pub session: String,
    #[serde(rename = "snapshot_id")]
    pub snapshot: u64,
}

impl TryFrom<&MapOrigin> for SnapshotRef {
    type Error = Error;

    fn try_from(origin: &MapOrigin) -> crate::Result<Self> {
        let selected = Self {
            shard: origin.shard.clone().context("missing map shard")?,
            session: origin.session.clone().context("missing map session")?,
            snapshot: origin.snapshot_id.context("missing map snapshot ID")?,
        };
        selected.world_file()?;
        Ok(selected)
    }
}

impl SnapshotRef {
    pub fn world_file(&self) -> crate::Result<PathBuf> {
        validate_configured_shard_name(&self.shard)?;
        let file = format!("session/{}/{:010}", self.session, self.snapshot);
        Ok(saves::snapshot_file(&self.shard, &self.session, &file)?.1)
    }

    pub(crate) fn check_generated(&self, room: &RoomReader) -> Result<()> {
        let path = self.world_file()?;
        let check = || -> Result<()> {
            let bytes = world_bytes(&room.open_regular(&path)?)?;
            dst_worldgen::validate_save(&bytes, &self.session)?
                .context("missing meta.saveversion")?;
            Ok(())
        };
        check().with_context(|| format!("validate stopped world {}", path.display()))
    }

    pub(crate) fn project_complete(
        &self,
        bytes: &[u8],
        fields: &MapFields,
    ) -> Result<Option<RawMapView>> {
        let start = bytes.trim_ascii_start();
        if b"local".starts_with(start)
            || b"return".starts_with(start)
            || (start.starts_with(b"local") && !has_native_footer(bytes, false))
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

    fn project(&self, bytes: &[u8], fields: &MapFields) -> Result<RawMapView> {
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
        Ok(map)
    }
}

fn has_io_kind(error: &anyhow::Error, kind: ErrorKind) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == kind)
}

fn has_native_footer(bytes: &[u8], sampled: bool) -> bool {
    let tail = bytes.strip_suffix(&[0]).unwrap_or(bytes).trim_ascii_end();
    let mut tail = tail.strip_suffix(b";").unwrap_or(tail);
    for word in [b"savedata".as_slice(), b"return"] {
        tail = tail.trim_ascii_end();
        let Some(before) = tail.strip_suffix(word) else {
            // Whitespace can push part or all of the token outside the sample.
            return sampled && word.ends_with(tail);
        };
        tail = before;
    }
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveReceipt {
    pub snapshot_id: u64,
    pub sessions_by_shard: BTreeMap<String, String>,
}

fn world_bytes(file: &File) -> Result<Vec<u8>> {
    let limit = dst_worldgen::MAX_SAVE_BYTES;
    crate::files::read_bounded_file(
        file,
        limit as u64,
        &format!("world file exceeds {limit} bytes"),
    )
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
        .and_then(|file| world_bytes(&file))
        .with_context(|| format!("read world file {}", path.display()))
}

pub fn read_image_origin(path: &Path) -> crate::Result<ImageOrigin> {
    Ok(
        ImageOrigin::from_reader(BufReader::new(open_map_file(path)?))
            .with_context(|| format!("read map image {}", path.display()))?,
    )
}

pub fn compare_generated(left: &[u8], right: &[u8]) -> crate::Result<GenerationDifference> {
    Ok(dst_worldgen::compare_generated(left, right)?)
}

pub fn read_file(path: &Path, fields: &MapFields) -> Result<RawMapView> {
    decode_raw(&read_world_bytes(path)?, fields)
        .with_context(|| format!("decode map file {}", path.display()))
}

pub fn read_snapshot(
    room: &RoomReader,
    selected: &SnapshotRef,
    fields: &MapFields,
) -> Result<RawMapView> {
    let path = selected.world_file()?;
    completed_world(room, selected, fields, None)?
        .with_context(|| format!("incomplete world snapshot {}", path.display()))
}

pub fn read_room(
    room: &RoomReader,
    shard: &str,
    snapshot: Option<u64>,
    fields: &MapFields,
) -> Result<RawMapView> {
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
        |source| completed_world(room, source, fields, None),
    )
}

pub fn read_imported(
    room: &ImportedCluster,
    shard: &str,
    snapshot: Option<u64>,
    fields: &MapFields,
) -> Result<RawMapView> {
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
    mut load: impl FnMut(&SnapshotRef) -> Result<Option<RawMapView>>,
) -> Result<RawMapView> {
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
        if let Some(map) = read(id)? {
            return Ok(map);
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
) -> Result<RawMapView> {
    if let Some(shard) = shard {
        if tokio::fs::symlink_metadata(&source).await?.is_dir() {
            let save = saves::Save::open(source).await?;
            return Ok(save.read_map_with(&shard, snapshot, fields).await?.into());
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
    cancel: &CancellationToken,
) -> Result<()> {
    export_selected(selected, destination, cancel, |snapshot, output| {
        completed_world(room, snapshot, &MapFields::terrain(), Some(output))
    })
}

pub(crate) fn export_selected(
    selected: &[SnapshotRef],
    destination: &Path,
    cancel: &CancellationToken,
    mut capture: impl FnMut(&SnapshotRef, &StagedDirectory) -> Result<Option<RawMapView>>,
) -> Result<()> {
    ensure!(
        !selected.is_empty(),
        "select at least one snapshot to export"
    );
    let check = || -> Result<()> {
        ensure!(!cancel.is_cancelled(), "snapshot export cancelled");
        Ok(())
    };
    check()?;
    let output = StagedDirectory::new(destination)?;
    let mut written = BTreeSet::new();
    for snapshot in selected {
        check()?;
        let path = snapshot.world_file()?;
        if written.insert(path.clone()) {
            capture(snapshot, &output)?
                .with_context(|| format!("incomplete world snapshot {}", path.display()))?;
        }
    }
    check()?;
    output.publish()
}

fn world_metadata(file: &File, path: &Path) -> Result<Metadata> {
    let metadata = file.metadata()?;
    ensure!(
        metadata.len() <= dst_worldgen::MAX_SAVE_BYTES as u64,
        "{} exceeds the world file limit",
        path.display()
    );
    Ok(metadata)
}

fn stage_world(
    room: &RoomReader,
    output: &StagedDirectory,
    path: &Path,
    before: Metadata,
    world: impl Read,
) -> Result<()> {
    let size = before.len();
    let copied = output.write(path, world.take(size + 1))?;
    let meta = path.with_extension("meta");
    let metadata = room.read_optional_bytes(&meta)?;
    let after = room.open_regular(path)?.metadata()?;
    ensure!(
        copied == size
            && (after.dev(), after.ino(), after.len(), after.modified()?)
                == (before.dev(), before.ino(), size, before.modified()?),
        "{} changed during capture",
        path.display()
    );
    if let Some(bytes) = metadata {
        output.write(&meta, bytes.as_slice())?;
    }
    Ok(())
}

// Generation must pin the first save before the next tick. Decode it after shutdown.
pub(crate) fn pin_world(
    room: &RoomReader,
    source: &SnapshotRef,
    output: &StagedDirectory,
) -> Result<()> {
    let path = source.world_file()?;
    let file = room.open_regular(&path)?;
    let before = world_metadata(&file, &path)?;
    ensure!(before.len() > 0, "empty native snapshot");
    stage_world(room, output, &path, before, &file)
}

// DST's writer creates the file first. Check the short native footer before reading megabytes.
pub(crate) fn completed_world(
    room: &RoomReader,
    source: &SnapshotRef,
    fields: &MapFields,
    output: Option<&StagedDirectory>,
) -> Result<Option<RawMapView>> {
    let path = source.world_file()?;
    let mut file = match room.open_regular(&path) {
        Err(error) if has_io_kind(&error, ErrorKind::NotFound) => return Ok(None),
        result => result.with_context(|| format!("open {}", path.display()))?,
    };
    let before = world_metadata(&file, &path)?;
    let size = before.len();
    let mut sample = [0; 64];
    if size > sample.len() as u64 {
        file.read_exact(&mut sample)?;
        if sample.trim_ascii_start().starts_with(b"local") {
            file.seek(SeekFrom::Start(size - sample.len() as u64))?;
            file.read_exact(&mut sample)?;
            if !has_native_footer(&sample, true) {
                return Ok(None);
            }
        }
        file.rewind()?;
    }
    // Keep the original inode alive until the captured world and metadata have been checked.
    let bytes = world_bytes(&file)?;
    let map = source.project_complete(&bytes, fields)?;
    if map.is_some()
        && let Some(output) = output
    {
        stage_world(room, output, &path, before, bytes.as_slice())?;
    }
    Ok(map)
}

/// Wait for every file named in a single save receipt; a later autosave cannot satisfy it.
pub async fn wait_for_snapshots(
    room: &RoomReader,
    receipt: &SaveReceipt,
    timeout: Duration,
    fields: &MapFields,
    snapshots: Option<&Path>,
) -> Result<BTreeMap<String, RawMapView>> {
    let output = snapshots
        .map(StagedDirectory::new)
        .transpose()?
        .map(Arc::new);
    let maps = collect_snapshots(
        room,
        receipt,
        timeout,
        fields,
        output.clone(),
        &TaskTracker::new(),
    )
    .await?;
    if let Some(output) = output {
        output.publish()?;
    }
    Ok(maps)
}

pub(crate) async fn collect_snapshots(
    room: &RoomReader,
    receipt: &SaveReceipt,
    timeout: Duration,
    fields: &MapFields,
    output: Option<Arc<StagedDirectory>>,
    tracker: &TaskTracker,
) -> Result<BTreeMap<String, RawMapView>> {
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
        let output = output.clone();
        let (maps, changed) = tracker
            .spawn_blocking(move || -> Result<_> {
                for target in targets.iter() {
                    let session = saves::read_indexed_session(&room, &target.shard)?;
                    if session.as_deref() != Some(target.session.as_str()) {
                        return Ok((complete, Some(target.shard.clone())));
                    }
                    if !complete.contains_key(&target.shard)
                        && let Some(map) =
                            completed_world(&room, target, &fields, output.as_deref())?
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
    snapshots: Option<&Path>,
) -> Result<BTreeMap<String, RawMapView>> {
    ensure!(!timeout.is_zero(), "save timeout must be positive");
    let deadline = Instant::now()
        .checked_add(timeout)
        .context("save timeout is too large")?;
    let room = RoomReader::open(directory)?;
    let client = crate::AgentClient::connect_room(&room).await?;
    let mut request = Envelope::new(Target::Room, Request::SaveMapSnapshot {})?;
    request.timeout = Some(timeout.as_secs_f64());
    let reply = client.call(request).await;
    client.close().await?;
    let RoomReply::Saved(receipt) = reply? else {
        return Err(Error::new(ErrorCode::Protocol, "invalid save receipt from room Agent").into());
    };
    wait_for_snapshots(
        &room,
        &receipt,
        deadline.saturating_duration_since(Instant::now()),
        &fields,
        snapshots,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn export_rejects_metadata_from_a_replaced_world() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let room = RoomReader::open(tmp.path())?;
        let output = StagedDirectory::new(&tmp.path().join("selected"))?;
        let path = Path::new("Master/save/session/up/0000000002");
        let world = tmp.path().join(path);
        fs::create_dir_all(world.parent().unwrap())?;
        fs::write(&world, b"first")?;
        let file = room.open_regular(path)?;
        let before = world_metadata(&file, path)?;
        let bytes = world_bytes(&file)?;

        // Roll back to a different inode with the same size and modification time.
        let replacement = world.with_extension("new");
        fs::write(&replacement, b"later")?;
        File::open(&replacement)?.set_modified(before.modified()?)?;
        fs::rename(replacement, &world)?;
        fs::write(world.with_extension("meta"), b"later metadata")?;

        let error = stage_world(&room, &output, path, before, bytes.as_slice()).unwrap_err();
        assert!(error.to_string().contains("changed during capture"));
        assert!(!output.reader.has_file(&path.with_extension("meta"))?);
        Ok(())
    }

    #[test]
    fn generation_pins_only_the_first_nonempty_bounded_save() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let room = RoomReader::open(tmp.path())?;
        let output = StagedDirectory::new(&tmp.path().join("selected"))?;
        let source = SnapshotRef {
            shard: "Master".into(),
            session: "up".into(),
            snapshot: 2,
        };
        let path = source.world_file()?;
        let world = tmp.path().join(&path);
        fs::create_dir_all(world.parent().unwrap())?;
        let pin = || pin_world(&room, &source, &output);
        let file = File::create(&world)?;
        assert!(pin().is_err());
        file.set_len(dst_worldgen::MAX_SAVE_BYTES as u64 + 1)?;
        assert!(pin().is_err());
        fs::write(&world, b"first\0")?;
        fs::write(world.with_extension("meta"), b"before")?;
        pin()?;
        fs::write(&world, b"second")?;
        fs::write(world.with_extension("meta"), b"after")?;
        assert!(pin().is_err());
        assert_eq!(output.reader.read_text(&path)?, "first\0");
        assert_eq!(
            output.reader.read_text(path.with_extension("meta"))?,
            "before"
        );
        assert!(!tmp.path().join("selected").exists());
        Ok(())
    }

    #[test]
    fn pending_snapshot_copy_finishes_after_cancelling_the_wait() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let room = RoomReader::open(tmp.path())?;
        let output = Arc::new(StagedDirectory::new(&tmp.path().join("selected"))?);
        let receipt = SaveReceipt {
            snapshot_id: 2,
            sessions_by_shard: BTreeMap::from([("Master".into(), "up".into())]),
        };
        let path = "Master/save/session/up/0000000002";
        let world = r#"return {map={width=1,height=1,tiles="VlJTTgABAAAAAQA="}}"#;
        fs::create_dir_all(tmp.path().join("Master/save/session/up"))?;
        fs::write(tmp.path().join(path), world)?;
        fs::write(
            tmp.path().join("Master/save/shardindex"),
            r#"return {server={},session_id="up"}"#,
        )?;

        // Occupy the only blocking worker until the caller drops the collection future.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .build()?;
        let (release, gate) = std::sync::mpsc::channel();
        let _blocker = runtime.spawn_blocking(move || gate.recv());
        let tracker = TaskTracker::new();
        runtime.block_on(async {
            let fields = MapFields::default();
            let collect = collect_snapshots(
                &room,
                &receipt,
                Duration::ZERO,
                &fields,
                Some(output.clone()),
                &tracker,
            );
            assert!(futures::poll!(Box::pin(collect)).is_pending());
            tracker.close();
            assert!(!tracker.is_empty());
            release.send(())?;
            tracker.wait().await;
            assert_eq!(output.reader.read_text(path)?, world);
            Ok(())
        })
    }
}
