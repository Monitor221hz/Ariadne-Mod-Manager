use std::fmt;
use std::str::FromStr;

use percent_encoding::utf8_percent_encode;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use crate::link::{ESCAPE_DATA_STRING, SchemeLink};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NxmModLink {
    pub game_domain: Box<str>,
    pub mod_id: u32,
    pub file_id: u32,
    pub key: Box<str>,
    pub expires: i64,
    pub uid: i64,
}

impl NxmModLink {
    pub fn key_encoded(&self) -> String {
        utf8_percent_encode(&self.key, ESCAPE_DATA_STRING).to_string()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NxmCollectionLink {
    pub game_domain: Box<str>,
    pub slug: Box<str>,
    pub revision: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NxmLink {
    Mod(NxmModLink),
    Collection(NxmCollectionLink),
}

#[derive(Debug, Error)]
pub enum NxmParseError {
    #[error("invalid URL: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("invalid scheme {0:?}, expected \"nxm\"")]
    InvalidScheme(Box<str>),
    #[error("invalid game domain {0:?}")]
    InvalidGameDomain(Box<str>),
    #[error("invalid path {0:?}")]
    InvalidPath(Box<str>),
    #[error("invalid number for {0}")]
    InvalidNumber(&'static str),
    #[error("missing query parameter {0:?}")]
    MissingQueryParam(&'static str),
}

impl SchemeLink for NxmLink {
    fn scheme(&self) -> &'static str {
        "nxm"
    }
}

impl fmt::Display for NxmModLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = utf8_percent_encode(&self.key, ESCAPE_DATA_STRING);
        write!(
            f,
            "nxm://{}/mods/{}/files/{}?key={}&expires={}&user_id={}",
            self.game_domain, self.mod_id, self.file_id, key, self.expires, self.uid
        )
    }
}

impl fmt::Display for NxmCollectionLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "nxm://{}/collections/{}/revisions/{}",
            self.game_domain, self.slug, self.revision
        )
    }
}

impl fmt::Display for NxmLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NxmLink::Mod(link) => link.fmt(f),
            NxmLink::Collection(link) => link.fmt(f),
        }
    }
}

impl FromStr for NxmLink {
    type Err = NxmParseError;

