//! Control a local Agent. A cancelled wait does not cancel an accepted operation.
//!
//! Room-wide observations are keyed by shard directory. Use [AgentClient::shard]
//! to query a single shard or restrict a player operation to that shard.

use std::{collections::BTreeMap, time::Duration};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

use crate::{
    Error, Outcome, Result,
    config::{ClusterSettings, Policy},
    management::ConfigSource,
    model,
};
pub use crate::{
    maps::SaveReceipt,
    model::{
        Countdown, CountdownParameter, Envelope, Method, MethodDescription, PlayerState, Request,
        Scope, SessionIdentity, ShardResult, ShardStatus, StopResult, Target, describe,
    },
    recovery::Snapshot,
    room::{Permissions, RoomReply, SnapshotList, SnapshotRecord},
    rpc::{AgentClient, Batch as SubscriptionBatch, Description, StreamKind, Subscription},
    status::GameStatus,
};

mod game;
pub use game::*;

/// A single shard on an existing connection.
pub struct Shard<'a> {
    client: &'a AgentClient,
    name: &'a str,
}

/// Unset values use the defaults registered for each RPC.
#[derive(Clone, Copy, Debug, Default)]
pub struct Defaults {
    pub command_timeout: Option<Duration>,
    pub announcement_interval: Option<Duration>,
    pub snapshot_limit: Option<u64>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Vitals {
    pub health: Option<f64>,
    pub hunger: Option<f64>,
    pub sanity: Option<f64>,
    pub temperature: Option<f64>,
    pub moisture: Option<f64>,
}

pub(crate) fn config_patch(settings: &ClusterSettings) -> Result<Option<Request>> {
    crate::validation::check(settings)
        .map_err(|error| Error::invalid(&error.path, error.to_string()))?;
    let Value::Object(fields) = settings.to_value() else {
        return Err(Error::invalid(
            "settings",
            "cluster settings must be an object",
        ));
    };
    Ok((!fields.is_empty()).then(|| Request::EditConfiguration {
        changes: fields
            .into_iter()
            .map(|(name, value)| (format!("/cluster/settings/{name}"), value))
            .collect(),
        unset: Vec::new(),
    }))
}

fn decode<T: DeserializeOwned>(value: Value, method: Method) -> Result<T> {
    serde_json::from_value(value).map_err(|_| method.invalid_reply())
}

pub(crate) fn typed<T: DeserializeOwned + Serialize>(
    value: Value,
    method: Method,
) -> Result<Value> {
    serde_json::to_value(decode::<T>(value, method)?).map_err(Error::internal)
}

impl RoomReply {
    /// Normalize native game values for language bindings. Raw calls retain Mod extensions.
    #[doc(hidden)]
    pub fn into_typed_value(mut self, method: Method) -> Result<Value> {
        let Some(project) = method.native else {
            return self.into_value();
        };
        match &mut self {
            Self::Native(value) => return project(value.take(), method),
            Self::Player(player) => player.player = project(player.player.take(), method)?,
            Self::Shards(rows) => {
                for row in rows {
                    match &mut row.result {
                        Outcome::Success { value } => *value = project(value.take(), method)?,
                        Outcome::Failure { error } => return Err(error.clone()),
                    }
                }
            }
            _ => return Err(method.invalid_reply()),
        }
        self.into_value()
    }
}

macro_rules! reply {
    ($call:expr, $pattern:pat => $value:expr) => {
        match $call.await? {
            $pattern => $value,
            _ => unreachable!("reply type checked by AgentClient::call"),
        }
    };
}

// These requests have identical arguments and results at both scopes.
macro_rules! shared_methods {
    () => {
        async fn native<T: DeserializeOwned>(&self, request: Request) -> Result<T> {
            let method = request.metadata();
            reply!(self.run(request), RoomReply::Native(value) => decode(value, method))
        }

        async fn flag(&self, request: Request) -> Result<bool> {
            reply!(self.run(request), RoomReply::Bool(value) => Ok(value))
        }

        pub async fn list_snapshots(&self) -> Result<SnapshotList> {
            self.list_snapshots_with(None, None).await
        }

        /// Pass `None` for `limit` to reuse the client's page size.
        pub async fn list_snapshots_with(
            &self, limit: impl Into<Option<u64>>, before: Option<u64>,
        ) -> Result<SnapshotList> {
            let limit = limit.into()
                .or(self.defaults().snapshot_limit)
                .unwrap_or(model::SNAPSHOT_LIMIT);
            reply!(self.run(Request::Snapshots { limit, before }), RoomReply::Snapshots(value) => Ok(value))
        }

        pub async fn get_inventory(&self, userid: &str) -> Result<Option<Inventory>> {
            self.native(Request::Inventory { userid: userid.into() }).await
        }

        pub async fn set_vitals(&self, userid: &str, vitals: Vitals) -> Result<bool> {
            self.flag(Request::SetVitals {
                userid: userid.into(), health: vitals.health, hunger: vitals.hunger,
                sanity: vitals.sanity, temperature: vitals.temperature, moisture: vitals.moisture,
            }).await
        }

        pub async fn kill_player(&self, userid: &str) -> Result<bool> {
            self.flag(Request::KillPlayer { userid: userid.into() }).await
        }

        pub async fn revive(&self, userid: &str) -> Result<bool> {
            self.flag(Request::Revive { userid: userid.into() }).await
        }

        pub async fn despawn(&self, userid: &str) -> Result<bool> {
            self.flag(Request::Despawn { userid: userid.into() }).await
        }

        pub async fn teleport(&self, userid: &str, x: f64, y: f64, z: f64) -> Result<bool> {
            self.flag(Request::Teleport { userid: userid.into(), x, y, z }).await
        }

        pub async fn migrate(&self, userid: &str, shard_id: &str) -> Result<bool> {
            self.migrate_with(userid, shard_id, model::DEFAULT_PORTAL).await
        }

        pub async fn migrate_with(&self, userid: &str, shard_id: &str, portal_id: u64) -> Result<bool> {
            self.flag(Request::Migrate { userid: userid.into(), shard_id: shard_id.into(), portal_id }).await
        }

        pub async fn give(&self, userid: &str, item: &str) -> Result<u64> {
            self.give_with(userid, item, model::DEFAULT_COUNT).await
        }

        pub async fn give_with(&self, userid: &str, item: &str, count: u64) -> Result<u64> {
            let request = Request::Give { userid: userid.into(), item: item.into(), count };
            reply!(self.run(request), RoomReply::Count(count) => Ok(count))
        }

        pub async fn remove(&self, userid: &str, item: &str) -> Result<u64> {
            self.remove_with(userid, item, model::DEFAULT_COUNT).await
        }

        pub async fn remove_with(&self, userid: &str, item: &str, count: u64) -> Result<u64> {
            let request = Request::Remove { userid: userid.into(), item: item.into(), count };
            reply!(self.run(request), RoomReply::Count(count) => Ok(count))
        }
    };
}

impl AgentClient {
    fn defaults(&self) -> Defaults {
        self.defaults
    }

