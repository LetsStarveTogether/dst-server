mod local;

use anyhow::{Context, Result, ensure};
pub(crate) use local::{read_local_game, read_local_shard, write_local_game, write_local_shard};

use super::{
    REDACTED,
    control::{
        read_control, read_targets, read_timestamp, write_control, write_targets, write_timestamp,
    },
    failure::{read_error, write_redacted},
    optional_text,
    stats::{read_stats, write_stats},
    text,
};
use crate::{
    configuration::validate_shard_name,
    host::{HostStatus, UnitStatus},
    host_status_capnp as wire,
    model::{
        OperationHistory, OperationStatus, Phase, Readiness, RoomStatus, SessionIdentity,
        ShardStatus, Target,
    },
    mods::monitor::{Check, Versions},
    room_capnp::target,
    rpc::codec::{read_error_code, write_error_code},
    status::{AgentStatus, GameStatus},
};

wire_enum!(
    Phase,
    wire::Phase,
    Stopped,
    Preparing,
    Starting,
    Running,
    Stopping,
    Failed
);

pub(super) fn write_status(
    mut out: wire::host_status::Builder<'_>,
    value: &HostStatus,
) -> Result<()> {
    out.set_number(super::room(value.number)?);
    out.set_has_configuration_error(value.configuration_error.is_some());
    out.set_has_error(value.error.is_some());
    write_unit(out.reborrow().init_service(), &value.service);
    if let Some(saved) = &value.saved {
        write_control(out.reborrow().init_saved(), saved)?;
    }
    if let Some(game) = &value.game {
        write_game(out.init_game(), game)?;
    }
    Ok(())
}

pub(super) fn read_status(reader: wire::host_status::Reader<'_>) -> Result<HostStatus> {
    ensure!(
        reader.get_number() <= crate::rooms::MAX_ROOM_SLOT,
        "invalid room number"
    );
    ensure!(reader.has_service(), "missing room service status");
    Ok(HostStatus {
        number: reader.get_number(),
        service: read_unit(reader.get_service()?)?,
        saved: reader
            .has_saved()
            .then(|| read_control(reader.get_saved()?))
            .transpose()?,
        game: reader
            .has_game()
            .then(|| read_game(reader.get_game()?))
            .transpose()?,
        configuration_error: reader
            .get_has_configuration_error()
            .then(|| REDACTED.into()),
        error: reader.get_has_error().then(|| REDACTED.into()),
    })
}

fn write_game(mut out: wire::game_status::Builder<'_>, game: &GameStatus) -> Result<()> {
    write_room(out.reborrow().init_room(), &game.room)?;
    let mut agent = out.init_agent();
    agent.set_ready(game.agent.ready);
    agent.set_requires_container_restart(game.agent.requires_container_restart);
    agent.set_has_error(game.agent.error.is_some());
    write_control(agent.reborrow().init_control(), &game.agent.control)?;
    write_check(agent.reborrow().init_mod_check(), &game.agent.mod_check)?;
    write_stats(agent.init_telemetry(), &game.agent.telemetry)
}

fn read_game(reader: wire::game_status::Reader<'_>) -> Result<GameStatus> {
    ensure!(
        reader.has_room() && reader.has_agent(),
        "incomplete game status"
    );
    let agent = reader.get_agent()?;
    ensure!(
        agent.has_control() && agent.has_mod_check() && agent.has_telemetry(),
        "incomplete Agent status"
    );
    Ok(GameStatus {
        room: read_room(reader.get_room()?)?,
        agent: AgentStatus {
            control: read_control(agent.get_control()?)?,
            ready: agent.get_ready(),
            requires_container_restart: agent.get_requires_container_restart(),
            error: agent.get_has_error().then(|| REDACTED.into()),
            mod_check: read_check(agent.get_mod_check()?)?,
            telemetry: read_stats(agent.get_telemetry()?)?,
        },
    })
}

