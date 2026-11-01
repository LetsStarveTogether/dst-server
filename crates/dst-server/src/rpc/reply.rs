//! Typed replies from the local Agent, including unredacted configuration and diagnostics.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

use anyhow::{Context, Result, bail, ensure};

use super::{
    MAX_OUTCOME,
    codec::{Budget, read_dynamic, write_dynamic},
    failure::{read_error, write_error},
    game,
    policy::{read_policy, write_policy},
};
use crate::{
    configuration::validate_shard_name,
    files,
    maps::SaveReceipt,
    model::{Outcome, PlayerLocation, PlayerState, ShardResult, StopResult, identifier},
    process::{ExitSummary, OutputStats},
    remote::{
        optional_text,
        stats::{read_counters, write_counters},
        status::{
            read_identity, read_local_game, read_local_shard, write_identity, write_local_game,
            write_local_shard,
        },
        text, wire_enum,
    },
    room::{Permissions, RoomConfiguration, RoomReply},
    room_reply_capnp as wire,
    settings::ClusterConfig,
};

wire_enum!(
    PlayerState,
    wire::PlayerState,
    Loading,
    Active,
    Departing,
    Disconnected,
    Conflict
);

pub(super) fn write(mut out: wire::reply::Builder<'_>, value: &RoomReply) -> Result<()> {
    match value {
        RoomReply::Game(status) => write_local_game(out.init_game(), status)?,
        RoomReply::Shard(status) => write_local_shard(out.init_shard(), status)?,
        RoomReply::Stopped(stopped) => {
            write_stop(out.init_stopped(), stopped, &mut Budget::new(MAX_OUTCOME))?
        }
        RoomReply::Restarted { stopped, restart } => {
            let mut result = out.init_restarted();
            result.set_restart(*restart);
            write_stop(
                result.init_stopped(),
                stopped,
                &mut Budget::new(MAX_OUTCOME),
            )?;
        }
        RoomReply::Queued { queued, restart } => {
            ensure!(*queued, "Agent did not queue the update");
            out.init_queued().set_restart(*restart);
        }
        RoomReply::Configuration(config) => {
            let mut result = out.init_configuration();
            if let Some(template) = &config.template {
                result.set_template(template.as_str());
            }
            write_policy(result.reborrow().init_policy(), &config.policy)?;
            write_dynamic(
                result.init_cluster(),
                &config.cluster.as_value(),
                MAX_OUTCOME,
            )?;
        }
        RoomReply::Configured {
            changed,
            policy_changed,
        } => {
            let mut result = out.init_configured();
            result.set_policy_changed(*policy_changed);
            let mut paths = result.init_changed(changed.len().try_into()?);
            for (index, path) in (0..).zip(changed) {
                paths.set(
                    index,
                    path.to_str().context("configuration path must be UTF-8")?,
                );
            }
        }
        RoomReply::Policy(policy) => write_policy(out.init_policy(), policy)?,
        RoomReply::Saved(receipt) => {
            let mut result = out.init_saved();
            result.set_snapshot_id(receipt.snapshot_id);
            let mut sessions =
                result.init_sessions_by_shard(receipt.sessions_by_shard.len().try_into()?);
            for (index, (shard, session)) in (0..).zip(&receipt.sessions_by_shard) {
                let mut entry = sessions.reborrow().get(index);
                entry.set_shard(shard.as_str());
                entry.set_session_id(session.as_str());
            }
        }
        RoomReply::Native(value) => write_dynamic(out.init_native(), value, MAX_OUTCOME)?,
        RoomReply::Player(player) => {
            let mut result = out.init_player();
            result.set_userid(player.userid.as_str());
            result.set_state(player.state.into());
            if let Some(shard) = &player.shard {
                result.set_shard(shard.as_str());
            }
            if let Some(id) = &player.identity {
                write_identity(result.reborrow().init_identity(), id);
            }
            write_dynamic(result.init_player(), &player.player, MAX_OUTCOME)?;
        }
        RoomReply::Permissions(users) => {
            let mut result = out.init_permissions();
            result.set_adminlist(checked_users(&users.adminlist)?)?;
            result.set_whitelist(checked_users(&users.whitelist)?)?;
            result.set_blocklist(checked_users(&users.blocklist)?)?;
        }
        RoomReply::Users(users) => out.set_users(checked_users(users)?)?,
        RoomReply::Text(text) => out.set_text(text.as_str()),
        RoomReply::Count(count) => out.set_count(*count),
        RoomReply::Bool(_)
        | RoomReply::Done
        | RoomReply::Snapshot(_)
        | RoomReply::Snapshots(_)
        | RoomReply::Shards(_) => game::write(out.init_shared(), value, MAX_OUTCOME)?,
        RoomReply::Room(_) | RoomReply::Downloaded(_) => bail!("direct Room result in Agent reply"),
    }
    Ok(())
}

