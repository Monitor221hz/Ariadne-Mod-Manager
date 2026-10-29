use std::fs::{File, OpenOptions, TryLockError};
use std::io::Write;
use std::process;
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use thiserror::Error;
use tokio::time;

use crate::Command;
use crate::client::Client;

pub fn endpoint_name(scope: &str) -> String {
    format!("ariadne-core-{scope}")
}

const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(5);
const TAKEOVER_POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Error)]
pub enum ClaimError {
    #[error("another core owns the socket and did not shut down in time")]
    AlreadyRunning,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub struct Claimed {
    _lock: File,
    scope: String,
    dir: Utf8PathBuf,
}

impl Claimed {
    pub fn endpoint_name(&self) -> String {
        endpoint_name(&self.scope)
    }

    pub fn state_dir(&self) -> &Utf8Path {
        &self.dir
    }
}

pub async fn claim(scope: &str, dir: &Utf8Path) -> Result<Claimed, ClaimError> {
    std::fs::create_dir_all(dir)?;
    let mut lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(format!("{dir}/{scope}.lock"))?;

    let acquired = tokio::time::timeout(TAKEOVER_TIMEOUT, async {
        loop {
            match lock.try_lock() {
                Ok(()) => break Ok(()),
                Err(TryLockError::WouldBlock) => {
                    let client = Client::new(scope);
                    match client.execute(Command::Shutdown).await {
                        Ok(_) => loop {
                            time::sleep(TAKEOVER_POLL).await;
                            match lock.try_lock() {
                                Ok(_) => return Ok(()),
                                Err(TryLockError::WouldBlock) => {}
                                Err(TryLockError::Error(e)) => return Err(ClaimError::Io(e)),
                            }
                        },
                        Err(_) => {
                            return Err(ClaimError::AlreadyRunning);
                        }
                    }
                }
                Err(TryLockError::Error(e)) => break Err(ClaimError::Io(e)),
            }
        }
    })
    .await;

    match acquired {
        Ok(Ok(())) => {
            let pid = process::id().to_string().into_bytes();
            lock.set_len(0)?;
            lock.write_all(&pid)?;
        }
        Ok(Err(e)) => return Err(e),
        Err(_timeout) => {
            return Err(ClaimError::AlreadyRunning);
        }
    }
    Ok(Claimed {
        _lock: lock,
        scope: scope.into(),
        dir: dir.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn unique_scope(test: &str) -> String {
        format!("claim-{test}-{}", std::process::id())
    }

    #[tokio::test]
    async fn reclaim_after_drop_succeeds() {
        let dir = tempdir().unwrap();
        let dir = Utf8Path::from_path(dir.path()).unwrap();
        let scope = unique_scope("reclaim");

        let first = claim(&scope, dir).await.unwrap();

        assert!(matches!(
            claim(&scope, dir).await,
            Err(ClaimError::AlreadyRunning)
        ));
        drop(first);

        let second = claim(&scope, dir).await.unwrap();
        drop(second);
    }
}
