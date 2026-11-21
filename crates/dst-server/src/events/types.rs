//! Game event payloads shared by native validation and subscriptions.

use garde::Validate;
use serde::{Deserialize, Serialize};

use crate::validation::FiniteNumber;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GameEvent {
    #[garde(pattern("^[0-7][0-9A-HJKMNP-TV-Z]{25}$"))]
    pub nonce: String,
    #[garde(dive)]
    pub generation: Counter,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub session_id: Option<Identifier>,
    #[garde(dive)]
    pub seq: PositiveCounter,
    #[garde(dive)]
    pub tick: Counter,
    #[garde(dive)]
    pub monotonic_ms: Counter,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub cycle: Option<Counter>,
    #[serde(flatten)]
    #[garde(dive)]
    pub body: EventBody,
}

macro_rules! game_events {
    (@entity ConditionData, $data:ident.$role:ident) => {
        Some($data.$role())
    };
    (@entity $ty:ident, $data:ident.$role:ident) => {
        Option::<&EntityRef>::from(&$data.$role)
    };
    (@matches $userid:ident, $ty:ident, $data:ident.$role:ident [] $(.$field:ident)?) => {
        $data.$role.iter().any(|entry| entry$(.$field)?.0 == $userid)
    };
    (@matches $userid:ident, $ty:ident, $data:ident.$role:ident.$field:ident) => {
        game_events!(@entity $ty, $data.$role)
            .and_then(|entity| entity.$field.as_ref())
            .is_some_and(|id| id.0 == $userid)
    };
    (@matches $userid:ident, $ty:ident, $data:ident.$role:ident) => {
        Option::<&Identifier>::from(&$data.$role).is_some_and(|id| id.0 == $userid)
    };
    ($(
        $variant:ident($data:ident) => $name:literal, $statistics:literal, [$($hook:literal),+],
        [$($role:ident $([$($array:tt)*])? $(.$field:ident)?),*]
    ),+ $(,)?) => {
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
        #[serde(tag = "event", content = "data", deny_unknown_fields)]
        pub enum EventBody {
            $(#[serde(rename = $name)] $variant(#[garde(dive)] $data)),+
        }

        pub const EVENT_NAMES: &[&str] = &[$($name),+];

        /// Statistics capture and producer hooks contributing to this event.
        pub fn capture_requirements(name: &str) -> Option<(bool, &'static [&'static str])> {
            match name {
                $($name => Some(($statistics, &[$($hook),+])),)+
                _ => None,
            }
        }

        /// Body paths with a participant ID; array elements render as `[]` in Netdata.
        pub fn participant_fields(name: &str) -> &'static [&'static str] {
            match name {
                $($name => &[$(
                    concat!(stringify!($role) $(, stringify!([$($array)*]))? $(, ".", stringify!($field))?)
                ),*],)+
                _ => &[],
            }
        }

        impl EventBody {
            pub fn name(&self) -> &'static str {
                match self { $(Self::$variant(_) => $name),+ }
            }

            pub(crate) fn contributes_to_statistics(&self) -> bool {
                match self { $(Self::$variant(_) => $statistics),+ }
            }

            pub(crate) fn has_participant(&self, userid: &str) -> bool {
                match self {
                    $(Self::$variant(_data) => false $(||
                        game_events!(@matches userid, $data, _data.$role $([$($array)*])? $(.$field)?)
                    )*,)+
                }
            }

            pub(crate) fn into_data(self) -> serde_json::Value {
                match self { $(Self::$variant(data) => serde_json::to_value(data)),+ }
                    .expect("serializable event body")
            }
        }
    };
}

