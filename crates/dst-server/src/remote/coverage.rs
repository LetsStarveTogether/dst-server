//! Telemetry coverage records in Host history pages.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use super::{MAX_REPLY, text};
use crate::{
    driver::TelemetryProfile,
    events::coverage::{
        Capability, CaptureHealth, CoverageBody, Fault, LastError, RoomLoss, ShardLoss,
        TelemetryStatus,
    },
    host_coverage_capnp as wire,
};

wire_enum!(
    TelemetryProfile,
    wire::TelemetryProfile,
    Off,
    Timeline,
    Play
);
wire_enum!(
    TelemetryStatus,
    wire::TelemetryStatus,
    Disabled,
    Active,
    Degraded,
    Failed
);
wire_enum!(
    Capability,
    wire::Capability,
    Disabled,
    Active,
    Unsupported,
    Failed
);
wire_enum!(
    Fault,
    wire::Fault,
    CallbackFailed,
    EncodingFailed,
    EventTooLarge,
    InstallationFailed,
    QueueFull,
    ScheduleFailed,
    WriteFailed
);

pub(super) fn write_coverage(
    mut out: wire::coverage::Builder<'_>,
    value: &CoverageBody,
    agent_instance_id: &str,
) -> Result<()> {
    let health = &value.health;
    out.set_agent_instance_id(agent_instance_id);
    out.set_requested_profile(value.requested_profile.into());
    out.set_profile(health.profile.into());
    out.set_telemetry_status(health.telemetry_status.into());
    let mut capabilities = out
        .reborrow()
        .init_capabilities(health.capabilities.len().try_into()?);
    for (index, (name, &state)) in (0..).zip(&health.capabilities) {
        let mut entry = capabilities.reborrow().get(index);
        entry.set_name(name.as_str());
        entry.set_value(state.into());
    }
    let mut faults = out.reborrow().init_faults(health.faults.len().try_into()?);
    for (index, (name, &fault)) in (0..).zip(&health.faults) {
        let mut entry = faults.reborrow().get(index);
        entry.set_name(name.as_str());
        entry.set_value(fault.into());
    }
    out.set_revision(health.revision);
    out.set_errors(health.errors);
    out.set_play_queue_dropped(health.play_queue_dropped);
    if let Some(last) = &health.last_error {
        let mut error = out.reborrow().init_last_error();
        error.set_stage(last.stage.as_str());
        error.set_message(last.message.into());
        error.set_count(last.count);
        error.set_revision(last.revision);
    }
    let shard = value.shard_loss;
    let mut loss = out.reborrow().init_shard_loss();
    loss.set_telemetry_gaps(shard.telemetry_gaps);
    loss.set_invalid_telemetry(shard.invalid_telemetry);
    loss.set_generation_rejected(shard.generation_rejected);
    loss.set_sequence_rejected(shard.sequence_rejected);
    loss.set_reply_dropped(shard.reply_dropped);
    loss.set_relay_dropped(shard.relay_dropped);
    out.init_room_loss()
        .set_stdout_dropped(value.room_loss.stdout_dropped);
    Ok(())
}

