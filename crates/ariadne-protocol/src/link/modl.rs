use std::fmt;
use std::str::FromStr;

use percent_encoding::utf8_percent_encode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::link::{ESCAPE_DATA_STRING, SchemeLink};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModlLink {
    pub game_id: Box<str>,
    pub dl_uri: Url,
}

#[derive(Debug, Error)]
pub enum ModlParseError {
    #[error("invalid URL: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("invalid scheme {0:?}, expected \"modl\"")]
    InvalidScheme(Box<str>),
    #[error("invalid game ID {0:?}")]
    InvalidGameId(Box<str>),
    #[error("invalid path {0:?}, expected empty or \"/\"")]
    InvalidPath(Box<str>),
    #[error("missing query parameter {0:?}")]
    MissingQueryParam(&'static str),
    #[error("invalid download URL: {0}")]
    InvalidDownloadUrl(url::ParseError),
    #[error("invalid download URL scheme {0:?}, expected \"http\" or \"https\"")]
    InvalidDownloadScheme(Box<str>),
}

impl SchemeLink for ModlLink {
    fn scheme(&self) -> &'static str {
        "modl"
    }
}

impl fmt::Display for ModlLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let encoded = utf8_percent_encode(self.dl_uri.as_str(), ESCAPE_DATA_STRING);
        write!(f, "modl://{}/?url={}", self.game_id, encoded)
    }
}

impl FromStr for ModlLink {
    type Err = ModlParseError;

    fn from_str(link: &str) -> Result<Self, Self::Err> {
        let url = Url::from_str(link.trim())?;
        if url.scheme() != "modl" {
            return Err(ModlParseError::InvalidScheme(url.scheme().into()));
        }

        let game_id = url.host_str().unwrap_or_default().to_lowercase();
        if game_id.is_empty()
            || !game_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(ModlParseError::InvalidGameId(game_id.into()));
        }

        if !matches!(url.path(), "" | "/") {
            return Err(ModlParseError::InvalidPath(url.path().into()));
        }

        let encoded = url
            .query_pairs()
            .find(|(key, _)| key == "url")
            .map(|(_, value)| value)
            .filter(|value| !value.is_empty())
            .ok_or(ModlParseError::MissingQueryParam("url"))?;

        let dl_uri = Url::from_str(&encoded).map_err(ModlParseError::InvalidDownloadUrl)?;
        if !matches!(dl_uri.scheme(), "http" | "https") {
            return Err(ModlParseError::InvalidDownloadScheme(
                dl_uri.scheme().into(),
            ));
        }

        Ok(ModlLink {
            game_id: game_id.into(),
            dl_uri,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_link() {
        let link: ModlLink =
            "modl://skyrimspecialedition/?url=https%3A%2F%2Fexample.com%2Ffile.zip"
                .parse()
                .unwrap();
        assert_eq!(&*link.game_id, "skyrimspecialedition");
        assert_eq!(link.dl_uri.as_str(), "https://example.com/file.zip");
    }

    #[test]
    fn lowercases_game_id() {
        let link: ModlLink = "modl://SKYRIM/?url=https%3A%2F%2Fexample.com%2Ffile.zip"
            .parse()
            .unwrap();
        assert_eq!(&*link.game_id, "skyrim");
    }

    #[test]
    fn display_roundtrips() {
        let link = ModlLink {
            game_id: "skyrimspecialedition".into(),
            dl_uri: Url::from_str("https://example.com/some file.zip?a=b&c=d").unwrap(),
        };
        let text = link.to_string();
        assert_eq!(
            text,
            "modl://skyrimspecialedition/?url=https%3A%2F%2Fexample.com%2Fsome%2520file.zip%3Fa%3Db%26c%3Dd"
        );
        assert_eq!(text.parse::<ModlLink>().unwrap(), link);
    }

    #[test]
    fn rejects_wrong_scheme() {
        assert!(matches!(
            "https://skyrim/?url=https%3A%2F%2Fexample.com%2F".parse::<ModlLink>(),
            Err(ModlParseError::InvalidScheme(_))
        ));
    }

    #[test]
    fn rejects_invalid_game_id() {
        assert!(matches!(
            "modl://bad_game/?url=https%3A%2F%2Fexample.com%2F".parse::<ModlLink>(),
            Err(ModlParseError::InvalidGameId(_))
        ));
    }

    #[test]
    fn rejects_non_root_path() {
        assert!(matches!(
            "modl://skyrim/path?url=https%3A%2F%2Fexample.com%2F".parse::<ModlLink>(),
            Err(ModlParseError::InvalidPath(_))
        ));
    }

    #[test]
    fn rejects_missing_url_param() {
        assert!(matches!(
            "modl://skyrim/".parse::<ModlLink>(),
            Err(ModlParseError::MissingQueryParam("url"))
        ));
        assert!(matches!(
            "modl://skyrim/?url=".parse::<ModlLink>(),
            Err(ModlParseError::MissingQueryParam("url"))
        ));
    }

    #[test]
    fn rejects_relative_download_url() {
        assert!(matches!(
            "modl://skyrim/?url=notaurl".parse::<ModlLink>(),
            Err(ModlParseError::InvalidDownloadUrl(_))
        ));
    }

    #[test]
    fn rejects_non_http_download_url() {
        assert!(matches!(
            "modl://skyrim/?url=ftp%3A%2F%2Fexample.com%2Ffile.zip".parse::<ModlLink>(),
            Err(ModlParseError::InvalidDownloadScheme(_))
        ));
    }
}