fn write_unit(mut out: wire::unit_status::Builder<'_>, value: &UnitStatus) {
    out.set_name(value.name.as_str());
    out.set_load(value.load.as_str());
    out.set_active(value.active.as_str());
    out.set_sub(value.sub.as_str());
    out.set_job_id(value.job_id);
    out.set_result(value.result.as_str());
    if let Some(code) = value.exec_main_code {
        out.reborrow().init_exec_main_code().set_value(code);
    }
    if let Some(status) = value.exec_main_status {
        out.reborrow().init_exec_main_status().set_value(status);
    }
    if let Some(restart) = &value.restart {
        out.set_restart(restart.as_str());
    }
    if let Some(usec) = &value.restart_usec {
        out.set_restart_usec(usec.as_str());
    }
    if let Some(interval) = &value.start_limit_interval_usec {
        out.set_start_limit_interval_usec(interval.as_str());
    }
    if let Some(burst) = value.start_limit_burst {
        out.reborrow().init_start_limit_burst().set_value(burst);
    }
    if let Some(status) = &value.restart_prevent_exit_status {
        out.set_restart_prevent_exit_status(status.as_str());
    }
}

fn read_unit(reader: wire::unit_status::Reader<'_>) -> Result<UnitStatus> {
    ensure!(
        reader.has_active() && reader.has_load(),
        "incomplete service status"
    );
    Ok(UnitStatus {
        name: text(reader.get_name())?,
        load: text(reader.get_load())?,
        active: text(reader.get_active())?,
        sub: text(reader.get_sub())?,
        job_id: reader.get_job_id(),
        result: text(reader.get_result())?,
        exec_main_code: reader
            .has_exec_main_code()
            .then_some(reader.get_exec_main_code()?.get_value()),
        exec_main_status: reader
            .has_exec_main_status()
            .then_some(reader.get_exec_main_status()?.get_value()),
        restart: optional_text(reader.has_restart(), reader.get_restart())?,
        restart_usec: optional_text(reader.has_restart_usec(), reader.get_restart_usec())?,
        start_limit_interval_usec: optional_text(
            reader.has_start_limit_interval_usec(),
            reader.get_start_limit_interval_usec(),
        )?,
        start_limit_burst: reader
            .has_start_limit_burst()
            .then_some(reader.get_start_limit_burst()?.get_value()),
        restart_prevent_exit_status: optional_text(
            reader.has_restart_prevent_exit_status(),
            reader.get_restart_prevent_exit_status(),
        )?,
    })
}

fn write_check(mut out: wire::mod_check::Builder<'_>, value: &Check) -> Result<()> {
    out.set_has_error(value.error.is_some());
    if let Some(time) = value.checked_at {
        write_timestamp(out.reborrow().init_checked_at(), time);
    }
    write_targets(
        out.reborrow().init_targets(value.targets.len().try_into()?),
        &value.targets,
    )?;
    let mut versions = out
        .reborrow()
        .init_versions(value.versions.len().try_into()?);
    for (index, (&id, version)) in (0..).zip(&value.versions) {
        let mut item = versions.reborrow().get(index);
        item.set_id(id);
        if let Some(declared) = &version.declared {
            item.set_declared(declared.as_str());
        }
        let mut loaded = item.init_loaded(version.loaded.len().try_into()?);
        for (index, (shard, version)) in (0..).zip(&version.loaded) {
            let mut entry = loaded.reborrow().get(index);
            entry.set_shard(shard.as_str());
            entry.set_version(version.as_str());
        }
    }
    let mut unavailable = out.init_unavailable(value.unavailable.len().try_into()?);
    for (index, &id) in (0..).zip(value.unavailable.keys()) {
        let mut item = unavailable.reborrow().get(index);
        item.set_id(id);
        item.set_reason(REDACTED);
    }
    Ok(())
}

fn read_check(reader: wire::mod_check::Reader<'_>) -> Result<Check> {
    ensure!(
        reader.has_targets() && reader.has_versions() && reader.has_unavailable(),
        "incomplete Mod check"
    );
    let mut check = Check {
        checked_at: reader
            .has_checked_at()
            .then(|| read_timestamp(reader.get_checked_at()?))
            .transpose()?,
        targets: read_targets(reader.get_targets()?)?,
        error: reader.get_has_error().then(|| REDACTED.into()),
        ..Default::default()
    };
    for item in reader.get_versions()? {
        ensure!(
            item.get_id() != 0 && item.has_loaded(),
            "invalid Mod version"
        );
        let mut versions = Versions {
            declared: optional_text(item.has_declared(), item.get_declared())?,
            ..Default::default()
        };
        for entry in item.get_loaded()? {
            let shard = text(entry.get_shard())?;
            validate_shard_name(&shard)?;
            ensure!(entry.has_version(), "missing loaded Mod version");
            let old = versions.loaded.insert(shard, text(entry.get_version())?);
            ensure!(old.is_none(), "duplicate loaded Mod shard");
        }
        ensure!(
            check.versions.insert(item.get_id(), versions).is_none(),
            "duplicate Mod version"
        );
    }
    for item in reader.get_unavailable()? {
        ensure!(
            item.get_id() != 0 && item.get_reason()?.to_str()? == REDACTED,
            "invalid unavailable Mod"
        );
        let old = check.unavailable.insert(item.get_id(), REDACTED.into());
        ensure!(old.is_none(), "duplicate unavailable Mod");
    }
    Ok(check)
}

