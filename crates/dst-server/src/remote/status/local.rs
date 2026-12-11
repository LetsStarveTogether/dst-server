//! Diagnostics are only attached to the Unix socket response.

use std::collections::BTreeSet;

use super::*;
use crate::{
    model::Error,
    room_capnp,
    rpc::{MAX_OUTCOME, codec::Budget, failure},
};

fn validate_shard(shard: &ShardStatus) -> Result<()> {
    validate_shard_name(&shard.name)?;
    let mut missing = BTreeSet::new();
    for name in &shard.readiness.missing_shards {
        validate_shard_name(name)?;
        ensure!(missing.insert(name), "duplicate missing shard");
    }
    Ok(())
}

fn validate_game(game: &GameStatus) -> Result<()> {
    let room = &game.room;
    validate_shard_name(&room.master)?;
    let mut names = BTreeSet::new();
    for shard in &room.shards {
        validate_shard(shard)?;
        ensure!(names.insert(&shard.name), "duplicate shard status");
        ensure!(
            shard.is_master == (shard.name == room.master),
            "inconsistent master shard"
        );
    }
    ensure!(
        names.contains(&room.master) || (names.is_empty() && room.phase != Phase::Running),
        "missing master shard"
    );
    for operation in room.operations.current.iter().chain(&room.operations.last) {
        crate::model::identifier("operation_id", &operation.id)?;
        crate::model::identifier("method", &operation.method)?;
        operation.target.validate()?;
    }
    ensure!(
        room.operations
            .current
            .as_ref()
            .is_none_or(|op| op.completed_at_ns.is_none() && op.error.is_none())
            && room
                .operations
                .last
                .as_ref()
                .is_none_or(|op| op.completed_at_ns.is_some()),
        "inconsistent operation history"
    );
    Ok(())
}

pub(crate) fn write_local_game(
    mut out: wire::local_game_status::Builder<'_>,
    game: &GameStatus,
) -> Result<()> {
    validate_game(game)?;
    let mut budget = Budget::new(MAX_OUTCOME);
    write_game(out.reborrow().init_status(), game)?;
    if let Some(error) = &game.room.error {
        failure::write_error(out.reborrow().init_room_error(), error, &mut budget)?;
    }
    let errors = game
        .room
        .shards
        .iter()
        .filter_map(|shard| Some((&shard.name, shard.error.as_ref()?)));
    let mut entries = out
        .reborrow()
        .init_shard_errors(errors.clone().count().try_into()?);
    for (index, (name, error)) in (0..).zip(errors) {
        let mut entry = entries.reborrow().get(index);
        entry.set_name(name.as_str());
        failure::write_error(entry.init_error(), error, &mut budget)?;
    }
    let agent = &game.agent;
    if let Some(error) = &agent.error {
        out.set_agent_error(error.as_str());
    }
    if let Some(error) = &agent.mod_check.error {
        out.set_mod_check_error(error.as_str());
    }
    if let Some(error) = &agent.control.maintenance.error {
        out.set_maintenance_error(error.as_str());
    }
    if let Some(error) = agent
        .telemetry
        .exporter
        .as_ref()
        .and_then(|s| s.last_error.as_deref())
    {
        out.set_exporter_error(error);
    }
    if let Some(error) = &agent.telemetry.statistics_error {
        out.set_statistics_error(error.as_str());
    }
    let unavailable = &agent.mod_check.unavailable;
    let mut entries = out.init_unavailable(unavailable.len().try_into()?);
    for (index, (&id, reason)) in (0..).zip(unavailable) {
        let mut entry = entries.reborrow().get(index);
        entry.set_id(id);
        entry.set_reason(reason.as_str());
    }
    Ok(())
}

