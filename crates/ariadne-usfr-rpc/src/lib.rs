use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const CONFIGURE_PROCEDURE: &str = "configure";

pub type ConfigureFn = fn(RedirectConfig) -> Result<(), String>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedirectConfig {
    /// FOLDERID_RoamingAppData / CSIDL_APPDATA
    pub roaming_app_data: Option<PathBuf>,
    /// FOLDERID_LocalAppData / CSIDL_LOCAL_APPDATA
    pub local_app_data: Option<PathBuf>,
    /// FOLDERID_Documents / CSIDL_PERSONAL
    pub documents: Option<PathBuf>,
    /// FOLDERID_SavedGames, no CSIDL
    pub saved_games: Option<PathBuf>,
    /// FOLDERID_LocalAppDataLow, no CSIDL
    /// Default `Application.persistentDataPath` location for Unity games
    pub local_app_data_low: Option<PathBuf>,
}
