//! Typed, anonymous Steam Web API reads, independent of room and Mod policy.
//!
//! Reuse a [`SteamClient`] to share its connection pool. [`SteamClient::get_published_file_details`]
//! preserves individual Steam failures inside a successful batch.
//!
//! ```no_run
//! use dst_server::{SteamClient, Outcome, steam::PublishedFileId};
//!
//! # async fn example() -> dst_server::Result<()> {
//! let client = SteamClient::new()?;
//! for file in client.get_published_file_details(&[PublishedFileId(2189004162)]).await? {
//!     match file.result {
//!         Outcome::Success { value } => println!("{}: {}", file.id, value.title),
//!         Outcome::Failure { error } => eprintln!("{}: {error}", file.id),
//!     }
//! }
//! # Ok(())
//! # }
//! ```

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    str::FromStr,
    time::{Duration, SystemTime},
};

use chrono::{DateTime, Utc};
use reqwest::{StatusCode, Url, header::RETRY_AFTER, redirect::Policy};
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use serde_json::json;
use tokio::time::Instant;

use crate::model::{self, ErrorCode, Outcome};

const PUBLISHED_FILE_DETAILS: &str =
    "https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/";
const OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_ATTEMPTS: usize = 3;

/// This client's batch bound; larger caller batches must be split explicitly.
pub const MAX_PUBLISHED_FILES: usize = 100;

/// A Workshop item ID. Zero is rejected before sending a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PublishedFileId(#[serde(with = "decimal_u64")] pub u64);

impl fmt::Display for PublishedFileId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for PublishedFileId {
    type Err = std::num::ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

/// A Steam account identifier, retaining all 64 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SteamId(#[serde(with = "decimal_u64")] pub u64);

/// A Steam application identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AppId(pub u32);

/// An opaque content handle, not an ordered version number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct UgcHandle(#[serde(with = "decimal_u64")] pub u64);

/// Steam's EResult value, including codes unknown to this client.
///
/// <https://partner.steamgames.com/doc/api/steam_api#EResult>
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, thiserror::Error)]
#[error("Steam result {0}")]
#[serde(transparent)]
pub struct ResultCode(pub i32);

impl ResultCode {
    pub const OK: Self = Self(1);
    pub const FILE_NOT_FOUND: Self = Self(9);
    pub const ACCESS_DENIED: Self = Self(15);
}

/// Workshop visibility, preserving future values without guessing their meaning.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Visibility(pub u32);

impl Visibility {
    pub const PUBLIC: Self = Self(0);
    pub const FRIENDS_ONLY: Self = Self(1);
    pub const PRIVATE: Self = Self(2);
    pub const UNLISTED: Self = Self(3);
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub tag: String,
}

/// Successful metadata. Missing required fields fail decoding instead of becoming defaults.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedFileDetails {
    pub creator: SteamId,
    pub creator_app_id: AppId,
    pub consumer_app_id: AppId,
    pub filename: String,
    #[serde(with = "decimal_u64")]
    pub file_size: u64,
    /// An empty upstream URL is represented as `None`; URLs are never fetched here.
    #[serde(with = "optional_url")]
    pub file_url: Option<Url>,
    /// Kept verbatim, including native sentinel values; metadata alone does not prove downloadability.
    #[serde(rename = "hcontent_file")]
    pub content_handle: UgcHandle,
    #[serde(with = "optional_url")]
    pub preview_url: Option<Url>,
    #[serde(rename = "hcontent_preview")]
    pub preview_handle: UgcHandle,
    pub title: String,
    pub description: String,
    #[serde(rename = "time_created", with = "chrono::serde::ts_seconds")]
    pub created_at: DateTime<Utc>,
    #[serde(rename = "time_updated", with = "chrono::serde::ts_seconds")]
    pub updated_at: DateTime<Utc>,
    pub visibility: Visibility,
    #[serde(deserialize_with = "deserialize_bool")]
    pub banned: bool,
    pub ban_reason: String,
    pub subscriptions: u64,
    pub favorited: u64,
    pub lifetime_subscriptions: u64,
    pub lifetime_favorited: u64,
    pub views: u64,
    pub tags: Vec<Tag>,
}

/// The ID remains available even when Steam cannot return that item's metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PublishedFile {
    pub id: PublishedFileId,
    /// Steam's EResult, or None for a missing or malformed code.
    pub result_code: Option<ResultCode>,
    pub result: Outcome<PublishedFileDetails>,
}

/// A transport failure category, without URLs or underlying peer messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(rename_all = "snake_case")]
pub(crate) enum TransportError {
    /// The HTTP client or request could not be constructed.
    #[error("client or request configuration failed")]
    Configuration,
    /// A connection could not be established.
    #[error("connection failed")]
    Connection,
    /// The request failed before a response was received.
    #[error("request failed")]
    Request,
    /// Reading or decompressing the response body failed.
    #[error("response body read failed")]
    ResponseBody,
}

