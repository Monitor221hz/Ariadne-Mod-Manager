use crate::config::SupportedGame;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vendor {
    Steam(u32),
    Gog(u32),
}
impl std::fmt::Display for Vendor {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Vendor::Steam(id) => write!(f, "steam_{id}"),
            Vendor::Gog(id) => write!(f, "gog_{id}"),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorParseError {
    InvalidPrefix,
    InvalidId,
}

impl std::str::FromStr for Vendor {
    type Err = VendorParseError;
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        if let Some(id) = name.strip_prefix("steam_") {
            id.parse::<u32>()
                .map(Vendor::Steam)
                .map_err(|_| VendorParseError::InvalidId)
        } else if let Some(id) = name.strip_prefix("gog_") {
            id.parse::<u32>()
                .map(Vendor::Gog)
                .map_err(|_| VendorParseError::InvalidId)
        } else {
            Err(VendorParseError::InvalidPrefix)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGame<'a> {
    pub path: PathBuf,
    pub config: &'a SupportedGame,
    pub vendor: Vendor,
}
pub mod steam;
pub mod store;
