//! Native gameplay results. Mods can extend the underlying Lua documents.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{PlayerState, SessionIdentity, StopResult};
use crate::events::coverage::CaptureHealth;

#[derive(Debug, Serialize)]
pub struct RestartResult {
    pub stopped: StopResult,
    pub restart: bool,
}

#[derive(Debug, Serialize)]
pub struct QueuedUpdate {
    pub queued: bool,
    pub restart: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct ConfigChanges {
    pub changed: Vec<PathBuf>,
    pub policy_changed: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Health {
    pub generation: u64,
    pub control_ready: bool,
    pub events_emitted: u64,
    #[serde(flatten)]
    pub capture: CaptureHealth,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Presence {
    pub session_id: String,
    pub observation_epoch: u64,
    pub reliable: bool,
    pub client_count: u64,
    pub player_count: u64,
    pub idle_seconds: f64,
    pub observed_seconds: f64,
    pub day: Option<u64>,
    pub max_players: u64,
    pub outdated_mods: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Runtime {
    pub session_id: String,
    pub snapshot: u64,
    pub shard_id: String,
    pub is_master_shard: bool,
    pub is_cave: bool,
    pub seed: Option<i64>,
    #[serde(default)]
    pub seeded_regeneration: bool,
    pub build_version: String,
    pub save_version: Option<f64>,
    pub generated_on_save_version: Option<f64>,
    pub level_id: String,
    pub branch: String,
    pub app_version: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct ConnectedShard {
    pub id: String,
    pub name: String,
    pub is_current: bool,
    pub ready: bool,
    pub tags: Vec<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Mod {
    pub id: String,
    pub name: String,
    pub version: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Room {
    pub name: String,
    pub description: String,
    pub game_mode: String,
    pub playstyle: Option<String>,
    pub max_players: u64,
    pub player_count: u64,
    pub pvp: bool,
    pub is_paused: bool,
    pub has_password: bool,
    pub is_dedicated: bool,
    pub is_online: bool,
    pub lan_only: bool,
    pub friends_only: bool,
    pub mods_enabled: bool,
    pub clan_id: Option<String>,
    pub clan_only: bool,
    pub shard_id: String,
    pub is_master_shard: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct World {
    pub age: f64,
    pub cycles: u64,
    pub day: u64,
    pub time: f64,
    pub time_in_phase: Option<f64>,
    pub phase: Option<String>,
    pub is_day: bool,
    pub is_dusk: bool,
    pub is_night: bool,
    pub moon_phase: Option<String>,
    pub is_waxing_moon: bool,
    pub is_full_moon: bool,
    pub is_new_moon: bool,
    pub season: String,
    pub is_spring: Option<bool>,
    pub is_summer: Option<bool>,
    pub is_autumn: Option<bool>,
    pub is_winter: Option<bool>,
    pub elapsed_days_in_season: Option<f64>,
    pub season_progress: Option<f64>,
    pub remaining_days_in_season: Option<f64>,
    pub spring_length: Option<f64>,
    pub summer_length: Option<f64>,
    pub autumn_length: Option<f64>,
    pub winter_length: Option<f64>,
    pub temperature: Option<f64>,
    pub moisture: Option<f64>,
    pub moisture_ceiling: Option<f64>,
    pub precipitation_probability: Option<f64>,
    pub precipitation_rate: Option<f64>,
    pub precipitation: Option<String>,
    pub is_raining: Option<bool>,
    pub is_snowing: Option<bool>,
    pub is_lunar_hailing: Option<bool>,
    pub is_acid_raining: Option<bool>,
    pub is_snow_covered: Option<bool>,
    pub snow_level: Option<f64>,
    pub lunar_hail_level: Option<f64>,
    pub lunar_hail_rate: Option<f64>,
    pub wetness: Option<f64>,
    pub is_wet: Option<bool>,
    pub is_cave: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Position {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Player {
    pub userid: String,
    pub steam_id: Option<String>,
    pub name: Option<String>,
    pub prefab: Option<String>,
    pub admin: Option<bool>,
    pub moderator: Option<bool>,
    pub is_ghost: Option<bool>,
    pub position: Option<Position>,
    pub age: Option<PlayerAge>,
    /// Detailed queries include component and character data when loaded.
    pub vitals: Option<PlayerVitals>,
    pub state: Option<PlayerDetails>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Entity {
    pub prefab: String,
    pub guid: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlayerDetails {
    pub network_score: Option<i64>,
    pub combat_target: Option<Entity>,
    pub weapon: Option<Entity>,
    pub mount: Option<Entity>,
    pub follower_count: u64,
    pub followers: Vec<Entity>,
    pub skill_xp: Option<u64>,
    pub available_skill_points: Option<i64>,
    pub activated_skills: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlayerVitals {
    pub health: Option<Meter>,
    pub hunger: Option<Meter>,
    pub sanity: Option<Meter>,
    pub temperature: Option<Meter>,
    pub moisture: Option<Meter>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Meter {
    pub current: f64,
    pub maximum: f64,
    pub percent: Option<f64>,
    pub is_dead: Option<bool>,
    pub is_invincible: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct PlayerAge {
    pub seconds: f64,
    pub days: f64,
    pub display_days: f64,
}

#[derive(Debug, Serialize)]
pub struct PlayerLocation {
    pub userid: String,
    pub shard: Option<String>,
    pub identity: Option<SessionIdentity>,
    pub state: PlayerState,
    pub player: Option<Player>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Inventory {
    pub userid: String,
    pub items: Vec<Slot<u64>>,
    pub equipment: Vec<Slot<String>>,
    pub active_item: Option<Item>,
    pub overflow: Option<Container>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Container {
    pub prefab: String,
    pub guid: u64,
    pub slots: Vec<Slot<u64>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Slot<T> {
    pub slot: T,
    pub item: Item,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Item {
    pub prefab: String,
    pub guid: u64,
    pub stack_size: u64,
    pub skin: Option<String>,
    pub moisture_percent: Option<f64>,
    pub uses_percent: Option<f64>,
    pub freshness_percent: Option<f64>,
    pub fuel_percent: Option<f64>,
    pub armor_percent: Option<f64>,
    pub charge_percent: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct VoteCommand {
    pub command: String,
    pub command_hash: i64,
    pub requires_target: bool,
    pub options: Vec<String>,
    pub timeout: u64,
    pub minimum_pass_count: u64,
    pub minimum_starter_age: Option<f64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct VoteStatus {
    pub enabled: bool,
    pub current: Option<Vote>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Vote {
    pub command: String,
    pub command_hash: i64,
    pub starter_userid: Option<String>,
    pub target_userid: Option<String>,
    pub countdown: i64,
    pub options: Vec<VoteOption>,
    pub voters: Vec<Voter>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct VoteOption {
    pub description: String,
    pub count: u64,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Voter {
    pub userid: String,
    pub can_vote: bool,
    pub selection: Option<u64>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Evaluation {
    pub output: String,
    pub values: Vec<LuaValue>,
    pub error: Option<LuaError>,
    pub truncated: bool,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LuaValue {
    pub r#type: String,
    pub text: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct LuaError {
    pub kind: String,
    pub message: String,
}
