use secrecy::SecretString;
use serde::{Deserialize, Serialize};

use crate::http::{NexusHttp, RateLimits};
use crate::{NexusError, http};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NexusAccount {
    pub name: String,
    pub is_premium: bool,
    pub profile_url: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ValidateResponse {
    name: Option<String>,
    is_premium: Option<bool>,
    profile_url: Option<String>,
    message: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AccountClient {
    http: NexusHttp,
}

impl AccountClient {
    pub fn new() -> Self {
        AccountClient {
            http: NexusHttp::default(),
        }
    }
    pub fn with_http(http: NexusHttp) -> Self {
        AccountClient { http }
    }

    pub fn rate_limits(&self) -> RateLimits {
        self.http.rate_limits()
    }

    pub async fn validate(&self, api_key: &SecretString) -> Result<NexusAccount, NexusError> {
        let resp = self.http.get("users/validate", api_key).await?;
        http::success_else_err(resp.status())?;

        let response: ValidateResponse = resp.json().await?;
        let Some(name) = response.name else {
            return Err(NexusError::Unauthorized(response.message));
        };

        Ok(NexusAccount {
            name,
            is_premium: response.is_premium.unwrap_or(false),
            profile_url: response.profile_url,
        })
    }
}

#[cfg(test)]
mod tests {
    use reqwest::Client;

    use super::*;
    use crate::http::{BASE_TEST_LOCK, set_api_base_override};

    async fn client_for(server: &mockito::ServerGuard) -> AccountClient {
        set_api_base_override(Some(format!("{}/", server.url())));
        AccountClient::with_http(NexusHttp::with_client(Client::new()))
    }

    #[tokio::test]
    async fn validate_ok_premium_account() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", "/users/validate")
            .with_status(200)
            .with_header("x-rl-daily-limit", "1000")
            .with_header("x-rl-daily-remaining", "987")
            .with_body(
                r#"{"name":"testuser","is_premium":true,"profile_url":"https://www.nexusmods.com/u/testuser"}"#,
            )
            .create_async()
            .await;
        let client = client_for(&server).await;

        let account = client
            .validate(&SecretString::from("fake-key"))
            .await
            .unwrap();

        assert_eq!(
            account,
            NexusAccount {
                name: "testuser".into(),
                is_premium: true,
                profile_url: Some("https://www.nexusmods.com/u/testuser".into()),
            }
        );
        assert_eq!(client.rate_limits().daily_limit(), Some(1000));
        assert_eq!(client.rate_limits().daily_remaining(), Some(987));
        mock.assert_async().await;
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn validate_message_response_is_unauthorized() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", "/users/validate")
            .with_status(200)
            .with_body(r#"{"message":"Invalid API Key"}"#)
            .create_async()
            .await;
        let client = client_for(&server).await;

        let result = client.validate(&SecretString::from("bad-key")).await;

        let Err(NexusError::Unauthorized(msg)) = result else {
            panic!("expected Unauthorized, got {result:?}");
        };
        assert_eq!(msg.as_deref(), Some("Invalid API Key"));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn validate_401_is_unauthorized() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", "/users/validate")
            .with_status(401)
            .create_async()
            .await;
        let client = client_for(&server).await;

        let result = client.validate(&SecretString::from("bad-key")).await;

        assert!(matches!(result, Err(NexusError::Unauthorized(None))));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn validate_server_error_is_status() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", "/users/validate")
            .with_status(500)
            .create_async()
            .await;
        let client = client_for(&server).await;

        let result = client.validate(&SecretString::from("fake-key")).await;

        assert!(matches!(
            result,
            Err(NexusError::Status(
                reqwest::StatusCode::INTERNAL_SERVER_ERROR
            ))
        ));
        set_api_base_override(None);
    }
}
