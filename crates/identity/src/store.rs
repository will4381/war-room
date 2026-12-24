//! Private keys in the OS credential store: macOS Keychain or Linux Secret Service.
//!
//! Each profile is one item that holds the current key and, during a rotation, the next one. Every change
//! is therefore a single write. A lock file serialises War Room processes, because neither OS store
//! offers "create only if absent" through a common interface. Private keys are never written to a file.

use std::{
    collections::HashMap,
    fmt,
    fs::{self, File},
    path::{Path, PathBuf},
    str::FromStr,
    sync::Arc,
};

use keyring_core::{CredentialStore, Entry, Error as KeyringError};
use zeroize::Zeroizing;

use war_core::{ActorKind, PublicIdentity};

use crate::{
    key::{KEY_RECORD_LEN, PrivateIdentity},
    recovery::{self, RecoveryError},
};

/// Service name of every item in the OS credential store.
const SERVICE: &str = "war-room.identity";
const ITEM_VERSION: u8 = 1;

/// Name of a local key, for example `default` or `ci-bot`. It is never sent to the server.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProfileName(String);

impl ProfileName {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ProfileName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ProfileName {
    type Err = StoreError;

    fn from_str(name: &str) -> Result<Self, StoreError> {
        let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        let valid = (1..=64).contains(&name.len())
            && name.bytes().all(|b| alphanumeric(b) || b"._-".contains(&b))
            && alphanumeric(name.as_bytes()[0]);
        if valid {
            Ok(Self(name.to_owned()))
        } else {
            Err(StoreError::InvalidProfileName)
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    #[error(
        "a profile name has 1 to 64 characters from a-z, 0-9, '.', '_' and '-', and starts with a letter or digit"
    )]
    InvalidProfileName,
    #[error("profile `{0}` already has a key; it was not changed")]
    ProfileExists(ProfileName),
    #[error("profile `{0}` has no key on this device")]
    ProfileNotFound(ProfileName),
    #[error("the stored key of profile `{0}` is damaged or was written by a newer version")]
    DamagedKey(ProfileName),
    #[error("profile `{0}` has an unfinished key rotation")]
    RotationPending(ProfileName),
    #[error("profile `{0}` has no key rotation in progress")]
    NoRotation(ProfileName),
    #[error("the given public key does not belong to profile `{0}`")]
    KeyMismatch(ProfileName),
    #[error("the OS credential store is unavailable or locked: {0}")]
    Unavailable(String),
    #[error("the OS credential store did not keep the key")]
    NotPersisted,
    #[error("the operating system's random number generator failed")]
    Random,
    #[error("could not lock the key store: {0}")]
    Lock(#[source] std::io::Error),
    #[error(transparent)]
    Recovery(#[from] RecoveryError),
}

/// Both keys of a rotation that has begun and is not yet committed.
#[derive(Debug)]
pub struct Rotation {
    pub current: PrivateIdentity,
    pub next: PrivateIdentity,
}

/// The local private keys of this OS user. All methods block, and the OS may ask the user to unlock.
pub struct IdentityStore {
    backend: Arc<CredentialStore>,
    lock_file: PathBuf,
}

impl IdentityStore {
    /// Opens the OS credential store.
    pub fn open() -> Result<Self, StoreError> {
        #[cfg(target_os = "macos")]
        let backend = apple_native_keyring_store::keychain::Store::new().map_err(unavailable)?;
        #[cfg(target_os = "linux")]
        let backend = zbus_secret_service_keyring_store::Store::new().map_err(unavailable)?;
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        compile_error!("war-identity stores keys on macOS and Linux only");

        let home = std::env::home_dir()
            .filter(|home| home.is_absolute())
            .ok_or_else(|| StoreError::Lock(std::io::ErrorKind::NotFound.into()))?;
        let state = if cfg!(target_os = "macos") {
            home.join("Library/Application Support")
        } else {
            home.join(".local/state")
        };
        Ok(Self::with_backend(
            backend,
            state.join("war-room/identity.lock"),
        ))
    }

    /// Uses another credential store, such as `keyring_core::mock::Store` in tests.
    ///
    /// `lock_file` holds no data. It must be the same path for every user of the same store.
    pub fn with_backend(backend: Arc<CredentialStore>, lock_file: impl AsRef<Path>) -> Self {
        Self {
            backend,
            lock_file: lock_file.as_ref().to_owned(),
        }
    }

    /// Generates a key for a new profile. An existing profile is an error and stays as it is.
    pub fn create(
        &self,
        profile: &ProfileName,
        kind: ActorKind,
    ) -> Result<PrivateIdentity, StoreError> {
        self.insert(profile, PrivateIdentity::ephemeral(kind)?)
    }

    pub fn load(&self, profile: &ProfileName) -> Result<PrivateIdentity, StoreError> {
        Ok(self.read(profile)?.current)
    }

    /// Names of all profiles with a key on this device, sorted.
    pub fn list(&self) -> Result<Vec<ProfileName>, StoreError> {
        let entries = self
            .backend
            .search(&HashMap::from([("service", SERVICE)]))
            .map_err(unavailable)?;
        let mut names: Vec<ProfileName> = entries
            .iter()
            .filter_map(Entry::get_specifiers)
            .filter(|(service, _)| service == SERVICE)
            .filter_map(|(_, name)| name.parse().ok())
            .collect();
        names.sort();
        Ok(names)
    }

    /// Destroys a profile's key, for example after it was revoked. `public` guards against naming the
    /// wrong profile. Without a recovery code the key is gone for good.
    pub fn delete(&self, profile: &ProfileName, public: &PublicIdentity) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let item = self.read(profile)?;
        if item.next.is_some() {
            return Err(StoreError::RotationPending(profile.clone()));
        }
        if item.current.public() != public {
            return Err(StoreError::KeyMismatch(profile.clone()));
        }
        self.entry(profile)?
            .delete_credential()
            .map_err(unavailable)
    }

    /// Generates the next key and stores it beside the current one, which stays in use.
    ///
    /// If a rotation has already begun this returns the same two keys, so an interrupted rotation is
    /// resumed by calling it again.
    pub fn begin_rotation(&self, profile: &ProfileName) -> Result<Rotation, StoreError> {
        let _lock = self.lock()?;
        let mut item = self.read(profile)?;
        if item.next.is_none() {
            item.next = Some(PrivateIdentity::ephemeral(item.current.kind())?);
            self.write(profile, &item)?;
        }
        let Item { current, next } = item;
        let next = next.expect("set above");
        Ok(Rotation { current, next })
    }

    /// Makes `next` the profile's key and destroys the previous one.
    ///
    /// Call this only once the server has accepted the key change. It is safe to repeat.
    pub fn commit_rotation(
        &self,
        profile: &ProfileName,
        next: &PublicIdentity,
    ) -> Result<PrivateIdentity, StoreError> {
        let _lock = self.lock()?;
        let item = self.read(profile)?;
        match item.next {
            None if item.current.public() == next => Ok(item.current),
            None => Err(StoreError::NoRotation(profile.clone())),
            Some(key) if key.public() == next => {
                let item = Item {
                    current: key,
                    next: None,
                };
                self.write(profile, &item)?;
                Ok(item.current)
            }
            Some(_) => Err(StoreError::KeyMismatch(profile.clone())),
        }
    }

    /// Destroys the next key of an unfinished rotation.
    ///
    /// Call this only once the server has confirmed that the current key is still active. If it did
    /// accept the change, the key destroyed here is the only one that works.
    pub fn cancel_rotation(&self, profile: &ProfileName) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let mut item = self.read(profile)?;
        if item.next.take().is_none() {
            return Err(StoreError::NoRotation(profile.clone()));
        }
        self.write(profile, &item)
    }