fn read_redacted(
    reader: crate::host_error_capnp::failure::Reader<'_>,
) -> Result<crate::model::Error> {
    let error = read_error(reader)?;
    ensure!(
        error.message == REDACTED && !reader.has_details(),
        "unexpected diagnostics in public status"
    );
    Ok(error)
}

fn write_room(mut out: wire::room_status::Builder<'_>, value: &RoomStatus) -> Result<()> {
    out.set_phase(value.phase.into());
    out.set_master(value.master.as_str());
    if let Some(error) = &value.error {
        write_redacted(out.reborrow().init_error(), error);
    }
    let mut operations = out.reborrow().init_operations();
    if let Some(current) = &value.operations.current {
        write_operation(operations.reborrow().init_current(), current);
    }
    if let Some(last) = &value.operations.last {
        write_operation(operations.init_last(), last);
    }
    let mut shards = out.init_shards(value.shards.len().try_into()?);
    for (index, shard) in (0..).zip(&value.shards) {
        write_shard(shards.reborrow().get(index), shard)?;
    }
    Ok(())
}

fn read_room(reader: wire::room_status::Reader<'_>) -> Result<RoomStatus> {
    ensure!(
        reader.has_master() && reader.has_shards() && reader.has_operations(),
        "incomplete room status"
    );
    let operations = reader.get_operations()?;
    Ok(RoomStatus {
        phase: reader.get_phase()?.into(),
        master: text(reader.get_master())?,
        shards: reader
            .get_shards()?
            .iter()
            .map(read_shard)
            .collect::<Result<_>>()?,
        operations: OperationHistory {
            current: operations
                .has_current()
                .then(|| read_operation(operations.get_current()?))
                .transpose()?,
            last: operations
                .has_last()
                .then(|| read_operation(operations.get_last()?))
                .transpose()?,
        },
        error: reader
            .has_error()
            .then(|| read_redacted(reader.get_error()?))
            .transpose()?,
    })
}

pub(crate) fn write_identity(
    mut out: wire::session_identity::Builder<'_>,
    value: &SessionIdentity,
) {
    out.set_session_id(value.session_id.as_str());
    out.set_process_id(value.process_id.as_str());
    out.set_generation(value.generation);
}

pub(crate) fn read_identity(reader: wire::session_identity::Reader<'_>) -> Result<SessionIdentity> {
    let session_id = crate::saves::checked_session(Some(text(reader.get_session_id())?))?
        .context("missing world session ID")?;
    let process_id = text(reader.get_process_id())?;
    crate::model::identifier("process_id", &process_id)?;
    Ok(SessionIdentity {
        session_id,
        process_id,
        generation: reader.get_generation(),
    })
}

fn write_shard(mut out: wire::shard_status::Builder<'_>, shard: &ShardStatus) -> Result<()> {
    out.set_name(shard.name.as_str());
    out.set_is_master(shard.is_master);
    out.set_phase(shard.phase.into());
    if let Some(pid) = shard.pid {
        out.reborrow().init_pid().set_value(pid);
    }
    if let Some(identity) = &shard.identity {
        write_identity(out.reborrow().init_identity(), identity);
    }
    if let Some(error) = &shard.error {
        write_redacted(out.reborrow().init_error(), error);
    }
    let mut ready = out.init_readiness();
    ready.set_process_running(shard.readiness.process_running);
    ready.set_world_loaded(shard.readiness.world_loaded);
    ready.set_control_ready(shard.readiness.control_ready);
    let mut missing = ready.init_missing_shards(shard.readiness.missing_shards.len().try_into()?);
    for (index, name) in (0..).zip(&shard.readiness.missing_shards) {
        missing.set(index, name.as_str());
    }
    Ok(())
}

