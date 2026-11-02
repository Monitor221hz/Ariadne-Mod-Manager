use camino::{Utf8Path, Utf8PathBuf};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use uncased::Uncased;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Executable {
    pub file: Utf8PathBuf,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct GamePath {
    pub path: Utf8PathBuf,
    pub patterns: Vec<String>,
}

impl GamePath {
    pub fn resolve(&self, installed_path: &Utf8Path) -> Utf8PathBuf {
        installed_path.join(&self.path)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct Configuration {
    pub root: GamePath,
    pub deploy_paths: IndexMap<String, GamePath>,
    pub install_paths: IndexMap<String, GamePath>,
    pub launch_targets: Vec<String>,
    pub load_order_builder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct SupportedGame {
    pub name: String,
    pub protocol_ids: IndexMap<String, String>,
    pub platforms: IndexMap<Uncased<'static>, Configuration>,
}

#[cfg(test)]
mod tests {
    use camino::Utf8PathBuf;
    use uncased::Uncased;

    use crate::config::SupportedGame;

    #[test]
    fn deserialize_supported_game() {
        let game: SupportedGame = serde_json::from_str(SAMPLE).unwrap();

        assert_eq!(game.name, "Skyrim Special Edition");
        assert_eq!(
            game.protocol_ids.get("nxm").expect("nxm id not found"),
            "skyrimspecialedition"
        );
        assert_eq!(
            game.protocol_ids.get("modl").expect("modl id not found"),
            "skyrimse"
        );
        let windows = game
            .platforms
            .get(&Uncased::from("Windows"))
            .expect("windows platform missing");
        let data = windows
            .install_paths
            .get("Data")
            .expect("Data target missing");
        assert_eq!(data.path, Utf8PathBuf::from("Data"));
        assert_eq!(data.patterns, ["*.esp", "*.bsa"]);
        assert_eq!(
            windows.launch_targets,
            ["skse64_loader.exe", "SkyrimSE.exe"]
        );

        assert!(windows.deploy_paths.contains_key("appData"));
        assert_eq!(windows.load_order_builder.as_deref(), Some("skyrimse"));
    }

    #[test]
    fn roundtrip_preserves_data() {
        let first: SupportedGame = serde_json::from_str(SAMPLE).unwrap();
        let json = serde_json::to_string(&first).unwrap();
        let second: SupportedGame = serde_json::from_str(&json).unwrap();
        assert_eq!(first, second);
    }

    const SAMPLE: &str = r#"{
        "name": "Skyrim Special Edition",
        "protocol_ids": { "nxm": "skyrimspecialedition", "modl": "skyrimse" },
        "platforms": {
            "windows": {
                "root": { "path": "", "patterns": [] },
                "deploy_paths": {
                    "appData": {
                        "path": "%LOCALAPPDATA%\\Skyrim Special Edition",
                        "patterns": []
                    }
                },
                "install_paths": {
                    "Data": { "path": "Data", "patterns": ["*.esp", "*.bsa"] },
                    "Root": { "path": "", "patterns": ["skse64*.dll"] }
                },
                "launch_targets": ["skse64_loader.exe", "SkyrimSE.exe"],
                "load_order_builder": "skyrimse"
            }
        }
    }"#;
}
