//! Fixed control results and the native game payloads that can carry Mod extensions.
use super::*;

#[derive(Debug, Serialize)]
pub struct SnapshotRecord {
    #[serde(flatten)]
    pub snapshot: recovery::Snapshot,
    pub metadata: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct SnapshotList {
    pub session_id: String,
    pub snapshots: Vec<SnapshotRecord>,
    pub has_more: bool,
}

#[derive(Debug, Serialize)]
pub struct Permissions {
    pub adminlist: Vec<String>,
    pub whitelist: Vec<String>,
    pub blocklist: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum RoomReply {
    Game(Box<crate::status::GameStatus>),
    Room(Box<RoomStatus>),
    Shard(Box<ShardStatus>),
    Stopped(StopResult),
    Restarted {
        stopped: StopResult,
        restart: bool,
    },
    Queued {
        queued: bool,
        restart: bool,
    },
    Downloaded(crate::mods::Download),
    Configuration(Box<RoomConfiguration>),
    Configured {
        changed: Vec<PathBuf>,
        policy_changed: bool,
    },
    Policy(crate::policy::Policy),
    Saved(crate::maps::SaveReceipt),
    Snapshot(SnapshotRecord),
    Snapshots(SnapshotList),
    Shards(Vec<ShardResult>),
    Player(Box<PlayerLocation>),
    Permissions(Permissions),
    Users(Vec<String>),
    Text(String),
    Count(u64),
    Bool(bool),
    Done,
    Native(Value),
}

impl StopResult {
    pub(crate) fn confirmed(&self, force: bool) -> bool {
        self.force_requested == force
            && self.shards.iter().all(|shard| {
                matches!(
                    &shard.result,
                    Outcome::Success {value} if value.output_drained && (force || value.is_clean())
                )
            })
    }
}

impl RoomReply {
    /// The public representation masks configuration secrets.
    pub fn into_value(self) -> Result<Value> {
        match self {
            Self::Native(value) => Ok(value),
            reply => serde_json::to_value(reply).map_err(Error::internal),
        }
    }

    pub(crate) fn into_stopped(self) -> Result<StopResult> {
        match self {
            Self::Stopped(result) => Ok(result),
            _ => Err(Error::internal("expected a stop result")),
        }
    }

    /// Only the Agent owns deferred starts and queued maintenance.
    pub(crate) fn matches_agent(&self, request: &Request, target: &Target) -> bool {
        use Request::*;
        match request {
            Status {} => match target {
                Target::Room => matches!(self, Self::Game(_)),
                Target::Shard(name) => matches!(self, Self::Shard(shard) if &shard.name == name),
            },
            Start {} => matches!(self, Self::Game(_)),
            Stop { .. } | GentlemanShutdown { .. } | Kill {} => {
                matches!(self, Self::Stopped(result) if result.confirmed(matches!(request, Kill {})))
            }
            Restart { .. } => {
                matches!(self, Self::Restarted { stopped, .. } if stopped.confirmed(false))
            }
            UpdateMods { restart, .. } => matches!(
                self, Self::Queued { queued: true, restart: actual } if actual == restart
            ),
            ReadConfiguration {} => matches!(self, Self::Configuration(_)),
            Configure { .. } | EditConfiguration { .. } => matches!(self, Self::Configured { .. }),
            SetPolicy { policy } => matches!(self, Self::Policy(actual) if actual == policy),
            SaveMapSnapshot {} => matches!(self, Self::Saved(_)),
            Reset {} | Rollback { .. } | RollbackToDay { .. } => matches!(self, Self::Snapshot(_)),
            Regenerate { require_empty, .. } => {
                matches!(self, Self::Done)
                    || *require_empty == Some(true) && matches!(self, Self::Bool(false))
            }
            RollbackToSnapshot { .. }
            | RegenerateShard { .. }
            | Ban { .. }
            | Unban { .. }
            | SetAdmin { .. }
            | Whitelist { .. }
            | Unwhitelist { .. } => matches!(self, Self::Done),
            Snapshots { limit, before } => matches!(self, Self::Snapshots(page)
                if page.snapshots.len() as u64 <= *limit
                    && before.is_none_or(|id| page.snapshots.first()
                        .is_none_or(|entry| entry.snapshot.snapshot_id < id))),
            Execute { .. } => matches!(self, Self::Text(_)),
            ExecuteAll { .. } => matches!(self, Self::Shards(_)),
            Pause { .. } => match target {
                Target::Room => matches!(self, Self::Shards(values) if values.iter().all(|row|
                    matches!(row.result, Outcome::Success { value: Value::Bool(_) })
                )),
                Target::Shard(_) => matches!(self, Self::Bool(_)),
            },
            Health {} | Presence {} | ListPlayers {} | Mods {} => match target {
                Target::Room => matches!(self, Self::Shards(_)),
                Target::Shard(_) => matches!(self, Self::Native(_)),
            },
            GetPlayer { userid } if matches!(target, Target::Room) => matches!(
                self, Self::Player(player)
                    if &player.userid == userid && players::matches_user(&player.player, userid)
            ),
            GetPlayer { userid } | Inventory { userid } => {
                matches!(self, Self::Native(value) if players::matches_user(value, userid))
            }
            Blocklist {} => matches!(self, Self::Users(_)),
            ReadPermissions {} => matches!(self, Self::Permissions(_)),
            Give { .. } | Remove { .. } => matches!(self, Self::Count(_)),
            Save {}
            | Announce { .. }
            | Kick { .. }
            | IsBlocked { .. }
            | IsAdmin { .. }
            | IsWhitelisted { .. }
            | CancelVote {}
            | SetVitals { .. }
            | KillPlayer { .. }
            | Revive { .. }
            | Despawn { .. }
            | Migrate { .. }
            | Teleport { .. } => matches!(self, Self::Bool(_)),
            ExecuteJson { .. }
            | Evaluate { .. }
            | Room {}
            | World {}
            | Runtime {}
            | ConnectedShards {}
            | VoteCommands {}
            | GetVote {}
            | StartVote { .. } => matches!(self, Self::Native(_)),
        }
    }
}
