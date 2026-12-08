//! Host policy, maintenance and rollback status.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use capnp::{struct_list, text_list};
use chrono::{DateTime, Utc};

use super::{REDACTED, optional_text, text};
use crate::{
    host_control_capnp as wire,
    mods::{UpdateTarget, UpdateTargets, validate_targets},
    policy::{ModMaintenance, ModOrigin, ModPhase, ModSource, ScheduleState},
    recovery::{
        ClosedReason, FailedFiles, FailedLoad, FixedTarget, RecordedLoad, RecoveryState,
        SavedShard, ShardPlan,
    },
    rpc::policy::{read_policy, write_policy},
    status::{ControlStatus, RecoveryDetails, RecoveryStatus},
};

wire_enum!(ModSource, wire::mod_origin::Source, Rpc, Manual, ModAuto);
wire_enum!(
    ClosedReason,
    wire::ClosedReason,
    Disk,
    Permission,
    Configuration,
    Mods,
    UnknownFailure,
    UnprovenSnapshots,
    SessionChanged,
    SnapshotGapExceeded,
    CurrentSaveChanged,
    UnprovenLoadFailure,
    CurrentRetriesExhausted,
    RollbackAlreadyUsed,
    NoPreviousCompleteSnapshot,
    RecoveryTargetFailed
);

pub(super) fn write_timestamp(mut out: wire::timestamp::Builder<'_>, value: DateTime<Utc>) {
    out.set_unix_seconds(value.timestamp());
    out.set_nanoseconds(value.timestamp_subsec_nanos());
}

pub(super) fn read_timestamp(reader: wire::timestamp::Reader<'_>) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp(reader.get_unix_seconds(), reader.get_nanoseconds())
        .context("invalid UTC timestamp")
}

fn write_shards(mut out: text_list::Builder<'_>, shards: &BTreeSet<String>) {
    for (index, name) in (0..).zip(shards) {
        out.set(index, name.as_str());
    }
}

fn read_shards(reader: text_list::Reader<'_>) -> Result<BTreeSet<String>> {
    let mut shards = BTreeSet::new();
    for name in reader {
        let name = text(name)?;
        crate::configuration::validate_shard_name(&name)?;
        ensure!(shards.insert(name), "duplicate shard");
    }
    Ok(shards)
}

pub(super) fn write_targets(
    mut out: struct_list::Builder<'_, wire::update_target::Owned>,
    targets: &UpdateTargets,
) -> Result<()> {
    for (index, (&id, target)) in (0..).zip(targets) {
        let mut item = out.reborrow().get(index);
        item.set_id(id);
        item.set_version(target.version.as_str());
        write_shards(
            item.init_shards(target.shards.len().try_into()?),
            &target.shards,
        );
    }
    Ok(())
}

pub(super) fn read_targets(
    reader: struct_list::Reader<'_, wire::update_target::Owned>,
) -> Result<UpdateTargets> {
    let mut targets = UpdateTargets::new();
    for item in reader {
        let target = UpdateTarget {
            version: text(item.get_version())?,
            shards: read_shards(item.get_shards()?)?,
        };
        ensure!(
            targets.insert(item.get_id(), target).is_none(),
            "duplicate Mod target"
        );
    }
    validate_targets(&targets)?;
    Ok(targets)
}

