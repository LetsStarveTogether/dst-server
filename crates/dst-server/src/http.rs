//! Shared HTTP policy for outbound SDK requests.
use std::{fmt, sync::RwLock, time::Duration};

use crate::{Error, Result};

/// An explicit route overrides environment proxies and their exclusions.
#[derive(Clone)]
pub enum Proxy {
    /// Use HTTP_PROXY, HTTPS_PROXY, ALL_PROXY and NO_PROXY.
    Environment,
    /// Ignore proxy settings for this client.
    Direct,
    /// Send HTTP and HTTPS requests through one HTTP(S) proxy.
    Url(String),
}

impl fmt::Debug for Proxy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Environment => "Environment",
            Self::Direct => "Direct",
            Self::Url(_) => "Url(<redacted>)",
        })
    }
}

impl From<String> for Proxy {
    fn from(value: String) -> Self {
        match value.as_str() {
            "env" => Self::Environment,
            "direct" => Self::Direct,
            _ => Self::Url(value),
        }
    }
}

static DEFAULT_PROXY: RwLock<Proxy> = RwLock::new(Proxy::Environment);

/// Set the default for future Klei and Steam clients and S3 uploads.
/// Existing clients keep their connection pools and routes.
pub fn set_default_proxy(proxy: Proxy) -> Result<()> {
    proxy.validate()?;
    *DEFAULT_PROXY.write().unwrap() = proxy;
    Ok(())
}

impl Proxy {
    pub(crate) fn resolve(proxy: Option<Self>) -> Result<Self> {
        let proxy = proxy.unwrap_or_else(|| DEFAULT_PROXY.read().unwrap().clone());
        proxy.validate()?;
        Ok(proxy)
    }

    fn validate(&self) -> Result<()> {
        if let Self::Url(url) = self {
            validate_proxy_url(url)?;
        }
        Ok(())
    }
}

pub(crate) fn validate_proxy_url(proxy: &str) -> Result<()> {
    let valid = !proxy.is_empty()
        && !proxy.chars().any(char::is_control)
        && reqwest::Url::parse(proxy).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.port().is_none_or(|port| port > 0)
        });
    if !valid {
        return Err(Error::invalid(
            "proxy",
            "proxy must be an HTTP(S) URL with a valid host and port",
        ));
    }
    Ok(())
}

pub(crate) fn client(proxy: Option<Proxy>, connect_timeout: Duration) -> Result<reqwest::Client> {
    let builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(connect_timeout)
        .user_agent(concat!("dst-server/", env!("CARGO_PKG_VERSION")));
    match Proxy::resolve(proxy)? {
        Proxy::Environment => builder,
        Proxy::Direct => builder.no_proxy(),
        Proxy::Url(url) => builder.proxy(
            reqwest::Proxy::all(url).map_err(|_| Error::invalid("proxy", "invalid HTTP proxy"))?,
        ),
    }
    .build()
    .map_err(|_| Error::invalid("http", "failed to configure HTTP client"))
}

pub(crate) fn endpoint(endpoint: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(endpoint)
        .map_err(|_| Error::invalid("endpoint", "endpoint must be an absolute HTTP URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(Error::invalid(
            "endpoint",
            "endpoint must be an HTTP URL without embedded credentials or fragments",
        ));
    }
    Ok(url)
}

pub(crate) async fn read_body<E>(
    mut response: reqwest::Response,
    limit: usize,
    on_transport: impl Fn(reqwest::Error) -> E,
    on_too_large: impl FnOnce() -> E,
) -> std::result::Result<Vec<u8>, E> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(on_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(&on_transport)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(on_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
