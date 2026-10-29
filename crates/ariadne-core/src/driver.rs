use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::command::Command;
use crate::event::{Event, Snapshot};
use crate::manager::ModManager;

const EVENT_CHANNEL_CAP: usize = 256;
const REQUEST_CHANNEL_CAP: usize = 64;

#[derive(Debug, Error)]
pub enum DriverError {
    #[error("driver is gone")]
    ChannelClosed,
}

enum DriverRequest {
    Execute {
        command: Command,
        reply: oneshot::Sender<Vec<Event>>,
    },
    Snapshot {
        reply: oneshot::Sender<Snapshot>,
    },
}

// bit of a weird name, but Handle collides too often with tokio
#[derive(Clone)]
pub struct Conduit {
    requests: mpsc::Sender<DriverRequest>,
    events: broadcast::Sender<Event>,
    stopped: CancellationToken,
}

impl Conduit {
    pub async fn execute(&self, command: Command) -> Result<Vec<Event>, DriverError> {
        let (tx, rx) = oneshot::channel::<Vec<Event>>();
        self.requests
            .send(DriverRequest::Execute { command, reply: tx })
            .await
            .map_err(|_| DriverError::ChannelClosed)?;
        rx.await.map_err(|_| DriverError::ChannelClosed)
    }

    pub async fn subscribe(&self) -> Result<(Snapshot, broadcast::Receiver<Event>), DriverError> {
        let events = self.events.subscribe();
        let (tx, rx) = oneshot::channel::<Snapshot>();
        self.requests
            .send(DriverRequest::Snapshot { reply: tx })
            .await
            .map_err(|_| DriverError::ChannelClosed)?;
        let snapshot = rx.await.map_err(|_| DriverError::ChannelClosed)?;
        Ok((snapshot, events))
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub fn stopped(&self) -> CancellationToken {
        self.stopped.clone()
    }
}

pub struct Driver {
    conduit: Conduit,
    join: JoinHandle<()>,
}

impl Driver {
    pub fn spawn(runtime: &Handle) -> Self {
        let (request_tx, request_rx) = mpsc::channel::<DriverRequest>(REQUEST_CHANNEL_CAP);
        let (event_tx, _) = broadcast::channel::<Event>(EVENT_CHANNEL_CAP);
        let stopped = CancellationToken::new();
        let join = runtime.spawn(run_loop(
            ModManager::new(),
            request_rx,
            event_tx.clone(),
            stopped.clone(),
        ));
        Self {
            conduit: Conduit {
                requests: request_tx,
                events: event_tx,
                stopped,
            },
            join,
        }
    }

    pub fn conduit(&self) -> Conduit {
        self.conduit.clone()
    }

    pub async fn execute(&self, command: Command) -> Result<Vec<Event>, DriverError> {
        self.conduit.execute(command).await
    }

    pub async fn subscribe(&self) -> Result<(Snapshot, broadcast::Receiver<Event>), DriverError> {
        self.conduit.subscribe().await
    }

    pub fn events(&self) -> broadcast::Receiver<Event> {
        self.conduit.events()
    }

    pub fn stopped(&self) -> CancellationToken {
        self.conduit.stopped()
    }

    pub async fn join(self) {
        let _ = self.join.await;
    }
}

async fn run_loop(
    mut core: ModManager,
    mut requests: mpsc::Receiver<DriverRequest>,
    events: broadcast::Sender<Event>,
    stopped: CancellationToken,
) {
    while let Some(request) = requests.recv().await {
        match request {
            DriverRequest::Execute { command, reply } => {
                let is_shutdown = matches!(command, Command::Shutdown);
                let produced = core.execute(command).await;
                for event in produced.iter() {
                    let _ = events.send(event.clone());
                }
                let _ = reply.send(produced);
                if is_shutdown {
                    break;
                }
            }
            DriverRequest::Snapshot { reply } => {
                let _ = reply.send(core.snapshot());
            }
        }
    }

    stopped.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::runtime::Handle;

    #[tokio::test]
    async fn execute_ping_returns_pong() {
        let handle = Driver::spawn(&Handle::current());
        let events = handle.execute(Command::Ping).await.unwrap();
        assert_eq!(events, vec![Event::Pong]);
        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn broadcast_reaches_all_subscribers() {
        let handle = Driver::spawn(&Handle::current());
        let mut a = handle.events();
        let mut b = handle.events();

        handle.execute(Command::Ping).await.unwrap();

        assert_eq!(a.recv().await.unwrap(), Event::Pong);
        assert_eq!(b.recv().await.unwrap(), Event::Pong);
        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn subscribe_returns_snapshot_then_live_events() {
        let handle = Driver::spawn(&Handle::current());

        let (snapshot, mut events) = handle.subscribe().await.unwrap();
        assert_eq!(snapshot, Snapshot::default());

        handle.execute(Command::Ping).await.unwrap();
        assert_eq!(events.recv().await.unwrap(), Event::Pong);
        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn shutdown_stops_the_driver() {
        let handle = Driver::spawn(&Handle::current());
        let stopped = handle.stopped();

        handle.execute(Command::Shutdown).await.unwrap();
        assert!(matches!(
            handle.execute(Command::Ping).await,
            Err(DriverError::ChannelClosed)
        ));
        stopped.cancelled().await;
        handle.join().await;
    }

    #[tokio::test]
    async fn dropping_handle_ends_loop_without_panic() {
        let handle = Driver::spawn(&Handle::current());
        let stopped = handle.stopped();
        drop(handle);
        stopped.cancelled().await;
    }

    #[tokio::test]
    async fn client_clone_shares_the_same_driver() {
        let handle = Driver::spawn(&Handle::current());
        let client = handle.conduit();
        let mut events = client.events();

        let produced = client.execute(Command::Ping).await.unwrap();
        assert_eq!(produced, vec![Event::Pong]);
        assert_eq!(events.recv().await.unwrap(), Event::Pong);

        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }
}