pub(super) fn read_coverage(input: wire::coverage::Reader<'_>) -> Result<(CoverageBody, String)> {
    let agent_instance_id = text(input.get_agent_instance_id())?;
    ensure!(
        !agent_instance_id.trim().is_empty()
            && input.has_capabilities()
            && input.has_faults()
            && input.has_shard_loss()
            && input.has_room_loss(),
        "incomplete coverage"
    );
    let states = input.get_capabilities()?;
    let failures = input.get_faults()?;
    ensure!(
        u64::from(states.len()) * size_of::<(String, Capability)>() as u64
            + u64::from(failures.len()) * size_of::<(String, Fault)>() as u64
            <= MAX_REPLY as u64,
        "too many coverage states"
    );
    let mut capabilities = BTreeMap::new();
    for entry in states {
        ensure!(entry.has_name(), "missing capability name");
        let name = text(entry.get_name())?;
        ensure!(
            capabilities
                .insert(name, entry.get_value()?.into())
                .is_none(),
            "duplicate coverage capability"
        );
    }
    let mut faults = BTreeMap::new();
    for entry in failures {
        ensure!(entry.has_name(), "missing fault name");
        let name = text(entry.get_name())?;
        ensure!(
            faults.insert(name, entry.get_value()?.into()).is_none(),
            "duplicate coverage fault"
        );
    }
    let last_error = if input.has_last_error() {
        let error = input.get_last_error()?;
        ensure!(error.has_stage(), "missing coverage error stage");
        Some(LastError {
            stage: text(error.get_stage())?,
            message: error.get_message()?.into(),
            count: error.get_count(),
            revision: error.get_revision(),
        })
    } else {
        None
    };
    let shard = input.get_shard_loss()?;
    let body = CoverageBody {
        requested_profile: input.get_requested_profile()?.into(),
        health: CaptureHealth {
            profile: input.get_profile()?.into(),
            telemetry_status: input.get_telemetry_status()?.into(),
            capabilities,
            faults,
            revision: input.get_revision(),
            errors: input.get_errors(),
            play_queue_dropped: input.get_play_queue_dropped(),
            last_error,
        },
        shard_loss: ShardLoss {
            telemetry_gaps: shard.get_telemetry_gaps(),
            invalid_telemetry: shard.get_invalid_telemetry(),
            generation_rejected: shard.get_generation_rejected(),
            sequence_rejected: shard.get_sequence_rejected(),
            reply_dropped: shard.get_reply_dropped(),
            relay_dropped: shard.get_relay_dropped(),
        },
        room_loss: RoomLoss {
            stdout_dropped: input.get_room_loss()?.get_stdout_dropped(),
        },
    };
    Ok((body, agent_instance_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::TypedBuilder;

    #[test]
    fn preserves_dynamic_hooks_and_rejects_incomplete_or_duplicate_entries() -> Result<()> {
        let value = CoverageBody {
            requested_profile: TelemetryProfile::Timeline,
            health: CaptureHealth {
                profile: TelemetryProfile::Off,
                telemetry_status: TelemetryStatus::Failed,
                capabilities: BTreeMap::from([("mod.hook".into(), Capability::Unsupported)]),
                faults: BTreeMap::from([("mod.hook".into(), Fault::InstallationFailed)]),
                revision: u64::MAX,
                errors: 1,
                play_queue_dropped: 0,
                last_error: None,
            },
            shard_loss: ShardLoss::default(),
            room_loss: RoomLoss::default(),
        };
        let mut message = TypedBuilder::<wire::coverage::Owned>::new_default();
        write_coverage(message.init_root(), &value, "agent")?;
        let (body, id) = read_coverage(message.get_root_as_reader()?)?;
        assert_eq!(id, "agent");
        assert_eq!(body, value);

        message.get_root()?.set_agent_instance_id(" ");
        assert!(read_coverage(message.get_root_as_reader()?).is_err());
        message.get_root()?.set_agent_instance_id("agent");
        message.get_root()?.init_last_error();
        assert!(read_coverage(message.get_root_as_reader()?).is_err());

        write_coverage(message.init_root(), &value, "agent")?;
        let mut capabilities = message.get_root()?.init_capabilities(2);
        capabilities.reborrow().get(0).set_name("mod.hook");
        assert!(read_coverage(message.get_root_as_reader()?).is_err());
        message
            .get_root()?
            .get_capabilities()?
            .get(1)
            .set_name("mod.hook");
        assert!(read_coverage(message.get_root_as_reader()?).is_err());

        write_coverage(message.init_root(), &value, "agent")?;
        let mut faults = message.get_root()?.init_faults(2);
        faults.reborrow().get(0).set_name("stage");
        faults.get(1).set_name("stage");
        assert!(read_coverage(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