fn read_shard(reader: wire::shard_status::Reader<'_>) -> Result<ShardStatus> {
    ensure!(
        reader.has_name() && reader.has_readiness(),
        "incomplete shard status"
    );
    let ready = reader.get_readiness()?;
    ensure!(ready.has_missing_shards(), "missing shard connection list");
    Ok(ShardStatus {
        name: text(reader.get_name())?,
        is_master: reader.get_is_master(),
        phase: reader.get_phase()?.into(),
        pid: reader.has_pid().then_some(reader.get_pid()?.get_value()),
        identity: reader
            .has_identity()
            .then(|| read_identity(reader.get_identity()?))
            .transpose()?,
        readiness: Readiness {
            process_running: ready.get_process_running(),
            world_loaded: ready.get_world_loaded(),
            control_ready: ready.get_control_ready(),
            missing_shards: ready
                .get_missing_shards()?
                .iter()
                .map(text)
                .collect::<Result<_>>()?,
        },
        error: reader
            .has_error()
            .then(|| read_redacted(reader.get_error()?))
            .transpose()?,
    })
}

fn write_operation(mut out: wire::operation_status::Builder<'_>, value: &OperationStatus) {
    out.set_id(value.id.as_str());
    out.set_method(value.method.as_str());
    let mut target = out.reborrow().init_target();
    match &value.target {
        Target::Room => target.set_room(()),
        Target::Shard(shard) => target.set_shard(shard.as_str()),
    }
    out.set_started_at_ns(value.started_at_ns);
    if let Some(time) = value.completed_at_ns {
        out.reborrow().init_completed_at_ns().set_value(time);
    }
    if let Some(code) = value.error {
        out.init_error().set_code(write_error_code(code));
    }
}

