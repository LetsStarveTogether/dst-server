//! Bounded reads from Klei's build, release, lobby and room services.

mod progress;
mod search;

pub use progress::*;
pub use search::*;

use std::{collections::BTreeMap, net::Ipv4Addr, str::FromStr, sync::LazyLock, time::Duration};

use chrono::NaiveDate;
use regex::Regex;
use reqwest::{Client, RequestBuilder, redirect::Policy};
use scraper::{Html, Selector};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, IgnoredAny},
};
use serde_json::{Map, Value, json};

use crate::{
    lua,
    model::{Error, ErrorCode, Outcome, Result},
};

macro_rules! lobby_values {
    ($name:ident, $method:ident, { $($variant:ident => $wire:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
        pub enum $name {
            $(#[serde(rename = $wire)] $variant),+
        }

        impl $name {
            pub const ALL: [Self; [$($wire),+].len()] = [$(Self::$variant),+];

            pub const fn $method(self) -> &'static str {
                match self {
                    $(Self::$variant => $wire),+
                }
            }
        }
    };
}

lobby_values!(Region, as_str, {
    UsEast => "us-east-1",
    EuCentral => "eu-central-1",
    ApSoutheast => "ap-southeast-1",
    ApEast => "ap-east-1",
});

impl FromStr for Region {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|region| region.as_str() == value)
            .ok_or_else(|| Error::invalid("region", "unsupported Klei region"))
    }
}

lobby_values!(Platform, lobby_name, {
    Steam => "Steam",
    Psn => "PSN",
    Rail => "Rail",
    Xbone => "XBone",
    Switch => "Switch",
});

