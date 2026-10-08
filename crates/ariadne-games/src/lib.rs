use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VendorInfo {
    pub steam: Option<u64>,
    pub gog: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Executable {
    pub file: PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GamePath {
    pub path: PathBuf,
    pub patterns: Vec<String>,
}

impl GamePath {
    pub fn resolve(&self, installed_path: PathBuf) -> PathBuf {
        installed_path.join(&self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SupportedGame {
    pub name: String,
    pub vendors: VendorInfo,
    pub root: GamePath,
    pub deploy_paths: IndexMap<String, GamePath>,
    pub install_paths: IndexMap<String, GamePath>,
    pub launch_targets: Vec<String>,
    pub load_order_builder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledGame {
    pub path: PathBuf,
    pub config: SupportedGame,
}

impl InstalledGame {
    pub fn new(path: impl Into<PathBuf>, config: SupportedGame) -> InstalledGame {
        let path = path.into();
        InstalledGame { path, config }
    }
}