fn write_maintenance(
    mut out: wire::mod_maintenance::Builder<'_>,
    value: &ModMaintenance,
) -> Result<()> {
    value.validate()?;
    out.set_attempts(value.attempts);
    out.set_manual(value.manual);
    out.set_resume_game(value.resume_game);
    out.set_has_error(value.error.is_some());
    write_targets(
        out.reborrow().init_targets(value.targets.len().try_into()?),
        &value.targets,
    )?;
    if let Some(origin) = &value.origin {
        let mut item = out.reborrow().init_origin();
        item.set_operation_id(origin.operation_id.as_str());
        item.set_source(origin.source.into());
    }
    match value.phase {
        ModPhase::Idle => out.set_idle(()),
        ModPhase::Pending => out.set_pending(()),
        ModPhase::Announcing {
            deadline,
            next_notice,
        } => {
            let mut item = out.init_announcing();
            write_timestamp(item.reborrow().init_deadline(), deadline);
            write_timestamp(item.init_next_notice(), next_notice);
        }
        ModPhase::Stopping => out.set_stopping(()),
        ModPhase::Updating => out.set_updating(()),
        ModPhase::Verifying => out.set_verifying(()),
        ModPhase::Retry { not_before } => write_timestamp(out.init_retry_not_before(), not_before),
        ModPhase::Failed => out.set_failed(()),
    }
    Ok(())
}

fn read_maintenance(reader: wire::mod_maintenance::Reader<'_>) -> Result<ModMaintenance> {
    use wire::mod_maintenance::Which;
    ensure!(reader.has_targets(), "missing Mod maintenance targets");
    let phase = match reader.which()? {
        Which::Idle(()) => ModPhase::Idle,
        Which::Pending(()) => ModPhase::Pending,
        Which::Announcing(item) => {
            ensure!(
                item.has_deadline() && item.has_next_notice(),
                "missing Mod countdown time"
            );
            ModPhase::Announcing {
                deadline: read_timestamp(item.get_deadline()?)?,
                next_notice: read_timestamp(item.get_next_notice()?)?,
            }
        }
        Which::Stopping(()) => ModPhase::Stopping,
        Which::Updating(()) => ModPhase::Updating,
        Which::Verifying(()) => ModPhase::Verifying,
        Which::RetryNotBefore(time) => {
            ensure!(reader.has_retry_not_before(), "missing Mod retry time");
            ModPhase::Retry {
                not_before: read_timestamp(time?)?,
            }
        }
        Which::Failed(()) => ModPhase::Failed,
    };
    let origin = if reader.has_origin() {
        let item = reader.get_origin()?;
        Some(ModOrigin {
            operation_id: text(item.get_operation_id())?,
            source: item.get_source()?.into(),
        })
    } else {
        None
    };
    let maintenance = ModMaintenance {
        phase,
        attempts: reader.get_attempts(),
        manual: reader.get_manual(),
        resume_game: reader.get_resume_game(),
        targets: read_targets(reader.get_targets()?)?,
        error: reader.get_has_error().then(|| REDACTED.into()),
        origin,
    };
    maintenance.validate()?;
    Ok(maintenance)
}

fn write_files(mut out: struct_list::Builder<'_, wire::recorded_load::Owned>, files: &FailedFiles) {
    for (index, (name, record)) in (0..).zip(files) {
        let mut item = out.reborrow().get(index);
        item.set_shard(name.as_str());
        item.set_session_id(record.file.session_id.as_str());
        item.set_world_file(record.file.world_file.as_str());
        if let Some(hash) = &record.sha256 {
            item.set_sha256(hash.as_str());
        }
    }
}

fn read_files(reader: struct_list::Reader<'_, wire::recorded_load::Owned>) -> Result<FailedFiles> {
    let mut files = FailedFiles::new();
    for item in reader {
        let record = RecordedLoad {
            file: FailedLoad {
                session_id: text(item.get_session_id())?,
                world_file: text(item.get_world_file())?,
            },
            sha256: optional_text(item.has_sha256(), item.get_sha256())?,
        };
        ensure!(
            files.insert(text(item.get_shard())?, record).is_none(),
            "duplicate failed shard"
        );
    }
    Ok(files)
}

fn write_saved(mut out: wire::saved_shard::Builder<'_>, value: &SavedShard) {
    out.set_session_id(value.session_id.as_str());
    out.set_snapshot_id(value.snapshot_id);
    out.set_world_file(value.world_file.as_str());
}

