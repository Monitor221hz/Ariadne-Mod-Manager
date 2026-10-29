use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use crate::command::{Command, Outcome};
use crate::event::{Event, Snapshot};

#[derive(Debug, Error)]
pub enum WireError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("expected {0} on the wire")]
    Unexpected(&'static str),
    #[error("protocol rejected, server speaks version {server_version}")]
    Rejected { server_version: u32 },
    #[error("connection closed")]
    Eof,
}

pub type Connection<S> = Framed<S, LengthDelimitedCodec>;

pub fn framed<S>(stream: S) -> Connection<S>
where
    S: AsyncRead + AsyncWrite,
{
    Framed::new(stream, LengthDelimitedCodec::new()) // default max frame size 8 MiB
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMessage {
    Hello { protocol_version: u32 },
    Execute(Command),
    Subscribe,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ServerMessage {
    HelloAck { server_version: u32, accepted: bool },
    Ack { receipt: Outcome },
    Snapshot(Snapshot),
    Event(Event),
}

// consider bitcode if frames get big chungus enough for lag
pub fn encode<T: Serialize>(message: &T) -> Result<Bytes, WireError> {
    Ok(Bytes::from(serde_json::to_vec(message)?))
}

pub fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, WireError> {
    Ok(serde_json::from_slice(frame)?)
}

pub async fn send<S, T>(conn: &mut Connection<S>, message: &T) -> Result<(), WireError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: Serialize,
{
    conn.send(encode(message)?).await?;
    Ok(())
}

pub async fn recv<S, T>(conn: &mut Connection<S>) -> Result<Option<T>, WireError>
where
    S: AsyncRead + AsyncWrite + Unpin,
    T: DeserializeOwned,
{
    match conn.next().await {
        None => Ok(None),
        Some(Err(io)) => Err(WireError::Io(io)),
        Some(Ok(frame)) => decode::<T>(&frame).map(Some),
    }
}

pub async fn client_handshake<S>(
    conn: &mut Connection<S>,
    protocol_version: u32,
) -> Result<u32, WireError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let hello = ClientMessage::Hello { protocol_version };
    send(conn, &hello).await?;
    let response: ServerMessage = recv(conn).await?.ok_or(WireError::Eof)?;
    let ServerMessage::HelloAck {
        server_version,
        accepted,
    } = response
    else {
        return Err(WireError::Unexpected("HelloAck"));
    };
    if accepted {
        Ok(server_version)
    } else {
        Err(WireError::Rejected { server_version })
    }
}

pub async fn server_handshake<S>(
    conn: &mut Connection<S>,
    protocol_version: u32,
) -> Result<(), WireError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let response: ClientMessage = recv(conn).await?.ok_or(WireError::Eof)?;
    let ClientMessage::Hello {
        protocol_version: client_version,
    } = response
    else {
        return Err(WireError::Unexpected("Hello"));
    };
    let accepted = protocol_version == client_version;
    let ack = ServerMessage::HelloAck {
        server_version: protocol_version,
        accepted,
    };
    send(conn, &ack).await?;
    if accepted {
        Ok(())
    } else {
        Err(WireError::Rejected {
            server_version: protocol_version,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::PROTOCOL_VERSION;

    #[tokio::test]
    async fn messages_round_trip_through_framed_duplex() {
        let (a, b) = tokio::io::duplex(4096);
        let mut a = framed(a);
        let mut b = framed(b);

        send(&mut a, &ClientMessage::Execute(Command::Ping))
            .await
            .unwrap();
        let got: ClientMessage = recv(&mut b).await.unwrap().unwrap();
        assert_eq!(got, ClientMessage::Execute(Command::Ping));

        send(
            &mut b,
            &ServerMessage::Event(Event::Snapshot(Snapshot::default())),
        )
        .await
        .unwrap();
        let got: ServerMessage = recv(&mut a).await.unwrap().unwrap();
        assert_eq!(
            got,
            ServerMessage::Event(Event::Snapshot(Snapshot::default()))
        );
    }

    #[tokio::test]
    async fn handshake_accepts_matching_version() {
        let (a, b) = tokio::io::duplex(4096);
        let mut a = framed(a);
        let mut b = framed(b);

        let client = tokio::spawn(async move { client_handshake(&mut a, PROTOCOL_VERSION).await });
        let server = tokio::spawn(async move { server_handshake(&mut b, PROTOCOL_VERSION).await });

        assert_eq!(client.await.unwrap().unwrap(), PROTOCOL_VERSION);
        server.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn handshake_rejects_mismatched_version() {
        let (a, b) = tokio::io::duplex(4096);
        let mut a = framed(a);
        let mut b = framed(b);

        let client = tokio::spawn(async move { client_handshake(&mut a, PROTOCOL_VERSION).await });
        let server =
            tokio::spawn(async move { server_handshake(&mut b, PROTOCOL_VERSION + 99).await });

        assert!(matches!(
            client.await.unwrap(),
            Err(WireError::Rejected {
                server_version
            }) if server_version == PROTOCOL_VERSION + 99
        ));
        assert!(matches!(
            server.await.unwrap(),
            Err(WireError::Rejected { .. })
        ));
    }
}