/// Request failures expose only typed values and fixed messages, never upstream error text.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("Steam HTTP {0}")]
    Transport(#[source] TransportError),
    #[error("Steam returned HTTP {status}")]
    Http {
        status: StatusCode,
        retry_after: Option<Duration>,
    },
    #[error("Steam request timed out")]
    Timeout,
    #[error("Steam response exceeds {MAX_RESPONSE_BYTES} bytes")]
    ResponseTooLarge,
    #[error("invalid Steam response at line {line}, column {column}")]
    Decode { line: usize, column: usize },
    #[error("Steam reported success with missing or invalid data")]
    InvalidData,
    #[error(
        "Steam item count mismatch: requested {requested}, reported {reported}, received {received}"
    )]
    ItemCountMismatch {
        requested: usize,
        reported: usize,
        received: usize,
    },
    #[error("Steam response is missing requested item {0}")]
    MissingItem(PublishedFileId),
    #[error("{0}")]
    Api(#[source] ResultCode),
}

impl Error {
    fn transport(error: reqwest::Error) -> Self {
        if error.is_timeout() {
            return Self::Timeout;
        }
        Self::Transport(if error.is_builder() {
            TransportError::Configuration
        } else if error.is_connect() {
            TransportError::Connection
        } else if error.is_body() || error.is_decode() {
            // reqwest also classifies truncated response streams as decode errors.
            TransportError::ResponseBody
        } else {
            TransportError::Request
        })
    }

    fn retryable(&self) -> bool {
        match self {
            Self::Timeout => true,
            Self::Transport(error) => *error != TransportError::Configuration,
            Self::Http { status, .. } => {
                matches!(status.as_u16(), 408 | 429 | 500 | 502 | 503 | 504)
            }
            _ => false,
        }
    }
}

impl From<Error> for model::Error {
    fn from(error: Error) -> Self {
        let message = error.to_string();
        match error {
            Error::Transport(TransportError::Configuration) => Self::invalid("steam", message),
            Error::Transport(category) => {
                Self::new(ErrorCode::Transport, message).with_details(json!({"category": category}))
            }
            Error::Http {
                status,
                retry_after,
            } => Self::new(ErrorCode::Transport, message).with_details(json!({
                "status": status.as_u16(),
                "retry_after": retry_after.map(|delay| delay.as_secs_f64()),
            })),
            Error::Timeout => Self::new(ErrorCode::Timeout, message),
            Error::ResponseTooLarge => Self::new(ErrorCode::Overflow, message),
            Error::Decode { line, column } => Self::new(ErrorCode::Protocol, message)
                .with_details(json!({"line": line, "column": column})),
            Error::InvalidData => Self::new(ErrorCode::Protocol, message)
                .with_details(json!({"result_code": ResultCode::OK})),
            Error::ItemCountMismatch {
                requested,
                reported,
                received,
            } => Self::new(ErrorCode::Protocol, message).with_details(
                json!({"requested": requested, "reported": reported, "received": received}),
            ),
            Error::MissingItem(id) => {
                Self::new(ErrorCode::Protocol, message).with_details(json!({"id": id.0}))
            }
            Error::Api(code) => {
                let kind = if code == ResultCode::FILE_NOT_FOUND {
                    ErrorCode::NotFound
                } else {
                    ErrorCode::Unknown
                };
                Self::new(kind, message).with_details(json!({"result_code": code}))
            }
        }
    }
}

/// Trusted endpoint, proxy and time budgets for a reusable client.
#[derive(Clone)]
pub struct SteamConfig {
    pub endpoint: String,
    pub proxy: Option<String>,
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub timeout: Duration,
}

impl Default for SteamConfig {
    fn default() -> Self {
        Self {
            endpoint: PUBLISHED_FILE_DETAILS.into(),
            proxy: None,
            connect_timeout: Duration::from_secs(3),
            request_timeout: REQUEST_TIMEOUT,
            timeout: OPERATION_TIMEOUT,
        }
    }
}

/// Omitted values inherit the client's time budgets. Both limits must be positive.
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryOptions {
    /// Total budget including retries, response bodies and decoding.
    pub timeout: Option<Duration>,
    /// Maximum duration of one HTTP attempt.
    pub request_timeout: Option<Duration>,
}

fn deadline(field: &str, timeout: Duration) -> crate::Result<Instant> {
    Instant::now()
        .checked_add(timeout)
        .filter(|_| !timeout.is_zero())
        .ok_or_else(|| {
            model::Error::invalid(field, "Steam timeout must be positive and representable")
        })
}

