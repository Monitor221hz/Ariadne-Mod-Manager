use camino::Utf8PathBuf;

use crate::{
    config::SupportedGame,
    location::{InstalledGame, Vendor},
};

pub fn find_installed_games<'a>(supported_games: &'a [SupportedGame]) -> Vec<InstalledGame<'a>> {
    let Ok(steam_dir) = steamlocate::locate() else {
        return vec![];
    };
    supported_games
        .iter()
        .filter_map(|game| {
            let steam_id = game.vendors.steam?;
            let (app, lib) = steam_dir.find_app(steam_id).ok()??;
            let path = Utf8PathBuf::from_path_buf(lib.resolve_app_dir(&app)).ok()?;
            Some(InstalledGame {
                path: path,
                config: game,
                vendor: Vendor::Steam(app.app_id),
            })
        })
        .collect()
}
