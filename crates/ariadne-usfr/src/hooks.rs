//! Detours for the shell32 folder-resolution functions.

use std::error::Error;
use std::path::PathBuf;

use ariadne_usfr_rpc::RedirectConfig;
use retour::static_detour;
use widestring::U16CString;
use windows::Win32::Foundation::{HANDLE, HWND, MAX_PATH, S_OK};
use windows::Win32::Globalization::{CP_ACP, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte};
use windows::Win32::System::Com::CoTaskMemAlloc;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::UI::Shell::{
    CSIDL_APPDATA, CSIDL_LOCAL_APPDATA, CSIDL_PERSONAL, FOLDERID_Documents, FOLDERID_LocalAppData,
    FOLDERID_LocalAppDataLow, FOLDERID_RoamingAppData, FOLDERID_SavedGames,
};
use windows::core::{BOOL, GUID, HRESULT, PSTR, PWSTR, s, w};

use crate::config;

type FnShGetKnownFolderPath =
    unsafe extern "system" fn(*const GUID, u32, HANDLE, *mut PWSTR) -> HRESULT;

type FnShGetFolderPathW = unsafe extern "system" fn(HWND, i32, HANDLE, u32, PWSTR) -> HRESULT;

type FnShGetFolderPathA = unsafe extern "system" fn(HWND, i32, HANDLE, u32, PSTR) -> HRESULT;

static_detour! {
    static ShGetKnownFolderPathHook: unsafe extern "system" fn(*const GUID, u32, HANDLE, *mut PWSTR) -> HRESULT;
    static ShGetFolderPathWHook: unsafe extern "system" fn(HWND, i32, HANDLE, u32, PWSTR) -> HRESULT;
    static ShGetFolderPathAHook: unsafe extern "system" fn(HWND, i32, HANDLE, u32, PSTR) -> HRESULT;
}

fn redirect_for_rfid(config: &RedirectConfig, rfid: &GUID) -> Option<PathBuf> {
    if *rfid == FOLDERID_RoamingAppData {
        config.roaming_app_data.clone()
    } else if *rfid == FOLDERID_LocalAppData {
        config.local_app_data.clone()
    } else if *rfid == FOLDERID_Documents {
        config.documents.clone()
    } else if *rfid == FOLDERID_SavedGames {
        config.saved_games.clone()
    } else if *rfid == FOLDERID_LocalAppDataLow {
        config.local_app_data_low.clone()
    } else {
        None
    }
}

fn redirect_for_csidl(config: &RedirectConfig, csidl: i32) -> Option<PathBuf> {
    let csidl = csidl as u32 & 0xFF;
    if csidl == CSIDL_APPDATA {
        config.roaming_app_data.clone()
    } else if csidl == CSIDL_LOCAL_APPDATA {
        config.local_app_data.clone()
    } else if csidl == CSIDL_PERSONAL {
        config.documents.clone()
    } else {
        None
    }
}

fn write_wide_path(dest: *mut u16, src_with_nul: &[u16], capacity: usize) -> bool {
    if src_with_nul.len() > capacity {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(src_with_nul.as_ptr(), dest, src_with_nul.len()) };
    true
}

fn write_ansi_path(dest: *mut u8, src_with_nul: &[u8], capacity: usize) -> bool {
    if src_with_nul.len() > capacity {
        return false;
    }
    unsafe { std::ptr::copy_nonoverlapping(src_with_nul.as_ptr(), dest, src_with_nul.len()) };
    true
}

fn to_ansi(wide_with_nul: &[u16], code_page: u32) -> Option<Vec<u8>> {
    unsafe {
        let mut used_default = BOOL::default();
        let needed = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide_with_nul,
            None,
            None,
            Some(&mut used_default),
        );
        if needed == 0 || used_default.as_bool() {
            return None;
        }

        let mut buf = vec![0u8; needed as usize];
        let written = WideCharToMultiByte(
            code_page,
            WC_NO_BEST_FIT_CHARS,
            wide_with_nul,
            Some(&mut buf),
            None,
            Some(&mut used_default),
        );
        if written == needed && !used_default.as_bool() {
            Some(buf)
        } else {
            None
        }
    }
}

