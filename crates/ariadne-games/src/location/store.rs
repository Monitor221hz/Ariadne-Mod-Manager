use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::{
    config::GameCatalog,
    location::{InstalledGame, Vendor},
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
struct InstalledGameStub {
    path: PathBuf,
}

pub fn file_name(vendor: &Vendor) -> String {
    format!("{vendor}.json")
}

pub fn save(game: &InstalledGame, folder: &Path) -> io::Result<()> {
    let stub = InstalledGameStub {
        path: game.path.clone(),
    };
    let json = serde_json::to_string_pretty(&stub).map_err(io::Error::other)?;
    fs::create_dir_all(folder)?;
    let mut file = File::create(folder.join(file_name(&game.vendor)))?;
    file.write_all(json.as_bytes())?;
    Ok(())
}

pub fn load<'a>(file: &Path, catalog: &'a GameCatalog) -> io::Result<InstalledGame<'a>> {
    let json = fs::read_to_string(file)?;
    let vendor: Vendor = file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(|stem| stem.parse::<Vendor>().ok())
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "unrecognized vendor filename")
        })?;
    let game = catalog
        .find(&vendor)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "unsupported game"))?;
    let stub: InstalledGameStub = serde_json::from_str(&json).map_err(io::Error::other)?;
    Ok(InstalledGame {
        path: stub.path,
        config: game,
        vendor,
    })
}

pub fn load_all<'a>(folder: &Path, catalog: &'a GameCatalog) -> io::Result<Vec<InstalledGame<'a>>> {
    let dir_entries = fs::read_dir(folder)?;
    Ok(dir_entries
        .filter_map(|result| {
            let entry = result.ok()?;
            let path = entry.path();
            Some(load(&path, catalog).ok()?)
        })
        .collect())
}
