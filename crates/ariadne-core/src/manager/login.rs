use std::sync::Arc;

use ariadne_nexus::{
    NexusError,
    account::{AccountClient, NexusAccount},
    http,
    sso::{SsoOutcome, SsoSession},
};
use ariadne_security::SecretStore;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::{
    Event,
    event::AccountEvent,
    jobs::{TaskCompletion, TaskSender},
};

const SERVICE: &str = "ariadne";
const NEXUS_KEY: &str = "nexus:api_key";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NexusLoginState {
    LoggedOut,
    Unvalidated,
    Validated(Arc<NexusAccount>),
}

impl Default for NexusLoginState {
    fn default() -> Self {
        NexusLoginState::LoggedOut
    }
}

#[derive(Debug, Clone, Default)]
pub struct NexusCredentials {
    api_key: Option<SecretString>,
}

impl NexusCredentials {
    pub fn api_key(&self) -> Option<&SecretString> {
        self.api_key.as_ref()
    }
}

pub struct LoginEffect {
    pub state: Option<NexusLoginState>,
    pub events: Vec<Event>,
}

impl LoginEffect {
    pub fn noop() -> Self {
        Self {
            state: None,
            events: vec![],
        }
    }
}

#[derive(Debug, Clone)]
pub struct NexusLogin {
    store: SecretStore,
    client: AccountClient,
    pub creds: NexusCredentials,
}

impl NexusLogin {
    pub fn new() -> Self {
        Self {
            store: SecretStore::new(SERVICE),
            client: AccountClient::new(),
            creds: NexusCredentials::default(),
        }
    }

    #[cfg(test)]
    pub fn with_service(service: impl Into<String>) -> Self {
        Self {
            store: SecretStore::new(service),
            client: AccountClient::new(),
            creds: NexusCredentials::default(),
        }
    }

    pub fn initial_state(&mut self) -> NexusLoginState {
        match self.store.get_str(NEXUS_KEY) {
            Ok(Some(key)) => {
                self.creds.api_key = Some(key);
                NexusLoginState::Unvalidated
            }
            _ => NexusLoginState::LoggedOut,
        }
    }

    pub async fn ensure_validated(
        &mut self,
        current: &NexusLoginState,
    ) -> Result<LoginEffect, NexusError> {
        match current {
            NexusLoginState::Unvalidated => {
                let Some(key) = self.creds.api_key.clone() else {
                    return Ok(LoginEffect {
                        state: Some(NexusLoginState::LoggedOut),
                        events: vec![],
                    });
                };
                match self.client.validate(&key).await {
                    Ok(acc) => Ok(LoginEffect {
                        state: Some(NexusLoginState::Validated(acc.clone().into())),
                        events: vec![Event::Account(AccountEvent::NexusAuth(acc))],
                    }),
                    Err(NexusError::Unauthorized(message)) => {
                        let _ = self.store.delete(NEXUS_KEY);
                        self.creds.api_key = None;
                        Ok(LoginEffect {
                            state: Some(NexusLoginState::LoggedOut),
                            events: vec![Event::Account(AccountEvent::FailedAuth(
                                message.unwrap_or_else(|| "api key rejected".into()),
                            ))],
                        })
                    }
                    Err(e) => Err(e),
                }
            }
            _ => Ok(LoginEffect::noop()),
        }
    }

    pub fn begin(&mut self, completion: TaskSender) -> Url {
        let session = SsoSession::new(http::NEXUS_APP_SLUG);
        let url = session.authorization_uri();
        tokio::spawn(Self::login_task(session, completion));
        url
    }

    async fn login_task(session: SsoSession, completion: TaskSender) {
        let outcome = session.connect(CancellationToken::new()).await;
        let _ = completion.send(TaskCompletion::Login(outcome)).await;
    }

    pub async fn finish(&mut self, outcome: SsoOutcome) -> LoginEffect {
        let (state, event) = match outcome {
            SsoOutcome::Failed(error) => (None, AccountEvent::FailedAuth(error)),
            SsoOutcome::Authorized(api_key) => match self.store.set_str(NEXUS_KEY, &api_key) {
                Err(e) => (None, AccountEvent::FailedAuth(e.to_string())),
                Ok(()) => match self.client.validate(&api_key).await {
                    Ok(acc) => {
                        self.creds.api_key = Some(api_key);
                        (
                            Some(NexusLoginState::Validated(acc.clone().into())),
                            AccountEvent::NexusAuth(acc),
                        )
                    }
                    Err(e) => (None, AccountEvent::FailedAuth(e.to_string())),
                },
            },
        };
        LoginEffect {
            state,
            events: vec![Event::Account(event)],
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoginManager {
    pub nexus: NexusLogin,
}

impl LoginManager {
    pub fn new() -> Self {
        LoginManager {
            nexus: NexusLogin::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::mock_keyring;

    fn service(test: &str) -> String {
        format!("ariadne-test-login-{test}-{}", std::process::id())
    }

    fn login_with_key(service: &str) -> NexusLogin {
        mock_keyring();
        let store = SecretStore::new(service);
        store
            .set_str(NEXUS_KEY, &SecretString::from("test-key".to_owned()))
            .unwrap();
        NexusLogin::with_service(service)
    }

    #[test]
    fn initial_state_loads_key_into_creds_as_unvalidated() {
        let service = service("initial-with-key");
        let mut login = login_with_key(&service);

        let state = login.initial_state();

        assert_eq!(state, NexusLoginState::Unvalidated);
        assert!(login.creds.api_key().is_some());
    }

    #[test]
    fn initial_state_without_key_is_logged_out() {
        mock_keyring();
        let mut login = NexusLogin::with_service(service("initial-no-key"));

        let state = login.initial_state();

        assert_eq!(state, NexusLoginState::LoggedOut);
        assert!(login.creds.api_key().is_none());
    }

    #[tokio::test]
    async fn ensure_validated_is_noop_when_logged_out() {
        mock_keyring();
        let mut login = NexusLogin::with_service(service("noop-logged-out"));

        let effect = login
            .ensure_validated(&NexusLoginState::LoggedOut)
            .await
            .unwrap();

        assert_eq!(effect.state, None);
        assert!(effect.events.is_empty());
    }

    #[tokio::test]
    async fn ensure_validated_is_noop_when_already_validated() {
        let service = service("noop-validated");
        let mut login = login_with_key(&service);
        let current = NexusLoginState::Validated(Arc::new(NexusAccount {
            name: "testuser".into(),
            is_premium: true,
            profile_url: None,
        }));

        let effect = login.ensure_validated(&current).await.unwrap();

        assert_eq!(effect.state, None);
        assert!(effect.events.is_empty());
    }
}
