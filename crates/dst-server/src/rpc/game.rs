//! Public game results shared by the Room and Host protocols.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};

use super::codec::{Budget, read_value_with_budget, write_value};
use crate::{
    configuration::validate_shard_name,
    game_reply_capnp::{game_reply, snapshot_record},
    model::{MAX_SAFE_INTEGER, Outcome, ShardResult},
    recovery::Snapshot,
    room::{RoomReply, SnapshotList, SnapshotRecord},
    saves,
};

fn check_snapshot(
    id: u64,
    file: Option<&str>,
    session: Option<&str>,
    budget: &mut Budget,
) -> Result<()> {
    budget.take(24)?;
    ensure!(id <= MAX_SAFE_INTEGER, "invalid snapshot ID");
    if let Some(file) = file {
        budget.text(file)?;
        // A single rollback result carries its session only in the file name.
        let session = session
            .or_else(|| file.rsplit('/').nth(1))
            .context("missing snapshot session")?;
        ensure!(
            saves::snapshot_file("", session, file)?.0 == id,
            "snapshot file ID mismatch"
        );
    } else {
        ensure!(session.is_some(), "missing selected snapshot file");
    }
    Ok(())
}

fn write_snapshot(
    mut out: snapshot_record::Builder<'_>,
    record: &SnapshotRecord,
    session: Option<&str>,
    budget: &mut Budget,
) -> Result<()> {
    let snapshot = &record.snapshot;
    let file = snapshot.world_file.as_deref();
    check_snapshot(snapshot.snapshot_id, file, session, budget)?;
    out.set_snapshot_id(snapshot.snapshot_id);
    if let Some(file) = file {
        out.set_world_file(file);
    }
    if let Some(value) = &record.metadata {
        write_value(out.init_metadata(), value, budget, 0)?;
    }
    Ok(())
}

fn read_snapshot(
    input: snapshot_record::Reader<'_>,
    session: Option<&str>,
    budget: &mut Budget,
) -> Result<SnapshotRecord> {
    let snapshot_id = input.get_snapshot_id();
    let file = if input.has_world_file() {
        Some(input.get_world_file()?.to_str()?)
    } else {
        None
    };
    check_snapshot(snapshot_id, file, session, budget)?;
    Ok(SnapshotRecord {
        snapshot: Snapshot {
            snapshot_id,
            world_file: file.map(str::to_owned),
        },
        metadata: if input.has_metadata() {
            Some(read_value_with_budget(input.get_metadata()?, budget, 0)?)
        } else {
            None
        },
    })
}

fn check_page(session: &str, count: usize, has_more: bool, budget: &mut Budget) -> Result<()> {
    ensure!(
        saves::checked_session(Some(session))?.is_some(),
        "missing snapshot session"
    );
    ensure!(
        count <= 100 && (!has_more || count != 0),
        "invalid snapshot page"
    );
    budget.take(24)?;
    budget.text(session)?;
    budget.list(count, 24)?;
    Ok(())
}

fn check_order(records: &[SnapshotRecord]) -> Result<()> {
    ensure!(
        records
            .windows(2)
            .all(|pair| pair[0].snapshot.snapshot_id > pair[1].snapshot.snapshot_id),
        "snapshot IDs must be strictly descending"
    );
    Ok(())
}

fn check_shard<'a>(name: &'a str, seen: &mut BTreeSet<&'a str>, budget: &mut Budget) -> Result<()> {
    validate_shard_name(name)?;
    ensure!(seen.insert(name), "duplicate shard result");
    budget.take(16)?;
    budget.text(name)?;
    Ok(())
}

