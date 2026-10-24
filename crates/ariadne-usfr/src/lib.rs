#![cfg(windows)]

pub mod config;
pub mod env;
pub mod hooks;
pub mod propagate;

pub use ariadne_usfr_rpc::RedirectConfig;

#[dll_syringe::payload_procedure]
fn configure(config: RedirectConfig) -> Result<(), String> {
    env::apply(&config).map_err(|e| e.to_string())?;
    config::store(config);
    hooks::install().map_err(|e| e.to_string())?;
    propagate::install().map_err(|e| e.to_string())
}