pub(super) fn read(input: wire::reply::Reader<'_>) -> Result<RoomReply> {
    use wire::reply::Which;
    Ok(match input.which()? {
        Which::Game(status) if input.has_game() => {
            RoomReply::Game(Box::new(read_local_game(status?)?))
        }
        Which::Shard(status) if input.has_shard() => {
            RoomReply::Shard(Box::new(read_local_shard(status?)?))
        }
        Which::Stopped(result) if input.has_stopped() => {
            RoomReply::Stopped(read_stop(result?, &mut Budget::new(MAX_OUTCOME))?)
        }
        Which::Restarted(result) if input.has_restarted() => {
            let result = result?;
            ensure!(result.has_stopped(), "missing stop result");
            RoomReply::Restarted {
                stopped: read_stop(result.get_stopped()?, &mut Budget::new(MAX_OUTCOME))?,
                restart: result.get_restart(),
            }
        }
        Which::Queued(result) if input.has_queued() => RoomReply::Queued {
            queued: true,
            restart: result?.get_restart(),
        },
        Which::Configuration(config) if input.has_configuration() => {
            let config = config?;
            ensure!(
                config.has_cluster() && config.has_policy(),
                "incomplete room configuration"
            );
            RoomReply::Configuration(Box::new(RoomConfiguration {
                cluster: ClusterConfig::from_value(read_dynamic(
                    config.get_cluster()?,
                    MAX_OUTCOME,
                )?)?,
                policy: read_policy(config.get_policy()?)?,
                template: optional_text(config.has_template(), config.get_template())?,
            }))
        }
        Which::Configured(result) if input.has_configured() => {
            let result = result?;
            ensure!(result.has_changed(), "missing configuration paths");
            let paths = result.get_changed()?;
            ensure!(
                paths.len() as usize <= files::MAX_CONFIG_FILES,
                "too many configuration paths"
            );
            let mut changed = Vec::with_capacity(paths.len() as usize);
            for path in paths {
                let path = PathBuf::from(text(path)?);
                files::relative_components(&path)?;
                changed.push(path);
            }
            RoomReply::Configured {
                changed,
                policy_changed: result.get_policy_changed(),
            }
        }
        Which::Policy(policy) if input.has_policy() => RoomReply::Policy(read_policy(policy?)?),
        Which::Saved(receipt) if input.has_saved() => RoomReply::Saved(read_receipt(receipt?)?),
        Which::Native(value) if input.has_native() => {
            RoomReply::Native(read_dynamic(value?, MAX_OUTCOME)?)
        }
        Which::Player(player) if input.has_player() => {
            RoomReply::Player(Box::new(read_player(player?)?))
        }
        Which::Permissions(users) if input.has_permissions() => {
            let users = users?;
            ensure!(
                users.has_adminlist() && users.has_whitelist() && users.has_blocklist(),
                "incomplete permission lists"
            );
            RoomReply::Permissions(Permissions {
                adminlist: read_users(users.get_adminlist()?)?,
                whitelist: read_users(users.get_whitelist()?)?,
                blocklist: read_users(users.get_blocklist()?)?,
            })
        }
        Which::Users(users) if input.has_users() => RoomReply::Users(read_users(users?)?),
        Which::Text(value) if input.has_text() => RoomReply::Text(text(value)?),
        Which::Count(count) => RoomReply::Count(count),
        Which::Shared(value) if input.has_shared() => game::read(value?, MAX_OUTCOME)?,
        _ => bail!("invalid or incomplete Agent reply"),
    })
}

