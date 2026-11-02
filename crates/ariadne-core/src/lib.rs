pub mod claim;
pub mod client;
pub mod command;
pub mod db;
pub mod dirs;
pub mod driver;
pub mod event;
pub mod jobs;
pub mod manager;
pub mod server;
pub mod wire;

pub use client::Client;
pub use command::{Command, Outcome};

#[cfg(test)]
pub(crate) mod testutil {
    use std::sync::Once;

    static INIT: Once = Once::new();

    pub(crate) static API_TEST_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

    pub(crate) fn mock_keyring() {
        INIT.call_once(|| {
            let _ = ariadne_security::SecretStore::new("ariadne-test-init").get_str("probe");
            keyring_core::set_default_store(keyring_core::mock::Store::new().unwrap());
        });
    }
}
pub use dirs::{default_scope, default_state_dir};
pub use driver::{Conduit, Driver, DriverError};
pub use event::{Event, PROTOCOL_VERSION, Snapshot};
pub use manager::ModManager;

pub mod util;
