use crate::claim::{ClaimError, claim, endpoint_name};
use crate::command::Command;
use crate::driver::{Conduit, Driver};
use crate::event::PROTOCOL_VERSION;
use crate::wire::{self, ClientMessage, Connection, ServerMessage};
use camino::Utf8Path;
use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName, tokio::prelude::*};
use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::broadcast::error::RecvError;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("claim: {0}")]
    Claim(#[from] ClaimError),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub struct Server {
    _claimed: crate::claim::Claimed,
    listener: LocalSocketListener,
    handle: Driver,
}

impl Server {
    pub async fn bind(
        runtime: &Handle,
        scope: &str,
        state_dir: &Utf8Path,
    ) -> Result<Self, ServerError> {
        let claimed = claim(scope, state_dir).await?;
        let bind = endpoint_name(scope).to_ns_name::<GenericNamespaced>()?;
        let listener = ListenerOptions::new().name(bind).create_tokio()?;
        Ok(Self {
            _claimed: claimed,
            listener,
            handle: Driver::spawn(runtime),
        })
    }

    pub async fn run(self, runtime: &Handle) -> Result<(), ServerError> {
        let Self {
            listener, handle, ..
        } = self;

        let _ = handle.execute(Command::Reconcile).await;

        let stopped = handle.stopped();
        loop {
            tokio::select! {
                _ = stopped.cancelled() => break,
                stream = listener.accept() => match stream {
                    Ok(stream) => { runtime.spawn(handle_connection(stream, handle.conduit())); }
                    Err(_) => continue,
                },
            }
        }

        handle.join().await;
        Ok(())
    }
}

pub async fn serve(runtime: &Handle, scope: &str, state_dir: &Utf8Path) -> Result<(), ServerError> {
    Server::bind(runtime, scope, state_dir)
        .await?
        .run(runtime)
        .await
}

async fn handle_connection<S>(stream: S, client: Conduit)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    let mut conn = wire::framed(stream);
    if wire::server_handshake(&mut conn, PROTOCOL_VERSION)
        .await
        .is_err()
    {
        return;
    };
    while let Ok(Some(message)) = wire::recv(&mut conn).await {
        match message {
            ClientMessage::Execute(cmd) => {
                let Ok(outcome) = client.execute(cmd).await else {
                    return;
                };
                let _ = wire::send(&mut conn, &ServerMessage::Ack { outcome }).await;
                return;
            }
            ClientMessage::Subscribe => {
                let Ok((snapshot, receiver)) = client.subscribe().await else {
                    return;
                };
                let _ = wire::send(&mut conn, &ServerMessage::Snapshot(snapshot)).await;
                serve_events(conn, receiver).await;
                return;
            }
            ClientMessage::Hello {
                protocol_version: _,
            } => {
                return;
            }
        }
    }
}

async fn serve_events<S>(
    mut conn: Connection<S>,
    mut events: tokio::sync::broadcast::Receiver<crate::event::Event>,
) where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    loop {
        tokio::select! {
            _ = wire::recv::<_, ClientMessage>(&mut conn) => { return; },
                ev = events.recv() => match ev {
                    Ok(event) => {
                        if wire::send(&mut conn, &ServerMessage::Event(event)).await.is_err() {
                            return;
                        }
                    }
                    Err(RecvError::Lagged(_)) => {  },
                    Err(RecvError::Closed) => return,
                }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::Client;
    use crate::testutil::mock_keyring;
    use tempfile::tempdir;
    use tokio::task::JoinHandle;

    fn unique_scope(test: &str) -> String {
        format!("server-{test}-{}", std::process::id())
    }

    struct TestServer {
        scope: String,
        state_dir: camino::Utf8PathBuf,
        _dir: tempfile::TempDir,
        join: JoinHandle<Result<(), ServerError>>,
    }

    impl TestServer {
        async fn start(test: &str) -> Self {
            mock_keyring();
            let scope = unique_scope(test);
            let dir = tempdir().unwrap();
            let state_dir = Utf8Path::from_path(dir.path()).unwrap().to_owned();
            let handle = Handle::current();
            let server = Server::bind(&handle, &scope, &state_dir).await.unwrap();
            let join = tokio::spawn(async move { server.run(&handle).await });
            TestServer {
                scope,
                state_dir,
                _dir: dir,
                join,
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn ping_over_socket_returns_pong() {
        let server = TestServer::start("ping").await;
        let client = Client::new(&server.scope);

        let outcome = client.execute(Command::Ping).await.unwrap();
        assert_eq!(outcome, crate::command::Outcome::Pong);

        client.execute(Command::Shutdown).await.unwrap();
        server.join.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn subscriber_gets_snapshot_and_no_pong_noise() {
        let server = TestServer::start("subscribe").await;
        let client = Client::new(&server.scope);

        let (snapshot, mut events) = client.subscribe().await.unwrap();
        assert_eq!(snapshot, crate::event::Snapshot::default());

        let other = Client::new(&server.scope);
        other.execute(Command::Ping).await.unwrap();

        let grace = std::time::Duration::from_millis(100);
        assert!(tokio::time::timeout(grace, events.recv()).await.is_err());

        other.execute(Command::Shutdown).await.unwrap();
        server.join.await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_command_stops_server() {
        let server = TestServer::start("shutdown").await;
        let client = Client::new(&server.scope);

        client.execute(Command::Shutdown).await.unwrap();
        server.join.await.unwrap().unwrap();

        assert!(client.connect().await.is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn takeover_transfers_ownership_to_new_server() {
        let first = TestServer::start("takeover").await;
        let client = Client::new(&first.scope);
        client.execute(Command::Ping).await.unwrap();

        let state_dir = first.state_dir.clone();
        let scope = first.scope.clone();
        let handle = Handle::current();
        let second = Server::bind(&handle, &scope, &state_dir).await.unwrap();
        let second_join = tokio::spawn(async move { second.run(&handle).await });

        first.join.await.unwrap().unwrap();

        let outcome = client.execute(Command::Ping).await.unwrap();
        assert_eq!(outcome, crate::command::Outcome::Pong);

        client.execute(Command::Shutdown).await.unwrap();
        second_join.await.unwrap().unwrap();
    }
}
