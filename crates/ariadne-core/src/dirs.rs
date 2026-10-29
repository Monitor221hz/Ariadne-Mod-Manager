use std::io;

use camino::Utf8PathBuf;
use directories::ProjectDirs;

pub fn default_state_dir() -> io::Result<Utf8PathBuf> {
    let dirs = ProjectDirs::from("", "", "ariadne")
        .ok_or_else(|| io::Error::other("could not determine home directory"))?;
    let dir = dirs.runtime_dir().unwrap_or_else(|| dirs.data_local_dir());
    Utf8PathBuf::from_path_buf(dir.to_path_buf())
        .map_err(|_| io::Error::other("state dir is not valid UTF-8"))
}

pub fn default_scope() -> String {
    let user = whoami::username()
        .map(|name| {
            name.chars()
                .flat_map(char::to_lowercase)
                .filter(|c| matches!(c, 'a'..='z' | '0'..='9' | '-' | '_' | '.'))
                .collect::<String>()
        })
        .unwrap_or_else(|_| "user".into());
    format!("core-{user}")
}
