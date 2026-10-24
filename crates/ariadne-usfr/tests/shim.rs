#![cfg(windows)]

use std::path::PathBuf;

use ariadne_usfr::{RedirectConfig, config, env, hooks};
use tempfile::TempDir;
use windows::Win32::UI::Shell::*;
use windows::core::GUID;

fn folder_path_w(csidl: i32) -> PathBuf {
    let mut buf = [0u16; 260];
    unsafe { SHGetFolderPathW(None, csidl, None, 0, &mut buf) }.unwrap();
    let end = buf.iter().position(|&c| c == 0).unwrap();
    PathBuf::from(String::from_utf16(&buf[..end]).unwrap())
}

fn folder_path_a(csidl: i32) -> PathBuf {
    let mut buf = [0u8; 260];
    unsafe { SHGetFolderPathA(None, csidl, None, 0, &mut buf) }.unwrap();
    let end = buf.iter().position(|&c| c == 0).unwrap();
    PathBuf::from(String::from_utf8_lossy(&buf[..end]).into_owned())
}

fn known_folder_path(rfid: &GUID) -> PathBuf {
    unsafe {
        let p = SHGetKnownFolderPath(rfid, KNOWN_FOLDER_FLAG::default(), None).unwrap();
        let path = PathBuf::from(p.to_string().unwrap());
        windows::Win32::System::Com::CoTaskMemFree(Some(p.as_ptr() as _));
        path
    }
}

#[test]
fn hooks_redirect_and_fall_through() {
    let tmp = TempDir::new().unwrap();
    let cfg = RedirectConfig {
        roaming_app_data: Some(tmp.path().join("roaming")),
        local_app_data: Some(tmp.path().join("local")),
        documents: Some(tmp.path().join("docs")),
        saved_games: Some(tmp.path().join("saves")),
        local_app_data_low: Some(tmp.path().join("low")),
    };

    let real_desktop = folder_path_w(CSIDL_DESKTOP as i32);
    let real_profile = known_folder_path(&FOLDERID_Profile);
    let real_env_appdata = std::env::var_os("APPDATA").unwrap();
    let real_env_local = std::env::var_os("LOCALAPPDATA").unwrap();

    env::apply(&cfg).unwrap();
    config::store(cfg);
    hooks::install().unwrap();

    let join = |name: &str| tmp.path().join(name);

    assert_eq!(folder_path_w(CSIDL_APPDATA as i32), join("roaming"));
    assert_eq!(folder_path_w(CSIDL_LOCAL_APPDATA as i32), join("local"));
    assert_eq!(folder_path_w(CSIDL_PERSONAL as i32), join("docs"));
    assert_eq!(folder_path_a(CSIDL_APPDATA as i32), join("roaming"));
    assert_eq!(folder_path_a(CSIDL_LOCAL_APPDATA as i32), join("local"));
    assert_eq!(folder_path_a(CSIDL_PERSONAL as i32), join("docs"));
    assert_eq!(known_folder_path(&FOLDERID_RoamingAppData), join("roaming"));
    assert_eq!(known_folder_path(&FOLDERID_LocalAppData), join("local"));
    assert_eq!(known_folder_path(&FOLDERID_Documents), join("docs"));
    assert_eq!(known_folder_path(&FOLDERID_SavedGames), join("saves"));
    assert_eq!(known_folder_path(&FOLDERID_LocalAppDataLow), join("low"));

    assert_eq!(folder_path_w(CSIDL_DESKTOP as i32), real_desktop);
    assert_eq!(known_folder_path(&FOLDERID_Profile), real_profile);

    assert_eq!(
        std::env::var_os("APPDATA").unwrap(),
        *join("roaming").as_os_str()
    );
    assert_eq!(
        std::env::var_os("LOCALAPPDATA").unwrap(),
        *join("local").as_os_str()
    );
    assert_ne!(std::env::var_os("APPDATA").unwrap(), real_env_appdata);
    assert_ne!(std::env::var_os("LOCALAPPDATA").unwrap(), real_env_local);

    for name in ["roaming", "local", "docs", "saves", "low"] {
        assert!(join(name).is_dir(), "redirect dir {name} was not created");
    }
}