fn restore_error(
    public: &mut Option<Error>,
    present: bool,
    input: capnp::Result<room_capnp::error::Reader<'_>>,
    budget: &mut Budget,
) -> Result<()> {
    ensure!(public.is_some() == present, "inconsistent local error");
    if let Some(error) = public {
        let local = failure::read_error(input?, budget)?;
        ensure!(error.code == local.code, "inconsistent local error code");
        *error = local;
    }
    Ok(())
}

fn restore_text(
    public: &mut Option<String>,
    present: bool,
    input: capnp::Result<capnp::text::Reader<'_>>,
) -> Result<()> {
    ensure!(public.is_some() == present, "inconsistent local diagnostic");
    *public = optional_text(present, input)?;
    Ok(())
}

pub(crate) fn read_local_game(reader: wire::local_game_status::Reader<'_>) -> Result<GameStatus> {
    ensure!(
        reader.has_status() && reader.has_shard_errors() && reader.has_unavailable(),
        "incomplete local game status"
    );
    let mut game = read_game(reader.get_status()?)?;
    validate_game(&game)?;
    let mut budget = Budget::new(MAX_OUTCOME);
    restore_error(
        &mut game.room.error,
        reader.has_room_error(),
        reader.get_room_error(),
        &mut budget,
    )?;
    let mut errors = reader.get_shard_errors()?.iter();
    for shard in &mut game.room.shards {
        if shard.error.is_some() {
            let entry = errors.next().context("missing shard error")?;
            ensure!(
                entry.get_name()?.to_str()? == shard.name,
                "mismatched shard error"
            );
            restore_error(
                &mut shard.error,
                entry.has_error(),
                entry.get_error(),
                &mut budget,
            )?;
        }
    }
    ensure!(errors.next().is_none(), "unexpected shard error");
    let agent = &mut game.agent;
    restore_text(
        &mut agent.error,
        reader.has_agent_error(),
        reader.get_agent_error(),
    )?;
    restore_text(
        &mut agent.mod_check.error,
        reader.has_mod_check_error(),
        reader.get_mod_check_error(),
    )?;
    restore_text(
        &mut agent.control.maintenance.error,
        reader.has_maintenance_error(),
        reader.get_maintenance_error(),
    )?;
    if let Some(stats) = &mut agent.telemetry.exporter {
        restore_text(
            &mut stats.last_error,
            reader.has_exporter_error(),
            reader.get_exporter_error(),
        )?;
    } else {
        ensure!(!reader.has_exporter_error(), "unexpected exporter error");
    }
    restore_text(
        &mut agent.telemetry.statistics_error,
        reader.has_statistics_error(),
        reader.get_statistics_error(),
    )?;
    let reasons = reader.get_unavailable()?;
    let unavailable = &mut agent.mod_check.unavailable;
    ensure!(
        reasons.len() as usize == unavailable.len(),
        "inconsistent unavailable Mods"
    );
    for (entry, (&id, reason)) in reasons.iter().zip(unavailable) {
        ensure!(
            entry.get_id() == id && entry.has_reason(),
            "mismatched Mod diagnostic"
        );
        *reason = text(entry.get_reason())?;
    }
    Ok(game)
}

pub(crate) fn write_local_shard(
    mut out: wire::local_shard_status::Builder<'_>,
    shard: &ShardStatus,
) -> Result<()> {
    validate_shard(shard)?;
    write_shard(out.reborrow().init_status(), shard)?;
    if let Some(error) = &shard.error {
        failure::write_error(out.init_error(), error, &mut Budget::new(MAX_OUTCOME))?;
    }
    Ok(())
}

pub(crate) fn read_local_shard(
    reader: wire::local_shard_status::Reader<'_>,
) -> Result<ShardStatus> {
    ensure!(reader.has_status(), "missing local shard status");
    let mut shard = read_shard(reader.get_status()?)?;
    validate_shard(&shard)?;
    restore_error(
        &mut shard.error,
        reader.has_error(),
        reader.get_error(),
        &mut Budget::new(MAX_OUTCOME),
    )?;
    Ok(shard)
}
