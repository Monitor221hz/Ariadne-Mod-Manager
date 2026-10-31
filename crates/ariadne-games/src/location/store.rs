use std::{
    fs::{self, File},
    io::{self, Write},
};

use camino::{Utf8Path, Utf8PathBuf};

use crate::location::{InstalledGame, VendorId};

pub fn file_name(vendor: &VendorId) -> String {
    format!("{vendor}.json")
}

pub fn save(game: &InstalledGame, folder: &Utf8Path) -> io::Result<()> {
    let json = serde_json::to_string_pretty(game).map_err(io::Error::other)?;
    fs::create_dir_all(folder)?;
    let mut file = File::create(folder.join(file_name(&game.vendor)))?;
    file.write_all(json.as_bytes())?;
    Ok(())
}

pub fn load(file: &Utf8Path) -> io::Result<InstalledGame> {
    let json = fs::read_to_string(file)?;
    let game: InstalledGame = serde_json::from_str(&json).map_err(io::Error::other)?;
    Ok(game)
}

pub fn load_all(folder: &Utf8Path) -> io::Result<Vec<InstalledGame>> {
    let dir_entries = fs::read_dir(folder)?;
    Ok(dir_entries
        .filter_map(|result| {
            let entry = result.ok()?;
            let path = Utf8PathBuf::from_path_buf(entry.path()).ok()?;
            Some(load(&path).ok()?)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use camino::{Utf8Path, Utf8PathBuf};

    use tempfile::tempdir;

    use crate::location::{
        InstalledGame, VendorId,
        store::{load, save},
    };

    #[test]
    fn save_and_load_roundtrips() {
        let dir = tempdir().unwrap();
        let installed_game = InstalledGame {
            path: Utf8PathBuf::from("C:/Games/TestGame"),
            vendor: VendorId::Steam(489830),
        };
        let dir_path = Utf8Path::from_path(dir.path()).unwrap();
        save(&installed_game, dir_path).unwrap();
        let loaded = load(&dir_path.join("steam_489830.json")).unwrap();
        assert_eq!(loaded.path, installed_game.path);
        assert_eq!(loaded.vendor, installed_game.vendor);
    }
}