fn read_operation(reader: wire::operation_status::Reader<'_>) -> Result<OperationStatus> {
    ensure!(
        reader.has_id() && reader.has_method() && reader.has_target(),
        "incomplete operation"
    );
    Ok(OperationStatus {
        id: text(reader.get_id())?,
        method: text(reader.get_method())?,
        target: match reader.get_target()?.which()? {
            target::Room(()) => Target::Room,
            target::Shard(shard) => Target::Shard(text(shard)?),
        },
        started_at_ns: reader.get_started_at_ns(),
        completed_at_ns: reader
            .has_completed_at_ns()
            .then_some(reader.get_completed_at_ns()?.get_value()),
        error: if reader.has_error() {
            Some(read_error_code(reader.get_error()?.get_code()?))
        } else {
            None
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Error, ErrorCode, PublicError},
        status::{ControlStatus, RecoveryDetails, TelemetryStats},
        telemetry::ExportStats,
    };
    use capnp::message::TypedBuilder;
    use serde_json::json;

    const PRIVATE: &str = "/private/room/cluster.ini";

    fn status() -> Result<HostStatus> {
        let now = chrono::Utc::now();
        let mut control = ControlStatus::from_document(&Default::default(), now)?;
        control.maintenance.error = Some(format!("maintenance {PRIVATE}"));
        let room = RoomStatus {
            master: "Master".into(),
            phase: Phase::Running,
            shards: vec![
                ShardStatus {
                    name: "Master".into(),
                    is_master: true,
                    phase: Phase::Running,
                    pid: Some(123),
                    identity: Some(SessionIdentity {
                        session_id: "session".into(),
                        process_id: "process".into(),
                        generation: u64::MAX,
                    }),
                    readiness: Readiness {
                        process_running: true,
                        world_loaded: true,
                        control_ready: true,
                        missing_shards: vec!["洞穴".into()],
                    },
                    error: Some(
                        Error::new(ErrorCode::Timeout, format!("master {PRIVATE}"))
                            .with_details(json!({"path":PRIVATE, "attempt":u64::MAX})),
                    ),
                },
                ShardStatus {
                    name: "洞穴".into(),
                    is_master: false,
                    phase: Phase::Failed,
                    pid: None,
                    identity: None,
                    readiness: Default::default(),
                    error: Some(
                        Error::new(ErrorCode::Internal, format!("caves {PRIVATE}")).with_public(
                            PublicError {
                                submitted: Some(false),
                                ..Default::default()
                            },
                        ),
                    ),
                },
            ],
            operations: OperationHistory {
                current: None,
                last: Some(OperationStatus {
                    id: "operation".into(),
                    method: "save".into(),
                    target: Target::Shard("Master".into()),
                    started_at_ns: u64::MAX - 1,
                    completed_at_ns: Some(u64::MAX),
                    error: Some(ErrorCode::Timeout),
                }),
            },
            error: Some(
                Error::new(ErrorCode::Internal, PRIVATE)
                    .with_details(json!({"stderr":[PRIVATE, null, false]})),
            ),
        };
        let mut mod_check = Check {
            checked_at: Some(now),
            error: Some(format!("check {PRIVATE}")),
            unavailable: [(42, format!("unavailable {PRIVATE}"))].into(),
            ..Default::default()
        };
        mod_check.versions.insert(
            u64::MAX,
            Versions {
                loaded: [("error".into(), "1.0".into())].into(),
                declared: Some(String::new()),
            },
        );
        Ok(HostStatus {
            number: 0,
            service: UnitStatus {
                active: "active".into(),
                load: "loaded".into(),
                exec_main_code: Some(-1),
                exec_main_status: Some(0),
                restart: Some(String::new()),
                start_limit_burst: Some(0),
                ..Default::default()
            },
            saved: None,
            game: Some(GameStatus {
                room,
                agent: AgentStatus {
                    control,
                    ready: true,
                    requires_container_restart: false,
                    error: Some(PRIVATE.into()),
                    mod_check,
                    telemetry: TelemetryStats {
                        exporter: Some(ExportStats {
                            last_error: Some(format!("exporter {PRIVATE}")),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                },
            }),
            configuration_error: Some(PRIVATE.into()),
            error: Some(PRIVATE.into()),
        })
    }

    #[test]
    fn status_preserves_game_data_but_keeps_diagnostics_off_the_wire() -> Result<()> {
        let status = status()?;
        let mut message = TypedBuilder::<wire::host_status::Owned>::new_default();
        write_status(message.init_root(), &status)?;
        let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
        assert!(
            !bytes
                .windows(PRIVATE.len())
                .any(|window| window == PRIVATE.as_bytes())
        );
        let decoded = read_status(message.get_root_as_reader()?)?;
        assert_eq!(decoded.number, status.number);
        assert_eq!(decoded.service, status.service);
        assert_eq!(decoded.configuration_error.as_deref(), Some(REDACTED));
        assert_eq!(decoded.error, decoded.configuration_error);
        let game = decoded.game.unwrap();
        let expected = status.game.unwrap();
        assert_eq!(game.room.operations, expected.room.operations);
        assert_eq!(game.room.shards.len(), expected.room.shards.len());
        for (actual, mut shard) in game.room.shards.iter().zip(expected.room.shards) {
            shard.error = shard.error.map(|error| Error::new(error.code, REDACTED));
            assert_eq!(*actual, shard);
        }
        assert_eq!(
            game.room.error,
            Some(Error::new(ErrorCode::Internal, REDACTED))
        );
        assert_eq!(game.agent.error.as_deref(), Some(REDACTED));
        assert_eq!(
            game.agent.control.maintenance.error.as_deref(),
            Some(REDACTED)
        );
        assert_eq!(
            game.agent.telemetry.exporter.unwrap().last_error.as_deref(),
            Some(REDACTED)
        );
        let check = game.agent.mod_check;
        assert_eq!(check.checked_at, expected.agent.mod_check.checked_at);
        assert_eq!(check.error.as_deref(), Some(REDACTED));
        assert_eq!(check.unavailable[&42], REDACTED);
        let versions = &check.versions[&u64::MAX];
        assert_eq!(versions.loaded["error"], "1.0");
        assert_eq!(versions.declared.as_deref(), Some(""));
        Ok(())
    }

    #[test]
    fn public_status_rejects_diagnostics_even_when_they_are_public_error_fields() -> Result<()> {
        let mut message = TypedBuilder::<wire::host_status::Owned>::new_default();
        write_status(message.init_root(), &status()?)?;
        message
            .get_root()?
            .get_game()?
            .get_room()?
            .get_error()?
            .init_details()
            .init_submitted()
            .set_value(false);
        assert!(read_status(message.get_root_as_reader()?).is_err());
        Ok(())
    }

    #[test]
    fn local_status_preserves_each_diagnostic_and_structured_error() -> Result<()> {
        let mut game = status()?.game.unwrap();
        let mut message = TypedBuilder::<wire::local_game_status::Owned>::new_default();
        for with_error in [true, false] {
            if !with_error {
                game.room.shards[0].error = None;
                game.room.error = None;
                game.agent.error = Some(String::new());
                game.agent.telemetry.exporter = None;
                game.agent.control.recovery.closed = Some(crate::recovery::ClosedReason::Disk);
            }
            write_local_game(message.init_root(), &game)?;
            let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
            let reader = capnp::serialize::read_message(&bytes[..], Default::default())?;
            let decoded = read_local_game(reader.get_root()?)?;
            assert_eq!(serde_json::to_value(decoded)?, serde_json::to_value(&game)?);
            let shard = &game.room.shards[0];
            let mut single = TypedBuilder::<wire::local_shard_status::Owned>::new_default();
            write_local_shard(single.init_root(), shard)?;
            assert_eq!(read_local_shard(single.get_root_as_reader()?)?, *shard);
        }
        game.room.phase = Phase::Stopped;
        game.room.shards.clear();
        write_local_game(message.init_root(), &game)?;
        assert!(
            read_local_game(message.get_root_as_reader()?)?
                .room
                .shards
                .is_empty()
        );
        Ok(())
    }

    #[test]
    fn local_status_rejects_legacy_recovery_and_mismatched_diagnostics() -> Result<()> {
        let mut game = status()?.game.unwrap();
        let mut message = TypedBuilder::<wire::local_game_status::Owned>::new_default();
        write_local_game(message.init_root(), &game)?;
        message
            .get_root()?
            .get_status()?
            .get_agent()?
            .get_control()?
            .get_recovery()?
            .set_legacy(());
        assert!(read_local_game(message.get_root_as_reader()?).is_err());

        write_local_game(message.init_root(), &game)?;
        message
            .get_root()?
            .get_shard_errors()?
            .get(0)
            .set_name("洞穴");
        assert!(read_local_game(message.get_root_as_reader()?).is_err());

        write_local_game(message.init_root(), &game)?;
        message
            .get_root()?
            .get_status()?
            .get_agent()?
            .set_has_error(false);
        assert!(read_local_game(message.get_root_as_reader()?).is_err());

        game.agent.control.recovery.details = RecoveryDetails::Withheld {};
        assert!(write_local_game(message.init_root(), &game).is_err());
        let old = json!({"recovery":{"restarts_used":2}});
        game.agent.control =
            ControlStatus::from_document(old.as_object().unwrap(), chrono::Utc::now())?;
        assert!(write_local_game(message.init_root(), &game).is_err());
        Ok(())
    }

    #[test]
    fn local_status_rejects_duplicate_shards_and_wrong_error_codes() -> Result<()> {
        let mut game = status()?.game.unwrap();
        game.room.shards[1].error = None;
        let mut message = TypedBuilder::<wire::local_game_status::Owned>::new_default();
        write_local_game(message.init_root(), &game)?;
        let mut duplicate = message
            .get_root()?
            .get_status()?
            .get_room()?
            .get_shards()?
            .get(1);
        duplicate.set_name("Master");
        duplicate.set_is_master(true);
        assert!(read_local_game(message.get_root_as_reader()?).is_err());

        let mut single = TypedBuilder::<wire::local_shard_status::Owned>::new_default();
        write_local_shard(single.init_root(), &game.room.shards[0])?;
        single
            .get_root()?
            .get_error()?
            .set_code(write_error_code(ErrorCode::Internal));
        assert!(read_local_shard(single.get_root_as_reader()?).is_err());
        Ok(())
    }

    #[test]
    fn duplicate_mod_ids_are_rejected() -> Result<()> {
        let mut message = TypedBuilder::<wire::mod_check::Owned>::new_default();
        write_check(message.init_root(), &Check::default())?;
        let mut entries = message.get_root()?.init_unavailable(2);
        for index in 0..2 {
            let mut entry = entries.reborrow().get(index);
            entry.set_id(123);
            entry.set_reason(REDACTED);
        }
        assert!(read_check(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
