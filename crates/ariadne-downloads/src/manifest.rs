use camino::{Utf8Path, Utf8PathBuf};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::fs;

const MANIFEST_EXTENSION: &str = ".manifest.json";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadManifest {
    pub repository: String,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub game: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mod_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mod_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub mod_file_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub size_in_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub source_link: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub resolved_url: Option<String>,
    pub downloaded_utc: DateTime<Utc>,
}

impl DownloadManifest {
    pub fn new(repository: String, downloaded_utc: DateTime<Utc>) -> Self {
        Self {
            repository,
            game: None,
            mod_id: None,
            file_id: None,
            mod_name: None,
            version: None,
            file_name: None,
            mod_file_name: None,
            size_in_bytes: None,
            source_link: None,
            resolved_url: None,
            downloaded_utc,
        }
    }
}

pub fn manifest_path(downloaded: &Utf8Path) -> Utf8PathBuf {
    let mut path = downloaded.as_str().to_owned();
    path.push_str(MANIFEST_EXTENSION);
    Utf8PathBuf::from(path)
}

pub async fn write(downloaded: &Utf8Path, manifest: &DownloadManifest) -> std::io::Result<()> {
    let path = manifest_path(downloaded);
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).await?;
    }
    fs::write(path, serde_json::to_string_pretty(manifest)?).await
}

pub async fn try_read(downloaded: &Utf8Path) -> Option<DownloadManifest> {
    let json = fs::read_to_string(manifest_path(downloaded)).await.ok()?;
    serde_json::from_str(&json).ok()
}

pub async fn delete_with_manifest(downloaded: &Utf8Path) {
    let _ = fs::remove_file(downloaded).await;
    let _ = fs::remove_file(manifest_path(downloaded)).await;
}

#[cfg(test)]
mod tests {

    use super::*;
    use tempfile::tempdir;

    fn sample_manifest() -> DownloadManifest {
        DownloadManifest {
            game: Some("Skyrim Special Edition".into()),
            mod_id: Some(126),
            mod_name: Some("SkyUI".into()),
            version: Some("5.2SE".into()),
            file_name: Some("SkyUI_5_2_SE.7z".into()),
            size_in_bytes: Some(1_426_321),
            source_link: Some("nxm://skyrimspecialedition/mods/12604/files/35407".into()),
            resolved_url: Some("https://files.nexus-cdn.com/1234/SkyUI_5_2_SE.7z".into()),
            ..DownloadManifest::new("nxm".into(), Utc::now())
        }
    }

    #[tokio::test]
    async fn write_then_try_read_round_trips_manifest() {
        let dir = tempdir().unwrap();
        let downloaded = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.7z");
        std::fs::write(&downloaded, b"archive bytes").unwrap();
        let manifest = sample_manifest();

        write(&downloaded, &manifest).await.unwrap();
        assert!(manifest_path(&downloaded).exists());

        let read = try_read(&downloaded).await.unwrap();
        assert_eq!(read, manifest);
    }

    #[tokio::test]
    async fn try_read_missing_returns_none() {
        let dir = tempdir().unwrap();
        let downloaded = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.7z");
        assert_eq!(try_read(&downloaded).await, None);
    }

    #[tokio::test]
    async fn try_read_corrupted_returns_none() {
        let dir = tempdir().unwrap();
        let downloaded = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.7z");
        std::fs::write(manifest_path(&downloaded), b"{ not json !!").unwrap();
        assert_eq!(try_read(&downloaded).await, None);
    }

    #[tokio::test]
    async fn delete_with_manifest_removes_both_files() {
        let dir = tempdir().unwrap();
        let downloaded = Utf8Path::new(dir.path().to_str().unwrap()).join("archive.7z");
        std::fs::write(&downloaded, b"archive bytes").unwrap();
        write(&downloaded, &sample_manifest()).await.unwrap();

        delete_with_manifest(&downloaded).await;

        assert!(!downloaded.exists());
        assert!(!manifest_path(&downloaded).exists());
    }
}
