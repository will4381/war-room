//! Profiles and preferences shared by the CLI and the desktop app: one JSON file, no credentials.

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Endpoint, Error, new_id};

/// The production server. Set `WAR_DEFAULT_ENDPOINT` at build time for another deployment.
pub const DEFAULT_ENDPOINT: &str = match option_env!("WAR_DEFAULT_ENDPOINT") {
    Some(endpoint) => endpoint,
    None => "wss://war-room.on-lucra-inc.workers.dev",
};
const FILE: &str = "config.json";
const MAX_BYTES: u64 = 1024 * 1024;

/// One workspace that this device can open.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    /// Unique and stable. Names can change, so refer to a profile by this.
    pub id: String,
    pub name: String,
    pub workspace_id: String,
    /// Name of the key in the OS Keychain (`war_identity::ProfileName`). Never the key itself.
    pub identity: String,
    /// Overrides the default endpoint for this workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Endpoint>,
}

impl Profile {
    /// A profile with a new unique ID. Add it with [`Config::insert`].
    pub fn new(name: &str, workspace_id: &str, identity: &str, endpoint: Option<Endpoint>) -> Self {
        Self {
            id: new_id(),
            name: name.into(),
            workspace_id: workspace_id.into(),
            identity: identity.into(),
            endpoint,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Preferences {
    /// Used by profiles that do not set their own endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<Endpoint>,
    /// Application-specific values, and keys written by newer versions. Never put a secret here.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    /// [`Profile::id`] used when none is named.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub preferences: Preferences,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

impl Config {
    /// Finds a profile by ID or name. `None` returns the active one, or the only one.
    pub fn profile(&self, id_or_name: Option<&str>) -> Result<&Profile, Error> {
        let missing = |what: String| Error::Config(what);
        match (id_or_name.or(self.active.as_deref()), &self.profiles[..]) {
            (Some(key), all) => all
                .iter()
                .find(|p| p.id == key)
                .or_else(|| all.iter().find(|p| p.name == key))
                .ok_or_else(|| missing(format!("no profile {key:?}"))),
            (None, [only]) => Ok(only),
            (None, []) => Err(missing("no workspace is set up on this device".into())),
            (None, _) => Err(missing("several profiles exist; name one".into())),
        }
    }

    /// Adds a profile, or replaces the one with the same ID. Names must be unique.
    pub fn insert(&mut self, profile: Profile) -> Result<(), Error> {
        if profile.name.trim().is_empty() {
            return Err(Error::Config("a profile needs a name".into()));
        }
        if self
            .profiles
            .iter()
            .any(|p| p.name == profile.name && p.id != profile.id)
        {
            return Err(Error::Config(format!(
                "profile {:?} already exists",
                profile.name
            )));
        }
        match self.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(slot) => *slot = profile,
            None => self.profiles.push(profile),
        }
        Ok(())
    }

    /// Removes a profile by ID. Its key stays in the Keychain.
    pub fn remove(&mut self, id: &str) -> Option<Profile> {
        if self.active.as_deref() == Some(id) {
            self.active = None;
        }
        let index = self.profiles.iter().position(|p| p.id == id)?;
        Some(self.profiles.remove(index))
    }

    /// Order: `WAR_ENDPOINT`, the profile, the preferences, [`DEFAULT_ENDPOINT`].
    pub fn endpoint(&self, profile: Option<&Profile>) -> Result<Endpoint, Error> {
        self.endpoint_from(env::var("WAR_ENDPOINT").ok().as_deref(), profile)
    }

    /// For local enrollment, a process environment must not redirect the owner's connection.
    pub fn saved_endpoint(&self, profile: &Profile) -> Result<Endpoint, Error> {
        self.endpoint_from(None, Some(profile))
    }

    fn endpoint_from(
        &self,
        env: Option<&str>,
        profile: Option<&Profile>,
    ) -> Result<Endpoint, Error> {
        if let Some(value) = env.filter(|v| !v.is_empty()) {
            return Endpoint::parse(value);
        }
        match profile
            .and_then(|p| p.endpoint.as_ref())
            .or(self.preferences.endpoint.as_ref())
        {
            Some(endpoint) => Ok(endpoint.clone()),
            None => Endpoint::parse(DEFAULT_ENDPOINT),
        }
    }
}

/// The config file. Safe to use from the CLI and the desktop app at the same time.
#[derive(Debug, Clone)]
pub struct ConfigStore {
    dir: PathBuf,
}

impl ConfigStore {
    /// `$WAR_CONFIG_DIR`, else `~/Library/Application Support/war-room` on macOS, else
    /// `$XDG_CONFIG_HOME/war-room` or `~/.config/war-room`.
    pub fn open() -> Result<Self, Error> {
        let var = |name| {
            env::var_os(name)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        if let Some(dir) = var("WAR_CONFIG_DIR") {
            return Ok(Self::at(dir));
        }
        let home = env::home_dir().ok_or_else(|| Error::Config("no home directory".into()))?;
        let base = if cfg!(target_os = "macos") {
            home.join("Library/Application Support")
        } else {
            var("XDG_CONFIG_HOME")
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"))
        };
        Ok(Self::at(base.join("war-room")))
    }

    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// A missing file is an empty config. A damaged file is an error and is never overwritten.
    pub fn load(&self) -> Result<Config, Error> {
        let path = self.path();
        let fail = |e: &dyn std::fmt::Display| Error::Config(format!("{}: {e}", path.display()));
        match fs::metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
            Err(e) => return Err(fail(&e)),
            Ok(m) if m.len() > MAX_BYTES => return Err(fail(&"too large")),
            Ok(_) => {}
        }
        let bytes = fs::read(&path).map_err(|e| fail(&e))?;
        serde_json::from_slice(&bytes).map_err(|e| fail(&e))
    }

    /// Reads, changes and atomically replaces the file while holding a lock across processes.
    /// Nothing is written if `change` fails.
    pub fn update<T>(
        &self,
        change: impl FnOnce(&mut Config) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let io = |e: io::Error| Error::Config(format!("{}: {e}", self.dir.display()));
        create_private_dir(&self.dir).map_err(io)?;
        // The lock is a separate file, because the rename replaces the config file itself.
        let lock = private_file(&self.dir.join("config.lock")).map_err(io)?;
        lock.lock().map_err(io)?;
        let mut config = self.load()?;
        let value = change(&mut config)?;
        let mut bytes =
            serde_json::to_vec_pretty(&config).map_err(|e| Error::Config(e.to_string()))?;
        bytes.push(b'\n');
        let tmp = self.dir.join("config.json.tmp");
        let mut file = private_file(&tmp).map_err(io)?;
        file.set_len(0).map_err(io)?;
        file.write_all(&bytes).map_err(io)?;
        file.sync_all().map_err(io)?;
        fs::rename(&tmp, self.path()).map_err(io)?;
        Ok(value)
    }
}

fn private_file(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> ConfigStore {
        ConfigStore::at(env::temp_dir().join(format!("war-client-test-{}", new_id())))
    }

    #[test]
    fn concurrent_updates_are_not_lost_and_unknown_keys_survive() {
        let store = store();
        store.update(|_| Ok(())).unwrap();
        fs::write(
            store.path(),
            r#"{"future":1,"preferences":{"pane":320,"reduced_motion":true}}"#,
        )
        .unwrap();
        std::thread::scope(|s| {
            for i in 0..8 {
                let store = &store;
                s.spawn(move || {
                    let p = Profile::new(&format!("p{i}"), "w", "default", None);
                    store.update(|c| c.insert(p)).unwrap();
                });
            }
        });
        let config = store.load().unwrap();
        assert_eq!(config.profiles.len(), 8);
        assert_eq!(config.extra["future"], 1);
        assert_eq!(config.preferences.extra["pane"], 320);
        // Older desktops can still read their preference. System settings now control motion.
        assert_eq!(config.preferences.extra["reduced_motion"], true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn damaged_file_is_reported_and_kept() {
        let store = store();
        store.update(|_| Ok(())).unwrap();
        fs::write(store.path(), "{oops").unwrap();
        assert!(store.update(|_| Ok(())).is_err());
        assert_eq!(fs::read_to_string(store.path()).unwrap(), "{oops");
        fs::remove_dir_all(&store.dir).unwrap();
    }

    #[test]
    fn endpoint_order_and_profile_lookup() {
        let e = |s: &str| Endpoint::parse(s).unwrap();
        let mut c = Config::default();
        assert!(c.profile(None).is_err());
        assert_eq!(
            c.endpoint_from(None, None).unwrap().as_str(),
            DEFAULT_ENDPOINT
        );
        c.preferences.endpoint = Some(e("wss://prefs.example"));
        let p = Profile::new("a", "w", "default", Some(e("wss://profile.example")));
        c.insert(p.clone()).unwrap();
        assert_eq!(c.profile(None).unwrap(), &p);
        assert_eq!(
            c.endpoint_from(None, None).unwrap(),
            e("wss://prefs.example")
        );
        assert_eq!(
            c.endpoint_from(None, Some(&p)).unwrap(),
            e("wss://profile.example")
        );
        assert_eq!(
            c.endpoint_from(Some("wss://env.example"), Some(&p))
                .unwrap(),
            e("wss://env.example")
        );
        assert!(c.insert(Profile::new("a", "w2", "default", None)).is_err());
        c.insert(Profile::new("b", "w2", "default", None)).unwrap();
        assert!(c.profile(None).is_err());
        assert_eq!(c.profile(Some("b")).unwrap().workspace_id, "w2");
    }
}