    /// Encrypts a profile's private key with a password. See [`crate::recovery`] for the format.
    ///
    /// Refused during a rotation, because the code would hold a key that is about to stop working.
    pub fn export_recovery(
        &self,
        profile: &ProfileName,
        password: &str,
    ) -> Result<String, StoreError> {
        let item = self.read(profile)?;
        if item.next.is_some() {
            return Err(StoreError::RotationPending(profile.clone()));
        }
        Ok(recovery::seal(&item.current, password)?)
    }

    /// Restores a private key into a new profile. An existing profile is an error and stays as it is.
    pub fn import_recovery(
        &self,
        profile: &ProfileName,
        code: &str,
        password: &str,
    ) -> Result<PrivateIdentity, StoreError> {
        self.insert(profile, recovery::open(code, password)?)
    }

    fn insert(
        &self,
        profile: &ProfileName,
        identity: PrivateIdentity,
    ) -> Result<PrivateIdentity, StoreError> {
        let _lock = self.lock()?;
        match self.read(profile) {
            Err(StoreError::ProfileNotFound(_)) => {}
            Ok(_) => return Err(StoreError::ProfileExists(profile.clone())),
            Err(error) => return Err(error),
        }
        let item = Item {
            current: identity,
            next: None,
        };
        self.write(profile, &item)?;
        Ok(item.current)
    }