    fn from_str(link: &str) -> Result<Self, Self::Err> {
        let url = Url::from_str(link.trim())?;
        if url.scheme() != "nxm" {
            return Err(NxmParseError::InvalidScheme(url.scheme().into()));
        }

        let game_domain = url.host_str().unwrap_or_default().to_lowercase();
        if game_domain.is_empty()
            || !game_domain
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        {
            return Err(NxmParseError::InvalidGameDomain(game_domain.into()));
        }

        let segments: Vec<&str> = url
            .path_segments()
            .map(Iterator::collect)
            .unwrap_or_default();

        fn parse_num<T: FromStr>(name: &'static str, value: &str) -> Result<T, NxmParseError> {
            value
                .parse()
                .map_err(|_| NxmParseError::InvalidNumber(name))
        }

        match segments.as_slice() {
            ["mods", mod_id, "files", file_id] => {
                let param = |name: &'static str| -> Result<_, NxmParseError> {
                    url.query_pairs()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value)
                        .filter(|value| !value.is_empty())
                        .ok_or(NxmParseError::MissingQueryParam(name))
                };
                Ok(NxmLink::Mod(NxmModLink {
                    game_domain: game_domain.into(),
                    mod_id: parse_num("mod", mod_id)?,
                    file_id: parse_num("file", file_id)?,
                    key: param("key")?.into(),
                    expires: parse_num("expires", &param("expires")?)?,
                    uid: parse_num("user_id", &param("user_id")?)?,
                }))
            }
            ["collections", slug, "revisions", revision]
                if !slug.is_empty() && slug.bytes().all(|b| b.is_ascii_alphanumeric()) =>
            {
                Ok(NxmLink::Collection(NxmCollectionLink {
                    game_domain: game_domain.into(),
                    slug: (*slug).into(),
                    revision: parse_num("revision", revision)?,
                }))
            }
            _ => Err(NxmParseError::InvalidPath(url.path().into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mod_link() {
        let link: NxmLink =
            "nxm://skyrimspecialedition/mods/123/files/456?key=abc%20def&expires=1700000000&user_id=789"
                .parse()
                .unwrap();
        assert_eq!(
            link,
            NxmLink::Mod(NxmModLink {
                game_domain: "skyrimspecialedition".into(),
                mod_id: 123,
                file_id: 456,
                key: "abc def".into(),
                expires: 1700000000,
                uid: 789,
            })
        );
    }

    #[test]
    fn mod_link_display_roundtrips() {
        let link = NxmModLink {
            game_domain: "skyrimspecialedition".into(),
            mod_id: 123,
            file_id: 456,
            key: "a/b?c&d=e f".into(),
            expires: 1700000000,
            uid: 789,
        };
        let text = link.to_string();
        assert_eq!(
            text,
            "nxm://skyrimspecialedition/mods/123/files/456?key=a%2Fb%3Fc%26d%3De%20f&expires=1700000000&user_id=789"
        );
        assert_eq!(text.parse::<NxmLink>().unwrap(), NxmLink::Mod(link));
    }

    #[test]
    fn lowercases_game_domain() {
        let link: NxmLink = "nxm://SKYRIM/mods/1/files/2?key=k&expires=3&user_id=4"
            .parse()
            .unwrap();
        assert_eq!(
            link,
            NxmLink::Mod(NxmModLink {
                game_domain: "skyrim".into(),
                mod_id: 1,
                file_id: 2,
                key: "k".into(),
                expires: 3,
                uid: 4,
            })
        );
    }

    #[test]
    fn parses_collection_link() {
        let link: NxmLink = "nxm://skyrimspecialedition/collections/abc123/revisions/42"
            .parse()
            .unwrap();
        assert_eq!(
            link,
            NxmLink::Collection(NxmCollectionLink {
                game_domain: "skyrimspecialedition".into(),
                slug: "abc123".into(),
                revision: 42,
            })
        );
    }

    #[test]
    fn collection_link_display_roundtrips() {
        let link = NxmCollectionLink {
            game_domain: "skyrimspecialedition".into(),
            slug: "abc123".into(),
            revision: 42,
        };
        let text = link.to_string();
        assert_eq!(
            text,
            "nxm://skyrimspecialedition/collections/abc123/revisions/42"
        );
        assert_eq!(text.parse::<NxmLink>().unwrap(), NxmLink::Collection(link));
    }

    #[test]
    fn rejects_wrong_scheme() {
        assert!(matches!(
            "https://skyrim/mods/1/files/2?key=k&expires=3&user_id=4".parse::<NxmLink>(),
            Err(NxmParseError::InvalidScheme(_))
        ));
    }

    #[test]
    fn rejects_invalid_game_domain() {
        assert!(matches!(
            "nxm://bad_domain/mods/1/files/2?key=k&expires=3&user_id=4".parse::<NxmLink>(),
            Err(NxmParseError::InvalidGameDomain(_))
        ));
    }

    #[test]
    fn rejects_unknown_path() {
        assert!(matches!(
            "nxm://skyrim/unknown/1".parse::<NxmLink>(),
            Err(NxmParseError::InvalidPath(_))
        ));
    }

    #[test]
    fn rejects_missing_query_param() {
        assert!(matches!(
            "nxm://skyrim/mods/1/files/2?key=k&expires=3".parse::<NxmLink>(),
            Err(NxmParseError::MissingQueryParam("user_id"))
        ));
    }

    #[test]
    fn rejects_invalid_number() {
        assert!(matches!(
            "nxm://skyrim/mods/x/files/2?key=k&expires=3&user_id=4".parse::<NxmLink>(),
            Err(NxmParseError::InvalidNumber("mod"))
        ));
    }
}