fn read_saved(reader: wire::saved_shard::Reader<'_>) -> Result<SavedShard> {
    Ok(SavedShard {
        session_id: text(reader.get_session_id())?,
        snapshot_id: reader.get_snapshot_id(),
        world_file: text(reader.get_world_file())?,
    })
}

fn write_recovery(
    mut out: wire::recovery_status::Builder<'_>,
    value: &RecoveryStatus,
) -> Result<()> {
    if let Some(reason) = value.closed {
        out.reborrow().init_closed().set_reason(reason.into());
    }
    let RecoveryDetails::State(state) = &value.details else {
        out.set_legacy(());
        return Ok(());
    };
    state.validate()?;
    match state {
        RecoveryState::Clear {} => out.set_clear(()),
        RecoveryState::Observed { files } => {
            write_files(out.init_observed(files.len().try_into()?), files);
        }
        RecoveryState::Confirmed {
            files,
            rollback_before,
        } => {
            let mut item = out.init_confirmed();
            if let Some(id) = rollback_before {
                item.reborrow().init_rollback_before().set_value(*id);
            }
            write_files(item.init_files(files.len().try_into()?), files);
        }
        RecoveryState::Pinned { target } => {
            let mut pinned = out.init_pinned();
            pinned.set_snapshot_id(target.snapshot_id);
            let mut shards = pinned.init_shards(target.shards.len().try_into()?);
            for (index, (name, plan)) in (0..).zip(&target.shards) {
                let mut item = shards.reborrow().get(index);
                item.set_shard(name.as_str());
                write_saved(item.reborrow().init_original(), &plan.original);
                write_saved(item.reborrow().init_target(), &plan.target);
                item.set_before(plan.before.as_str());
                item.set_after(plan.after.as_str());
            }
        }
        RecoveryState::Used { shards } => {
            write_shards(out.init_used(shards.len().try_into()?), shards)
        }
    }
    Ok(())
}

fn read_recovery(reader: wire::recovery_status::Reader<'_>) -> Result<RecoveryStatus> {
    use wire::recovery_status::Which;
    let closed = if reader.has_closed() {
        Some(reader.get_closed()?.get_reason()?.into())
    } else {
        None
    };
    let state = match reader.which()? {
        Which::Clear(()) => RecoveryState::Clear {},
        Which::Observed(files) => RecoveryState::Observed {
            files: read_files(files?)?,
        },
        Which::Confirmed(item) => RecoveryState::Confirmed {
            files: read_files(item.get_files()?)?,
            rollback_before: item
                .has_rollback_before()
                .then_some(item.get_rollback_before()?.get_value()),
        },
        Which::Pinned(pinned) => {
            let mut shards = BTreeMap::new();
            for item in pinned.get_shards()? {
                let plan = ShardPlan {
                    original: read_saved(item.get_original()?)?,
                    target: read_saved(item.get_target()?)?,
                    before: text(item.get_before())?,
                    after: text(item.get_after())?,
                };
                ensure!(
                    shards.insert(text(item.get_shard())?, plan).is_none(),
                    "duplicate pinned shard"
                );
            }
            RecoveryState::Pinned {
                target: FixedTarget {
                    snapshot_id: pinned.get_snapshot_id(),
                    shards,
                },
            }
        }
        Which::Used(shards) => {
            ensure!(reader.has_used(), "missing recovery shards");
            RecoveryState::Used {
                shards: read_shards(shards?)?,
            }
        }
        Which::Legacy(()) => {
            return Ok(RecoveryStatus {
                closed,
                details: RecoveryDetails::Withheld {},
            });
        }
    };
    state.validate()?;
    Ok(RecoveryStatus {
        closed,
        details: RecoveryDetails::State(state),
    })
}

pub(super) fn write_control(
    mut out: wire::control_status::Builder<'_>,
    value: &ControlStatus,
) -> Result<()> {
    write_policy(out.reborrow().init_policy(), &value.policy)?;
    let mut schedule = out.reborrow().init_schedule();
    schedule.set_open(value.schedule.open);
    if let Some(time) = value.schedule.opening_id {
        write_timestamp(schedule.reborrow().init_opening_id(), time);
    }
    if let Some(time) = value.schedule.next_change {
        write_timestamp(schedule.init_next_change(), time);
    }
    write_maintenance(out.reborrow().init_maintenance(), &value.maintenance)?;
    write_recovery(out.init_recovery(), &value.recovery)
}