pub(super) fn write_stop(
    mut out: wire::stop_result::Builder<'_>,
    value: &StopResult,
    budget: &mut Budget,
) -> Result<()> {
    budget.list(value.shards.len(), size_of::<ShardResult<ExitSummary>>())?;
    out.set_force_requested(value.force_requested);
    let mut shards = out.init_shards(value.shards.len().try_into()?);
    for (index, shard) in (0..).zip(&value.shards) {
        let mut entry = shards.reborrow().get(index);
        budget.take(size_of::<ShardResult<ExitSummary>>())?;
        budget.text(&shard.shard)?;
        entry.set_shard(shard.shard.as_str());
        match &shard.result {
            Outcome::Failure { error } => write_error(entry.init_error(), error, budget)?,
            Outcome::Success { value } => write_exit(entry.init_exit(), value, budget)?,
        }
    }
    Ok(())
}

pub(super) fn read_stop(
    input: wire::stop_result::Reader<'_>,
    budget: &mut Budget,
) -> Result<StopResult> {
    use wire::shard_exit::Which;
    ensure!(input.has_shards(), "missing stopped shards");
    let mut seen = BTreeSet::new();
    let mut shards = Vec::new();
    let entries = input.get_shards()?;
    budget.list(
        entries.len() as usize,
        size_of::<ShardResult<ExitSummary>>(),
    )?;
    for entry in entries {
        let shard = entry.get_shard()?.to_str()?;
        validate_shard_name(shard)?;
        budget.take(size_of::<ShardResult<ExitSummary>>())?;
        budget.text(shard)?;
        ensure!(seen.insert(shard), "duplicate stopped shard");
        let result = match entry.which()? {
            Which::Error(error) if entry.has_error() => Outcome::Failure {
                error: read_error(error?, budget)?,
            },
            Which::Exit(exit) if entry.has_exit() => Outcome::Success {
                value: read_exit(exit?, budget)?,
            },
            _ => bail!("missing shard stop result"),
        };
        shards.push(ShardResult {
            shard: shard.to_owned(),
            result,
        });
    }
    Ok(StopResult {
        force_requested: input.get_force_requested(),
        shards,
    })
}

pub(super) fn write_exit(
    mut exit: wire::exit_summary::Builder<'_>,
    value: &ExitSummary,
    budget: &mut Budget,
) -> Result<()> {
    if let Some(code) = value.returncode {
        exit.reborrow().init_returncode().set_value(code);
    }
    if let Some(error) = &value.protocol_error {
        budget.text(error)?;
        exit.set_protocol_error(error.as_str());
    }
    exit.set_forced(value.forced);
    exit.set_output_drained(value.output_drained);
    write_counters(exit.reborrow().init_dropped(), value.stats.dropped);
    write_counters(exit.reborrow().init_oversized(), value.stats.oversized);
    write_counters(exit.init_read_errors(), value.stats.read_errors);
    Ok(())
}

pub(super) fn read_exit(
    exit: wire::exit_summary::Reader<'_>,
    budget: &mut Budget,
) -> Result<ExitSummary> {
    ensure!(
        exit.has_dropped() && exit.has_oversized() && exit.has_read_errors(),
        "missing exit counters"
    );
    if exit.has_protocol_error() {
        budget.text(exit.get_protocol_error()?.to_str()?)?;
    }
    Ok(ExitSummary {
        returncode: exit
            .has_returncode()
            .then_some(exit.get_returncode()?.get_value()),
        forced: exit.get_forced(),
        output_drained: exit.get_output_drained(),
        protocol_error: optional_text(exit.has_protocol_error(), exit.get_protocol_error())?,
        stats: OutputStats {
            dropped: read_counters(exit.get_dropped()?),
            oversized: read_counters(exit.get_oversized()?),
            read_errors: read_counters(exit.get_read_errors()?),
        },
    })
}