pub(crate) fn write(
    mut out: game_reply::Builder<'_>,
    value: &RoomReply,
    limit: usize,
) -> Result<()> {
    let mut budget = Budget::new(limit);
    budget.take(16)?;
    match value {
        RoomReply::Bool(value) => out.set_boolean(*value),
        RoomReply::Done => out.set_done(()),
        RoomReply::Snapshot(record) => {
            write_snapshot(out.init_snapshot(), record, None, &mut budget)?
        }
        RoomReply::Snapshots(page) => {
            let count = page.snapshots.len();
            check_page(&page.session_id, count, page.has_more, &mut budget)?;
            check_order(&page.snapshots)?;
            let mut list = out.init_snapshots();
            list.set_session_id(page.session_id.as_str());
            list.set_has_more(page.has_more);
            let mut rows = list.init_snapshots(count.try_into()?);
            for (index, record) in (0..).zip(&page.snapshots) {
                write_snapshot(
                    rows.reborrow().get(index),
                    record,
                    Some(&page.session_id),
                    &mut budget,
                )?;
            }
        }
        RoomReply::Shards(shards) => {
            budget.list(shards.len(), 48)?;
            let mut rows = out.init_shards(shards.len().try_into()?);
            let mut seen = BTreeSet::new();
            for (index, shard) in (0..).zip(shards) {
                let Outcome::Success { value } = &shard.result else {
                    bail!("failed shard in successful game reply");
                };
                check_shard(&shard.shard, &mut seen, &mut budget)?;
                let mut row = rows.reborrow().get(index);
                row.set_shard(shard.shard.as_str());
                write_value(row.init_value(), value, &mut budget, 0)?;
            }
        }
        _ => bail!("local room result only"),
    }
    Ok(())
}