/// An anonymous client with a shared connection pool and bounded requests.
#[derive(Clone)]
pub struct SteamClient {
    http: reqwest::Client,
    endpoint: String,
    timeout: Duration,
    request_timeout: Duration,
}

impl fmt::Debug for SteamClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SteamClient")
            .field("timeout", &self.timeout)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

impl SteamClient {
    pub fn new() -> crate::Result<Self> {
        Self::new_with(SteamConfig::default())
    }

    /// An explicit proxy overrides the HTTP client's defaults.
    pub fn new_with(config: SteamConfig) -> crate::Result<Self> {
        crate::http_endpoint(&config.endpoint)?;
        deadline("connect_timeout", config.connect_timeout)?;
        deadline("request_timeout", config.request_timeout)?;
        deadline("timeout", config.timeout)?;
        Self::build(reqwest::Client::builder(), config).map_err(Into::into)
    }

    pub(crate) fn with_explicit_proxy(proxy: Option<&str>) -> Result<Self, Error> {
        Self::build(
            reqwest::Client::builder().no_proxy(),
            SteamConfig {
                proxy: proxy.map(str::to_owned),
                ..SteamConfig::default()
            },
        )
    }

    fn build(http: reqwest::ClientBuilder, config: SteamConfig) -> Result<Self, Error> {
        let mut http = http
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .connect_timeout(config.connect_timeout)
            .user_agent(concat!("dst-server/", env!("CARGO_PKG_VERSION")));
        if let Some(proxy) = config.proxy {
            http = http.proxy(reqwest::Proxy::all(proxy).map_err(Error::transport)?);
        }
        Ok(Self {
            http: http.build().map_err(Error::transport)?,
            endpoint: config.endpoint,
            timeout: config.timeout,
            request_timeout: config.request_timeout,
        })
    }

    /// Query up to [`MAX_PUBLISHED_FILES`] IDs without a Steam token.
    ///
    /// Results follow request order, including explicitly repeated IDs.
    /// Missing, extra or mismatched IDs fail the batch. Invalid metadata fails only its item.
    /// Item failures remain in [`PublishedFile::result`].
    ///
    /// This read-only POST retries temporary transport and HTTP failures at most twice,
    /// honors `Retry-After` within the call, and defaults to a 30 second budget.
    /// Synchronous decoding runs to completion. A late result is reported as a timeout.
    ///
    /// <https://partner.steamgames.com/doc/webapi/ISteamRemoteStorage#GetPublishedFileDetails>
    pub async fn get_published_file_details(
        &self,
        ids: &[PublishedFileId],
    ) -> crate::Result<Vec<PublishedFile>> {
        self.get_published_file_details_with(ids, QueryOptions::default())
            .await
    }

    /// Query Workshop metadata with per-call time budgets.
    pub async fn get_published_file_details_with(
        &self,
        ids: &[PublishedFileId],
        options: QueryOptions,
    ) -> crate::Result<Vec<PublishedFile>> {
        if !(1..=MAX_PUBLISHED_FILES).contains(&ids.len()) {
            return Err(model::Error::invalid(
                "ids",
                format!("expected 1 to {MAX_PUBLISHED_FILES} published file IDs"),
            ));
        }
        if ids.contains(&PublishedFileId(0)) {
            return Err(model::Error::invalid(
                "ids",
                "published file IDs must be positive",
            ));
        }
        let request_timeout = options.request_timeout.unwrap_or(self.request_timeout);
        deadline("request_timeout", request_timeout)?;
        let deadline = deadline("timeout", options.timeout.unwrap_or(self.timeout))?;
        let mut params = vec![("itemcount".to_owned(), ids.len().to_string())];
        params.extend(
            ids.iter()
                .enumerate()
                .map(|(index, id)| (format!("publishedfileids[{index}]"), id.to_string())),
        );
        let result = tokio::time::timeout_at(deadline, async {
            for attempt in 0..MAX_ATTEMPTS {
                let error = match self.request(&params, request_timeout).await {
                    Ok(bytes) => return decode(&bytes, ids),
                    Err(error) => error,
                };
                if !error.retryable() || attempt + 1 == MAX_ATTEMPTS {
                    return Err(error);
                }
                let retry_after = match error {
                    Error::Http { retry_after, .. } => retry_after,
                    _ => None,
                };
                let delay = retry_after.unwrap_or(Duration::from_millis(250 << attempt));
                if delay >= deadline.saturating_duration_since(Instant::now()) {
                    return Err(error);
                }
                tokio::time::sleep(delay).await;
            }
            unreachable!("the final attempt always returns")
        })
        .await;
        match result {
            Ok(result) if Instant::now() < deadline => result.map_err(Into::into),
            _ => Err(Error::Timeout.into()),
        }
    }

