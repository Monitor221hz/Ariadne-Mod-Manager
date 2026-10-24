#[cfg(windows)]
use std::io::Read;
#[cfg(windows)]
use std::process::Command;

#[cfg(windows)]
use windows::Win32::System::Com::CoTaskMemFree;
#[cfg(windows)]
use windows::Win32::System::Environment::GetEnvironmentVariableW;
#[cfg(windows)]
use windows::Win32::UI::Shell::*;
#[cfg(windows)]
use windows::core::w;

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn wide_str(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

#[cfg(windows)]
fn main() {
    let child_mode = std::env::args().any(|a| a == "--child");
    if !child_mode {
        let mut byte = [0u8; 1];
        std::io::stdin().read_exact(&mut byte).unwrap();
    }
    let prefix = if child_mode { "CHILD_" } else { "" };

    unsafe {
        let mut wbuf = [0u16; 260];
        SHGetFolderPathW(None, CSIDL_APPDATA as i32, None, 0, &mut wbuf).unwrap();
        println!("{prefix}FOLDERW_APPDATA={}", wide_str(&wbuf));

        let mut abuf = [0u8; 260];
        SHGetFolderPathA(None, CSIDL_LOCAL_APPDATA as i32, None, 0, &mut abuf).unwrap();
        let end = abuf.iter().position(|&c| c == 0).unwrap_or(abuf.len());
        println!(
            "{prefix}FOLDERA_LOCALAPPDATA={}",
            String::from_utf8_lossy(&abuf[..end])
        );

        let docs =
            SHGetKnownFolderPath(&FOLDERID_Documents, KNOWN_FOLDER_FLAG::default(), None).unwrap();
        println!(
            "{prefix}KNOWNFOLDER_DOCUMENTS={}",
            docs.to_string().unwrap()
        );
        CoTaskMemFree(Some(docs.as_ptr() as _));

        let mut ebuf = [0u16; 260];
        GetEnvironmentVariableW(w!("APPDATA"), Some(&mut ebuf));
        println!("{prefix}ENVW_APPDATA={}", wide_str(&ebuf));

        println!(
            "{prefix}ENVSTD_APPDATA={}",
            std::env::var("APPDATA").unwrap()
        );
    }

    if !child_mode {
        let exe = std::env::current_exe().unwrap();
        let status = Command::new(exe).arg("--child").status().unwrap();
        assert!(status.success());
    }
}