impl FromStr for Platform {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|platform| platform.lobby_name().eq_ignore_ascii_case(value))
            .ok_or_else(|| Error::invalid("platform", "unsupported Klei platform"))
    }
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
    #[serde(rename = "__addr")]
    pub addr: Option<Ipv4Addr>,
    pub steamid: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Lobby {
    #[serde(rename = "__rowId", deserialize_with = "deserialize_id")]
    pub row_id: String,
    pub name: String,
    #[serde(rename = "__addr")]
    pub addr: Ipv4Addr,
    pub port: u16,
    #[serde(deserialize_with = "deserialize_id")]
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

impl Lobby {
    pub fn connect_code(&self) -> String {
        format!("c_connect('{}', {})", self.addr, self.port)
    }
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

/// Accept Klei's static Lua player arrays or their already decoded JSON form.
pub fn parse_players(value: Value) -> Result<Vec<Player>> {
    let value = match value {
        Value::Null => return Ok(Vec::new()),
        Value::String(source) => {
            let source = source.trim();
            if source.is_empty() {
                return Ok(Vec::new());
            }
            let source = source
                .strip_prefix("return")
                .filter(|rest| {
                    rest.chars()
                        .next()
                        .is_none_or(|character| !character.is_alphanumeric() && character != '_')
                })
                .unwrap_or(source);
            lua::parse_literal(source).map_err(|_| {
                Error::new(
                    ErrorCode::Protocol,
                    "Klei players must contain static Lua data",
                )
            })?
        }
        value => value,
    };
    if value.as_object().is_some_and(Map::is_empty) {
        return Ok(Vec::new());
    }
    if !value.is_array() {
        return Err(Error::new(
            ErrorCode::Protocol,
            "Klei players must be a literal array",
        ));
    }
    serde_json::from_value(value).map_err(|_| {
        Error::new(
            ErrorCode::Protocol,
            "Klei player does not match the player schema",
        )
    })
}

fn deserialize_players<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Vec<Player>, D::Error> {
    parse_players(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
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

pub fn parse_versions(html: &str) -> Result<Vec<Version>> {
    static ROW: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse("li.cCmsRecord_row").unwrap());
    static LINK: LazyLock<Selector> = LazyLock::new(|| Selector::parse("a.cRelease").unwrap());
    static HEADING: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse("h3.ipsType_sectionHead").unwrap());
    static BADGE: LazyLock<Selector> = LazyLock::new(|| Selector::parse("span.ipsBadge").unwrap());
    static META: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse(".ipsDataItem_meta").unwrap());
    static HOTFIX: LazyLock<Selector> =
        LazyLock::new(|| Selector::parse(".cUpdate_hotfix").unwrap());
    static NUMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[0-9]+|[0-9]{1,3}(?:,[0-9]{3})+)$").unwrap());
    static DATE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:Released\s+)?([0-9]{1,2})/([0-9]{1,2})/(?:20)?([0-9]{2})(?:\.{3})?$")
            .unwrap()
    });
    let parse_number = |text: &str| {
        let text = text.trim();
        if !NUMBER.is_match(text) {
            return None;
        }
        text.replace(',', "").parse().ok()
    };
    let malformed = || {
        Error::new(
            ErrorCode::Protocol,
            "Klei version row is missing or has invalid required fields",
        )
    };
    let document = Html::parse_document(html);
    let mut versions = Vec::new();
    for row in document.select(&ROW) {
        let link = row.select(&LINK).next().ok_or_else(malformed)?;
        let heading = row.select(&HEADING).next().ok_or_else(malformed)?;
        let badge = heading
            .select(&BADGE)
            .next()
            .ok_or_else(malformed)?
            .text()
            .collect::<String>();
        let heading = heading.text().collect::<Vec<_>>().join(" ");
        let number = heading
            .trim()
            .strip_suffix(badge.trim())
            .and_then(parse_number)
            .ok_or_else(malformed)?;
        let meta = row
            .select(&META)
            .next()
            .ok_or_else(malformed)?
            .text()
            .collect::<Vec<_>>()
            .join(" ");
        let date = DATE.captures(meta.trim()).ok_or_else(malformed)?;
        let date = NaiveDate::from_ymd_opt(
            2000 + date[3].parse::<i32>().map_err(|_| malformed())?,
            date[1].parse().map_err(|_| malformed())?,
            date[2].parse().map_err(|_| malformed())?,
        )
        .ok_or_else(malformed)?;
        versions.push(Version {
            number,
            kind: match badge.trim() {
                "Release" => VersionType::Release,
                "Test" => VersionType::Test,
                _ => return Err(malformed()),
            },
            date,
            url: link.value().attr("href").ok_or_else(malformed)?.into(),
            row_id: row.value().attr("data-rowid").and_then(parse_number),
            release_id: link.value().attr("data-releaseid").and_then(parse_number),
            is_current_release: link.value().attr("data-currentrelease").is_some(),
            is_hotfix: row.select(&HOTFIX).next().is_some(),
        });
    }
    if versions.is_empty() {
        return Err(malformed());
    }
    versions.sort_by_key(|version| std::cmp::Reverse((version.date, version.number)));
    Ok(versions)
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct KleiEndpoints {
    pub builds: String,
    pub versions: String,
    pub regions: String,
    pub lobby: String,
    pub room: String,
}

impl Default for KleiEndpoints {
    fn default() -> Self {
        Self {
            builds: "https://s3.amazonaws.com/dstbuilds/builds.json".into(),
            versions: "https://kleiforums.com/game-updates/dst/".into(),
            regions: "https://lobby-v2-cdn.klei.com/regioncapabilities-v2.json".into(),
            lobby: "https://lobby-v2-cdn.klei.com/{region}-{platform}.json.gz".into(),
            room: "https://lobby-v2-{region}.klei.com/lobby/read".into(),
        }
    }
}

/// Endpoint overrides are explicit and trusted, including their access to the
/// room token. Redirects and ambient proxy configuration are always disabled.
#[derive(Clone)]
pub struct KleiConfig {
    pub access_token: Option<String>,
    pub endpoints: KleiEndpoints,
    pub branch: String,
    pub regions: Vec<Region>,
    pub platforms: Vec<Platform>,
    pub timeout: Duration,
    pub connect_timeout: Duration,
    pub max_response_bytes: usize,
    pub lobby_concurrency: usize,
    pub room_concurrency: usize,
}

