use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use dst_server::{
    maps::{
        MapFields, SaveReceipt, SnapshotRef, export_snapshots, read_room, read_snapshot,
        wait_for_snapshots,
    },
    runtime::files::RoomReader,
    runtime::model::{Error, ErrorCode},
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

#[test]
fn latest_uses_the_last_complete_snapshot_in_the_indexed_session() -> anyhow::Result<()> {
    let room = tempfile::tempdir()?;
    let shard = room.path().join("Master");
    let old = shard.join("save/session/old");
    fs::create_dir_all(&old)?;
    fs::write(shard.join("server.ini"), "")?;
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
    let reader = RoomReader::open(room.path())?;
    let read = |id| read_room(&reader, "Master", id, &MapFields::default());
    let latest = SnapshotRef::try_from(&read(None)?.origin)?;
    assert_eq!(latest.snapshot, 2);
    assert!(
        read(Some(3))
            .unwrap_err()
            .to_string()
            .contains("0000000003")
    );
    assert!(
        read(Some(4))
            .unwrap_err()
            .to_string()
            .contains("0000000004")
    );
    let destination = room.path().join("selected");
    let snapshots = [
        latest,
        SnapshotRef {
            shard: "Master".into(),
            session: "current".into(),
            snapshot: 4,
        },
    ];
    let cancel = tokio_util::sync::CancellationToken::new();
    assert!(
        export_snapshots(&reader, &snapshots, &destination, &cancel)
            .unwrap_err()
            .to_string()
            .contains("incomplete world snapshot")
    );
    assert!(!destination.exists());
    for spaces in [51, 60, 64, 128] {
        let pad = " ".repeat(spaces);
        fs::write(&head, format!("{WORLD}{pad};\n\0"))?;
        assert_eq!(read(None)?.origin.snapshot_id, Some(4));
        fs::write(
            &head,
            WORLD.replace("return savedata", &format!("return{pad}savedata")),
        )?;
        assert_eq!(read(Some(4))?.origin.snapshot_id, Some(4));
    }
    fs::write(&head, format!("{WORLD};{:80}\n\0", ""))?;
    let meta = head.with_extension("meta");
    fs::File::create(&meta)?.set_len(dst_server::runtime::files::MAX_FILE_BYTES as u64 + 1)?;
    assert!(export_snapshots(&reader, &snapshots, &destination, &cancel).is_err());
    assert!(!destination.exists());
    fs::remove_file(meta)?;
    let mut selected = snapshots.to_vec();
    selected.push(snapshots[0].clone());
    let stopped = cancel.child_token();
    stopped.cancel();
    assert!(export_snapshots(&reader, &selected, &destination, &stopped).is_err());
    assert!(!destination.exists());
    export_snapshots(&reader, &selected, &destination, &cancel)?;
    assert_eq!(
        fs::read(destination.join(snapshots[1].world_file()?))?,
        fs::read(&head)?
    );
    assert_eq!(SnapshotRef::try_from(&read(None)?.origin)?, snapshots[1]);
    // A complete, invalid world must still report its decoding error to the caller.
    fs::write(head, "return {map={}}")?;
    assert!(format!("{:#}", read(None).unwrap_err()).contains("missing map.width"));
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
async fn seed_search_keeps_original_indices_and_preview_round_trips() -> dst_server::Result<()> {
    use dst_server::maps::{self, ImageFormat, seeds};

    let mut search = seeds::search_with(
        3..32,
        seeds::SearchOptions {
            required_tasks: vec!["Frogs and bugs".into()],
            required_layouts: vec!["Maxwell6".into()],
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
