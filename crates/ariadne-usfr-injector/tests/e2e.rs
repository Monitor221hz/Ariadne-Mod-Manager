#![cfg(windows)]

use std::collections::HashMap;
use std::error::Error;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

use ariadne_usfr_injector::{RedirectConfig, inject};
use dll_syringe::process::OwnedProcess;
use tempfile::TempDir;

fn target_dir() -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
}

fn cargo_build(args: &[&str]) {
    let status = Command::new(env!("CARGO")).args(args).status().unwrap();
    assert!(status.success(), "cargo build {args:?} failed");
}

fn payload_dll() -> PathBuf {
    if let Some(p) = std::env::var_os("USFR_PAYLOAD_DLL") {
        return p.into();
    }
    target_dir().join("debug").join("ariadne_usfr.dll")
}

#[test]
fn inject_configures_victim() -> Result<(), Box<dyn Error>> {
    if std::env::var_os("USFR_PAYLOAD_DLL").is_none() {
        cargo_build(&["build", "-p", "ariadne-usfr"]);
    }
    cargo_build(&[
        "build",
        "-p",
        "ariadne-usfr-injector",
        "--example",
        "victim",
    ]);

    let dll = payload_dll();
    assert!(dll.exists(), "payload DLL not found at {}", dll.display());

    let tmp = TempDir::new()?;
    let join = |name: &str| tmp.path().join(name);
    let cfg = RedirectConfig {
        roaming_app_data: Some(join("roaming")),
        local_app_data: Some(join("local")),
        documents: Some(join("docs")),
        saved_games: None,
        local_app_data_low: None,
    };

    let victim_path = target_dir()
        .join("debug")
        .join("examples")
        .join("victim.exe");
    assert!(
        victim_path.exists(),
        "victim not found at {}",
        victim_path.display()
    );

    let mut victim = Command::new(&victim_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;

    let mut stdin = victim.stdin.take().unwrap();
    if let Err(e) = inject(OwnedProcess::from_pid(victim.id())?, &dll, cfg) {
        let _ = victim.kill();
        return Err(e.into());
    }

    stdin.write_all(b"\n")?;
    drop(stdin);

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        if let Some(status) = victim.try_wait()? {
            break status;
        }
        if std::time::Instant::now() > deadline {
            let _ = victim.kill();
            panic!("victim did not exit within 30s");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    };
    assert!(status.success());

    let mut stdout = String::new();
    victim.stdout.take().unwrap().read_to_string(&mut stdout)?;
    let values: HashMap<&str, &str> = stdout.lines().filter_map(|l| l.split_once('=')).collect();

    let path = |key: &str| PathBuf::from(values[key]);
    for prefix in ["", "CHILD_"] {
        assert_eq!(path(&format!("{prefix}FOLDERW_APPDATA")), join("roaming"));
        assert_eq!(
            path(&format!("{prefix}FOLDERA_LOCALAPPDATA")),
            join("local")
        );
        assert_eq!(
            path(&format!("{prefix}KNOWNFOLDER_DOCUMENTS")),
            join("docs")
        );
        assert_eq!(path(&format!("{prefix}ENVW_APPDATA")), join("roaming"));
        assert_eq!(path(&format!("{prefix}ENVSTD_APPDATA")), join("roaming"));
    }
    Ok(())
}