game_events! {
    ClientAuthenticated(ClientData) => "dst.client.authenticated", false, ["connections"], [userid],
    ClientDisconnected(ClientData) => "dst.client.disconnected", false, ["connections"], [userid],
    EntityDeath(EntityDeathData) => "dst.entity.death", true, ["world"], [victim.userid, afflicter.userid, attributed_userid],
    PlayerActionPerformed(ActionPerformedData) => "dst.player.action_performed", false, ["actions"], [player.userid, target.userid],
    PlayerAte(AteData) => "dst.player.ate", false, ["players"], [player.userid, feeder.userid],
    PlayerCombatContact(CombatContactData) => "dst.player.combat_contact", false, ["players"], [source.userid, target.userid],
    PlayerConditionChanged(ConditionData) => "dst.player.condition_changed", false, ["players"], [player.userid],
    PlayerCrafted(CraftedData) => "dst.player.crafted", true, ["players"], [player.userid],
    PlayerCreatureMurdered(CreatureMurderedData) => "dst.player.creature_murdered", true, ["players"], [player.userid],
    PlayerDiceRolled(DiceRolledData) => "dst.player.dice_rolled", false, ["dice"], [userid],
    PlayerDishHarvested(DishHarvestedData) => "dst.player.dish_harvested", true, ["cooking"], [player.userid, chef_userid],
    PlayerFinishedWork(FinishedWorkData) => "dst.player.finished_work", true, ["players","work"], [player.userid, target.userid],
    PlayerWorkYield(FinishedWorkData) => "dst.player.work_yield", true, ["work"], [player.userid, target.userid],
    PlayerFished(FishedData) => "dst.player.fished", true, ["players", "fishing"], [player.userid],
    PlayerGhosted(GhostedData) => "dst.player.ghosted", false, ["players"], [player.userid],
    PlayerHarvested(HarvestedData) => "dst.player.harvested", true, ["picking"], [player.userid, source.userid],
    PlayerIncident(IncidentData) => "dst.player.incident", false, ["players"], [player.userid],
    PlayerItemDeployed(ItemDeployedData) => "dst.player.item_deployed", true, ["deployment"], [player.userid],
    PlayerLoaded(PlayerLoadedData) => "dst.player.loaded", true, ["players"], [player.userid],
    PlayerMigrationStarted(MigrationStartedData) => "dst.player.migration_started", true, ["world"], [player.userid],
    PlayerPicked(PickedData) => "dst.player.picked", true, ["players", "picking"], [player.userid],
    PlayerPlanted(PlantedData) => "dst.player.planted", true, ["deployment"], [player.userid],
    PlayerPublicChat(PublicChatData) => "dst.player.public_chat", false, ["public_chat"], [userid],
    PlayerRecipeUnlocked(RecipeUnlockedData) => "dst.player.recipe_unlocked", false, ["players"], [player.userid],
    PlayerRevivalBound(RevivalBoundData) => "dst.player.revival_bound", false, ["players"], [player.userid],
    PlayerRevived(RevivedData) => "dst.player.revived", true, ["players", "player_lifecycle"], [player.userid, reviver.userid],
    PlayerShardLeft(PlayerData) => "dst.player.shard_left", true, ["players", "world"], [player.userid],
    PlayerTraded(TradedData) => "dst.player.traded", false, ["players"], [player.userid, giver.userid],
    ServerPauseChanged(PauseData) => "dst.server.pause_changed", true, ["world", "connections"], [],
    ServerPresence(PresenceData) => "dst.server.presence", true, ["presence"], [clients[], players[].userid],
    VoteResult(VoteResultData) => "dst.vote.result", false, ["votes"], [starter_userid, target_userid],
    VoteStarted(VoteStartedData) => "dst.vote.started", false, ["votes"], [starter_userid, target_userid],
    WorldDaywalkerDefeated(DaywalkerDefeatedData) => "dst.world.daywalker_defeated", false, ["world_logs"], [],
    WorldRiftChanged(RiftChangedData) => "dst.world.rift_changed", false, ["world_logs"], [rift.userid],
    WorldRiftUnlocked(RiftUnlockedData) => "dst.world.rift_unlocked", false, ["world_logs"], [],
    WorldStateChanged(StateData) => "dst.world.state_changed", false, ["world_logs"], [],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct Identifier(#[garde(length(chars, min = 1, max = 128))] pub String);

pub(crate) fn validate_userid(userid: &str) -> anyhow::Result<()> {
    Identifier(userid.to_owned())
        .validate()
        .map_err(|_| anyhow::anyhow!("Klei ID must contain 1 to 128 characters"))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct Counter(#[garde(range(max = crate::model::MAX_SAFE_INTEGER))] pub u64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct PositiveCounter(#[garde(range(min = 1, max = crate::model::MAX_SAFE_INTEGER))] pub u64);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct Position {
    #[garde(dive)]
    pub x: FiniteNumber,
    #[garde(dive)]
    pub y: FiniteNumber,
    #[garde(dive)]
    pub z: FiniteNumber,
}

fn valid_age_seconds(value: &FiniteNumber, _: &()) -> garde::Result {
    if value
        .0
        .as_f64()
        .is_some_and(|age| age.is_finite() && age >= 0.0)
    {
        Ok(())
    } else {
        Err(garde::Error::new("must be a non-negative finite age"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct EntityRef {
    #[garde(dive)]
    pub guid: PositiveCounter,
    #[garde(dive)]
    pub prefab: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub userid: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ClientData {
    #[garde(dive)]
    pub userid: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PlayerData {
    #[garde(dive)]
    pub player: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct EntityDeathData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub is_player: Option<bool>,
    #[garde(dive)]
    pub victim: EntityRef,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub afflicter: Option<EntityRef>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub attributed_userid: Option<Identifier>,
    #[garde(skip)]
    pub is_epic: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(length(chars, max = 256))]
    pub cause: Option<String>,
    #[garde(skip)]
    pub corpsing: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(inner(custom(valid_age_seconds)))]
    pub age_seconds: Option<FiniteNumber>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub position: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ActionPerformedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub action_id: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub target: Option<EntityRef>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub item: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct AteData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub food: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub feeder: Option<EntityRef>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CombatContactData {
    #[garde(dive)]
    pub source: EntityRef,
    #[garde(dive)]
    pub target: EntityRef,
    #[garde(skip)]
    pub kind: CombatContactKind,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub weapon: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CombatContactKind {
    Pvp,
    Epic,
    Ordinary,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PublicChatData {
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub userid: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub prefab: Option<Identifier>,
    // The producer uses the running game's chat limit, which mods can change.
    #[garde(skip)]
    pub message: String,
    #[garde(skip)]
    pub emote: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "condition", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConditionData {
    FireDamage {
        #[garde(skip)]
        active: bool,
        #[garde(dive)]
        player: EntityRef,
    },
    Freezing {
        #[garde(skip)]
        active: bool,
        #[garde(dive)]
        player: EntityRef,
    },
    LunarBurn {
        #[garde(skip)]
        active: bool,
        #[garde(dive)]
        player: EntityRef,
    },
    Overheating {
        #[garde(skip)]
        active: bool,
        #[garde(dive)]
        player: EntityRef,
    },
    Sanity {
        #[garde(dive)]
        player: EntityRef,
        #[garde(skip)]
        state: ConditionState,
    },
    Starving {
        #[garde(skip)]
        active: bool,
        #[garde(dive)]
        player: EntityRef,
    },
}

impl ConditionData {
    pub(crate) fn player(&self) -> &EntityRef {
        match self {
            Self::FireDamage { player, .. }
            | Self::Freezing { player, .. }
            | Self::LunarBurn { player, .. }
            | Self::Overheating { player, .. }
            | Self::Sanity { player, .. }
            | Self::Starving { player, .. } => player,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConditionState {
    Sane,
    Insane,
    Enlightened,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CraftedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub recipe: Identifier,
    #[garde(skip)]
    pub kind: CraftedKind,
    #[garde(dive)]
    pub item: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CraftedKind {
    Item,
    Structure,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct CreatureMurderedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub victim: Identifier,
    #[garde(dive)]
    pub count: PositiveCounter,
    #[garde(skip)]
    pub negligent: bool,
    #[garde(skip)]
    pub incinerated: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DiceRolledData {
    #[garde(dive)]
    pub max: PositiveCounter,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub name: Option<String>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub prefab: Option<Identifier>,
    #[garde(dive)]
    pub rolls: Vec<PositiveCounter>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub userid: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DishHarvestedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub product: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub chef_userid: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct FinishedWorkData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub action_id: Option<Identifier>,
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub target: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct FishedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[garde(dive)]
    pub fish: Identifier,
    #[garde(skip)]
    pub method: FishedMethod,
    #[garde(dive)]
    pub player: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FishedMethod {
    Inland,
    Ocean,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct GhostedData {
    #[garde(skip)]
    pub corpse: bool,
    #[garde(dive)]
    pub player: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HarvestedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub source: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct IncidentData {
    #[garde(skip)]
    pub kind: IncidentKind,
    #[garde(dive)]
    pub player: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IncidentKind {
    WashedAshore,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct ItemDeployedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub item: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub position: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PlayerLoadedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(skip)]
    pub is_ghost: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(inner(custom(valid_age_seconds)))]
    pub age_seconds: Option<FiniteNumber>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct MigrationStartedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub destination_shard_id: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PickedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(inner(custom(valid_products)))]
    pub products: Option<Products>,
    #[garde(dive)]
    pub player: EntityRef,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub source: Option<Identifier>,
    #[garde(dive)]
    pub count: PositiveCounter,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PlantedData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(dive)]
    pub item: Option<Identifier>,
    #[garde(dive)]
    pub player: EntityRef,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub position: Option<Position>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RecipeUnlockedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub recipe: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RevivalBoundData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub source: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RevivedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(skip)]
    pub method: RevivedMethod,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub reviver: Option<EntityRef>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(inner(custom(valid_age_seconds)))]
    pub age_seconds: Option<FiniteNumber>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevivedMethod {
    Ghost,
    Corpse,
    Charlie,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TradedData {
    #[garde(dive)]
    pub player: EntityRef,
    #[garde(dive)]
    pub giver: EntityRef,
    #[garde(dive)]
    pub item: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "domain", rename_all = "lowercase", deny_unknown_fields)]
pub enum PauseData {
    Server {
        #[garde(skip)]
        autopause: bool,
        #[garde(skip)]
        gameautopause: bool,
        #[garde(skip)]
        pause: bool,
        #[serde(deserialize_with = "Option::deserialize")]
        #[garde(skip)]
        source: Option<String>,
    },
    Simulation {
        #[garde(skip)]
        paused: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PresenceData {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(skip)]
    pub paused: Option<bool>,
    #[garde(dive)]
    pub clients: Vec<Identifier>,
    #[garde(dive)]
    pub players: Vec<PresencePlayer>,
    #[garde(dive)]
    pub world: PresenceWorld,
    #[garde(skip)]
    pub reason: PresenceReason,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PresencePlayer {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[garde(dive)]
    pub guid: Option<PositiveCounter>,
    #[garde(dive)]
    pub userid: Identifier,
    #[garde(dive)]
    pub prefab: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub loaded: Option<bool>,
    #[garde(skip)]
    pub is_ghost: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct PresenceWorld {
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub season: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub phase: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub moonphase: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub nightmarephase: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub israining: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub issnowing: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub isacidraining: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub islunarhailing: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub lunar_rifts_enabled: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(skip)]
    pub shadow_rifts_enabled: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceReason {
    Startup,
    Periodic,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct VoteStartedData {
    #[garde(dive)]
    pub command: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub starter_userid: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub target_userid: Option<Identifier>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct VoteResultData {
    #[garde(dive)]
    pub command: Identifier,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub starter_userid: Option<Identifier>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(dive)]
    pub target_userid: Option<Identifier>,
    #[garde(skip)]
    pub passed: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DaywalkerDefeatedData {
    #[garde(dive)]
    pub shard_id: Identifier,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RiftChangedData {
    #[garde(skip)]
    pub active: bool,
    #[garde(dive)]
    pub rift: EntityRef,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct RiftUnlockedData {
    #[garde(skip)]
    pub kind: RiftUnlockedKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiftUnlockedKind {
    Lunar,
    Shadow,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "name", rename_all = "lowercase", deny_unknown_fields)]
pub enum StateData {
    Cavemoonphase {
        #[garde(dive)]
        value: Identifier,
    },
    Cavephase {
        #[garde(dive)]
        value: Identifier,
    },
    Cycles {
        #[garde(dive)]
        value: Counter,
    },
    Isacidraining {
        #[garde(skip)]
        value: bool,
    },
    Islunarhailing {
        #[garde(skip)]
        value: bool,
    },
    Israining {
        #[garde(skip)]
        value: bool,
    },
    Issnowing {
        #[garde(skip)]
        value: bool,
    },
    Moonphase {
        #[garde(dive)]
        value: Identifier,
    },
    Nightmarephase {
        #[garde(dive)]
        value: Identifier,
    },
    Phase {
        #[garde(dive)]
        value: Identifier,
    },
    Season {
        #[garde(dive)]
        value: Identifier,
    },
}

pub type Products = std::collections::BTreeMap<String, u32>;

fn valid_products(products: &Products, _: &()) -> garde::Result {
    if products.len() <= 128
        && products
            .iter()
            .all(|(name, n)| !name.is_empty() && name.chars().count() <= 128 && *n > 0)
    {
        Ok(())
    } else {
        Err(garde::Error::new("invalid product quantities"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> Identifier {
        Identifier(value.into())
    }

    fn entity(userid: Option<&str>) -> EntityRef {
        EntityRef {
            guid: PositiveCounter(1),
            prefab: id("wilson"),
            userid: userid.map(id),
        }
    }

    #[test]
    fn participants_include_optional_roles_and_ignore_unrelated_fields() {
        let meal = |feeder| {
            EventBody::PlayerAte(AteData {
                player: entity(None),
                food: id("carrot"),
                feeder,
            })
        };
        let fed = meal(Some(entity(Some("KU_feeder"))));
        assert_eq!(
            participant_fields(fed.name()),
            ["player.userid", "feeder.userid"]
        );
        assert!(fed.has_participant("KU_feeder"));
        assert!(!fed.has_participant("carrot"));
        assert!(!fed.has_participant("wilson"));
        assert!(!meal(None).has_participant("KU_feeder"));

        let vote = EventBody::VoteStarted(VoteStartedData {
            command: id("kick"),
            starter_userid: None,
            target_userid: Some(id("KU_target")),
        });
        assert!(vote.has_participant("KU_target"));
        assert!(!vote.has_participant("kick"));

        let condition = EventBody::PlayerConditionChanged(ConditionData::Sanity {
            player: entity(Some("KU_player")),
            state: ConditionState::Sane,
        });
        assert!(condition.has_participant("KU_player"));

        let world = EventBody::WorldDaywalkerDefeated(DaywalkerDefeatedData {
            shard_id: id("KU_player"),
        });
        assert!(participant_fields(world.name()).is_empty());
        assert!(!world.has_participant("KU_player"));
    }

    #[test]
    fn presence_matches_ids_in_both_rosters() {
        let player = |userid| PresencePlayer {
            guid: Some(PositiveCounter(1)),
            userid: id(userid),
            prefab: id("wilson"),
            loaded: None,
            is_ghost: false,
        };
        let presence = EventBody::ServerPresence(PresenceData {
            paused: Some(false),
            clients: vec![id("KU_both"), id("KU_client")],
            players: vec![player("KU_both"), player("KU_player")],
            world: PresenceWorld {
                season: None,
                phase: None,
                moonphase: None,
                nightmarephase: None,
                israining: None,
                issnowing: None,
                isacidraining: None,
                islunarhailing: None,
                lunar_rifts_enabled: None,
                shadow_rifts_enabled: None,
            },
            reason: PresenceReason::Periodic,
        });
        assert_eq!(
            participant_fields(presence.name()),
            ["clients[]", "players[].userid"]
        );
        assert!(presence.has_participant("KU_client"));
        assert!(presence.has_participant("KU_player"));
        assert!(!presence.has_participant("KU_"));
        assert!(!presence.has_participant("wilson"));
    }
}