    pub fn shard<'a>(&'a self, shard: &'a str) -> Shard<'a> {
        Shard {
            client: self,
            name: shard,
        }
    }

    async fn run(&self, request: Request) -> Result<RoomReply> {
        self.call(Envelope::new(Target::Room, request)?).await
    }

    async fn by_shard<T: DeserializeOwned>(&self, request: Request) -> Result<BTreeMap<String, T>> {
        let method = request.metadata();
        let rows = reply!(self.run(request), RoomReply::Shards(rows) => rows);
        rows.into_iter()
            .map(|row| match row.result {
                Outcome::Success { value } => Ok((row.shard, decode(value, method)?)),
                Outcome::Failure { error } => Err(error),
            })
            .collect()
    }

    shared_methods!();

    pub async fn get_status(&self) -> Result<GameStatus> {
        reply!(self.run(Request::Status {}), RoomReply::Game(value) => Ok(*value))
    }

    pub async fn get_health(&self) -> Result<BTreeMap<String, Health>> {
        self.by_shard(Request::Health {}).await
    }

    pub async fn get_presence(&self) -> Result<BTreeMap<String, Presence>> {
        self.by_shard(Request::Presence {}).await
    }

    pub async fn list_mods(&self) -> Result<BTreeMap<String, Vec<Mod>>> {
        self.by_shard(Request::Mods {}).await
    }

    pub async fn list_players(&self) -> Result<BTreeMap<String, Vec<Player>>> {
        self.by_shard(Request::ListPlayers {}).await
    }

