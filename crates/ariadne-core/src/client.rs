use std::time::Duration;

use interprocess::local_socket::{GenericNamespaced, ToNsName, tokio::prelude::*};
use thiserror::Error;
use tokio::time;

use crate::claim::endpoint_name;
use crate::command::{Command, Outcome};
use crate::event::{Event, PROTOCOL_VERSION, Snapshot};
use crate::wire::{self, ClientMessage, Connection, ServerMessage, WireError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SPAWN_TIMEOUT: Duration = Duration::from_secs(10);
const SPAWN_RETRY: Duration = Duration::from_millis(25);

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("wire: {0}")]
    Wire(#[from] WireError),
    #[error("connection timed out")]
    TimedOut,
    #[error("server is gone")]
    ServerGone,
    #[error("namespace too long")]
    NamespaceTooLong,
    #[error("no server answered after spawning the daemon")]
    DaemonUnavailable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    scope: String,
}

impl Client {
    pub fn new(scope: impl Into<String>) -> Self {
        Self {
            scope: scope.into(),
        }
    }

    pub fn scope(&self) -> &str {
        &self.scope
    }

    pub async fn connect(&self) -> Result<Connection<LocalSocketStream>, ClientError> {
        let name = endpoint_name(&self.scope)
            .to_ns_name::<GenericNamespaced>()
            .map_err(|_| ClientError::NamespaceTooLong)?;
        let stream = time::timeout(CONNECT_TIMEOUT, LocalSocketStream::connect(name))
            .await
            .map_err(|_| ClientError::TimedOut)?
            .map_err(|io| ClientError::Wire(WireError::Io(io)))?;
        let mut framed = wire::framed(stream);
        wire::client_handshake(&mut framed, PROTOCOL_VERSION).await?;
        Ok(framed)
    }

    pub async fn execute(&self, command: Command) -> Result<Outcome, ClientError> {
        let mut conn = self.connect().await?;
        wire::send(&mut conn, &ClientMessage::Execute(command)).await?;
        let response: ServerMessage = wire::recv(&mut conn)
            .await?
            .ok_or(ClientError::ServerGone)?;
        let ServerMessage::Ack { outcome } = response else {
            return Err(WireError::Unexpected("Ack").into());
        };
        Ok(outcome)
    }

    pub async fn connect_or_spawn(
        &self,
        spawn: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<Connection<LocalSocketStream>, ClientError> {
        match self.connect().await {
            Ok(conn) => Ok(conn),
            Err(_) => {
                spawn().map_err(|io| ClientError::Wire(WireError::Io(io)))?;
                let deadline = time::Instant::now() + SPAWN_TIMEOUT;
                loop {
                    match self.connect().await {
                        Ok(conn) => return Ok(conn),
                        Err(_) if time::Instant::now() < deadline => {
                            time::sleep(SPAWN_RETRY).await;
                        }
                        Err(_) => return Err(ClientError::DaemonUnavailable),
                    }
                }
            }
        }
    }

    pub async fn execute_or_spawn(
        &self,
        command: Command,
        spawn: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<Outcome, ClientError> {
        match self.execute(command.clone()).await {
            Ok(receipt) => Ok(receipt),
            Err(_) => {
                spawn().map_err(|io| ClientError::Wire(WireError::Io(io)))?;
                let deadline = time::Instant::now() + SPAWN_TIMEOUT;
                loop {
                    match self.execute(command.clone()).await {
                        Ok(receipt) => return Ok(receipt),
                        Err(_) if time::Instant::now() < deadline => {
                            time::sleep(SPAWN_RETRY).await;
                        }
                        Err(_) => return Err(ClientError::DaemonUnavailable),
                    }
                }
            }
        }
    }

    pub async fn snapshot(&self) -> Result<Snapshot, ClientError> {
        let mut conn = self.connect().await?;
        wire::send(&mut conn, &ClientMessage::Subscribe).await?;
        let response: ServerMessage = wire::recv(&mut conn)
            .await?
            .ok_or(ClientError::ServerGone)?;
        let ServerMessage::Snapshot(snapshot) = response else {
            return Err(WireError::Unexpected("Snapshot").into());
        };
        Ok(snapshot)
    }

    pub async fn subscribe(&self) -> Result<(Snapshot, EventStream), ClientError> {
        let mut conn = self.connect().await?;
        wire::send(&mut conn, &ClientMessage::Subscribe).await?;
        let response: ServerMessage = wire::recv(&mut conn)
            .await?
            .ok_or(ClientError::ServerGone)?;
        let ServerMessage::Snapshot(snapshot) = response else {
            return Err(WireError::Unexpected("Snapshot").into());
        };
        Ok((
            snapshot,
            EventStream {
                conn,
                client: self.clone(),
            },
        ))
    }
}

pub struct EventStream {
    conn: Connection<LocalSocketStream>,
    pub client: Client,
}

impl EventStream {
    pub async fn recv(&mut self) -> Result<Event, ClientError> {
        let response: ServerMessage = wire::recv(&mut self.conn)
            .await?
            .ok_or(ClientError::ServerGone)?;
        let ServerMessage::Event(event) = response else {
            return Err(ClientError::Wire(WireError::Unexpected("Event")));
        };
        Ok(event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::serve;
    use camino::Utf8Path;
    use tempfile::tempdir;
    use tokio::runtime::Handle;

    #[tokio::test(flavor = "multi_thread")]
    async fn execute_or_spawn_starts_daemon_when_absent() {
        crate::testutil::mock_keyring();
        let scope = format!("client-spawn-{}", std::process::id());
        let dir = tempdir().unwrap();
        let state_dir = Utf8Path::from_path(dir.path()).unwrap().to_owned();
        let client = Client::new(&scope);
        let handle = Handle::current();

        let receipt = client
            .execute_or_spawn(Command::Ping, {
                let scope = scope.clone();
                let state_dir = state_dir.clone();
                let handle = handle.clone();
                move || {
                    tokio::spawn(async move { serve(&handle, &scope, &state_dir).await });
                    Ok(())
                }
            })
            .await
            .unwrap();

        assert_eq!(receipt, Outcome::Pong);
        client.execute(Command::Shutdown).await.unwrap();
    }
}
