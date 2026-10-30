use ariadne_protocol::link::nxm::NxmModLink;
use secrecy::SecretString;
use serde::Deserialize;

use crate::http::{NexusHttp, RateLimits};
use crate::{NexusError, http};

#[derive(Debug, Clone, PartialEq)]
pub struct NexusFileMetadata {
    pub file_id: u64,
    pub name: Option<String>,
    pub file_name: Option<String>,
    pub version: Option<String>,
    pub size_in_bytes: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct FileResponse {
    file_id: u64,
    name: Option<String>,
    file_name: Option<String>,
    version: Option<String>,
    size_in_bytes: Option<u64>,
}

pub struct FileClient {
    http: NexusHttp,
}

impl FileClient {
    pub fn new(http: NexusHttp) -> Self {
        Self { http }
    }

    pub fn rate_limits(&self) -> RateLimits {
        self.http.rate_limits()
    }

    pub async fn get_file(
        &self,
        link: &NxmModLink,
        api_key: &SecretString,
    ) -> Result<NexusFileMetadata, NexusError> {
        let path = format!(
            "games/{}/mods/{}/files/{}.json",
            link.game_domain, link.mod_id, link.file_id
        );
        let resp = self.http.get(&path, api_key).await?;

        http::success_else_err(resp.status())?;
        let fr: FileResponse = resp.json().await.map_err(|e| NexusError::Malformed(e))?;

        Ok(NexusFileMetadata {
            file_id: fr.file_id,
            name: fr.name,
            file_name: fr.file_name,
            version: fr.version,
            size_in_bytes: fr.size_in_bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{BASE_TEST_LOCK, set_api_base_override};
    use ariadne_protocol::link::nxm::NxmLink;
    use reqwest::Client;
    use std::str::FromStr;

    fn test_link() -> NxmModLink {
        match NxmLink::from_str(
            "nxm://skyrimspecialedition/mods/12604/files/35407?key=abc&expires=1700000000&user_id=789",
        )
        .unwrap()
        {
            NxmLink::Mod(link) => link,
            other => panic!("expected mod link, got {other:?}"),
        }
    }

    const FILE_PATH: &str = "/games/skyrimspecialedition/mods/12604/files/35407.json";

    #[tokio::test]
    async fn get_file_ok() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", FILE_PATH)
            .with_status(200)
            .with_body(
                r#"{"file_id":35407,"name":"SkyUI 5.2 SE","file_name":"SkyUI_5_2_SE.7z","version":"5.2SE","size_in_bytes":1426321}"#,
            )
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let client = FileClient::new(NexusHttp::with_client(Client::new()));

        let metadata = client
            .get_file(&test_link(), &SecretString::from("fake-key"))
            .await
            .unwrap();

        assert_eq!(
            metadata,
            NexusFileMetadata {
                file_id: 35407,
                name: Some("SkyUI 5.2 SE".into()),
                file_name: Some("SkyUI_5_2_SE.7z".into()),
                version: Some("5.2SE".into()),
                size_in_bytes: Some(1_426_321),
            }
        );
        mock.assert_async().await;
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn get_file_unauthorized() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", FILE_PATH)
            .with_status(401)
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let client = FileClient::new(NexusHttp::with_client(Client::new()));

        let result = client
            .get_file(&test_link(), &SecretString::from("bad-key"))
            .await;

        assert!(matches!(result, Err(NexusError::Unauthorized(None))));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn get_file_not_found() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", FILE_PATH)
            .with_status(404)
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let client = FileClient::new(NexusHttp::with_client(Client::new()));

        let result = client
            .get_file(&test_link(), &SecretString::from("fake-key"))
            .await;

        assert!(matches!(
            result,
            Err(NexusError::Status(reqwest::StatusCode::NOT_FOUND))
        ));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn get_file_malformed_body() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", FILE_PATH)
            .with_status(200)
            .with_body("{ not json !!")
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let client = FileClient::new(NexusHttp::with_client(Client::new()));

        let result = client
            .get_file(&test_link(), &SecretString::from("fake-key"))
            .await;

        assert!(matches!(result, Err(NexusError::Malformed(_))));
        set_api_base_override(None);
    }
}