    pub async fn get_player(&self, userid: &str) -> Result<PlayerLocation> {
        let request = Request::GetPlayer {
            userid: userid.into(),
        };
        let method = request.metadata();
        let location = reply!(self.run(request), RoomReply::Player(value) => *value);
        Ok(PlayerLocation {
            userid: location.userid,
            shard: location.shard,
            identity: location.identity,
            state: location.state,
            player: decode(location.player, method)?,
        })
    }

    pub async fn start(&self) -> Result<GameStatus> {
        reply!(self.run(Request::Start {}), RoomReply::Game(value) => Ok(*value))
    }

    pub async fn stop(&self) -> Result<StopResult> {
        self.stop_with(model::shutdown_notice()).await
    }

    /// Pass None to shut down without a countdown.
    pub async fn stop_with(&self, notice: Option<Countdown>) -> Result<StopResult> {
        self.run(Request::Stop { notice }).await?.into_stopped()
    }

    pub async fn gentleman_shutdown(&self) -> Result<StopResult> {
        self.run(Request::gentleman_shutdown())
            .await?
            .into_stopped()
    }

    pub async fn gentleman_shutdown_with(
        &self,
        message: &str,
        interval: Duration,
        delay: Duration,
    ) -> Result<StopResult> {
        self.run(Request::GentlemanShutdown {
            message: message.into(),
            interval: interval.as_secs_f64(),
            delay: delay.as_secs_f64(),
        })
        .await?
        .into_stopped()
    }

    pub async fn kill(&self) -> Result<StopResult> {
        self.run(Request::Kill {}).await?.into_stopped()
    }

    pub async fn restart(&self) -> Result<RestartResult> {
        self.restart_with(model::restart_notice()).await
    }

    pub async fn restart_with(&self, notice: Option<Countdown>) -> Result<RestartResult> {
        let request = Request::Restart { notice };
        reply!(self.run(request), RoomReply::Restarted { stopped, restart } => Ok(RestartResult { stopped, restart }))
    }

    pub async fn update_mods(&self) -> Result<QueuedUpdate> {
        self.update_mods_with(model::RESTART_AFTER_UPDATE, model::mod_notice())
            .await
    }

    pub async fn update_mods_with(
        &self,
        restart: bool,
        notice: Option<Countdown>,
    ) -> Result<QueuedUpdate> {
        let request = Request::UpdateMods { restart, notice };
        reply!(self.run(request), RoomReply::Queued { queued, restart } => Ok(QueuedUpdate { queued, restart }))
    }

    /// Read editable settings, including credentials, from the local Agent.
    pub async fn get_config(&self) -> Result<crate::ClusterConfig> {
        reply!(self.run(Request::ReadConfiguration {}), RoomReply::Configuration(value) => Ok(value.cluster.into()))
    }

    pub async fn get_policy(&self) -> Result<Policy> {
        reply!(self.run(Request::ReadConfiguration {}), RoomReply::Configuration(value) => Ok(value.policy))
    }

    pub async fn set_policy(&self, policy: &Policy) -> Result<Policy> {
        reply!(self.run(Request::SetPolicy { policy: policy.clone() }), RoomReply::Policy(policy) => Ok(policy))
    }

    pub async fn replace_config(&self, source: impl ConfigSource) -> Result<ConfigChanges> {
        self.replace_config_with(source, false).await
    }

    pub async fn replace_config_with(
        &self,
        source: impl ConfigSource,
        replace_permissions: bool,
    ) -> Result<ConfigChanges> {
        self.configure(Request::Configure {
            configuration: Box::new(source.cluster_config()?),
            replace_permissions,
        })
        .await
    }

    pub async fn patch_config(&self, settings: &ClusterSettings) -> Result<()> {
        if let Some(request) = config_patch(settings)? {
            self.configure(request).await?;
        }
        Ok(())
    }

    pub async fn edit_fields(
        &self,
        changes: Vec<(String, Value)>,
        unset: Vec<String>,
    ) -> Result<ConfigChanges> {
        self.configure(Request::EditConfiguration { changes, unset })
            .await
    }

    async fn configure(&self, request: Request) -> Result<ConfigChanges> {
        reply!(self.run(request), RoomReply::Configured { changed, policy_changed } => Ok(ConfigChanges { changed, policy_changed }))
    }

