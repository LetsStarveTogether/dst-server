use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use dst_server::{
    maps::{MapFields, SaveReceipt, read_snapshot, wait_for_snapshots},
    runtime::files::RoomReader,
    runtime::model::{Error, ErrorCode},
    saves::{Save, SnapshotRef},
};
use serde_json::json;

const WORLD: &str = r#"local savedata = {}
local tablefunctions = {}
tablefunctions["map_fn"] = function()
return {width=1,height=1,tiles="VlJTTgABAAAAAQA=",world_tile_map={GRASS=1}}
end
savedata["map"] = tablefunctions["map_fn"]()
return savedata"#;

fn write_shard_snapshots(
    root: &Path,
    shard: &str,
    session: &str,
    snapshots: &[(&str, &str)],
) -> anyhow::Result<std::path::PathBuf> {
    let save = root.join(shard).join("save");
    let directory = save.join("session").join(session);
    fs::create_dir_all(&directory)?;
    fs::write(
        save.join("shardindex"),
        format!(r#"return {{server={{}},session_id="{session}"}}"#),
    )?;
    for &(name, contents) in snapshots {
        fs::write(directory.join(name), contents)?;
    }
    Ok(directory)
}

#[tokio::test]
async fn latest_uses_the_last_complete_snapshot_in_the_indexed_session() -> anyhow::Result<()> {
    let room = tempfile::tempdir()?;
    let shard = room.path().join("Master");
    let old = shard.join("save/session/old");
    fs::create_dir_all(&old)?;
    fs::write(old.join("0000000099"), WORLD)?;
    let literal = r#"return {map={width=1,height=1,tiles="VlJTTgABAAAAAQA="}}"#;
    let current = write_shard_snapshots(
        room.path(),
        "Master",
        "current",
        &[
            ("0000000001", WORLD),
            ("0000000002", literal),
            ("0000000003", &literal[..literal.len() - 1]),
            ("0000000004", WORLD.trim_end_matches("return savedata")),
        ],
    )?;
    let head = current.join("0000000004");
    let save = Save::open(room.path()).await?;
    let read = |id| save.read_map_with("Master", id, MapFields::default());
    let latest = SnapshotRef::try_from(&read(None).await?.origin)?;
    assert_eq!(latest.snapshot_id, 2);
    for id in [3, 4] {
        let error = read(Some(id)).await.unwrap_err();
        assert!(error.message.contains(&format!("{id:010}")));
    }
    let destination = room.path().join("selected");
    let snapshots = [
        latest,
        SnapshotRef {
            shard: "Master".into(),
            session: "current".into(),
            snapshot_id: 4,
        },
    ];
    let error = save.export_snapshots(&snapshots, &destination).unwrap_err();
    assert!(error.message.contains("incomplete world snapshot"));
    assert!(!destination.exists());
    for spaces in [51, 60, 64, 128] {
        let pad = " ".repeat(spaces);
        fs::write(&head, format!("{WORLD}{pad};\n\0"))?;
        assert_eq!(read(None).await?.origin.snapshot_id, Some(4));
        fs::write(
            &head,
            WORLD.replace("return savedata", &format!("return{pad}savedata")),
        )?;
        assert_eq!(read(Some(4)).await?.origin.snapshot_id, Some(4));
    }
    fs::write(&head, format!("{WORLD};{:80}\n\0", ""))?;
    let meta = head.with_extension("meta");
    fs::File::create(&meta)?.set_len(dst_server::runtime::files::MAX_FILE_BYTES as u64 + 1)?;
    assert!(save.export_snapshots(&snapshots, &destination).is_err());
    assert!(!destination.exists());
    fs::remove_file(meta)?;
    let mut selected = snapshots.to_vec();
    selected.push(snapshots[0].clone());
    let stopped = tokio_util::sync::CancellationToken::new();
    stopped.cancel();
    assert!(
        save.export_snapshots_with(&selected, &destination, &stopped)
            .is_err()
    );
    assert!(!destination.exists());
    save.export_snapshots(&selected, &destination)?;
    assert_eq!(
        fs::read(destination.join(snapshots[1].world_file()?))?,
        fs::read(&head)?
    );
    assert_eq!(
        SnapshotRef::try_from(&read(None).await?.origin)?,
        snapshots[1]
    );
    // A complete, invalid world must still report its decoding error to the caller.
    fs::write(head, "return {map={}}")?;
    let error = read(None).await.unwrap_err();
    assert!(error.message.contains("missing map.width"));
    Ok(())
}

#[tokio::test]
async fn a_partial_selected_world_cannot_be_replaced_by_a_later_autosave() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let receipt = SaveReceipt {
        snapshot_id: 7,
        sessions_by_shard: BTreeMap::from([
            ("Caves".into(), "down".into()),
            ("Master".into(), "up".into()),
        ]),
    };
    let partial = WORLD.trim_end_matches("return savedata");
    for (shard, session) in &receipt.sessions_by_shard {
        let seven = if shard == "Caves" { partial } else { WORLD };
        write_shard_snapshots(
            temp.path(),
            shard,
            session,
            &[("0000000007", seven), ("0000000008", WORLD)],
        )?;
    }
    let room = RoomReader::open(temp.path())?;
    let fields = MapFields::default();
    let export = temp.path().join("export");
    let read = || wait_for_snapshots(&room, &receipt, Duration::ZERO, &fields, Some(&export));
    let error = read().await.unwrap_err().downcast::<Error>()?;
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_eq!(error.details()["target"]["snapshot_id"], 7);
    assert_eq!(error.details()["completed"], json!(["Master"]));
    assert!(!export.exists());

    fs::write(
        temp.path().join("Caves/save/session/down/0000000007"),
        WORLD,
    )?;
    let maps = read().await?;
    assert!(maps.values().all(|map| map.origin.snapshot_id == Some(7)));
    fs::write(
        temp.path().join("Caves/save/shardindex"),
        r#"return {server={},session_id="new"}"#,
    )?;
    let error = read().await.unwrap_err().downcast::<Error>()?;
    assert_eq!(error.code, ErrorCode::StaleReference);
    Ok(())
}