pub(crate) fn read(input: game_reply::Reader<'_>, limit: usize) -> Result<RoomReply> {
    use game_reply::Which;
    let mut budget = Budget::new(limit);
    budget.take(16)?;
    Ok(match input.which()? {
        Which::Boolean(value) => RoomReply::Bool(value),
        Which::Done(()) => RoomReply::Done,
        Which::Snapshot(record) if input.has_snapshot() => {
            RoomReply::Snapshot(read_snapshot(record?, None, &mut budget)?)
        }
        Which::Snapshots(list) if input.has_snapshots() => {
            let list = list?;
            ensure!(
                list.has_session_id() && list.has_snapshots(),
                "incomplete snapshot page"
            );
            let session = list.get_session_id()?.to_str()?;
            let rows = list.get_snapshots()?;
            check_page(
                session,
                rows.len() as usize,
                list.get_has_more(),
                &mut budget,
            )?;
            let snapshots = rows
                .iter()
                .map(|row| read_snapshot(row, Some(session), &mut budget))
                .collect::<Result<Vec<_>>>()?;
            check_order(&snapshots)?;
            RoomReply::Snapshots(SnapshotList {
                session_id: session.to_owned(),
                snapshots,
                has_more: list.get_has_more(),
            })
        }
        Which::Shards(rows) if input.has_shards() => {
            let rows = rows?;
            budget.list(rows.len() as usize, 48)?;
            let mut shards = Vec::with_capacity(rows.len() as usize);
            let mut seen = BTreeSet::new();
            for row in rows {
                ensure!(
                    row.has_shard() && row.has_value(),
                    "incomplete shard result"
                );
                let shard = row.get_shard()?.to_str()?;
                check_shard(shard, &mut seen, &mut budget)?;
                shards.push(ShardResult {
                    shard: shard.to_owned(),
                    result: Outcome::Success {
                        value: read_value_with_budget(row.get_value()?, &mut budget, 0)?,
                    },
                });
            }
            RoomReply::Shards(shards)
        }
        _ => bail!("invalid or incomplete game reply"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Error, ErrorCode};
    use capnp::message::TypedBuilder;
    use serde_json::{Value, json};

    fn record(id: u64, metadata: Option<Value>) -> SnapshotRecord {
        SnapshotRecord {
            snapshot: Snapshot {
                snapshot_id: id,
                world_file: (id > 0).then(|| format!("save/session/SESSION/{id:010}")),
            },
            metadata,
        }
    }

    fn shard(name: &str, value: Value) -> ShardResult {
        ShardResult {
            shard: name.into(),
            result: Outcome::Success { value },
        }
    }

    #[test]
    fn game_calls_preserve_native_metadata_and_mod_extensions() -> Result<()> {
        let extension: Value =
            serde_json::from_str(r#"{"mod":[null,18446744073709551616,"测试"]}"#)?;
        let mut message = TypedBuilder::<game_reply::Owned>::new_default();
        for value in [
            RoomReply::Bool(false),
            RoomReply::Done,
            RoomReply::Snapshot(record(9, Some(extension.clone()))),
            RoomReply::Snapshots(SnapshotList {
                session_id: "SESSION".into(),
                snapshots: vec![record(7, Some(Value::Null)), record(0, None)],
                has_more: true,
            }),
            RoomReply::Shards(vec![
                shard("Master", extension),
                shard("Caves", Value::Null),
            ]),
        ] {
            write(message.init_root(), &value, 1024)?;
            let actual = read(message.get_root_as_reader()?, 1024)?;
            assert_eq!(json!(actual), json!(value));
            if let RoomReply::Snapshots(page) = actual {
                assert_eq!(page.snapshots[0].metadata, Some(Value::Null));
                assert_eq!(page.snapshots[1].metadata, None);
            }
        }
        Ok(())
    }

    #[test]
    fn invalid_or_duplicate_snapshot_records_are_rejected() -> Result<()> {
        let mut message = TypedBuilder::<game_reply::Owned>::new_default();
        message.init_root().init_snapshot().set_snapshot_id(2);
        assert!(read(message.get_root_as_reader()?, 1024).is_err());
        message
            .init_root()
            .init_snapshots()
            .set_session_id("SESSION");
        assert!(read(message.get_root_as_reader()?, 1024).is_err());
        for second_id in [None, Some(2)] {
            let mut page = message.init_root().init_snapshots();
            page.set_session_id("SESSION");
            let mut rows = page.init_snapshots(2);
            rows.reborrow().get(0).set_snapshot_id(2);
            if let Some(id) = second_id {
                rows.get(1).set_snapshot_id(id);
            }
            assert!(read(message.get_root_as_reader()?, 1024).is_err());
        }

        let wrong_session = RoomReply::Snapshots(SnapshotList {
            session_id: "OTHER".into(),
            snapshots: vec![record(2, None)],
            has_more: false,
        });
        assert!(write(message.init_root(), &wrong_session, 1024).is_err());
        Ok(())
    }

    #[test]
    fn each_shard_requires_one_success_value() -> Result<()> {
        let mut message = TypedBuilder::<game_reply::Owned>::new_default();
        message
            .init_root()
            .init_shards(1)
            .get(0)
            .set_shard("Master");
        assert!(read(message.get_root_as_reader()?, 1024).is_err());
        let mut rows = message.init_root().init_shards(2);
        for i in 0..2 {
            let mut row = rows.reborrow().get(i);
            row.set_shard("Master");
            row.init_value().set_boolean(true);
        }
        assert!(read(message.get_root_as_reader()?, 1024).is_err());
        let failed = RoomReply::Shards(vec![ShardResult {
            shard: "Master".into(),
            result: Outcome::Failure {
                error: Error::new(ErrorCode::Lua, "private diagnostic"),
            },
        }]);
        assert!(write(message.init_root(), &failed, 1024).is_err());
        let method = crate::client::Request::ListPlayers {}.metadata();
        assert_eq!(
            failed.into_typed_value(method).unwrap_err().code,
            ErrorCode::Lua
        );
        Ok(())
    }

    #[test]
    fn dynamic_fields_share_one_reply_limit() -> Result<()> {
        let payload = json!("x".repeat(160));
        let mut message = TypedBuilder::<game_reply::Owned>::new_default();
        for reply in [
            RoomReply::Shards(vec![
                shard("Master", payload.clone()),
                shard("Caves", payload.clone()),
            ]),
            RoomReply::Snapshots(SnapshotList {
                session_id: "SESSION".into(),
                snapshots: vec![record(2, Some(payload.clone())), record(1, Some(payload))],
                has_more: false,
            }),
        ] {
            write(message.init_root(), &reply, 1024)?;
            let input = message.get_root_as_reader()?;
            let bytes = input.total_size()?.word_count as usize * 8;
            read(input, bytes)?;
            for error in [
                read(input, bytes - 1).unwrap_err(),
                write(message.init_root(), &reply, bytes - 1).unwrap_err(),
            ] {
                assert_eq!(error.downcast::<Error>()?.code, ErrorCode::Overflow);
            }
        }
        Ok(())
    }
}
