use std::collections::HashMap;

use crate::{config::SupportedGame, location::Vendor};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameCatalog {
    pub games: Vec<SupportedGame>,
    steam_map: HashMap<u32, usize>,
    gog_map: HashMap<u32, usize>,
}

impl GameCatalog {
    pub fn new(games: Vec<SupportedGame>) -> Self {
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

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;

    use indexmap::IndexMap;

    use crate::{
        catalog::GameCatalog,
        config::{GamePath, SupportedGame, VendorInfo},
        location::Vendor,
    };
    fn test_game(name: &str, steam: Option<u32>, gog: Option<u32>) -> SupportedGame {
        SupportedGame {
            name: name.to_string(),
            vendors: VendorInfo { steam, gog },
            protocol_ids: IndexMap::new(),
            root: GamePath {
                path: Utf8PathBuf::new(),
                patterns: vec![],
            },
            deploy_paths: IndexMap::new(),
            install_paths: IndexMap::new(),
            launch_targets: vec![],
            load_order_builder: None,
        }
    }
    #[test]
    fn find_matches_either_vendor() {
        let catalog = GameCatalog::new(vec![
            test_game("Steam Exclusive", Some(6767), None),
            test_game("Dual", Some(6969), Some(420)),
        ]);
        assert_eq!(
            catalog.find(&Vendor::Steam(6767)).unwrap().name,
            "Steam Exclusive"
        );
        assert_eq!(catalog.find(&Vendor::Steam(6969)).unwrap().name, "Dual");
        assert_eq!(catalog.find(&Vendor::Gog(420)).unwrap().name, "Dual");
        assert!(catalog.find(&Vendor::Steam(999)).is_none());
        assert!(catalog.find(&Vendor::Gog(999)).is_none());
    }
}
