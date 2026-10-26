use std::{
    fs::{self, File, TryLockError},
    io,
    path::PathBuf,
    str,
    time::Duration,
};

use directories::ProjectDirs;

use interprocess::local_socket::{GenericNamespaced, ListenerOptions, ToNsName, tokio::prelude::*};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    runtime::Handle,
    sync::mpsc::{self, Receiver, Sender},
    task::JoinHandle,
    time::timeout,
};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchIntent {
    pub scheme: Box<str>,
    pub link: Box<str>,
}

pub fn parse(arguments: &[String], scheme_by_option: &[(&str, &str)]) -> Option<LaunchIntent> {
    arguments.iter().enumerate().find_map(|(i, argument)| {
        scheme_by_option.iter().find_map(|&(option, scheme)| {
            let value = if argument == option {
                arguments.get(i + 1).map(String::as_str)
            } else {
                argument
                    .strip_prefix(option)
                    .and_then(|rest| rest.strip_prefix('='))
            };
            value
                .filter(|value| !value.trim().is_empty())
                .map(|value| LaunchIntent {
                    scheme: scheme.into(),
                    link: value.into(),
                })
        })
    })
}

fn sanitize(value: &str) -> Option<String> {
    let sanitized: String = value
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_' | '.'))
        .collect();
    if !sanitized.is_empty() {
        Some(sanitized)
    } else {
        None
    }
}

fn resolve_scope(instance_key: &str) -> Option<String> {
    let key = sanitize(instance_key)?;
    let user_name = whoami::username().ok()?;
    let user = sanitize(&user_name)?;
    Some(format!("{key}-{user}"))
}

fn resolve_dir() -> io::Result<PathBuf> {
    let dirs = ProjectDirs::from("", "", "ariadne")
        .ok_or_else(|| io::Error::other("could not determine home directory"))?;

    let dir = dirs.runtime_dir().unwrap_or_else(|| dirs.data_local_dir());
    fs::create_dir_all(dir)?;
    Ok(dir.to_path_buf())
}

fn resolve_lock(scope: &str) -> io::Result<PathBuf> {
    Ok(resolve_dir()?.join(format!("{scope}.lock")))
}

fn endpoint_name(scope: &str) -> String {
    format!("ariadne-{scope}")
}

const ACTIVATE_PAYLOAD: &str = "activate";
const MAX_PAYLOAD_BYTES: usize = 8192;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Payload {
    Activate,
    Link(LaunchIntent),
}

impl Payload {
    pub fn encode(&self) -> String {
        match self {
            Payload::Activate => ACTIVATE_PAYLOAD.to_owned(),
            Payload::Link(intent) => format!("{} {}", intent.scheme, intent.link),
        }
    }

    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let text = str::from_utf8(bytes).ok()?;
        if text == ACTIVATE_PAYLOAD {
            return Some(Payload::Activate);
        }
        let (scheme, link) = text.split_once(' ')?;
        if scheme.is_empty() {
            return None;
        }
        Some(Payload::Link(LaunchIntent {
            scheme: scheme.into(),
            link: link.into(),
        }))
    }
}

impl From<LaunchIntent> for Payload {
    fn from(intent: LaunchIntent) -> Self {
        Payload::Link(intent)
    }
}

impl From<Option<LaunchIntent>> for Payload {
    fn from(intent: Option<LaunchIntent>) -> Self {
        match intent {
            Some(intent) => Payload::Link(intent),
            None => Payload::Activate,
        }
    }
}

#[derive(Debug, Error)]
pub enum ForwardError {
    #[error("already running")]
    AlreadyRunning,
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("connection timed out")]
    TimedOut,
}

#[derive(Debug)]
pub struct Forwarder {
    _lock: File,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

impl Forwarder {
    pub fn acquire(runtime: &Handle, key: &str) -> Result<(Self, Receiver<Payload>), ForwardError> {
        let scope = resolve_scope(key).unwrap_or_else(|| String::from("user"));
        let lock_path = resolve_lock(&scope)?;
        let lock = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .read(true)
            .open(&lock_path)?;
        lock.try_lock().map_err(|e| match e {
            TryLockError::WouldBlock => ForwardError::AlreadyRunning,
            TryLockError::Error(e) => ForwardError::Io(e),
        })?;

        let socket_name = endpoint_name(&scope).to_ns_name::<GenericNamespaced>()?;
        let listener = ListenerOptions::new()
            .name(socket_name)
            .create_tokio()
            .map_err(|e| ForwardError::Io(e))?;

        let (tx, rx) = mpsc::channel::<Payload>(16);
        let cancel = CancellationToken::new();

        let handle = runtime.spawn(run_listener(listener, cancel.clone(), tx));
        let result = (
            Forwarder {
                _lock: lock,
                cancel,
                handle,
            },
            rx,
        );
        Ok(result)
    }

