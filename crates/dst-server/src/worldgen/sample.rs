//! Pin each generated file or await the exact coordinated save before projecting any map.
use super::{NativeJob, NativeStage, prepare::Prepared, remaining};
use crate::{
    driver::Driver,
    files::StagedDirectory,
    maps,
    room::Room,
    saves::{self, SnapshotRef},
};
use anyhow::{Context, Result, ensure};
use dst_worldgen::{MapFields, MapView};
use futures::future::try_join_all;
use serde_json::json;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tokio::time::{Instant, sleep};
use tokio_util::task::TaskTracker;

pub(super) async fn take(
    room: &Arc<Room>,
    prepared: &Prepared,
    job: &NativeJob,
    fields: &MapFields,
    deadline: Instant,
    tracker: &TaskTracker,
) -> Result<Selection> {
    let capture = job.stage == NativeStage::AtGeneration;
    let early = capture && job.playable.is_none();
    let start = room.start_for(deadline.saturating_duration_since(Instant::now()), None);
    if capture {
        let selected = prepared
            .selected
            .as_ref()
            .context("missing capture directory")?;
        let capture = capture_generation(room, prepared, selected, tracker);
        tokio::pin!(capture);
        let maps = if early {
            tokio::select! {
                files = &mut capture => files?,
                launched = start => { launched?; capture.await? },
            }
        } else {
            tokio::try_join!(async { Ok::<_, anyhow::Error>(start.await?) }, capture)?.1
        };
        Ok(Selection::Files(maps, selected.clone()))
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
        let maps = maps::collect_snapshots(
            room.reader(),
            &receipt,
            remaining(deadline)?,
            fields,
            prepared.selected.clone(),
            tracker,
        )
        .await?;
        Ok(Selection::Maps(maps))
    }
}

pub(super) enum Selection {
    Files(Vec<SnapshotRef>, Arc<StagedDirectory>),
    Maps(BTreeMap<String, MapView>),
}

impl Selection {
    pub(super) async fn decode(
        self,
        fields: &MapFields,
        check: impl Fn() -> Result<()> + Send + 'static,
    ) -> Result<BTreeMap<String, MapView>> {
        let (files, selected) = match self {
            Self::Files(files, selected) => (files, selected),
            Self::Maps(maps) => return Ok(maps),
        };
        let fields = fields.clone();
        tokio::task::spawn_blocking(move || {
            files
                .into_iter()
                .map(|source| {
                    check()?;
                    let map = maps::read_snapshot(&selected.reader, &source, &fields)?;
                    Ok((source.shard, map))
                })
                .collect()
        })
        .await?
    }
}

async fn capture_generation(
    room: &Room,
    prepared: &Prepared,
    selected: &Arc<StagedDirectory>,
    tracker: &TaskTracker,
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
        let reader = room.reader().try_clone()?;
        let selected = selected.clone();
        tracker
            .spawn_blocking(move || {
                let session = saves::read_indexed_session(&reader, &name)?;
                ensure!(
                    session.as_deref() == Some(&reference.session),
                    "generation session changed on shard {name}"
                );
                maps::pin_world(&reader, &reference, &selected)?;
                Ok::<_, anyhow::Error>(reference)
            })
            .await?
    }))
    .await
}

async fn first_save(driver: &Driver, shard: &str) -> Result<SnapshotRef> {
    let mut states = driver.watch();
    loop {
        // Release the watch borrow before taking the driver's state lock.
        let pending = {
            let state = states.borrow_and_update();
            state.running && !state.ready
        };
        if let Some(record) = driver.generated_world() {
            let session = record.session_id.context("missing generation session")?;
            let file = record
                .world_file
                .with_context(|| format!("generation wrote no world file for {shard}"))?;
            let (snapshot, _) = saves::snapshot_file(shard, &session, &file)?;
            return Ok(SnapshotRef {
                shard: shard.into(),
                session,
                snapshot_id: snapshot,
            });
        }
        ensure!(
            pending,
            "initial world file was not captured on shard {shard}"
        );
        states
            .changed()
            .await
            .context("driver closed before generation file was captured")?;
    }
}

#[tokio::test]
async fn later_world_file_cannot_replace_a_missing_generation_file() -> Result<()> {
    let nonce = ulid::Ulid::generate().to_string();
    let event = |file: Option<&str>| {
        json!({"nonce":nonce,"generation":1,"event":"generated_world",
               "session_id":"SESSION","world_file":file})
        .to_string()
    };
    let driver = Driver::attach(
        crate::process::ProcessSpec {
            program: "sh".into(),
            args: vec![
                "-c".into(),
                r#"printf 'DST_CONTROL|%s\n' "$@" >&4"#.into(),
                "sh".into(),
                event(None).into(),
                event(Some("session/SESSION/0000000002")).into(),
            ],
            cwd: std::env::temp_dir(),
        },
        nonce,
        "Master".into(),
        None,
    )?;
    driver.wait().await?;
    assert_eq!(driver.snapshot().control_count, 2);
    let error = first_save(&driver, "Master").await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "generation wrote no world file for Master"
    );
    Ok(())
}
