use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use crate::location::Vendor::{self};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VendorInfo {
    pub steam: Option<u32>,
    pub gog: Option<u32>,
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
    pub fn resolve(&self, installed_path: &Path) -> PathBuf {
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
pub struct GameCatalog {
    pub games: Vec<SupportedGame>,
    steam_map: HashMap<u32, usize>,
    gog_map: HashMap<u32, usize>,
}

impl GameCatalog {
    pub fn new(games: Vec<SupportedGame>) -> GameCatalog {
        let steam_map: HashMap<u32, usize> = games
            .iter()
            .enumerate()
            .filter_map(|(i, game)| game.vendors.steam.map(|id| (id, i)))
            .collect();
        let gog_map: HashMap<u32, usize> = games
            .iter()
            .enumerate()
            .filter_map(|(i, game)| game.vendors.gog.map(|id| (id, i)))
            .collect();
        GameCatalog {
            games,
            steam_map,
            gog_map,
        }
    }

    pub fn find(&self, vendor: &Vendor) -> Option<&SupportedGame> {
        self.games.get(*match vendor {
            Vendor::Steam(id) => self.steam_map.get(id)?,
            Vendor::Gog(id) => self.gog_map.get(id)?,
        })
    }
}