fn sh_get_known_folder_path_detour(
    rfid: *const GUID,
    flags: u32,
    token: HANDLE,
    out_path: *mut PWSTR,
) -> HRESULT {
    if !rfid.is_null() && !out_path.is_null() {
        let target = config::get().and_then(|c| redirect_for_rfid(c, unsafe { &*rfid }));
        if let Some(target) = target {
            let _ = std::fs::create_dir_all(&target);

            let wide = U16CString::from_os_str_truncate(&target);
            let wide = wide.as_slice_with_nul();
            unsafe {
                let mem = CoTaskMemAlloc(std::mem::size_of_val(wide)) as *mut u16;
                if !mem.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr(), mem, wide.len());
                    *out_path = PWSTR(mem);
                    return S_OK;
                }
            }
        }
    }
    unsafe { ShGetKnownFolderPathHook.call(rfid, flags, token, out_path) }
}

fn sh_get_folder_path_w_detour(
    hwnd: HWND,
    csidl: i32,
    token: HANDLE,
    flags: u32,
    out_path: PWSTR,
) -> HRESULT {
    if !out_path.is_null() {
        let target = config::get().and_then(|c| redirect_for_csidl(c, csidl));
        if let Some(target) = target {
            let _ = std::fs::create_dir_all(&target);
            let wide = U16CString::from_os_str_truncate(&target);
            if write_wide_path(
                out_path.as_ptr(),
                wide.as_slice_with_nul(),
                MAX_PATH as usize,
            ) {
                return S_OK;
            }
        }
    }
    unsafe { ShGetFolderPathWHook.call(hwnd, csidl, token, flags, out_path) }
}

fn sh_get_folder_path_a_detour(
    hwnd: HWND,
    csidl: i32,
    token: HANDLE,
    flags: u32,
    out_path: PSTR,
) -> HRESULT {
    if !out_path.is_null() {
        let target = config::get().and_then(|c| redirect_for_csidl(c, csidl));
        if let Some(target) = target {
            let _ = std::fs::create_dir_all(&target);
            let wide = U16CString::from_os_str_truncate(&target);
            if let Some(ansi) = to_ansi(wide.as_slice_with_nul(), CP_ACP) {
                if write_ansi_path(out_path.as_ptr(), &ansi, MAX_PATH as usize) {
                    return S_OK;
                }
            }
        }
    }
    unsafe { ShGetFolderPathAHook.call(hwnd, csidl, token, flags, out_path) }
}

