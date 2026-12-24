use std::{ops::Deref, path::PathBuf, sync::Arc};

use keyring_core::{CredentialStore, mock};
use war_identity::{IdentityStore, ProfileName};

/// An `IdentityStore` over an in-memory credential store. It never touches the OS store.
pub struct TestStore {
    store: IdentityStore,
    #[allow(dead_code)]
    pub backend: Arc<CredentialStore>,
    pub directory: PathBuf,
}

impl TestStore {
    pub fn new() -> Self {
        let mut random = [0; 8];
        getrandom::fill(&mut random).unwrap();
        let name = format!("war-identity-test-{:x}", u64::from_ne_bytes(random));
        let directory = std::env::temp_dir().join(name);
        let backend: Arc<CredentialStore> = mock::Store::new().unwrap();
        Self {
            store: IdentityStore::with_backend(backend.clone(), directory.join("state/lock")),
            backend,
            directory,
        }
    }
}

impl Deref for TestStore {
    type Target = IdentityStore;

    fn deref(&self) -> &IdentityStore {
        &self.store
    }
}

impl Drop for TestStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

pub fn profile(name: &str) -> ProfileName {
    name.parse().unwrap()
}
