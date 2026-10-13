use crate::config::SupportedGame;
use camino::Utf8PathBuf;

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
    pub path: Utf8PathBuf,
    pub config: &'a SupportedGame,
    pub vendor: Vendor,
}
pub mod steam;
pub mod store;

#[cfg(test)]
mod tests {
    use crate::location::{Vendor, VendorParseError};
    #[test]
    fn vendor_display_fromstr_roundtrip() {
        let v = Vendor::Steam(489830);
        assert_eq!(v.to_string(), "steam_489830");
        assert_eq!("steam_489830".parse::<Vendor>(), Ok(v))
    }
    #[test]
    fn vendor_parse_rejects_bad_input() {
        assert_eq!(
            "epic_1".parse::<Vendor>(),
            Err(VendorParseError::InvalidPrefix)
        );
        assert_eq!(
            "steam_abc".parse::<Vendor>(),
            Err(VendorParseError::InvalidId)
        )
    }
}