fn read_receipt(input: wire::save_receipt::Reader<'_>) -> Result<SaveReceipt> {
    ensure!(
        crate::saves::valid_save_target(input.get_snapshot_id()),
        "invalid map snapshot ID"
    );
    let mut sessions_by_shard = BTreeMap::new();
    for entry in input.get_sessions_by_shard()? {
        let shard = text(entry.get_shard())?;
        validate_shard_name(&shard)?;
        let session = crate::saves::checked_session(Some(text(entry.get_session_id())?))?
            .context("missing saved session")?;
        ensure!(
            sessions_by_shard.insert(shard, session).is_none(),
            "duplicate saved shard"
        );
    }
    ensure!(!sessions_by_shard.is_empty(), "save receipt has no shards");
    Ok(SaveReceipt {
        snapshot_id: input.get_snapshot_id(),
        sessions_by_shard,
    })
}

fn read_player(input: wire::player_location::Reader<'_>) -> Result<PlayerLocation> {
    ensure!(input.has_player(), "missing player data");
    let userid = text(input.get_userid())?;
    identifier("userid", &userid)?;
    let state = input.get_state()?.into();
    ensure!(
        input.has_shard() == input.has_identity(),
        "incomplete player location"
    );
    match state {
        PlayerState::Disconnected => ensure!(!input.has_shard(), "disconnected player has a shard"),
        PlayerState::Loading => {}
        _ => ensure!(input.has_shard(), "missing player shard"),
    }
    let shard = optional_text(input.has_shard(), input.get_shard())?;
    if let Some(shard) = &shard {
        validate_shard_name(shard)?;
    }
    Ok(PlayerLocation {
        userid,
        shard,
        identity: input
            .has_identity()
            .then(|| read_identity(input.get_identity()?))
            .transpose()?,
        state,
        player: read_dynamic(input.get_player()?, MAX_OUTCOME)?,
    })
}

fn checked_users(users: &[String]) -> Result<&[String]> {
    let mut budget = Budget::new(MAX_OUTCOME);
    budget.list(users.len(), size_of::<String>())?;
    budget.take(users.len() * 8)?;
    for userid in users {
        ensure!(!userid.is_empty(), "missing user ID");
        budget.text(userid)?;
    }
    Ok(users)
}

