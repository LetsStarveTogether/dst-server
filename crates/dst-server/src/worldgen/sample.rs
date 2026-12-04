//! Pin each generated file or await the exact coordinated save before projecting any map.
use super::{NativeJob, NativeStage, prepare::Prepared, remaining};
use crate::{
    driver::Driver,
    files::RoomReader,
    maps::{self, SavedMap, SnapshotRef},
    room::Room,
    saves,
};
use anyhow::{Context, Result, ensure};
use dst_worldgen::MapFields;
use futures::future::try_join_all;
use serde_json::json;
use std::{collections::BTreeMap, fs, io, path::Path, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep};

pub(super) async fn take(
    room: &Arc<Room>,
    prepared: &Prepared,
    job: &NativeJob,
    fields: &MapFields,
    selected: &Path,
    deadline: Instant,
) -> Result<Selection> {
    let capture = job.stage == NativeStage::AtGeneration;
    let early = capture && job.playable.is_none();
    let start = room.start_for(deadline.saturating_duration_since(Instant::now()), None);
    if capture {
        let capture = capture_generation(room, prepared, selected);
        tokio::pin!(capture);
        let maps = if early {
            tokio::select! {
                files = &mut capture => files?,
                launched = start => { launched?; capture.await? },
            }
        } else {
            tokio::try_join!(async { Ok::<_, anyhow::Error>(start.await?) }, capture)?.1
        };
        Ok(Selection::Files(maps))
    } else {
        start.await?;
        let master = &room.drivers()[&prepared.cluster.master().name];
        let info = master
            .request("room", json!({}), remaining(deadline)?)
            .await?;
        let paused = info["is_paused"].as_bool().context("missing pause state")?;
        if paused {
            ensure!(
                master
                    .request("pause", json!({"paused":false}), remaining(deadline)?)
                    .await?
                    == true,
                "failed to resume the empty job room"
            );
        }
        let receipt = room.save_map_snapshot().await?;
        let maps =
            maps::wait_for_snapshots(room.reader(), &receipt, remaining(deadline)?, fields).await?;
        if job.snapshots.is_some() {
            for saved in maps.values() {
                pin(room.reader(), &saved.source, selected)?;
            }
        }
        Ok(Selection::Maps(maps))
    }
}

pub(super) enum Selection {
    Files(Vec<SnapshotRef>),
    Maps(BTreeMap<String, SavedMap>),
}

impl Selection {
    pub(super) async fn decode(
        self,
        selected: &Path,
        fields: &MapFields,
    ) -> Result<BTreeMap<String, SavedMap>> {
        let files = match self {
            Self::Files(files) => files,
            Self::Maps(maps) => return Ok(maps),
        };
        let selected = selected.to_owned();
        let fields = fields.clone();
        tokio::task::spawn_blocking(move || {
            let room = RoomReader::open(selected)?;
            files
                .into_iter()
                .map(|r| Ok((r.shard.clone(), maps::read_snapshot(&room, &r, &fields)?)))
                .collect()
        })
        .await?
    }
}

async fn capture_generation(
    room: &Room,
    prepared: &Prepared,
    selected: &Path,
) -> Result<Vec<SnapshotRef>> {
    let drivers = loop {
        let drivers = room.drivers();
        if drivers.len() == prepared.cluster.shards.len() {
            break drivers;
        }
        sleep(Duration::from_millis(20)).await;
    };
    try_join_all(drivers.into_iter().map(|(name, driver)| async move {
        let reference = first_save(&driver, &name).await?;
        let session = saves::read_indexed_session(room.reader(), &name)?;
        ensure!(
            session.as_deref() == Some(&reference.session),
            "generation session changed on shard {name}"
        );
        pin(room.reader(), &reference, selected)?;
        Ok::<_, anyhow::Error>(reference)
    }))
    .await
}

async fn first_save(driver: &Driver, shard: &str) -> Result<SnapshotRef> {
    let mut states = driver.watch();
    loop {
        let state = states.borrow_and_update().clone();
        if let Some(record) = driver.generated_world() {
            let session = record["session_id"]
                .as_str()
                .context("missing generation session")?;
            let file = record["world_file"]
                .as_str()
                .with_context(|| format!("generation wrote no world file for {shard}"))?;
            let (snapshot, _) = saves::snapshot_file(shard, session, file)?;
            return Ok(SnapshotRef {
                shard: shard.into(),
                session: session.into(),
                snapshot,
            });
        }
        ensure!(
            state.running && !state.ready,
            "initial world file was not captured on shard {shard}"
        );
        states
            .changed()
            .await
            .context("driver closed before generation file was captured")?;
    }
}

fn pin(room: &RoomReader, source: &SnapshotRef, selected: &Path) -> Result<()> {
    let file = source.world_file()?;
    let destination = selected.join(&file);
    fs::create_dir_all(destination.parent().unwrap())?;
    let mut world = room.open_regular(&file)?;
    ensure!(
        world.metadata()?.len() <= dst_worldgen::MAX_SAVE_BYTES as u64,
        "native world exceeds the supported map size"
    );
    ensure!(
        io::copy(&mut world, &mut fs::File::create_new(&destination)?)? > 0,
        "empty native snapshot"
    );
    let meta = file.with_extension("meta");
    if room.has_file(&meta)? {
        io::copy(
            &mut room.open_regular(meta)?,
            &mut fs::File::create_new(destination.with_extension("meta"))?,
        )?;
    }
    Ok(())
}