impl Default for KleiConfig {
    fn default() -> Self {
        Self {
            access_token: None,
            endpoints: KleiEndpoints::default(),
            branch: "release".into(),
            regions: Region::ALL.into(),
            platforms: Platform::ALL.into(),
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            max_response_bytes: 32 * 1024 * 1024,
            lobby_concurrency: 8,
            room_concurrency: 24,
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RequestOptions {
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, Default)]
pub struct VersionOptions {
    pub branch: Option<String>,
    pub timeout: Option<Duration>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BatchOptions {
    pub timeout: Option<Duration>,
    pub concurrency: Option<usize>,
}

/// Omitted selections inherit the client's defaults. Empty selections issue no requests.
#[derive(Debug, Clone, Default)]
pub struct SearchOptions<F = ()> {
    pub filter: F,
    pub regions: Option<Vec<Region>>,
    pub platforms: Option<Vec<Platform>>,
    /// Per HTTP request, including each room detail lookup.
    pub timeout: Option<Duration>,
    /// Overrides both lobby and room concurrency for this operation.
    pub concurrency: Option<usize>,
}

impl<F> SearchOptions<F> {
    fn selections<'a>(&'a self, defaults: &'a KleiConfig) -> (&'a [Region], &'a [Platform]) {
        (
            self.regions.as_deref().unwrap_or(&defaults.regions),
            self.platforms.as_deref().unwrap_or(&defaults.platforms),
        )
    }

    fn batch(&self) -> BatchOptions {
        BatchOptions {
            timeout: self.timeout,
            concurrency: self.concurrency,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LobbyQuery {
    pub region: Region,
    pub platform: Platform,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomQuery {
    #[serde(deserialize_with = "deserialize_id")]
    row_id: String,
    pub region: Region,
}

impl RoomQuery {
    /// Validate the target before it enters a lazily consumed batch.
    pub fn new(row_id: impl Into<String>, region: Region) -> Result<Self> {
        let row_id = row_id.into();
        validate_text("row_id", &row_id)?;
        Ok(Self { row_id, region })
    }

    pub fn row_id(&self) -> &str {
        &self.row_id
    }
}

fn validate_text(field: &str, text: &str) -> Result<()> {
    if !valid_text(text) {
        return Err(Error::invalid(
            field,
            "expected nonblank text without NUL, up to 4096 bytes",
        ));
    }
    Ok(())
}

fn deserialize_id<'de, D: Deserializer<'de>>(input: D) -> std::result::Result<String, D::Error> {
    let id = String::deserialize(input)?;
    validate_text("id", &id).map_err(serde::de::Error::custom)?;
    Ok(id)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryResult<Q, T> {
    pub query: Q,
    pub result: Outcome<T>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoomDiscovery {
    /// Retained so an unavailable lobby cannot silently hide undiscovered rooms.
    pub lobbies: Vec<QueryResult<LobbyQuery, LobbyRows>>,
    pub rooms: Vec<QueryResult<RoomQuery, Option<Room>>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LobbyRows {
    pub rows: Vec<Lobby>,
    /// Number of malformed rows omitted from this response.
    pub invalid: usize,
}

fn valid_text(value: &str) -> bool {
    value.len() <= 4096 && !value.trim().is_empty() && !value.contains('\0')
}

fn checked_timeout(field: &str, timeout: Duration) -> Result<Duration> {
    if timeout.is_zero() || std::time::Instant::now().checked_add(timeout).is_none() {
        return Err(Error::invalid(
            field,
            "HTTP timeout is outside the supported range",
        ));
    }
    Ok(timeout)
}

fn checked_concurrency(value: usize) -> Result<usize> {
    if value == 0 {
        return Err(Error::invalid(
            "concurrency",
            "concurrency must be positive",
        ));
    }
    Ok(value)
}

pub struct KleiClient {
    client: Client,
    config: KleiConfig,
}

impl KleiClient {
    pub fn new() -> Result<Self> {
        Self::new_with(KleiConfig::default())
    }

    pub fn new_with(config: KleiConfig) -> Result<Self> {
        validate_text("branch", &config.branch)?;
        checked_concurrency(config.lobby_concurrency)?;
        checked_concurrency(config.room_concurrency)?;
        checked_timeout("timeout", config.timeout)?;
        checked_timeout("connect_timeout", config.connect_timeout)?;
        if config.max_response_bytes == 0 {
            return Err(Error::invalid(
                "max_response_bytes",
                "response byte limit must be positive",
            ));
        }
        if config
            .access_token
            .as_ref()
            .is_some_and(|token| token.trim().is_empty() || token.len() > 64 * 1024)
        {
            return Err(Error::invalid(
                "access_token",
                "Klei access token is empty or exceeds the size limit",
            ));
        }
        for endpoint in [
            &config.endpoints.builds,
            &config.endpoints.versions,
            &config.endpoints.regions,
            &config.endpoints.lobby,
            &config.endpoints.room,
        ] {
            crate::http_endpoint(
                &endpoint
                    .replace("{region}", Region::UsEast.as_str())
                    .replace("{platform}", Platform::Steam.lobby_name()),
            )?;
        }
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(config.connect_timeout)
            .user_agent(concat!("dst-server/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(http_error)?;
        Ok(Self { client, config })
    }

    fn timeout(&self, timeout: Option<Duration>) -> Result<Duration> {
        checked_timeout("timeout", timeout.unwrap_or(self.config.timeout))
    }

    fn version_options(&self, options: VersionOptions) -> Result<(String, Duration)> {
        let branch = options.branch.unwrap_or_else(|| self.config.branch.clone());
        validate_text("branch", &branch)?;
        Ok((branch, self.timeout(options.timeout)?))
    }

    pub async fn get_latest_build(&self) -> Result<u64> {
        self.get_latest_build_with(VersionOptions::default()).await
    }

    pub async fn get_latest_build_with(&self, options: VersionOptions) -> Result<u64> {
        let (branch, timeout) = self.version_options(options)?;
        self.latest_build(&branch, timeout).await
    }

    async fn latest_build(&self, branch: &str, timeout: Duration) -> Result<u64> {
        let bytes = self.get(&self.config.endpoints.builds, timeout).await?;
        let builds: Map<String, Value> = decode(&bytes, "builds")?;
        let versions = builds
            .get(branch)
            .and_then(Value::as_array)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Protocol,
                    "Klei build response requires an array for the requested branch",
                )
            })?;
        versions
            .iter()
            .filter_map(|version| {
                version.as_u64().or_else(|| {
                    version
                        .as_str()
                        .filter(|value| value.bytes().all(|byte| byte.is_ascii_digit()))?
                        .parse()
                        .ok()
                })
            })
            .max()
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::Protocol,
                    "Klei returned no numeric build for the requested branch",
                )
            })
    }

    pub async fn get_versions(&self) -> Result<Vec<Version>> {
        self.get_versions_with(RequestOptions::default()).await
    }

    pub async fn get_versions_with(&self, options: RequestOptions) -> Result<Vec<Version>> {
        let timeout = self.timeout(options.timeout)?;
        let bytes = self.get(&self.config.endpoints.versions, timeout).await?;
        let html = std::str::from_utf8(&bytes)
            .map_err(|_| Error::new(ErrorCode::Protocol, "Klei version page is not UTF-8"))?;
        parse_versions(html)
    }

    pub async fn get_regions(&self) -> Result<Vec<String>> {
        self.get_regions_with(RequestOptions::default()).await
    }

    pub async fn get_regions_with(&self, options: RequestOptions) -> Result<Vec<String>> {
        // Flattened metadata allows extra keys while requiring named JSON objects.
        #[derive(Deserialize)]
        struct Capabilities {
            #[serde(rename = "LobbyRegions")]
            regions: Vec<LobbyRegion>,
            #[serde(flatten)]
            _metadata: IgnoredAny,
        }
        #[derive(Deserialize)]
        struct LobbyRegion {
            #[serde(rename = "Region")]
            region: String,
            #[serde(flatten)]
            _metadata: IgnoredAny,
        }
        let timeout = self.timeout(options.timeout)?;
        let bytes = self.get(&self.config.endpoints.regions, timeout).await?;
        Ok(decode::<Capabilities>(&bytes, "regions")?
            .regions
            .into_iter()
            .map(|row| row.region)
            .collect())
    }

    /// Omit the platform only when the client has a single configured platform.
    pub async fn get_lobby(
        &self,
        region: Region,
        platform: impl Into<Option<Platform>>,
    ) -> Result<LobbyRows> {
        self.get_lobby_with(region, platform, RequestOptions::default())
            .await
    }

    pub async fn get_lobby_with(
        &self,
        region: Region,
        platform: impl Into<Option<Platform>>,
        options: RequestOptions,
    ) -> Result<LobbyRows> {
        let platform = match (platform.into(), self.config.platforms.as_slice()) {
            (Some(platform), _) => platform,
            (None, [platform]) => *platform,
            _ => return Err(Error::invalid("platform", "select one Klei platform")),
        };
        self.lobby_rows(region, platform, None, self.timeout(options.timeout)?)
            .await
    }

    async fn lobby_rows(
        &self,
        region: Region,
        platform: Platform,
        host: Option<&str>,
        timeout: Duration,
    ) -> Result<LobbyRows> {
        let endpoint = self
            .config
            .endpoints
            .lobby
            .replace("{region}", region.as_str())
            .replace("{platform}", platform.lobby_name());
        let bytes = self.get(&endpoint, timeout).await?;
        let mut rows = decode_rows(&bytes)?;
        if let Some(host) = host {
            // An unreadable host cannot rule out a match.
            rows.retain(|row| {
                row["host"]
                    .as_str()
                    .is_none_or(|owner| !valid_text(owner) || owner == host)
            });
        }
        let total = rows.len();
        let rows: Vec<_> = rows
            .into_iter()
            .filter_map(|row| decode_row::<Lobby>(row, region).ok())
            .collect();
        Ok(LobbyRows {
            invalid: total - rows.len(),
            rows,
        })
    }

    pub async fn get_room(&self, row_id: &str, region: Region) -> Result<Option<Room>> {
        self.get_room_with(row_id, region, RequestOptions::default())
            .await
    }

    pub async fn get_room_with(
        &self,
        row_id: &str,
        region: Region,
        options: RequestOptions,
    ) -> Result<Option<Room>> {
        let token = self.require_token()?;
        validate_text("row_id", row_id)?;
        self.read_room(token, row_id, region, self.timeout(options.timeout)?)
            .await
    }

    async fn read_room(
        &self,
        token: &str,
        row_id: &str,
        region: Region,
        timeout: Duration,
    ) -> Result<Option<Room>> {
        let endpoint = self
            .config
            .endpoints
            .room
            .replace("{region}", region.as_str());
        let payload = json!({"__gameId": "DontStarveTogether", "__token": token, "query": {"__rowId": row_id}});
        let bytes = self
            .read(
                self.client
                    .post(crate::http_endpoint(&endpoint)?)
                    .json(&payload),
                timeout,
            )
            .await?;
        let mut rows = decode_rows(&bytes)?;
        match rows.pop() {
            None => Ok(None),
            Some(row) if rows.is_empty() && row["__rowId"].as_str() == Some(row_id) => {
                decode_row(row, region).map(Some)
            }
            Some(_) => Err(Error::new(
                ErrorCode::Protocol,
                "Klei room response does not match the requested row",
            )),
        }
    }

    /// Each region/platform result remains visible, including a failed request.
    pub async fn get_lobbies(&self) -> Result<Vec<QueryResult<LobbyQuery, LobbyRows>>> {
        self.get_lobbies_with(SearchOptions::default()).await
    }

    pub async fn get_lobbies_with(
        &self,
        options: SearchOptions,
    ) -> Result<Vec<QueryResult<LobbyQuery, LobbyRows>>> {
        let (regions, platforms) = options.selections(&self.config);
        self.lobby_batches(regions, platforms, None, options.batch())
            .await
    }

    async fn lobby_batches(
        &self,
        regions: &[Region],
        platforms: &[Platform],
        host: Option<&str>,
        options: BatchOptions,
    ) -> Result<Vec<QueryResult<LobbyQuery, LobbyRows>>> {
        let timeout = self.timeout(options.timeout)?;
        let concurrency =
            checked_concurrency(options.concurrency.unwrap_or(self.config.lobby_concurrency))?;
        let queries = regions.iter().copied().flat_map(|region| {
            platforms
                .iter()
                .copied()
                .map(move |platform| LobbyQuery { region, platform })
        });
        Ok(crate::batch::collect(
            queries.map(|query| async move {
                QueryResult {
                    query,
                    result: self
                        .lobby_rows(query.region, query.platform, host, timeout)
                        .await
                        .into(),
                }
            }),
            concurrency,
        )
        .await)
    }

    /// Iterators are consumed only as request slots become available. A slow
    /// first room does not prevent later requests from finishing.
    pub async fn get_rooms<I: IntoIterator<Item = RoomQuery>>(
        &self,
        rooms: I,
    ) -> Result<Vec<QueryResult<RoomQuery, Option<Room>>>> {
        self.get_rooms_with(rooms, BatchOptions::default()).await
    }

    pub async fn get_rooms_with<I: IntoIterator<Item = RoomQuery>>(
        &self,
        rooms: I,
        options: BatchOptions,
    ) -> Result<Vec<QueryResult<RoomQuery, Option<Room>>>> {
        let token = self.require_token()?;
        let concurrency =
            checked_concurrency(options.concurrency.unwrap_or(self.config.room_concurrency))?;
        let timeout = self.timeout(options.timeout)?;
        Ok(crate::batch::collect(
            rooms.into_iter().map(|query| async move {
                let result = self
                    .read_room(token, &query.row_id, query.region, timeout)
                    .await
                    .into();
                QueryResult { query, result }
            }),
            concurrency,
        )
        .await)
    }

    pub async fn discover_rooms(&self) -> Result<RoomDiscovery> {
        self.discover_rooms_with(SearchOptions::default()).await
    }

    pub async fn discover_rooms_with(&self, options: SearchOptions) -> Result<RoomDiscovery> {
        self.require_token()?;
        let batch = options.batch();
        let lobbies = self.get_lobbies_with(options).await?;
        let queries: Vec<_> = lobbies
            .iter()
            .flat_map(|result| match &result.result {
                Outcome::Success { value } => value.rows.as_slice(),
                Outcome::Failure { .. } => &[],
            })
            .map(|lobby| RoomQuery {
                row_id: lobby.row_id.clone(),
                region: lobby.region,
            })
            .collect();
        let rooms = self.get_rooms_with(queries, batch).await?;
        Ok(RoomDiscovery { lobbies, rooms })
    }

    fn require_token(&self) -> Result<&str> {
        self.config.access_token.as_deref().ok_or_else(|| {
            Error::invalid(
                "access_token",
                "a Klei access token is required to query room details",
            )
        })
    }

    async fn get(&self, endpoint: &str, timeout: Duration) -> Result<Vec<u8>> {
        self.read(self.client.get(crate::http_endpoint(endpoint)?), timeout)
            .await
    }

    async fn read(&self, request: RequestBuilder, timeout: Duration) -> Result<Vec<u8>> {
        let response = request.timeout(timeout).send().await.map_err(http_error)?;
        if !response.status().is_success() {
            return Err(Error::new(
                ErrorCode::Transport,
                "Klei request returned an unsuccessful HTTP status",
            )
            .with_details(json!({"status": response.status().as_u16()})));
        }
        crate::read_http_body(response, self.config.max_response_bytes, http_error, || {
            Error::new(ErrorCode::Overflow, "Klei response exceeds the byte limit")
        })
        .await
    }
}

fn http_error(error: reqwest::Error) -> Error {
    Error::new(
        if error.is_timeout() {
            ErrorCode::Timeout
        } else {
            ErrorCode::Transport
        },
        format!("Klei HTTP request failed: {}", error.without_url()),
    )
}

fn decode<T: DeserializeOwned>(bytes: &[u8], kind: &str) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|error| {
        Error::new(
            ErrorCode::Protocol,
            format!("Klei {kind} response does not match its schema"),
        )
        .with_details(json!({"line": error.line(), "column": error.column()}))
    })
}

fn decode_rows(bytes: &[u8]) -> Result<Vec<Value>> {
    #[derive(Deserialize)]
    struct Rows {
        #[serde(rename = "GET")]
        rows: Vec<Value>,
        #[serde(flatten)]
        _metadata: IgnoredAny,
    }
    Ok(decode::<Rows>(bytes, "row")?.rows)
}

fn decode_row<T: DeserializeOwned>(mut value: Value, region: Region) -> Result<T> {
    let row = value
        .as_object_mut()
        .ok_or_else(|| Error::new(ErrorCode::Protocol, "Klei row must be an object"))?;
    let row_region = row
        .entry("region")
        .or_insert_with(|| region.as_str().into());
    if row_region.as_str() != Some(region.as_str()) {
        return Err(Error::new(
            ErrorCode::Protocol,
            "Klei row is outside the requested region",
        ));
    }
    serde_json::from_value(value)
        .map_err(|_| Error::new(ErrorCode::Protocol, "Klei row does not match its schema"))
}