fn read_users(input: capnp::text_list::Reader<'_>) -> Result<Vec<String>> {
    Budget::new(MAX_OUTCOME).list(input.len() as usize, size_of::<String>())?;
    input
        .iter()
        .map(|entry| {
            let userid = text(entry)?;
            ensure!(!userid.is_empty(), "missing user ID");
            Ok(userid)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Error, ErrorCode, SessionIdentity},
        policy::Policy,
    };
    use capnp::message::TypedBuilder;
    use serde_json::{Value, json};

    fn round_trip(reply: &RoomReply) -> Result<RoomReply> {
        let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
        write(message.init_root(), reply)?;
        let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
        let reader = capnp::serialize::read_message(&bytes[..], Default::default())?;
        read(reader.get_root()?)
    }

    #[test]
    fn receipts_must_identify_a_native_map_file() {
        for snapshot_id in [0, 1, u64::from(u32::MAX), u64::from(u32::MAX) + 1] {
            let receipt = RoomReply::Saved(SaveReceipt {
                snapshot_id,
                sessions_by_shard: [("Master".into(), "SESSION".into())].into(),
            });
            let origin = crate::maps::SnapshotRef {
                shard: "Master".into(),
                session: "SESSION".into(),
                snapshot: snapshot_id,
            };
            assert_eq!(round_trip(&receipt).is_ok(), origin.world_file().is_ok());
        }
    }

    #[test]
    fn editable_configuration_preserves_sparse_fields_and_secrets() -> Result<()> {
        let cluster = json!({
            "token": "local-token",
            "settings": {"cluster_key":"shared-key", "cluster_password":"password"},
            "shards": {"Master": {"settings": {}}}
        });
        let reply = RoomReply::Configuration(Box::new(RoomConfiguration {
            cluster: ClusterConfig::from_ref(&cluster)?,
            policy: Policy::default(),
            template: Some("pure_survival".into()),
        }));
        let RoomReply::Configuration(restored) = round_trip(&reply)? else {
            bail!("expected room configuration")
        };
        let public = json!(reply);
        assert_eq!(public, reply.into_value()?);
        assert_eq!(public["cluster"]["token"], "**********");
        assert_eq!(
            public["cluster"]["settings"]["cluster_password"],
            "**********"
        );
        assert_eq!(public["cluster"]["settings"]["cluster_key"], "**********");
        assert_eq!(restored.cluster.as_value(), cluster);
        assert_eq!(restored.policy, Policy::default());
        assert_eq!(restored.template.as_deref(), Some("pure_survival"));
        Ok(())
    }

    #[test]
    fn restart_preserves_each_shard_exit_or_error() -> Result<()> {
        let stopped = StopResult {
            force_requested: true,
            shards: vec![
                ShardResult {
                    shard: "Master".into(),
                    result: Outcome::Success {
                        value: ExitSummary {
                            returncode: Some(-9),
                            forced: true,
                            output_drained: false,
                            protocol_error: Some("lost replies".into()),
                            stats: OutputStats {
                                dropped: [1, 2, 3, 4],
                                oversized: [5, 6, 7, 8],
                                read_errors: [9, 0, 1, u64::MAX],
                            },
                        },
                    },
                },
                ShardResult {
                    shard: "Caves".into(),
                    result: Outcome::Failure {
                        error: Error::new(ErrorCode::Timeout, "timed out")
                            .with_details(json!({"cause":[null, "洞穴", u64::MAX]})),
                    },
                },
            ],
        };
        let reply = RoomReply::Restarted {
            stopped: stopped.clone(),
            restart: false,
        };
        assert!(
            matches!(round_trip(&reply)?, RoomReply::Restarted { stopped: actual, restart: false } if actual == stopped)
        );
        let mut message = TypedBuilder::<wire::stop_result::Owned>::new_default();
        write_stop(message.init_root(), &stopped, &mut Budget::new(MAX_OUTCOME))?;
        message.get_root()?.get_shards()?.get(1).set_shard("Master");
        assert!(read_stop(message.get_root_as_reader()?, &mut Budget::new(MAX_OUTCOME)).is_err());
        Ok(())
    }

    #[test]
    fn native_null_and_player_extensions_are_explicit() -> Result<()> {
        let player = PlayerLocation {
            userid: "KU_test".into(),
            shard: Some("Caves".into()),
            identity: Some(SessionIdentity {
                session_id: "world".into(),
                process_id: "process".into(),
                generation: u64::MAX,
            }),
            state: PlayerState::Active,
            player: json!({"userid":"KU_test", "mod":{"stats":[true, null, u64::MAX]}}),
        };
        let reply = RoomReply::Player(Box::new(player.clone()));
        assert!(matches!(round_trip(&reply)?, RoomReply::Player(actual) if *actual == player));
        assert!(matches!(
            round_trip(&RoomReply::Native(Value::Null))?,
            RoomReply::Native(Value::Null)
        ));
        Ok(())
    }

    #[test]
    fn incomplete_replies_and_invalid_configuration_are_rejected() -> Result<()> {
        let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
        assert!(read(message.init_root().into_reader()).is_err());
        message.init_root().init_restarted();
        assert!(read(message.get_root_as_reader()?).is_err());
        let mut shard = message.init_root().init_stopped().init_shards(1).get(0);
        shard.set_shard("Master");
        shard.init_exit().set_output_drained(true);
        assert!(read(message.get_root_as_reader()?).is_err());
        message.init_root().init_player().set_userid("KU_test");
        assert!(read(message.get_root_as_reader()?).is_err());
        let mut player = message.init_root().init_player();
        player.set_userid("KU_test");
        player.set_state(wire::PlayerState::Active);
        player.set_shard("Master");
        player.init_player().set_null(());
        assert!(read(message.get_root_as_reader()?).is_err());
        message.init_root().init_users(1);
        assert!(read(message.get_root_as_reader()?).is_err());
        let mut config = message.init_root().init_configuration();
        write_policy(config.reborrow().init_policy(), &Policy::default())?;
        config.init_cluster().set_null(());
        assert!(read(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
