//! Process-local environment variable overrides.
//! games using getenv dont work because CRT keeps _environ separate.

use std::error::Error;
use std::path::Path;

use widestring::U16CString;
use windows::Win32::System::Environment::SetEnvironmentVariableW;
use windows::core::{PCWSTR, w};

use ariadne_usfr_rpc::RedirectConfig;

pub fn apply(config: &RedirectConfig) -> Result<(), Box<dyn Error + Send + Sync>> {
    if let Some(path) = &config.roaming_app_data {
        set_var(w!("APPDATA"), path)?;
    }
    if let Some(path) = &config.local_app_data {
        set_var(w!("LOCALAPPDATA"), path)?;
    }

    Ok(())
}

fn set_var(name: PCWSTR, value: &Path) -> windows::core::Result<()> {
    let wide = U16CString::from_os_str_truncate(value);
    unsafe { SetEnvironmentVariableW(name, PCWSTR(wide.as_ptr())) }
}
