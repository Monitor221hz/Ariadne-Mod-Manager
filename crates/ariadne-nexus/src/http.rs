use std::sync::Arc;
use std::{num::NonZeroU32, str::FromStr};

use governor::{Quota, RateLimiter};
use parking_lot::Mutex;
use reqwest::{Client, RequestBuilder, Response, StatusCode, Url};
use secrecy::{ExposeSecret, SecretString};

use crate::NexusError;

pub(crate) const API_BASE: &str = "https://api.nexusmods.com/v1/";

pub const NEXUS_APP_SLUG: &str = "monitor221hz-ariadne";

static API_BASE_OVERRIDE: Mutex<Option<String>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_api_base_override(base: Option<String>) {
    *API_BASE_OVERRIDE.lock() = base;
}

#[cfg(test)]
pub(crate) static BASE_TEST_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn api_url(path: &str) -> Result<Url, url::ParseError> {
    Url::from_str(match API_BASE_OVERRIDE.lock().as_ref() {
        None => API_BASE,
        Some(b) => b,
    })?
    .join(path)
}

pub(crate) fn authed_get(client: &Client, url: Url, api_key: &SecretString) -> RequestBuilder {
    client
        .get(url)
        .header("apikey", api_key.expose_secret())
        .header("Application-Name", NEXUS_APP_SLUG)
        .header("Application-Version", env!("CARGO_PKG_VERSION"))
}

pub fn success_else_err(status: StatusCode) -> Result<(), NexusError> {
    if status.is_success() {
        Ok(())
    } else {
        match status {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(NexusError::Unauthorized(None)),
            e => Err(NexusError::Status(e)),
        }
    }
}

#[derive(Debug, Clone)]
pub struct NexusHttp {
    client: Client,
    limiter: Arc<governor::DefaultDirectRateLimiter>,
    limits: RateLimits,
}

impl Default for NexusHttp {
    fn default() -> Self {
        NexusHttp::new()
    }
}

impl NexusHttp {
    pub fn new() -> Self {
        NexusHttp::with_client(Client::new())
    }

    pub fn with_client(client: Client) -> Self {
        Self {
            client,
            limiter: RateLimiter::direct(
                Quota::per_second(NonZeroU32::new(15).unwrap())
                    .allow_burst(NonZeroU32::new(30).unwrap()),
            )
            .into(),
            limits: RateLimits::default(),
        }
    }

    pub fn with_quota(client: Client, quota: Quota) -> Self {
        Self {
            client,
            limiter: RateLimiter::direct(quota).into(),
            limits: RateLimits::default(),
        }
    }

    pub fn rate_limits(&self) -> RateLimits {
        self.limits.clone()
    }

    pub(crate) async fn get(
        &self,
        path: &str,
        api_key: &SecretString,
    ) -> Result<Response, NexusError> {
        let url = api_url(path).map_err(|e| NexusError::InvalidUri(e))?;
        let req = authed_get(&self.client, url, api_key);
        self.limiter.until_ready().await;
        match req.send().await {
            Ok(r) => {
                self.limits.update_from_headers(r.headers());
                Ok(r)
            }
            Err(e) => Err(NexusError::Http(e)),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct RateLimits {
    inner: Arc<Mutex<RateLimitsInner>>,
}

#[derive(Debug, Default)]
struct RateLimitsInner {
    daily_limit: Option<u32>,
    daily_remaining: Option<u32>,
    hourly_limit: Option<u32>,
    hourly_remaining: Option<u32>,
}

impl RateLimits {
    pub fn daily_limit(&self) -> Option<u32> {
        self.inner.lock().daily_limit
    }

    pub fn daily_remaining(&self) -> Option<u32> {
        self.inner.lock().daily_remaining
    }

    pub(crate) fn update_from_headers(&self, headers: &reqwest::header::HeaderMap) {
        fn u32_from_header(headers: &reqwest::header::HeaderMap, key: &str) -> Option<u32> {
            headers
                .get(key)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| u32::from_str(s).ok())
        }

        if let Some(daily_limit) = u32_from_header(headers, "x-rl-daily-limit") {
            self.inner.lock().daily_limit = Some(daily_limit);
        }
        if let Some(daily_remaining) = u32_from_header(headers, "x-rl-daily-remaining") {
            self.inner.lock().daily_remaining = Some(daily_remaining);
        }
        if let Some(hourly_limit) = u32_from_header(headers, "x-rl-hourly-limit") {
            self.inner.lock().hourly_limit = Some(hourly_limit);
        }
        if let Some(hourly_remaining) = u32_from_header(headers, "x-rl-hourly-remaining") {
            self.inner.lock().hourly_remaining = Some(hourly_remaining);
        }
    }
}