    pub async fn forward(key: &str, payload: &Payload) -> Result<(), ForwardError> {
        let scope = resolve_scope(key).unwrap_or_else(|| String::from("user"));
        let socket_name = endpoint_name(&scope).to_ns_name::<GenericNamespaced>()?;
        let mut stream = timeout(CONNECT_TIMEOUT, LocalSocketStream::connect(socket_name))
            .await
            .map_err(|_| ForwardError::TimedOut)?
            .map_err(|e| ForwardError::Io(e))?;
        Ok(stream
            .write_all(payload.encode().as_bytes())
            .await
            .map_err(|e| ForwardError::Io(e))?)
    }

    pub async fn shutdown(mut self) {
        self.cancel.cancel();
        let _ = timeout(SHUTDOWN_TIMEOUT, &mut self.handle).await;
    }
}

impl Drop for Forwarder {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

async fn run_listener(
    listener: LocalSocketListener,
    cancel: CancellationToken,
    tx: Sender<Payload>,
) {
    loop {
        let mut stream = tokio::select! {
            _ = cancel.cancelled() => break,
            connection = listener.accept() => match connection {
                Ok(stream) => stream,
                Err(_) => continue,
            },
        };
        if let Some(payload) = read_message(&mut stream, &cancel).await {
            let _ = tx.try_send(payload);
        }
    }
}

async fn read_message<S>(stream: &mut S, cancel: &CancellationToken) -> Option<Payload>
where
    S: AsyncRead + Unpin,
{
    let mut message = Vec::new();
    loop {
        tokio::select! {
            _ = cancel.cancelled() => return None,
            result = stream.read_buf(&mut message) => match result {
                Ok(0) => break,
                Ok(_) => if message.len() > MAX_PAYLOAD_BYTES {
                            return None;
                        },
                Err(_) => return None,
            },
        };
    }
    Payload::decode(&message)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_key(test: &str) -> String {
        format!("ariadne-test-{test}-{}", std::process::id())
    }

    #[test]
    fn payload_round_trips_activate() {
        let encoded = Payload::Activate.encode();
        assert_eq!(encoded, "activate");
        assert_eq!(Payload::decode(encoded.as_bytes()), Some(Payload::Activate));
    }

    #[test]
    fn payload_round_trips_link() {
        let intent = LaunchIntent {
            scheme: "nxm".into(),
            link: "nxm://skyrim/mods/1/files/2?key=abc".into(),
        };
        let encoded = Payload::Link(intent.clone()).encode();
        assert_eq!(encoded, "nxm nxm://skyrim/mods/1/files/2?key=abc");
        assert_eq!(
            Payload::decode(encoded.as_bytes()),
            Some(Payload::Link(intent))
        );
    }

    #[test]
    fn payload_decode_rejects_malformed() {
        assert_eq!(Payload::decode(b""), None);
        assert_eq!(Payload::decode(b"noseparator"), None);
        assert_eq!(Payload::decode(b" empty-scheme"), None);
        assert_eq!(Payload::decode(&[0xFF, 0xFE]), None);
    }

    #[test]
    fn plain_activation_maps_from_none() {
        assert_eq!(Payload::from(None), Payload::Activate);
    }

    #[tokio::test]
    async fn second_acquire_reports_already_running() {
        let key = unique_key("second");
        let handle = Handle::current();

        let (forwarder, _rx) = Forwarder::acquire(&handle, &key).unwrap();
        let second = Forwarder::acquire(&handle, &key);
        assert!(matches!(second, Err(ForwardError::AlreadyRunning)));

        forwarder.shutdown().await;
    }

    #[tokio::test]
    async fn forward_round_trip_delivers_payload() {
        let key = unique_key("roundtrip");
        let handle = Handle::current();

        let (forwarder, mut rx) = Forwarder::acquire(&handle, &key).unwrap();

        Forwarder::forward(&key, &Payload::Activate).await.unwrap();

        let payload = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("listener should deliver within 5s")
            .expect("channel should still be open");
        assert_eq!(payload, Payload::Activate);

        forwarder.shutdown().await;
    }
}