#[tokio::test]
async fn coordinated_export_keeps_the_bytes_read_before_a_rollback() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let worlds = root.path().join("worlds");
    let master = write_shard_snapshots(&worlds, "Master", "up", &[("0000000007", WORLD)])?;
    fs::write(master.join("0000000007.meta"), "before")?;
    let cave = write_shard_snapshots(&worlds, "Caves", "down", &[("0000000007", "return")])?;
    let receipt = SaveReceipt {
        snapshot_id: 7,
        sessions_by_shard: BTreeMap::from([
            ("Caves".into(), "down".into()),
            ("Master".into(), "up".into()),
        ]),
    };
    let room = RoomReader::open(&worlds)?;
    let fields = MapFields::default();
    let parent = root.path().join("exports");
    fs::create_dir(&parent)?;
    let export = parent.join("saved");
    let meta = Path::new("Master/save/session/up/0000000007.meta");
    let rollback = async {
        loop {
            if let Some(dir) = fs::read_dir(&parent)?.next().transpose()?
                && fs::read(dir.path().join(meta)).is_ok_and(|data| data == b"before")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!export.exists());
        fs::write(master.join("0000000007"), WORLD.replace("AQA=", "AgA="))?;
        fs::write(master.join("0000000007.meta"), "after")?;
        fs::write(cave.join("0000000007"), WORLD)?;
        Ok::<_, anyhow::Error>(())
    };
    let wait = wait_for_snapshots(
        &room,
        &receipt,
        Duration::from_secs(5),
        &fields,
        Some(&export),
    );
    let (saved, ()) = tokio::try_join!(wait, rollback)?;
    let source = SnapshotRef::try_from(&saved["Master"].origin)?;
    let path = export.join(source.world_file()?);
    assert_eq!(fs::read_to_string(&path)?, WORLD);
    assert_eq!(fs::read(export.join(meta))?, b"before");
    let standalone = dst_server::maps::read_file(&path, &fields)?;
    assert_eq!(standalone.tiles, saved["Master"].tiles);
    assert!(SnapshotRef::try_from(&standalone.origin).is_err());
    assert_eq!(
        read_snapshot(&RoomReader::open(&export)?, &source, &fields)?,
        saved["Master"]
    );
    Ok(())
}

#[tokio::test]
async fn searches_read_a_bounded_window_by_default() -> dst_server::Result<()> {
    use dst_server::maps::{self, SeedFilter};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let jobs = std::thread::available_parallelism().map_or(1, |n| n.get());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let inputs = (0..).inspect(move |_| {
        seen.fetch_add(1, Ordering::Relaxed);
    });
    let mut seeds = maps::seeds::search(inputs, SeedFilter::default());
    let (index, seed) = seeds.next().await.unwrap();
    assert_eq!(index, seed? as usize);
    seeds.close().await?;
    assert_eq!(count.load(Ordering::Relaxed), jobs);
    assert_eq!(maps::SearchOptions::default().concurrency.get(), jobs);
    Ok(())
}

#[tokio::test]
async fn rejected_tasks_skip_layout_draws_in_both_searches() {
    use dst_server::maps::{self, SearchOptions, SeedFilter, seeds};

    // The game fails to draw this seed's layouts, but it lacks the requested task.
    let seed = 19_042_652;
    assert!(seeds::choose_layouts(seed).is_err());
    let seed_filter = SeedFilter::default()
        .task("Magic meadow")
        .assigned("Maxwell6");
    let mut seeds = seeds::search([seed], seed_filter.clone());
    assert!(seeds.next().await.is_none());
    let options = SearchOptions {
        seed_filter,
        ..Default::default()
    };
    let mut maps = maps::search_with([seed], options, |_| Ok(true));
    assert!(maps.next().await.is_none());
}

