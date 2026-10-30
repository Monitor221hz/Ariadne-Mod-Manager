use ariadne_protocol::link::nxm::NxmModLink;

use secrecy::SecretString;
use serde::Deserialize;
use url::Url;

use crate::http::{NexusHttp, RateLimits};
use crate::{NexusError, http};

const CDN_SERVER_NAME: &str = "Nexus CDN";

#[derive(Debug, Clone, PartialEq)]
pub struct NexusDownloadLink {
    pub name: Option<String>,
    pub short_name: Option<String>,
    pub uri: Url,
}

#[derive(Debug, Clone, Deserialize)]
struct DownloadLinkRecord {
    name: Option<String>,
    short_name: Option<String>,
    #[serde(rename = "URI")]
    uri: Option<String>,
}

pub struct DownloadResolver {
    http: NexusHttp,
}

impl DownloadResolver {
    pub fn new(http: NexusHttp) -> Self {
        Self { http }
    }

    pub fn rate_limits(&self) -> RateLimits {
        self.http.rate_limits()
    }

    pub async fn resolve(
        &self,
        link: &NxmModLink,
        api_key: &SecretString,
        is_premium: bool,
        server_name: Option<&str>,
    ) -> Result<NexusDownloadLink, NexusError> {
        let path = format!(
            "games/{}/mods/{}/files/{}/download_link.json?key={}&expires={}",
            link.game_domain,
            link.mod_id,
            link.file_id,
            link.key_encoded(),
            link.expires
        );
        let resp = self.http.get(&path, api_key).await?;
        http::success_else_err(resp.status())?;
        let links: Vec<DownloadLinkRecord> =
            resp.json().await.map_err(|e| NexusError::Malformed(e))?;
        let server = if is_premium && let Some(server_name) = server_name {
            server_name
        } else {
            CDN_SERVER_NAME
        };
        let Some(link) = links.into_iter().find(|l| {
            l.short_name
                .as_deref()
                .is_some_and(|n| n.eq_ignore_ascii_case(server))
        }) else {
            return Err(NexusError::NoLinks);
        };
        let Some(uri) = &link.uri else {
            return Err(NexusError::NoLinks);
        };
        let url = Url::parse(uri).map_err(|e| NexusError::InvalidUri(e))?;

        Ok(NexusDownloadLink {
            name: link.name,
            short_name: link.short_name,
            uri: url,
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

    const RESOLVE_PATH: &str =
        "/games/skyrimspecialedition/mods/12604/files/35407/download_link.json";

    const LINKS_BODY: &str = r#"[
        {"name":"Nexus CDN","short_name":"Nexus CDN","URI":"https://files.nexus-cdn.com/1234/SkyUI.7z"},
        {"name":"Premium EU","short_name":"Premium EU","URI":"https://premium-eu.example.com/SkyUI.7z"}
    ]"#;

    async fn server_with_links(body: &'static str) -> mockito::ServerGuard {
        let mut server = mockito::Server::new_async().await;
        server
            .mock("GET", RESOLVE_PATH)
            .match_query("key=abc&expires=1700000000")
            .with_status(200)
            .with_body(body)
            .create_async()
            .await;
        server
    }

    #[tokio::test]
    async fn resolve_free_user_picks_cdn_pool() {
        let _guard = BASE_TEST_LOCK.lock();
        let server = server_with_links(LINKS_BODY).await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let link = resolver
            .resolve(
                &test_link(),
                &SecretString::from("fake-key"),
                false,
                Some("Premium EU"),
            )
            .await
            .unwrap();

        assert_eq!(
            link.uri.as_str(),
            "https://files.nexus-cdn.com/1234/SkyUI.7z"
        );
        assert_eq!(link.short_name.as_deref(), Some("Nexus CDN"));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn resolve_premium_picks_preferred_server_case_insensitive() {
        let _guard = BASE_TEST_LOCK.lock();
        let server = server_with_links(LINKS_BODY).await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let link = resolver
            .resolve(
                &test_link(),
                &SecretString::from("fake-key"),
                true,
                Some("premium eu"),
            )
            .await
            .unwrap();

        assert_eq!(link.uri.as_str(), "https://premium-eu.example.com/SkyUI.7z");
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn resolve_premium_unknown_server_is_no_links() {
        let _guard = BASE_TEST_LOCK.lock();
        let server = server_with_links(LINKS_BODY).await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let result = resolver
            .resolve(
                &test_link(),
                &SecretString::from("fake-key"),
                true,
                Some("Tokyo 3"),
            )
            .await;

        assert!(matches!(result, Err(NexusError::NoLinks)));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn resolve_empty_list_is_no_links() {
        let _guard = BASE_TEST_LOCK.lock();
        let server = server_with_links("[]").await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let result = resolver
            .resolve(&test_link(), &SecretString::from("fake-key"), false, None)
            .await;

        assert!(matches!(result, Err(NexusError::NoLinks)));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn resolve_404_is_status() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let _mock = server
            .mock("GET", RESOLVE_PATH)
            .match_query("key=abc&expires=1700000000")
            .with_status(404)
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let result = resolver
            .resolve(&test_link(), &SecretString::from("fake-key"), false, None)
            .await;

        assert!(matches!(
            result,
            Err(NexusError::Status(reqwest::StatusCode::NOT_FOUND))
        ));
        set_api_base_override(None);
    }

    #[tokio::test]
    async fn resolve_sends_key_and_expires_query() {
        let _guard = BASE_TEST_LOCK.lock();
        let mut server = mockito::Server::new_async().await;
        let mock = server
            .mock("GET", RESOLVE_PATH)
            .match_query("key=abc&expires=1700000000")
            .with_status(200)
            .with_body(LINKS_BODY)
            .create_async()
            .await;
        set_api_base_override(Some(format!("{}/", server.url())));
        let resolver = DownloadResolver::new(NexusHttp::with_client(Client::new()));

        let _ = resolver
            .resolve(&test_link(), &SecretString::from("fake-key"), false, None)
            .await;

        mock.assert_async().await;
        set_api_base_override(None);
    }
}