    async fn request(
        &self,
        params: &[(String, String)],
        timeout: Duration,
    ) -> Result<Vec<u8>, Error> {
        let response = self
            .http
            .post(&self.endpoint)
            .timeout(timeout)
            .form(params)
            .send()
            .await
            .map_err(Error::transport)?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = response.headers().get(RETRY_AFTER).and_then(|value| {
                let value = value.to_str().ok()?.trim();
                if let Ok(seconds) = value.parse::<u64>() {
                    return Some(Duration::from_secs(seconds));
                }
                httpdate::parse_http_date(value)
                    .ok()
                    .map(|date| date.duration_since(SystemTime::now()).unwrap_or_default())
            });
            return Err(Error::Http {
                status,
                retry_after,
            });
        }
        crate::read_http_body(response, MAX_RESPONSE_BYTES, Error::transport, || {
            Error::ResponseTooLarge
        })
        .await
    }
}

#[derive(Deserialize)]
struct Envelope {
    response: ApiResult<Batch>,
}

#[derive(Deserialize)]
struct Batch {
    resultcount: usize,
    publishedfiledetails: Vec<FileResponse>,
}

#[derive(Deserialize)]
struct FileResponse {
    #[serde(rename = "publishedfileid")]
    id: PublishedFileId,
    #[serde(flatten)]
    result: Option<ApiResult<PublishedFileDetails>>,
}

// Read the discriminator separately so invalid metadata cannot erase a known item ID.
#[derive(Deserialize)]
struct ApiResult<T> {
    #[serde(rename = "result")]
    code: ResultCode,
    #[serde(flatten)]
    data: Option<T>,
}

impl<T> ApiResult<T> {
    fn into_result(self) -> Result<T, Error> {
        if self.code == ResultCode::OK {
            self.data.ok_or(Error::InvalidData)
        } else {
            Err(Error::Api(self.code))
        }
    }
}

fn decode(bytes: &[u8], ids: &[PublishedFileId]) -> Result<Vec<PublishedFile>, Error> {
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|error| Error::Decode {
        line: error.line(),
        column: error.column(),
    })?;
    let batch = envelope.response.into_result()?;
    if batch.resultcount != ids.len() || batch.publishedfiledetails.len() != ids.len() {
        return Err(Error::ItemCountMismatch {
            requested: ids.len(),
            reported: batch.resultcount,
            received: batch.publishedfiledetails.len(),
        });
    }
    let mut by_id: HashMap<PublishedFileId, VecDeque<PublishedFile>> = HashMap::new();
    for file in batch.publishedfiledetails {
        let result_code = file.result.as_ref().map(|result| result.code);
        let result = match file.result {
            Some(result) => result.into_result().map_err(model::Error::from),
            None => Err(model::Error::new(
                ErrorCode::Protocol,
                "Steam item has no valid result code",
            )),
        };
        by_id.entry(file.id).or_default().push_back(PublishedFile {
            id: file.id,
            result_code,
            result: result.into(),
        });
    }
    ids.iter()
        .map(|id| {
            by_id
                .get_mut(id)
                .and_then(VecDeque::pop_front)
                .ok_or(Error::MissingItem(*id))
        })
        .collect()
}

mod decimal_u64 {
    use super::*;

    pub fn serialize<S: Serializer>(value: &u64, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Integer {
            Number(u64),
            Decimal(String),
        }
        match Integer::deserialize(deserializer)? {
            Integer::Number(value) => Ok(value),
            Integer::Decimal(value)
                if !value.is_empty() && value.bytes().all(|c| c.is_ascii_digit()) =>
            {
                value
                    .parse()
                    .map_err(|_| de::Error::custom("integer exceeds uint64"))
            }
            _ => Err(de::Error::custom("expected an unsigned decimal integer")),
        }
    }
}

mod optional_url {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Option<Url>, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value.as_ref().map_or("", Url::as_str))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Url>, D::Error> {
        let value = String::deserialize(deserializer)?;
        if value.is_empty() {
            Ok(None)
        } else {
            Url::parse(&value)
                .map(Some)
                .map_err(|_| de::Error::custom("invalid URL"))
        }
    }
}

fn deserialize_bool<'de, D: Deserializer<'de>>(deserializer: D) -> Result<bool, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Boolean {
        Bool(bool),
        Integer(u8),
    }
    match Boolean::deserialize(deserializer)? {
        Boolean::Bool(value) => Ok(value),
        Boolean::Integer(0) => Ok(false),
        Boolean::Integer(1) => Ok(true),
        _ => Err(de::Error::custom("expected a boolean or 0/1")),
    }
}

#[cfg(test)]
pub(crate) mod tests;
