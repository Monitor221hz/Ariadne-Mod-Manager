use camino::Utf8PathBuf;

use crate::{
    catalog::GameCatalog,
    location::{InstalledGame, VendorId},
};

pub fn find_installed_games(catalog: GameCatalog) -> Vec<InstalledGame> {
    let Ok(steam_dir) = steamlocate::locate() else {
        return vec![];
    };

    catalog
        .steam_games()
        .filter_map(|(id, _)| {
            let steam_id = *id;
            let (app, lib) = steam_dir.find_app(steam_id).ok()??;
            let path = Utf8PathBuf::from_path_buf(lib.resolve_app_dir(&app)).ok()?;
            Some(InstalledGame {
                path: path,
                vendor: VendorId::Steam(steam_id),
            })
        })
        .collect()
}