pub(super) fn read_control(reader: wire::control_status::Reader<'_>) -> Result<ControlStatus> {
    ensure!(
        reader.has_policy()
            && reader.has_schedule()
            && reader.has_maintenance()
            && reader.has_recovery(),
        "incomplete control status"
    );
    let schedule = reader.get_schedule()?;
    Ok(ControlStatus {
        policy: read_policy(reader.get_policy()?)?,
        schedule: ScheduleState {
            open: schedule.get_open(),
            opening_id: schedule
                .has_opening_id()
                .then(|| read_timestamp(schedule.get_opening_id()?))
                .transpose()?,
            next_change: schedule
                .has_next_change()
                .then(|| read_timestamp(schedule.get_next_change()?))
                .transpose()?,
        },
        maintenance: read_maintenance(reader.get_maintenance()?)?,
        recovery: read_recovery(reader.get_recovery()?)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;
    use serde_json::json;

    #[test]
    fn control_preserves_cross_midnight_schedule_and_rollback_evidence() -> Result<()> {
        let document = json!({
            "policy": {
                "timezone":"UTC", "schedule":[{"start":"23:59","end":"02:00"}],
                "mod_auto_update":false, "idle_regeneration":true
            },
            "policy_state":{"mods":{
                "phase":{
                    "state":"announcing", "deadline":"1970-01-01T00:00:01.987654321Z",
                    "next_notice":"1969-12-31T23:59:59.123456789Z"
                },
                "attempts":1, "manual":true, "resume_game":false,
                "targets":{"22":{"version":"v2","shards":["Master","Caves"]}},
                "origin":{"operation_id":"01ARZ3NDEKTSV4RRFFQ69G5FAV","source":"rpc"}
            }},
            "recovery":{"phase":"confirmed","rollback_before":52,"files":{"Master":{
                "session_id":"D6BBA545D6BBA545","world_file":"session/D6BBA545D6BBA545/0000000052",
                "sha256":"ab".repeat(32)
            }}}
        });
        let status =
            ControlStatus::from_document(document.as_object().unwrap(), DateTime::UNIX_EPOCH)?;
        let local = serde_json::from_value(serde_json::to_value(&status)?)?;
        let mut message = Builder::new_default();
        write_control(message.init_root(), &local)?;
        assert_eq!(read_control(message.get_root_as_reader()?)?, status);
        Ok(())
    }

    #[test]
    fn host_withholds_legacy_details_and_maintenance_diagnostics() -> Result<()> {
        let document = json!({"recovery":{
            "restarts_used":2, "closed":"disk", "last_failure":{"message":"private rollback data"}
        }});
        let mut status =
            ControlStatus::from_document(document.as_object().unwrap(), DateTime::UNIX_EPOCH)?;
        status.maintenance.error = Some("private download logs".into());
        let mut message = Builder::new_default();
        write_control(message.init_root(), &status)?;
        let bytes = capnp::serialize::write_message_to_words(&message);
        assert!(!String::from_utf8_lossy(&bytes).contains("private"));
        let remote = read_control(message.get_root_as_reader()?)?;
        assert_eq!(remote.maintenance.error.as_deref(), Some(REDACTED));
        assert_eq!(
            serde_json::to_value(remote.recovery)?,
            json!({"closed":"disk"})
        );
        Ok(())
    }

    #[test]
    fn invalid_timestamp_is_rejected() -> Result<()> {
        let mut message = Builder::new_default();
        let mut time: wire::timestamp::Builder<'_> = message.init_root();
        time.set_nanoseconds(u32::MAX);
        assert!(read_timestamp(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