#[tokio::test]
async fn map_search_checks_placement_and_the_successful_attempt() -> dst_server::Result<()> {
    use dst_server::maps::{self, SearchOptions, SeedFilter};

    let options = SearchOptions {
        seed_filter: SeedFilter::default()
            .task("The hunters")
            .assigned("tenticle_reeds"),
        placed_layouts: vec!["tenticle_reeds".into()],
        ..Default::default()
    };
    let mut hits = maps::search_with([120, 35], options, |map| Ok(map.count("walrus_camp")? == 4));
    let (index, result) = hits.next().await.unwrap();
    assert_eq!((index, result?.requested_seed), (1, Some(35)));
    assert!(hits.next().await.is_none());

    // The first attempt puts Moon Stone 168 units from the portal. The second succeeds.
    let mut hits = maps::search([973, 129], |map| {
        Ok(!map.near("multiplayer_portal", "moonbase", 250.)?)
    });
    let (index, result) = hits.next().await.unwrap();
    assert_eq!(index, 1);
    let hit = result?;
    assert_eq!(hit.attempts.unwrap().retries, 1);
    assert_eq!(hit.map, maps::generate_surface(129).await?.map);
    Ok(())
}

#[tokio::test]
async fn map_search_keeps_failure_indices_and_continues_after_exhaustion() -> dst_server::Result<()>
{
    use dst_server::maps::{self, SearchOptions, SeedFilter};

    let options = SearchOptions {
        seed_filter: SeedFilter::default()
            .task("The hunters")
            .accept(|level| Ok(level.has_layout("tenticle_reeds"))),
        placed_layouts: vec!["tenticle_reeds".into()],
        ..Default::default()
    };
    // 973 was assigned the layout but failed to place it. 1086 exhausts all five attempts.
    let mut hits = maps::search_with([973, 1086, 9655], options, |m| {
        Ok(m.near("multiplayer_portal", "moonbase", 250.)?
            && m.near("dragonfly_spawner", "antlion_spawner", 400.)?)
    });
    let mut results = BTreeMap::new();
    while let Some((index, result)) = hits.next().await {
        results.insert(index, result);
    }
    let error = results.remove(&1).unwrap().unwrap_err();
    assert_eq!(
        error.details()["exhaustion_by_shard"]["Master"]["seed"],
        1086
    );
    assert_eq!(results.remove(&2).unwrap()?.requested_seed, Some(9655));
    assert!(results.is_empty());
    hits.close().await
}

#[tokio::test]
async fn map_queries_use_world_positions_and_reciprocal_passages() -> dst_server::Result<()> {
    use dst_server::maps;

    let view = maps::generate_surface(385).await?.map;
    let map = maps::decode(&view.encode()?)?;
    let portal = &map.entities("multiplayer_portal")?[0];
    let moon = &map.entities("moonbase")?[0];
    assert!(map.near("moonbase", "multiplayer_portal", portal.distance_to(moon))?);
    assert!(!map.near("moonbase", "moonbase", 1000.)?);
    assert_eq!(map.count_within(portal, "multiplayer_portal", 0.)?, 1);
    assert!(map.count("unselected").is_err());
    assert!(map.near("moonbase", "wormhole", f64::NAN).is_err());
    let links = map.links("wormhole")?;
    assert_eq!(links.len(), 8);
    let mut shortcuts = 0;
    for (a, b) in links {
        if map.count_within(a, "multiplayer_portal", 40.)? > 0 {
            // Only the far end can reach Moon Stone. No single endpoint is near both sites.
            assert_eq!(map.count_within(a, "moonbase", 120.)?, 0);
            shortcuts += map.count_within(b, "moonbase", 120.)?;
        }
    }
    assert_eq!(shortcuts, 1);
    Ok(())
}

#[tokio::test]
async fn seed_search_keeps_original_indices_and_preview_round_trips() -> dst_server::Result<()> {
    use dst_server::maps::{self, ImageFormat, seeds};

    let mut search = seeds::search_with(
        3..32,
        seeds::SearchOptions {
            seed_filter: maps::SeedFilter::default()
                .task("Frogs and bugs")
                .assigned("Maxwell6"),
            concurrency: std::num::NonZeroUsize::new(2).unwrap(),
            ..Default::default()
        },
    );
    let mut matches = std::collections::BTreeMap::new();
    while let Some((index, result)) = search.next().await {
        matches.insert(index, result?);
    }
    search.close().await?;
    assert_eq!(matches, [(1, 4), (4, 7)].into());

    let preview = seeds::preview(12346)?;
    assert_ne!(preview.origin.stage, maps::MapStage::AtGeneration);
    assert!(preview.render(ImageFormat::Png)?.starts_with(b"\x89PNG"));
    let bytes = preview.encode()?;
    let decoded = maps::decode(&bytes)?;
    assert_eq!(preview.origin, decoded.origin);
    assert_eq!(preview.compare(&decoded)?.terrain.unwrap().changed, 0);
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("preview.cbor");
    std::fs::write(&file, bytes).unwrap();
    assert_eq!(maps::read(file).await?, decoded);
    Ok(())
}
