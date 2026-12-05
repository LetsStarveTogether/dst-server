use std::{collections::BTreeMap, fs, path::Path, time::Duration};

use dst_server::{
    files::RoomReader,
    maps::{MapFields, SaveReceipt, SnapshotRef, export_snapshots, read_room, wait_for_snapshots},
    model::{Error, ErrorCode},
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
    assert_eq!(read(None)?.source.snapshot, 2);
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
        read(None)?.source,
        SnapshotRef {
            shard: "Master".into(),
            session: "current".into(),
            snapshot: 4,
        },
    ];
    assert!(
        export_snapshots(&reader, &snapshots, &destination)
            .unwrap_err()
            .to_string()
            .contains("incomplete world snapshot")
    );
    assert!(!destination.exists());
    fs::write(&head, format!("{WORLD};\n\0"))?;
    export_snapshots(&reader, &snapshots, &destination)?;
    assert_eq!(
        fs::read(destination.join(snapshots[1].world_file()?))?,
        fs::read(&head)?
    );
    assert_eq!(read(None)?.source.snapshot, 4);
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
    let read = || wait_for_snapshots(&room, &receipt, Duration::ZERO, &fields);
    let error = read().await.unwrap_err().downcast::<Error>()?;
    assert_eq!(error.code, ErrorCode::Timeout);
    assert_eq!(error.details["target"]["snapshot_id"], 7);
    assert_eq!(error.details["completed"], json!(["Master"]));

    fs::write(
        temp.path().join("Caves/save/session/down/0000000007"),
        WORLD,
    )?;
    let maps = read().await?;
    assert!(
        maps.values()
            .all(|map| map.map.origin.snapshot_id == Some(7))
    );
    fs::write(
        temp.path().join("Caves/save/shardindex"),
        r#"return {server={},session_id="new"}"#,
    )?;
    let error = read().await.unwrap_err().downcast::<Error>()?;
    assert_eq!(error.code, ErrorCode::StaleReference);
    Ok(())
}