pub fn install() -> Result<(), Box<dyn Error + Send + Sync>> {
    unsafe {
        // LoadLibrary so  it works when shell32 is still loading
        let shell32 = LoadLibraryW(w!("shell32.dll"))?;

        let real_known_folder: FnShGetKnownFolderPath =
            std::mem::transmute(GetProcAddress(shell32, s!("SHGetKnownFolderPath")));
        ShGetKnownFolderPathHook
            .initialize(real_known_folder, sh_get_known_folder_path_detour)?
            .enable()?;

        let real_folder_w: FnShGetFolderPathW =
            std::mem::transmute(GetProcAddress(shell32, s!("SHGetFolderPathW")));
        ShGetFolderPathWHook
            .initialize(real_folder_w, sh_get_folder_path_w_detour)?
            .enable()?;

        let real_folder_a: FnShGetFolderPathA =
            std::mem::transmute(GetProcAddress(shell32, s!("SHGetFolderPathA")));
        ShGetFolderPathAHook
            .initialize(real_folder_a, sh_get_folder_path_a_detour)?
            .enable()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> RedirectConfig {
        RedirectConfig {
            roaming_app_data: Some("C:\\redir\\roaming".into()),
            local_app_data: Some("C:\\redir\\local".into()),
            documents: Some("C:\\redir\\docs".into()),
            saved_games: Some("C:\\redir\\saves".into()),
            local_app_data_low: Some("C:\\redir\\low".into()),
        }
    }

    #[test]
    fn rfid_mapping() {
        let c = config();
        assert_eq!(
            redirect_for_rfid(&c, &FOLDERID_RoamingAppData).unwrap(),
            PathBuf::from("C:\\redir\\roaming")
        );
        assert_eq!(
            redirect_for_rfid(&c, &FOLDERID_LocalAppData).unwrap(),
            PathBuf::from("C:\\redir\\local")
        );
        assert_eq!(
            redirect_for_rfid(&c, &FOLDERID_Documents).unwrap(),
            PathBuf::from("C:\\redir\\docs")
        );
        assert_eq!(
            redirect_for_rfid(&c, &FOLDERID_SavedGames).unwrap(),
            PathBuf::from("C:\\redir\\saves")
        );
        assert_eq!(
            redirect_for_rfid(&c, &FOLDERID_LocalAppDataLow).unwrap(),
            PathBuf::from("C:\\redir\\low")
        );
        assert!(redirect_for_rfid(&c, &GUID::zeroed()).is_none());
    }

    #[test]
    fn rfid_mapping_unconfigured_is_none() {
        let c = RedirectConfig::default();
        assert!(redirect_for_rfid(&c, &FOLDERID_Documents).is_none());
    }

    #[test]
    fn csidl_mapping() {
        let c = config();
        assert_eq!(
            redirect_for_csidl(&c, CSIDL_APPDATA as i32).unwrap(),
            PathBuf::from("C:\\redir\\roaming")
        );
        assert_eq!(
            redirect_for_csidl(&c, CSIDL_LOCAL_APPDATA as i32).unwrap(),
            PathBuf::from("C:\\redir\\local")
        );
        assert_eq!(
            redirect_for_csidl(&c, CSIDL_PERSONAL as i32).unwrap(),
            PathBuf::from("C:\\redir\\docs")
        );
        assert!(redirect_for_csidl(&c, 0x00).is_none());
    }

    #[test]
    fn csidl_mapping_ignores_flag_bits() {
        let c = config();
        const CSIDL_FLAG_CREATE: i32 = 0x8000u32 as i32;
        assert_eq!(
            redirect_for_csidl(&c, CSIDL_APPDATA as i32 | CSIDL_FLAG_CREATE).unwrap(),
            PathBuf::from("C:\\redir\\roaming")
        );
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[test]
    fn ansi_ascii() {
        let out = to_ansi(&wide("C:\\Games\\Skyrim"), 1252).unwrap();
        assert_eq!(out, b"C:\\Games\\Skyrim\0");
    }

    #[test]
    fn ansi_representable_non_ascii() {
        let out = to_ansi(&wide("C:\\Users\\Müller"), 1252).unwrap();
        assert_eq!(out, b"C:\\Users\\M\xfcller\0");
    }

    #[test]
    fn ansi_lossy_is_none() {
        assert!(to_ansi(&wide("C:\\Saves\\セーブ"), 1252).is_none());
    }

    #[test]
    fn ansi_same_chars_other_codepage() {
        assert!(to_ansi(&wide("C:\\Saves\\セーブ"), 932).is_some());
    }

    #[test]
    fn write_path_fits() {
        let src = wide("C:\\a");
        let mut buf = [0xAAu16; 10];
        assert!(write_wide_path(buf.as_mut_ptr(), &src, 6));
        assert_eq!(&buf[..src.len()], &src[..]);
        assert_eq!(buf[6], 0xAA);
        assert_eq!(buf[9], 0xAA);
    }

    #[test]
    fn write_path_exact_fit() {
        let src = wide("C:\\abcd");
        let mut buf = [0xAAu16; 8];
        assert!(write_wide_path(buf.as_mut_ptr(), &src, 8));
        assert_eq!(&buf[..], &src[..]);
    }

    #[test]
    fn write_path_too_long_writes_nothing() {
        let src = wide("C:\\way_too_long");
        let mut buf = [0xAAu16; 4];
        assert!(!write_wide_path(buf.as_mut_ptr(), &src, 4));
        assert_eq!(buf, [0xAAu16; 4]);
    }

    #[test]
    fn write_ansi_fits() {
        let src = b"C:\\a\0";
        let mut buf = [0xAAu8; 6];
        assert!(write_ansi_path(buf.as_mut_ptr(), src, 6));
        assert_eq!(&buf[..src.len()], src);
        assert_eq!(buf[src.len()], 0xAA);
    }
}