    pub async fn execute_all(&self, source: &str) -> Result<BTreeMap<String, String>> {
        self.by_shard(Request::ExecuteAll {
            source: source.into(),
        })
        .await
    }

    pub async fn announce(&self, message: &str) -> Result<bool> {
        self.announce_with(message, model::DEFAULT_COUNT, None)
            .await
    }

    /// Pass `None` to reuse the client's announcement interval.
    pub async fn announce_with(
        &self,
        message: &str,
        count: u64,
        interval: impl Into<Option<Duration>>,
    ) -> Result<bool> {
        let interval = interval.into().or(self.defaults.announcement_interval);
        self.flag(Request::Announce {
            message: message.into(),
            count,
            interval: interval.map_or_else(model::notice_interval, |value| value.as_secs_f64()),
        })
        .await
    }

    pub async fn save(&self) -> Result<bool> {
        self.flag(Request::Save {}).await
    }

    pub async fn save_map_snapshot(&self) -> Result<SaveReceipt> {
        reply!(self.run(Request::SaveMapSnapshot {}), RoomReply::Saved(value) => Ok(value))
    }

    pub async fn pause(&self, paused: bool) -> Result<BTreeMap<String, bool>> {
        self.by_shard(Request::Pause { paused }).await
    }

    pub async fn reset(&self) -> Result<SnapshotRecord> {
        reply!(self.run(Request::Reset {}), RoomReply::Snapshot(value) => Ok(value))
    }

    pub async fn rollback(&self) -> Result<SnapshotRecord> {
        self.rollback_with(model::DEFAULT_COUNT).await
    }

    pub async fn rollback_with(&self, count: u64) -> Result<SnapshotRecord> {
        reply!(self.run(Request::Rollback { count }), RoomReply::Snapshot(value) => Ok(value))
    }

    pub async fn rollback_to_day(&self, day: u64) -> Result<SnapshotRecord> {
        reply!(self.run(Request::RollbackToDay { day }), RoomReply::Snapshot(value) => Ok(value))
    }

    pub async fn rollback_to_snapshot(&self, session_id: &str, snapshot_id: u64) -> Result<()> {
        self.run(Request::RollbackToSnapshot {
            session_id: session_id.into(),
            snapshot_id,
        })
        .await?;
        Ok(())
    }

    pub async fn regenerate(&self) -> Result<bool> {
        self.regenerate_with(None, None).await
    }

    /// Returns false when the empty-room condition prevented regeneration.
    pub async fn regenerate_with(
        &self,
        expected_session_id: Option<&str>,
        require_empty: Option<bool>,
    ) -> Result<bool> {
        let request = Request::Regenerate {
            expected_session_id: expected_session_id.map(str::to_owned),
            require_empty,
        };
        Ok(matches!(self.run(request).await?, RoomReply::Done))
    }

    pub async fn kick(&self, userid: &str) -> Result<bool> {
        self.flag(Request::Kick {
            userid: userid.into(),
        })
        .await
    }

    pub async fn ban(&self, userid: &str) -> Result<()> {
        self.run(Request::Ban {
            userid: userid.into(),
            seconds: None,
        })
        .await?;
        Ok(())
    }

    pub async fn ban_with(&self, userid: &str, duration: Duration) -> Result<()> {
        if duration.subsec_nanos() != 0 {
            return Err(Error::invalid(
                "seconds",
                "ban duration must be a whole number of seconds",
            ));
        }
        self.run(Request::Ban {
            userid: userid.into(),
            seconds: Some(duration.as_secs()),
        })
        .await?;
        Ok(())
    }

    pub async fn unban(&self, userid: &str) -> Result<()> {
        self.run(Request::Unban {
            userid: userid.into(),
        })
        .await?;
        Ok(())
    }

    /// Permanent bans only. Timed bans expire in the game.
    pub async fn get_blocklist(&self) -> Result<Vec<String>> {
        reply!(self.run(Request::Blocklist {}), RoomReply::Users(users) => Ok(users))
    }

    pub async fn get_permissions(&self) -> Result<Permissions> {
        reply!(self.run(Request::ReadPermissions {}), RoomReply::Permissions(value) => Ok(value))
    }

    pub async fn is_blocked(&self, userid: &str) -> Result<bool> {
        self.flag(Request::IsBlocked {
            userid: userid.into(),
        })
        .await
    }

