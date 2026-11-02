use camino::Utf8PathBuf;
use hex::FromHexError;
use md5::{Digest, Md5, digest::DynDigest};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use std::time::SystemTime;
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HashAlgorithm {
    Md5,
    Sha256,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DownloadId(Uuid);

impl DownloadId {
    pub fn new() -> Self {
        DownloadId(Uuid::new_v4())
    }
}

impl Default for DownloadId {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Checksum {
    pub expected: Vec<u8>,
    pub func: HashAlgorithm,
}

impl Checksum {
    pub fn new(data: &str, func: HashAlgorithm) -> Result<Self, FromHexError> {
        Ok(Checksum {
            expected: hex::decode(data)?,
            func,
        })
    }
    pub fn digest(&self) -> Box<dyn DynDigest + Send> {
        match self.func {
            HashAlgorithm::Md5 => Box::new(Md5::new()),
            HashAlgorithm::Sha256 => Box::new(Sha256::new()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRequest {
    pub id: DownloadId,
    pub name: String,
    pub source: Url,
    pub dest: Utf8PathBuf,
    pub queued: SystemTime,
    pub checksum: Option<Checksum>,
}

impl DownloadRequest {
    pub fn new(name: String, source: Url, dest: Utf8PathBuf) -> Self {
        DownloadRequest {
            id: DownloadId::new(),
            name,
            source,
            dest,
            queued: SystemTime::now(),
            checksum: None,
        }
    }
    pub fn new_with_checksum(
        name: String,
        source: Url,
        dest: Utf8PathBuf,
        checksum: &str,
        hash: HashAlgorithm,
    ) -> Result<Self, FromHexError> {
        Ok(DownloadRequest {
            id: DownloadId::new(),
            name,
            source,
            dest,
            queued: SystemTime::now(),
            checksum: Some(Checksum::new(checksum, hash)?),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Status {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed,
    IntegrityMismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub id: DownloadId,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub bps: f64,
    pub status: Status,
}

impl DownloadProgress {
    pub fn new(id: DownloadId) -> Self {
        DownloadProgress {
            id,
            received_bytes: 0,
            total_bytes: 0,
            bps: 0.0,
            status: Status::Queued,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Download {
    pub request: DownloadRequest,
    pub received_bytes: u64,
    pub total_bytes: u64,
    pub bps: f64,
    pub started: SystemTime,
    pub finished: Option<SystemTime>,
    pub status: Status,
    pub error: Option<String>,
}

impl Download {
    pub fn new(request: DownloadRequest) -> Self {
        Download {
            request,
            received_bytes: 0,
            total_bytes: 0,
            bps: 0.0,
            started: SystemTime::now(),
            finished: None,
            status: Status::Queued,
            error: None,
        }
    }

    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress {
            id: self.request.id,
            received_bytes: self.received_bytes,
            total_bytes: self.total_bytes,
            bps: self.bps,
            status: self.status,
        }
    }
}

#[derive(Debug, Error)]
pub enum DownloadArtifactError {
    #[error("checksum mismatched, download likely corrupt or tampered")]
    BadIntegrity,
    #[error("download incomplete")]
    Incomplete,
    #[error("download was cancelled")]
    Cancelled,
    #[error("download failed")]
    Failed,
}

impl Download {
    pub fn to_artifact(self) -> Result<Artifact, DownloadArtifactError> {
        match self.status {
            Status::Failed => Err(DownloadArtifactError::Failed),
            Status::Cancelled => Err(DownloadArtifactError::Cancelled),
            Status::IntegrityMismatch => Err(DownloadArtifactError::BadIntegrity),
            Status::Running => Err(DownloadArtifactError::Incomplete),
            Status::Queued => Err(DownloadArtifactError::Incomplete),
            Status::Completed => Ok(Artifact {
                source: self.request.source,
                file: self.request.dest,
            }),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Artifact {
    pub source: Url,
    pub file: Utf8PathBuf,
}
