use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio::time;
use tokio_tungstenite::tungstenite::{self, Message, Utf8Bytes};
use tokio_util::sync::CancellationToken;
use url::Url;
use uuid::Uuid;

const SSO_ENDPOINT: &str = "wss://sso.nexusmods.com";
const PROTOCOL_VERSION: u32 = 2;
const PING_INTERVAL_SECS: u64 = 30;

#[derive(Debug, Clone)]
pub enum SsoOutcome {
    Authorized(SecretString),
    Failed(String),
}

#[derive(Debug, Serialize)]
struct SsoHandshake<'a> {
    id: &'a str,
    token: Option<&'a str>,
    protocol: u32,
}

#[derive(Debug, Deserialize)]
struct SsoResponse {
    success: bool,
    data: Option<SsoResponseData>,
}

#[derive(Debug, Deserialize)]
struct SsoResponseData {
    #[allow(dead_code)]
    connection_token: Option<String>,
    api_key: Option<String>,
}

#[derive(Debug, Clone)]
pub struct SsoSession {
    application_slug: String,
    session_id: Uuid,
}

impl SsoSession {
    pub fn new(application_slug: impl Into<String>) -> Self {
        Self {
            application_slug: application_slug.into(),
            session_id: Uuid::new_v4(),
        }
    }

    pub fn authorization_uri(&self) -> Url {
        let mut url = Url::parse("https://www.nexusmods.com/sso").unwrap();
        url.query_pairs_mut()
            .append_pair("id", &self.session_id.to_string());
        url.query_pairs_mut()
            .append_pair("application", &self.application_slug);
        url
    }

    pub async fn connect(&self, cancel: CancellationToken) -> SsoOutcome {
        self.connect_to(SSO_ENDPOINT, cancel).await
    }
    fn handle_next(next: Option<Result<Message, tungstenite::Error>>) -> Option<SsoOutcome> {
        match next {
            None => Some(SsoOutcome::Failed(
                "connection closed before an API key was issued".into(),
            )),
            Some(Ok(Message::Text(t))) => {
                let Ok(resp) = serde_json::from_str::<SsoResponse>(&t) else {
                    return Some(SsoOutcome::Failed(
                        "server rejected the auth request".into(),
                    ));
                };
                if !resp.success {
                    return Some(SsoOutcome::Failed(
                        "server rejected the auth request".into(),
                    ));
                }
                resp.data
                    .and_then(|d| d.api_key)
                    .map(|key| SsoOutcome::Authorized(SecretString::from(key)))
            }
            _ => None,
        }
    }
    pub(crate) async fn connect_to(&self, endpoint: &str, cancel: CancellationToken) -> SsoOutcome {
        let (mut stream, _) = match tokio_tungstenite::connect_async(endpoint).await {
            Ok(o) => o,
            Err(e) => {
                return SsoOutcome::Failed(e.to_string());
            }
        };
        let handshake = SsoHandshake {
            id: &self.session_id.to_string(),
            token: None,
            protocol: PROTOCOL_VERSION,
        };
        let frame = serde_json::to_string(&handshake).unwrap();
        let _ = stream.send(Message::Text(Utf8Bytes::from(frame))).await;
        let mut ping = time::interval(Duration::from_secs(PING_INTERVAL_SECS));
        ping.tick().await;
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return SsoOutcome::Failed("cancelled".into()),
                _ = ping.tick() => {
                    if stream.send(Message::Text("".into())).await.is_err() {
                        let _ = stream.close(None).await;
                                   return SsoOutcome::Failed("connection lost".into());
                               }
                    },
                    next = stream.next() => {
                        if let Some(outcome) = Self::handle_next(next) {
                            let _ = stream.close(None).await;
                            return outcome;
                        }
                    }

            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::tungstenite::Message;

    async fn spawn_server<F, Fut>(act: F) -> String
    where
        F: FnOnce(tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Fut
            + Send
            + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            act(ws).await;
        });
        format!("ws://{addr}")
    }

    #[tokio::test]
    async fn connect_receives_api_key() {
        let endpoint = spawn_server(async |mut ws| {
            let msg = ws.next().await.unwrap().unwrap();
            let handshake: serde_json::Value =
                serde_json::from_str(&msg.into_text().unwrap()).unwrap();
            assert_eq!(handshake["protocol"], PROTOCOL_VERSION);
            assert!(handshake["id"].is_string());
            assert!(handshake["token"].is_null());

            ws.send(Message::Text(
                r#"{"success":true,"data":{"connection_token":"tok"}}"#.into(),
            ))
            .await
            .unwrap();
            ws.send(Message::Text(
                r#"{"success":true,"data":{"api_key":"secret-key"}}"#.into(),
            ))
            .await
            .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        })
        .await;

        let outcome = SsoSession::new("ariadne")
            .connect_to(&endpoint, CancellationToken::new())
            .await;

        match outcome {
            SsoOutcome::Authorized(key) => {
                assert_eq!(secrecy::ExposeSecret::expose_secret(&key), "secret-key")
            }
            other => panic!("expected Authorized, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn connect_rejected_is_failed() {
        let endpoint = spawn_server(async |mut ws| {
            let _ = ws.next().await;
            ws.send(Message::Text(r#"{"success":false,"data":null}"#.into()))
                .await
                .unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        })
        .await;

        let outcome = SsoSession::new("ariadne")
            .connect_to(&endpoint, CancellationToken::new())
            .await;

        assert!(matches!(outcome, SsoOutcome::Failed(_)));
    }

    #[tokio::test]
    async fn connect_server_closes_early_is_failed() {
        let endpoint = spawn_server(async |mut ws| {
            let _ = ws.next().await;
        })
        .await;

        let outcome = SsoSession::new("ariadne")
            .connect_to(&endpoint, CancellationToken::new())
            .await;

        assert!(matches!(outcome, SsoOutcome::Failed(_)));
    }

    #[tokio::test]
    async fn authorization_uri_contains_session_and_slug() {
        let session = SsoSession::new("ariadne");
        let uri = session.authorization_uri();

        assert_eq!(uri.scheme(), "https");
        assert_eq!(uri.host_str(), Some("www.nexusmods.com"));
        assert_eq!(uri.path(), "/sso");
        let query = uri.query().unwrap_or_default();
        assert!(query.contains("application=ariadne"));
        assert!(query.contains(&format!("id={}", session.session_id)));
    }
}
