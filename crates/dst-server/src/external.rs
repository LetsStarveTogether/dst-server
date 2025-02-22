//! Bounded reads from Klei's build, release, lobby and room services.

use crate::model::{Outcome, Result};
use chrono::NaiveDate;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{collections::BTreeMap, net::Ipv4Addr, time::Duration};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Region {
    #[serde(rename = "us-east-1")]
    UsEast,
    #[serde(rename = "eu-central-1")]
    EuCentral,
    #[serde(rename = "ap-southeast-1")]
    ApSoutheast,
    #[serde(rename = "ap-east-1")]
    ApEast,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Platform {
    Steam,
    #[serde(rename = "PSN")]
    Psn,
    Rail,
    #[serde(rename = "XBone")]
    Xbone,
    Switch,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Player {
    pub name: String,
    pub netid: String,
    /// Custom Mod characters are retained without a closed character enum.
    pub prefab: String,
    pub colour: String,
    pub eventlevel: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Secondary {
    pub id: String,
    pub port: Option<u16>,
    #[serde(rename = "__addr", alias = "addr")]
    pub addr: Option<Ipv4Addr>,
    pub steamid: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lobby {
    #[serde(rename = "__rowId", alias = "row_id")]
    pub row_id: String,
    pub name: String,
    #[serde(rename = "__addr", alias = "addr")]
    pub addr: Ipv4Addr,
    pub port: u16,
    pub host: String,
    pub connected: u32,
    pub maxconnections: u32,
    pub v: u64,
    pub allownewplayers: bool,
    pub clanonly: bool,
    pub clienthosted: bool,
    pub dedicated: bool,
    pub fo: bool,
    pub lanonly: bool,
    pub mods: bool,
    pub password: bool,
    pub pvp: bool,
    pub serverpaused: bool,
    /// Klei's platform bit mask, including any combinations reported upstream.
    pub platform: u32,
    pub session: String,
    pub guid: String,
    pub intent: String,
    pub steamroom: String,
    pub region: Region,
    pub tags: Option<String>,
    pub mode: Option<String>,
    pub season: Option<String>,
    pub steamclanid: Option<String>,
    pub ownernetid: Option<String>,
    pub steamid: Option<String>,
    pub secondaries: Option<BTreeMap<String, Secondary>>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Room {
    #[serde(flatten)]
    pub lobby: Lobby,
    pub tick: u64,
    pub clientmodsoff: bool,
    pub nat: i64,
    pub data: Option<String>,
    pub worldgen: Option<String>,
    pub mods_info: Option<Vec<Value>>,
    #[serde(default, deserialize_with = "deserialize_players")]
    pub players: Vec<Player>,
    pub desc: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionType {
    Release,
    Test,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub number: u64,
    #[serde(rename = "type")]
    pub kind: VersionType,
    pub date: NaiveDate,
    pub url: String,
    pub row_id: Option<u64>,
    pub release_id: Option<u64>,
    pub is_current_release: bool,
    pub is_hotfix: bool,
}

#[derive(Debug, Clone)]
pub struct KleiEndpoints {
    pub builds: String,
    pub versions: String,
    pub regions: String,
    pub lobby: String,
    pub room: String,
}

/// Endpoint overrides are explicit and trusted, including their access to the
/// room token. Redirects and ambient proxy configuration are always disabled.
#[derive(Clone)]
pub struct KleiConfig {
    pub access_token: Option<String>,
    pub endpoints: KleiEndpoints,
    pub request_timeout: Duration,
    pub connect_timeout: Duration,
    pub max_response_bytes: usize,
    pub lobby_concurrency: usize,
    pub room_concurrency: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyQuery {
    pub region: Region,
    pub platform: Platform,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoomQuery {
    pub row_id: String,
    pub region: Region,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult<Q, T> {
    pub query: Q,
    pub result: Outcome<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomDiscovery {
    /// Retained so an unavailable lobby cannot silently hide undiscovered rooms.
    pub lobbies: Vec<QueryResult<LobbyQuery, Vec<Lobby>>>,
    pub rooms: Vec<QueryResult<RoomQuery, Option<Room>>>,
}

pub struct KleiClient {
    client: Client,
    config: KleiConfig,
}

impl KleiClient {
    pub async fn get_versions(&self) -> Result<Vec<Version>> {
        todo!()
    }

    pub fn get_lobbies(
        &self,
        regions: &[Region],
        platforms: &[Platform],
    ) -> impl Future<Output = Vec<QueryResult<LobbyQuery, Vec<Lobby>>>> + Send + '_ {
        todo!()
    }

    pub async fn get_rooms<I: IntoIterator<Item = RoomQuery>>(
        &self,
        rooms: I,
    ) -> Result<Vec<QueryResult<RoomQuery, Option<Room>>>> {
        todo!()
    }
}
