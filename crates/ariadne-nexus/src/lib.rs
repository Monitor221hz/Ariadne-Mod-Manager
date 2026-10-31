pub mod account;
pub mod files;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub mod registration;
pub mod resolver;
pub mod sso;

pub mod http;

pub use http::{NexusHttp, RateLimits};

use thiserror::Error;

#[derive(Debug, Error)]
pub enum NexusError {
    #[error("request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("nexus returned status {0}")]
    Status(reqwest::StatusCode),
    #[error("api key rejected")]
    Unauthorized(Option<String>),
    #[error("response body malformed: {0}")]
    Malformed(reqwest::Error),
    #[error("no download links returned")]
    NoLinks,
    #[error("invalid download uri: {0}")]
    InvalidUri(#[from] url::ParseError),
}