    pub async fn is_admin(&self, userid: &str) -> Result<bool> {
        self.flag(Request::IsAdmin {
            userid: userid.into(),
        })
        .await
    }

    pub async fn set_admin(&self, userid: &str, enabled: bool) -> Result<()> {
        self.run(Request::SetAdmin {
            userid: userid.into(),
            enabled,
        })
        .await?;
        Ok(())
    }

    pub async fn is_whitelisted(&self, userid: &str) -> Result<bool> {
        self.flag(Request::IsWhitelisted {
            userid: userid.into(),
        })
        .await
    }

    pub async fn whitelist(&self, userid: &str) -> Result<()> {
        self.run(Request::Whitelist {
            userid: userid.into(),
        })
        .await?;
        Ok(())
    }

    pub async fn unwhitelist(&self, userid: &str) -> Result<()> {
        self.run(Request::Unwhitelist {
            userid: userid.into(),
        })
        .await?;
        Ok(())
    }

    pub async fn list_vote_commands(&self) -> Result<Vec<VoteCommand>> {
        self.native(Request::VoteCommands {}).await
    }

    pub async fn get_vote(&self) -> Result<VoteStatus> {
        self.native(Request::GetVote {}).await
    }

    pub async fn start_vote(
        &self,
        command: &str,
        starter_userid: &str,
        target_userid: Option<&str>,
    ) -> Result<VoteStatus> {
        self.native(Request::StartVote {
            command: command.into(),
            starter_userid: starter_userid.into(),
            target_userid: target_userid.map(str::to_owned),
        })
        .await
    }

    pub async fn cancel_vote(&self) -> Result<bool> {
        self.flag(Request::CancelVote {}).await
    }
}

impl Shard<'_> {
    fn defaults(&self) -> Defaults {
        self.client.defaults
    }

    async fn run(&self, request: Request) -> Result<RoomReply> {
        self.client
            .call(Envelope::new(Target::Shard(self.name.into()), request)?)
            .await
    }

    shared_methods!();

    pub async fn get_status(&self) -> Result<ShardStatus> {
        reply!(self.run(Request::Status {}), RoomReply::Shard(value) => Ok(*value))
    }

    pub async fn get_health(&self) -> Result<Health> {
        self.native(Request::Health {}).await
    }

    pub async fn get_presence(&self) -> Result<Presence> {
        self.native(Request::Presence {}).await
    }

    pub async fn list_mods(&self) -> Result<Vec<Mod>> {
        self.native(Request::Mods {}).await
    }

    pub async fn list_players(&self) -> Result<Vec<Player>> {
        self.native(Request::ListPlayers {}).await
    }

    pub async fn get_player(&self, userid: &str) -> Result<Option<Player>> {
        self.native(Request::GetPlayer {
            userid: userid.into(),
        })
        .await
    }

    pub async fn pause(&self, paused: bool) -> Result<bool> {
        self.flag(Request::Pause { paused }).await
    }

    pub async fn get_room(&self) -> Result<Room> {
        self.native(Request::Room {}).await
    }

    pub async fn get_world(&self) -> Result<World> {
        self.native(Request::World {}).await
    }

    pub async fn get_runtime(&self) -> Result<Runtime> {
        self.native(Request::Runtime {}).await
    }

    pub async fn get_connected_shards(&self) -> Result<Vec<ConnectedShard>> {
        self.native(Request::ConnectedShards {}).await
    }

    pub async fn execute(&self, source: &str) -> Result<String> {
        reply!(self.run(Request::Execute { source: source.into() }), RoomReply::Text(output) => Ok(output))
    }

    pub async fn execute_json(&self, source: &str) -> Result<Value> {
        reply!(self.run(Request::ExecuteJson { source: source.into() }), RoomReply::Native(value) => Ok(value))
    }

    pub async fn evaluate(&self, source: &str) -> Result<Evaluation> {
        self.native(Request::Evaluate {
            source: source.into(),
        })
        .await
    }

    pub async fn regenerate_shard(&self) -> Result<()> {
        self.regenerate_shard_with(model::PRESERVE_SETTINGS).await
    }

    pub async fn regenerate_shard_with(&self, preserve_settings: bool) -> Result<()> {
        self.run(Request::RegenerateShard { preserve_settings })
            .await?;
        Ok(())
    }
}
