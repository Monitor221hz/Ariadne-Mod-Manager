use std::time::Duration;

use interprocess::local_socket::{GenericNamespaced, ToNsName, tokio::prelude::*};
use thiserror::Error;
use tokio::time;

use crate::claim::endpoint_name;
use crate::command::{Command, Outcome};
use crate::event::{Event, PROTOCOL_VERSION, Snapshot};
use crate::wire::{self, ClientMessage, Connection, ServerMessage, WireError};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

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
        let ServerMessage::Ack { receipt } = response else {
            return Err(WireError::Unexpected("Ack").into());
        };
        Ok(receipt)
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
