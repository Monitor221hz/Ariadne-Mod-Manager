use std::error::Error;
use std::path::PathBuf;
use std::sync::OnceLock;

use ariadne_usfr_rpc::{CONFIGURE_PROCEDURE, ConfigureFn};
use dll_syringe::Syringe;
use dll_syringe::process::OwnedProcess;
use retour::static_detour;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Security::SECURITY_ATTRIBUTES;
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW, GetProcAddress, LoadLibraryW,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, PROCESS_INFORMATION, ResumeThread, STARTUPINFOA, STARTUPINFOW,
};
use windows::core::{BOOL, PCSTR, PCWSTR, PSTR, PWSTR, s, w};

use crate::config;

type FnCreateProcessW = unsafe extern "system" fn(
    PCWSTR,
    PWSTR,
    *const SECURITY_ATTRIBUTES,
    *const SECURITY_ATTRIBUTES,
    BOOL,
    u32,
    *const core::ffi::c_void,
    PCWSTR,
    *const STARTUPINFOW,
    *mut PROCESS_INFORMATION,
) -> BOOL;

type FnCreateProcessA = unsafe extern "system" fn(
    PCSTR,
    PSTR,
    *const SECURITY_ATTRIBUTES,
    *const SECURITY_ATTRIBUTES,
    BOOL,
    u32,
    *const core::ffi::c_void,
    PCSTR,
    *const STARTUPINFOA,
    *mut PROCESS_INFORMATION,
) -> BOOL;

static_detour! {
    static CreateProcessWHook: unsafe extern "system" fn(PCWSTR, PWSTR, *const SECURITY_ATTRIBUTES, *const SECURITY_ATTRIBUTES, BOOL, u32, *const core::ffi::c_void, PCWSTR, *const STARTUPINFOW, *mut PROCESS_INFORMATION) -> BOOL;
    static CreateProcessAHook: unsafe extern "system" fn(PCSTR, PSTR, *const SECURITY_ATTRIBUTES, *const SECURITY_ATTRIBUTES, BOOL, u32, *const core::ffi::c_void, PCSTR, *const STARTUPINFOA, *mut PROCESS_INFORMATION) -> BOOL;
}

fn payload_path() -> Result<&'static PathBuf, Box<dyn Error + Send + Sync>> {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    if let Some(path) = PATH.get() {
        return Ok(path);
    }
    let path = unsafe {
        let mut hmodule = HMODULE::default();
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            PCWSTR(payload_path as *const u16),
            &mut hmodule,
        )?;
        let mut buf = vec![0u16; 260];
        let len = loop {
            let n = GetModuleFileNameW(Some(hmodule), &mut buf) as usize;
            if n == 0 {
                return Err("GetModuleFileNameW failed".into());
            }
            if n < buf.len() {
                break n;
            }
            buf.resize(buf.len() * 4, 0);
        };
        PathBuf::from(String::from_utf16(&buf[..len])?)
    };
    Ok(PATH.get_or_init(|| path))
}

fn inject_child(pid: u32) {
    let _ = try_inject_child(pid);
}

fn try_inject_child(pid: u32) -> Result<(), Box<dyn Error + Send + Sync>> {
    let Some(config) = config::get().cloned() else {
        return Ok(());
    };
    let syringe = Syringe::for_process(OwnedProcess::from_pid(pid)?);
    let module = syringe.inject(payload_path()?)?;
    let configure =
        unsafe { syringe.get_payload_procedure::<ConfigureFn>(module, CONFIGURE_PROCEDURE)? }
            .ok_or("payload does not export `configure`")?;
    configure.call(&config)?.map_err(|e| e.to_string())?;
    Ok(())
}

fn after_create(creation_flags: u32, result: BOOL, process_info: *mut PROCESS_INFORMATION) {
    if result.as_bool() && !process_info.is_null() {
        let pi = unsafe { &*process_info };
        inject_child(pi.dwProcessId);
        if creation_flags & CREATE_SUSPENDED.0 == 0 {
            unsafe { ResumeThread(pi.hThread) };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn create_process_w_detour(
    app_name: PCWSTR,
    cmd_line: PWSTR,
    proc_attrs: *const SECURITY_ATTRIBUTES,
    thread_attrs: *const SECURITY_ATTRIBUTES,
    inherit_handles: BOOL,
    creation_flags: u32,
    env: *const core::ffi::c_void,
    cwd: PCWSTR,
    startup_info: *const STARTUPINFOW,
    process_info: *mut PROCESS_INFORMATION,
) -> BOOL {
    let result = unsafe {
        CreateProcessWHook.call(
            app_name,
            cmd_line,
            proc_attrs,
            thread_attrs,
            inherit_handles,
            creation_flags | CREATE_SUSPENDED.0,
            env,
            cwd,
            startup_info,
            process_info,
        )
    };
    after_create(creation_flags, result, process_info);
    result
}

#[allow(clippy::too_many_arguments)]
fn create_process_a_detour(
    app_name: PCSTR,
    cmd_line: PSTR,
    proc_attrs: *const SECURITY_ATTRIBUTES,
    thread_attrs: *const SECURITY_ATTRIBUTES,
    inherit_handles: BOOL,
    creation_flags: u32,
    env: *const core::ffi::c_void,
    cwd: PCSTR,
    startup_info: *const STARTUPINFOA,
    process_info: *mut PROCESS_INFORMATION,
) -> BOOL {
    let result = unsafe {
        CreateProcessAHook.call(
            app_name,
            cmd_line,
            proc_attrs,
            thread_attrs,
            inherit_handles,
            creation_flags | CREATE_SUSPENDED.0,
            env,
            cwd,
            startup_info,
            process_info,
        )
    };
    after_create(creation_flags, result, process_info);
    result
}

pub fn install() -> Result<(), Box<dyn Error + Send + Sync>> {
    unsafe {
        let kernel32 = LoadLibraryW(w!("kernel32.dll"))?;

        let real_w: FnCreateProcessW =
            std::mem::transmute(GetProcAddress(kernel32, s!("CreateProcessW")));
        CreateProcessWHook
            .initialize(real_w, create_process_w_detour)?
            .enable()?;

        let real_a: FnCreateProcessA =
            std::mem::transmute(GetProcAddress(kernel32, s!("CreateProcessA")));
        CreateProcessAHook
            .initialize(real_a, create_process_a_detour)?
            .enable()?;
    }
    Ok(())
}
