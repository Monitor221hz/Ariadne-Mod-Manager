use std::{fs, io, str::FromStr};

use camino::{Utf8Path, Utf8PathBuf};
use indexmap::IndexMap;

use crate::{config::SupportedGame, location::VendorId};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameCatalog {
    steam_map: IndexMap<u32, SupportedGame>,
    gog_map: IndexMap<u32, SupportedGame>,
}

impl GameCatalog {
    pub fn new() -> Self {
        Self {
            steam_map: IndexMap::new(),
            gog_map: IndexMap::new(),
        }
    }

    #[cfg(test)]
    pub fn with_games(
        steam_games: Vec<(u32, SupportedGame)>,
        gog_games: Vec<(u32, SupportedGame)>,
    ) -> Self {
        let steam_map: IndexMap<u32, SupportedGame> = steam_games
            .iter()
            .filter_map(|game| Some((game.0, game.1.clone())))
            .collect();
        let gog_map: IndexMap<u32, SupportedGame> = gog_games
            .iter()
            .filter_map(|game| Some((game.0, game.1.clone())))
            .collect();

        GameCatalog { steam_map, gog_map }
    }

    pub fn steam_games(&self) -> impl Iterator<Item = (&u32, &SupportedGame)> + '_ {
        self.steam_map.iter()
    }

    pub fn gog_games(&self) -> impl Iterator<Item = (&u32, &SupportedGame)> + '_ {
        self.gog_map.iter()
    }

    pub fn collect(&mut self, dir: &Utf8Path) -> io::Result<()> {
        let dir = fs::read_dir(dir)?;
        for entry in dir {
            let entry = entry?;
            let Ok(path) = Utf8PathBuf::from_path_buf(entry.path()) else {
                continue;
            };
            if path.is_dir() {
                self.collect(&path)?;
                continue;
            }
            let Some(file_name) = path.file_stem() else {
                continue;
            };
            let Ok(id) = VendorId::from_str(file_name) else {
                continue;
            };

            let config: SupportedGame = serde_json::from_str(&fs::read_to_string(&path)?)?;
            match id {
                VendorId::Steam(s) => self.steam_map.insert(s, config),
                VendorId::Gog(g) => self.gog_map.insert(g, config),
            };
        }
        Ok(())
    }

    pub fn get(&self, vendor: &VendorId) -> Option<&SupportedGame> {
        match vendor {
            VendorId::Steam(id) => self.steam_map.get(id),
            VendorId::Gog(id) => self.gog_map.get(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;

    use indexmap::IndexMap;

    use uncased::Uncased;

    use crate::{
        catalog::GameCatalog,
        config::{Configuration, GamePath, SupportedGame},
        location::VendorId,
    };
    fn test_game(id: u32, name: &str) -> (u32, SupportedGame) {
        let windows_config = Configuration {
            root: GamePath {
                path: Utf8PathBuf::new(),
                patterns: vec![],
            },
            deploy_paths: IndexMap::new(),
            install_paths: IndexMap::new(),
            launch_targets: vec![],
            load_order_builder: None,
        };
        (
            id,
            SupportedGame {
                name: name.to_string(),
                protocol_ids: IndexMap::new(),
                platforms: IndexMap::from([(Uncased::from("windows"), windows_config)]),
            },
        )
    }
    #[test]
    fn find_matches_either_vendor() {
        let catalog = GameCatalog::with_games(
            vec![test_game(6767, "Steam Exclusive"), test_game(6969, "Dual")],
            vec![test_game(420, "Dual")],
        );
        assert_eq!(
            catalog.get(&VendorId::Steam(6767)).unwrap().name,
            "Steam Exclusive"
        );
        assert_eq!(catalog.get(&VendorId::Steam(6969)).unwrap().name, "Dual");
        assert_eq!(catalog.get(&VendorId::Gog(420)).unwrap().name, "Dual");
        assert!(catalog.get(&VendorId::Steam(999)).is_none());
        assert!(catalog.get(&VendorId::Gog(999)).is_none());
    }
}
