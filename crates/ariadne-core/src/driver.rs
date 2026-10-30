use thiserror::Error;
use tokio::runtime::Handle;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::command::{Command, Outcome};
use crate::event::{Event, Snapshot};
use crate::jobs::TaskCompletion;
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
        reply: oneshot::Sender<Outcome>,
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
    pub async fn execute(&self, command: Command) -> Result<Outcome, DriverError> {
        let (tx, rx) = oneshot::channel::<Outcome>();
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
        let (report_tx, report_rx) = mpsc::channel::<TaskCompletion>(REQUEST_CHANNEL_CAP);
        let stopped = CancellationToken::new();
        let join = runtime.spawn(run_loop(
            ModManager::new(report_tx),
            request_rx,
            report_rx,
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

    pub async fn execute(&self, command: Command) -> Result<Outcome, DriverError> {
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
    mut tasks: mpsc::Receiver<TaskCompletion>,
    events: broadcast::Sender<Event>,
    stopped: CancellationToken,
) {
    loop {
        tokio::select! {
            request = requests.recv() => {
                match request {
                    None => break,
                    Some(DriverRequest::Execute { command, reply }) => {
                        let is_shutdown = matches!(command, Command::Shutdown);
                        let (outcome, produced) = core.execute(command).await;
                        for event in produced.iter() {
                            let _ = events.send(event.clone());
                        }
                        let _ = reply.send(outcome);
                        if is_shutdown {
                            break;
                        }
                    }
                    Some(DriverRequest::Snapshot { reply }) => {
                        let _ = reply.send(core.snapshot());
                    }
                }
            },
            Some(done) = tasks.recv() => {
                let produced = core.handle_task_completion(done).await;
                for event in &produced {
                    let _ = events.send(event.clone());
                }
            }
        }
    }

    stopped.cancel();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::mock_keyring;
    use tokio::runtime::Handle;

    fn driver() -> Driver {
        mock_keyring();
        Driver::spawn(&Handle::current())
    }

    #[tokio::test]
    async fn execute_ping_returns_pong_receipt() {
        let handle = driver();
        let outcome = handle.execute(Command::Ping).await.unwrap();
        assert_eq!(outcome, Outcome::Pong);
        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn ping_emits_no_broadcast() {
        let handle = driver();
        let mut a = handle.events();
        let mut b = handle.events();

        handle.execute(Command::Ping).await.unwrap();

        let grace = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(grace, a.recv()).await.is_err());
        assert!(tokio::time::timeout(grace, b.recv()).await.is_err());
        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn subscribe_returns_snapshot() {
        let handle = driver();

        let (snapshot, _events) = handle.subscribe().await.unwrap();
        assert_eq!(snapshot, Snapshot::default());

        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }

    #[tokio::test]
    async fn shutdown_stops_the_driver() {
        let handle = driver();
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
        let handle = driver();
        let stopped = handle.stopped();
        drop(handle);
        stopped.cancelled().await;
    }

    #[tokio::test]
    async fn conduit_clone_shares_the_same_driver() {
        let handle = driver();
        let conduit = handle.conduit();
        let mut events = conduit.events();

        let outcome = conduit.execute(Command::Ping).await.unwrap();
        assert_eq!(outcome, Outcome::Pong);

        let grace = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(grace, events.recv()).await.is_err());

        handle.execute(Command::Shutdown).await.unwrap();
        handle.join().await;
    }
}
