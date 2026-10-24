use std::sync::OnceLock;

use ariadne_usfr_rpc::RedirectConfig;

static CONFIG: OnceLock<RedirectConfig> = OnceLock::new();

pub fn store(config: RedirectConfig) {
    let _ = CONFIG.set(config);
}

pub fn get() -> Option<&'static RedirectConfig> {
    CONFIG.get()
}
