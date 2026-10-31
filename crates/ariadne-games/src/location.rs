use camino::Utf8PathBuf;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
pub enum VendorId {
    Steam(u32),
    Gog(u32),
}

impl std::fmt::Display for VendorId {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            VendorId::Steam(id) => write!(f, "steam_{id}"),
            VendorId::Gog(id) => write!(f, "gog_{id}"),
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VendorParseError {
    InvalidPrefix,
    InvalidId,
}

impl std::str::FromStr for VendorId {
    type Err = VendorParseError;
    fn from_str(name: &str) -> Result<Self, Self::Err> {
        if let Some(id) = name.strip_prefix("steam_") {
            id.parse::<u32>()
                .map(VendorId::Steam)
                .map_err(|_| VendorParseError::InvalidId)
        } else if let Some(id) = name.strip_prefix("gog_") {
            id.parse::<u32>()
                .map(VendorId::Gog)
                .map_err(|_| VendorParseError::InvalidId)
        } else {
            Err(VendorParseError::InvalidPrefix)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct InstalledGame {
    pub path: Utf8PathBuf,
    pub vendor: VendorId,
}

pub mod steam;
pub mod store;

#[cfg(test)]
mod tests {
    use crate::location::{VendorId, VendorParseError};
    #[test]
    fn vendor_display_fromstr_roundtrip() {
        let v = VendorId::Steam(489830);
        assert_eq!(v.to_string(), "steam_489830");
        assert_eq!("steam_489830".parse::<VendorId>(), Ok(v))
    }
    #[test]
    fn vendor_parse_rejects_bad_input() {
        assert_eq!(
            "epic_1".parse::<VendorId>(),
            Err(VendorParseError::InvalidPrefix)
        );
        assert_eq!(
            "steam_abc".parse::<VendorId>(),
            Err(VendorParseError::InvalidId)
        )
    }
}
