#![cfg(windows)]

use std::path::Path;

use ariadne_usfr_rpc::{CONFIGURE_PROCEDURE, ConfigureFn};
use dll_syringe::Syringe;
use dll_syringe::process::{OwnedProcess, OwnedProcessModule};
use thiserror::Error;

pub use ariadne_usfr_rpc::RedirectConfig;

#[derive(Debug, Error)]
pub enum EjectError {
    #[error("failed to eject payload DLL: {0}")]
    Eject(#[from] dll_syringe::error::EjectError),
}

#[derive(Debug, Error)]
pub enum InjectError {
    #[error("failed to inject payload DLL: {0}")]
    Inject(#[from] dll_syringe::error::InjectError),
    #[error("failed to resolve payload procedure: {0}")]
    LoadProcedure(#[from] dll_syringe::error::LoadProcedureError),
    #[error("payload DLL does not export a `configure` procedure")]
    MissingConfigure,
    #[error("payload RPC failed: {0}")]
    Rpc(#[from] dll_syringe::rpc::PayloadRpcError),
    #[error("payload `configure` returned an error: {0}")]
    Configure(String),
    #[error("failed to open module handle: {0}")]
    ModuleHandle(#[from] std::io::Error),
}

pub struct Injection {
    syringe: Syringe,
    payload_module: OwnedProcessModule,
}

impl Injection {
    pub fn eject(&self) -> Result<(), EjectError> {
        self.syringe.eject(&self.payload_module)?;
        Ok(())
    }
}

pub fn inject(
    process: OwnedProcess,
    dll_path: impl AsRef<Path>,
    config: RedirectConfig,
) -> Result<Injection, InjectError> {
    let syringe = Syringe::for_process(process);
    let payload_module = syringe.inject(dll_path)?;

    let configure = unsafe {
        syringe.get_payload_procedure::<ConfigureFn>(payload_module, CONFIGURE_PROCEDURE)?
    }
    .ok_or(InjectError::MissingConfigure)?;

    configure.call(&config)?.map_err(InjectError::Configure)?;

    let payload_module = OwnedProcessModule::try_from(payload_module)?;

    Ok(Injection {
        syringe,
        payload_module,
    })
}