    /// Held until the returned file is dropped.
    fn lock(&self) -> Result<File, StoreError> {
        let open = || {
            if let Some(directory) = self.lock_file.parent() {
                fs::create_dir_all(directory)?;
            }
            let file = File::options()
                .write(true)
                .create(true)
                .truncate(false)
                .open(&self.lock_file)?;
            file.lock()?;
            Ok(file)
        };
        open().map_err(StoreError::Lock)
    }

    fn entry(&self, profile: &ProfileName) -> Result<Entry, StoreError> {
        self.backend
            .build(SERVICE, profile.as_str(), None)
            .map_err(unavailable)
    }

    fn read(&self, profile: &ProfileName) -> Result<Item, StoreError> {
        let bytes = match self.entry(profile)?.get_secret() {
            Ok(bytes) => Zeroizing::new(bytes),
            Err(KeyringError::NoEntry) => {
                return Err(StoreError::ProfileNotFound(profile.clone()));
            }
            Err(error) => return Err(unavailable(error)),
        };
        Item::from_bytes(&bytes).ok_or_else(|| StoreError::DamagedKey(profile.clone()))
    }

    /// Writes an item and proves that the store kept it before any caller relies on the key.
    fn write(&self, profile: &ProfileName, item: &Item) -> Result<(), StoreError> {
        let entry = self.entry(profile)?;
        let bytes = item.to_bytes();
        entry.set_secret(&bytes).map_err(unavailable)?;
        let stored = Zeroizing::new(entry.get_secret().map_err(unavailable)?);
        if *stored == *bytes {
            Ok(())
        } else {
            Err(StoreError::NotPersisted)
        }
    }
}

/// Keyring errors can carry the raw secret, so only messages known to be free of it are kept.
fn unavailable(error: KeyringError) -> StoreError {
    StoreError::Unavailable(match error {
        KeyringError::NoStorageAccess(cause) | KeyringError::PlatformFailure(cause) => {
            cause.to_string()
        }
        KeyringError::Ambiguous(_) => "more than one item matches this profile".into(),
        KeyringError::NoEntry => "the item disappeared".into(),
        _ => "unexpected response".into(),
    })
}

/// version ‖ current key record ‖ next key record, if any
struct Item {
    current: PrivateIdentity,
    next: Option<PrivateIdentity>,
}

impl Item {
    fn to_bytes(&self) -> Zeroizing<Vec<u8>> {
        let mut bytes = Zeroizing::new(Vec::with_capacity(1 + 2 * KEY_RECORD_LEN));
        bytes.push(ITEM_VERSION);
        for key in std::iter::once(&self.current).chain(&self.next) {
            bytes.extend_from_slice(key.to_record().as_slice());
        }
        bytes
    }

    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let (&ITEM_VERSION, keys) = bytes.split_first()? else {
            return None;
        };
        let (current, next) = keys.split_at_checked(KEY_RECORD_LEN)?;
        Some(Self {
            current: PrivateIdentity::from_record(current)?,
            next: match next {
                [] => None,
                next => Some(PrivateIdentity::from_record(next)?),
            },
        })
    }
}
