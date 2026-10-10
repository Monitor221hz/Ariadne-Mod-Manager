pub struct SecretStore {
    service: String,
}

impl SecretStore {
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }
    pub fn get_str(&self, key: &str) -> Result<Option<String>, keyring::Error> {
        match keyring::Entry::new(&self.service, key)?.get_password() {
            Ok(secret) => Ok(Some(secret)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e),
        }
    }
    pub fn set_str(&self, key: &str, value: &str) -> Result<(), keyring::Error> {
        keyring::Entry::new(&self.service, key)?.set_password(value)
    }
    pub fn delete(&self, key: &str) -> Result<(), keyring::Error> {
        match keyring::Entry::new(&self.service, key)?.delete_credential() {
            Ok(_) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Once;

    use crate::SecretStore;

    static INIT: Once = Once::new();
    fn store(test_name: &str) -> SecretStore {
        init_mock();
        SecretStore::new(format!("ariadne-test-{test_name}"))
    }
    fn init_mock() {
        INIT.call_once(|| {
            keyring_core::set_default_store(keyring_core::mock::Store::new().unwrap());
        });
    }
    #[test]
    fn get_missing_return_none() {
        assert_eq!(store("missing").get_str("nothing").unwrap(), None);
    }

    #[test]
    fn set_get_round_trips() {
        let service = store("round_trip");
        service.set_str("key", "value").unwrap();
        assert_eq!(service.get_str("key").unwrap().unwrap(), "value");
    }

    #[test]
    fn set_twice_overwrites_first() {
        let service = store("twice");
        service.set_str("key", "value").unwrap();
        service.set_str("key", "new value").unwrap();
        assert_eq!(service.get_str("key").unwrap().unwrap(), "new value");
    }

    #[test]
    fn set_delete_get_return_none() {
        let service = store("set_delete_get");
        service.set_str("key", "value").unwrap();
        service.delete("key").unwrap();
        assert_eq!(service.get_str("key").unwrap(), None);
    }

    #[test]
    fn delete_missing_ok() {
        assert!(store("delete_missing").delete("nothing").is_ok());
    }
}
