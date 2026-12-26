//! Local settings and the user service of an optional background runtime. See `docs/v2-runtime.md`.
//!
//! One runtime is one local agent key in one workspace with one runner. Everything here stays on this
//! machine: the server never selects a path, a command or a model. The CLI and the desktop
//! app share these blocking functions, so call them away from a UI thread.

use crate::{ConfigStore, Endpoint, Error, config::create_private_dir, new_id};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::BTreeSet,
    env, fs, io,
    io::Write as _,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use war_core::{Id, Millis, is_fingerprint, is_valid_id, limits, ops::Category};
use war_identity::ProfileName;

pub const MAX_CONCURRENT: u32 = 8;
pub const TIMEOUT_SECS: std::ops::RangeInclusive<u64> = 60..=24 * 60 * 60;
pub const MAX_RUNS_PER_HOUR: u32 = 120;
/// A report older than this comes from a runtime that no longer runs.
pub const REPORT_FRESH_MS: i64 = 90_000;
const MAX_BYTES: u64 = 256 * 1024;

fn fail(why: impl std::fmt::Display) -> Error {
    Error::Config(why.to_string())
}

/// How to start the local agent. Each one is a fixed command line, never a shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Adapter {
    Codex,
    Claude,
    Gemini,
    /// Any local program. It gets the prompt on stdin and no arguments.
    Custom,
}

impl Adapter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Gemini => "gemini",
            Self::Custom => "custom",
        }
    }
}

/// What the runner may do in its folder. None of these turns a runner's sandbox or approvals off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// The runner's own configuration decides, as in a terminal.
    #[default]
    Inherit,
    ReadOnly,
    /// Edit files in the folder without asking. Everything else still follows the runner's rules.
    Edit,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::ReadOnly => "read_only",
            Self::Edit => "edit",
        }
    }
}

/// Chosen by the person at this machine. Contains no credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub workspace_id: Id,
    pub endpoint: Endpoint,
    /// Name of the agent's key in the OS keychain.
    pub profile: String,
    /// Fingerprint of that key. A replaced key does not start anything.
    pub identity_id: Id,
    pub adapter: Adapter,
    pub executable: PathBuf,
    /// The checkout in which the agent works.
    pub cwd: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Report the configured model name to the workspace. Off for existing installations.
    #[serde(default)]
    pub share_model: bool,
    #[serde(default)]
    pub access: Access,
    pub max_concurrent: u32,
    pub timeout_secs: u64,
    pub max_runs_per_hour: u32,
    /// Requests that may start the agent here, whatever else the server offers.
    pub categories: BTreeSet<Category>,
    /// Names other members see. Never derived from this machine's name or folders.
    pub host_id: Id,
    pub label: String,
    /// Checkouts available here, such as `acme/app`, for the routing rules.
    #[serde(default)]
    pub repos: BTreeSet<String>,
    /// Accept no new work. Active runs finish.
    #[serde(default)]
    pub paused: bool,
}

impl Settings {
    pub fn new(
        workspace_id: &str,
        endpoint: Endpoint,
        profile: &str,
        identity_id: &str,
        adapter: Adapter,
        executable: PathBuf,
        cwd: PathBuf,
    ) -> Self {
        Self {
            workspace_id: workspace_id.into(),
            endpoint,
            profile: profile.into(),
            identity_id: identity_id.into(),
            adapter,
            executable,
            cwd,
            model: None,
            share_model: false,
            access: Access::default(),
            max_concurrent: 1,
            timeout_secs: 30 * 60,
            max_runs_per_hour: 10,
            categories: [Category::Work, Category::Review, Category::Question].into(),
            host_id: new_id(),
            label: if cfg!(target_os = "macos") {
                "Mac"
            } else {
                "Linux"
            }
            .into(),
            repos: BTreeSet::new(),
            paused: false,
        }
    }

    /// Stable for the same key, workspace and server, so there is one runtime for each on a machine.
    pub fn id(&self) -> String {
        let scope = scope(&self.endpoint, &self.workspace_id, &self.identity_id);
        scope[..32].to_owned()
    }

    /// Shape and bounds only. [`Settings::check_local`] also looks at the disk.
    pub fn validate(&self) -> Result<(), Error> {
        crate::AgentPrompt::validate(&self.workspace_id, &self.endpoint).map_err(fail)?;
        let profile: ProfileName = self.profile.parse().map_err(fail)?;
        if profile.as_str() == "default" || !is_fingerprint(&self.identity_id) {
            return Err(fail("choose a delegated agent key, not a personal profile"));
        }
        for path in [&self.executable, &self.cwd] {
            path_text(path)?;
        }
        if self.cwd.parent().is_none() {
            return Err(fail("choose a project folder"));
        }
        if self
            .model
            .as_deref()
            .is_some_and(|m| !war_core::ops::is_model(m))
        {
            return Err(fail("invalid model name"));
        }
        if !is_valid_id(&self.host_id)
            || self.label.trim().is_empty()
            || self.label.len() > limits::NAME_MAX
            || self.label.chars().any(char::is_control)
        {
            return Err(fail("give this machine a short name"));
        }
        if self.categories.is_empty() {
            return Err(fail("allow at least one kind of request"));
        }
        if self.repos.len() > war_core::ops::REPOS_MAX || !self.repos.iter().all(|r| is_repo(r)) {
            return Err(fail("name repositories like acme/app, not as paths"));
        }
        if !(1..=MAX_CONCURRENT).contains(&self.max_concurrent)
            || !TIMEOUT_SECS.contains(&self.timeout_secs)
            || !(1..=MAX_RUNS_PER_HOUR).contains(&self.max_runs_per_hour)
        {
            return Err(fail(format!(
                "use 1 to {MAX_CONCURRENT} runs at once, a time limit of 1 minute to 24 hours \
                 and 1 to {MAX_RUNS_PER_HOUR} runs per hour"
            )));
        }
        Ok(())
    }

    pub fn check_local(&self) -> Result<(), Error> {
        self.validate()?;
        if !is_executable(&self.executable) {
            return Err(fail(format!(
                "{} is not an executable file",
                self.executable.display()
            )));
        }
        if !self.cwd.is_dir() {
            return Err(fail(format!("{} is not a folder", self.cwd.display())));
        }
        Ok(())
    }
}

/// The lock and the history of started work use this too, so `war agent wake` and a runtime exclude each other.
pub fn scope(endpoint: &Endpoint, workspace_id: &str, identity_id: &str) -> String {
    let text = format!("{}\0{workspace_id}\0{identity_id}", endpoint.as_str());
    war_protocol::files::hash(text.as_bytes())
}

/// Paths on this machine must not reach the server by mistake.
fn is_repo(name: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && !p.starts_with('.')
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    name.len() <= limits::NAME_MAX && name.split('/').all(part)
}

/// Paths go into service files, so they need to be plain absolute text.
fn path_text(path: &Path) -> Result<&str, Error> {
    path.to_str()
        .filter(|p| path.is_absolute() && !p.chars().any(char::is_control))
        .ok_or_else(|| fail(format!("{} is not a usable absolute path", path.display())))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Services and apps opened from the Finder start with a minimal PATH. Add the usual places for agent CLIs.
pub fn search_path(first: &[&Path]) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = first.iter().map(|p| p.to_path_buf()).collect();
    if let Some(home) = env::home_dir() {
        dirs.extend([".local/bin", ".cargo/bin", ".bun/bin"].map(|d| home.join(d)));
    }
    dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    let inherited = env::var_os("PATH").unwrap_or_default();
    dirs.extend(env::split_paths(&inherited));
    dirs.extend(["/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    let mut seen = BTreeSet::new();
    dirs.retain(|d| d.is_absolute() && seen.insert(d.clone()));
    dirs
}

pub fn find_executable(name: &str) -> Option<PathBuf> {
    // The link is kept: it survives updates of the program behind it.
    search_path(&[])
        .into_iter()
        .map(|dir| dir.join(name))
        .find(|path| is_executable(path))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Connecting,
    Listening,
    Paused,
    /// Ended normally.
    Stopped,
    /// Ended because of `error`.
    Failed,
}

/// A known result awaiting its original server acknowledgment. No runner output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingFinish {
    pub op_id: Id,
    pub outcome: war_core::ops::Outcome,
    pub note: String,
}

/// One local run. Identifiers and host-generated diagnostics only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunReport {
    pub run_id: Id,
    pub reservation_id: Id,
    pub task_id: Id,
    pub task_number: i64,
    /// Process group of the runner, to know after a crash whether it is gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<u32>,
    pub started_at: Millis,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<Millis>,
    /// Absent while it runs, or if a signal ended it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingFinish>,
}

/// What the running process last said about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    pub version: String,
    pub pid: u32,
    pub phase: Phase,
    pub updated_at: Millis,
    #[serde(default)]
    pub active: Vec<RunReport>,
    /// Newest first.
    #[serde(default)]
    pub recent: Vec<RunReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Report {
    pub fn is_fresh(&self, now: Millis) -> bool {
        !matches!(self.phase, Phase::Stopped | Phase::Failed)
            && (now - self.updated_at).abs() < REPORT_FRESH_MS
    }
}

/// A runtime's ID and its settings, or why they cannot be used.
pub type Entry = (String, Result<Settings, Error>);

/// `runtime/` in the configuration folder.
#[derive(Debug, Clone)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn new(config: &ConfigStore) -> Self {
        Self {
            dir: config.path().with_file_name("runtime"),
        }
    }

    fn file(&self, id: &str, suffix: &str) -> Result<PathBuf, Error> {
        if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(fail("invalid runtime ID"));
        }
        Ok(self.dir.join(format!("{id}{suffix}")))
    }

    /// Output of recent runs.
    pub fn logs(&self, id: &str) -> Result<PathBuf, Error> {
        self.file(id, ".runs")
    }

    pub fn load(&self, id: &str) -> Result<Settings, Error> {
        let path = self.file(id, ".json")?;
        let settings: Settings =
            read(&path)?.ok_or_else(|| fail(format!("no runtime {id} on this machine")))?;
        settings.validate()?;
        if settings.id() != id {
            return Err(fail(format!("{} was changed by hand", path.display())));
        }
        Ok(settings)
    }

    /// Every runtime on this machine, damaged ones as errors.
    pub fn list(&self) -> Result<Vec<Entry>, Error> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(fail(e)),
        };
        let mut ids = Vec::new();
        for entry in entries {
            let name = entry.map_err(fail)?.file_name();
            if let Some(id) = name.to_str().and_then(|n| n.strip_suffix(".json"))
                && self.file(id, "").is_ok()
            {
                ids.push(id.to_owned());
            }
        }
        ids.sort();
        Ok(ids
            .into_iter()
            .map(|id| {
                let settings = self.load(&id);
                (id, settings)
            })
            .collect())
    }

    pub fn save(&self, settings: &Settings) -> Result<String, Error> {
        settings.validate()?;
        let id = settings.id();
        write(&self.file(&id, ".json")?, &json(settings)?)?;
        Ok(id)
    }

    /// A running process notices within one heartbeat, and always before it starts something.
    pub fn pause(&self, id: &str, paused: bool) -> Result<Settings, Error> {
        let mut settings = self.load(id)?;
        settings.paused = paused;
        self.save(&settings)?;
        Ok(settings)
    }

    /// Forgets the settings, the report and the logs. The history of started work stays, so nothing runs twice.
    pub fn remove(&self, id: &str) -> Result<(), Error> {
        for path in [self.file(id, ".json")?, self.file(id, ".status")?] {
            gone(fs::remove_file(path))?;
        }
        gone(fs::remove_dir_all(self.logs(id)?))
    }

    pub fn report(&self, id: &str) -> Result<Option<Report>, Error> {
        read(&self.file(id, ".status")?)
    }

    pub fn save_report(&self, id: &str, report: &Report) -> Result<(), Error> {
        write(&self.file(id, ".status")?, &json(report)?)
    }
}

fn gone(result: io::Result<()>) -> Result<(), Error> {
    match result {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(fail(e)),
        _ => Ok(()),
    }
}

fn json(value: &impl Serialize) -> Result<Vec<u8>, Error> {
    serde_json::to_vec_pretty(value).map_err(fail)
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, Error> {
    let bytes = match fs::metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Ok(m) if m.len() > MAX_BYTES => return Err(fail("the runtime file is too large")),
        _ => fs::read(path).map_err(fail)?,
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|e| fail(format!("{}: {e}", path.display())))
}

/// Replaces the file atomically. Only this user can read it.
fn write(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let dir = path.parent().ok_or_else(|| fail("no folder"))?;
    create_private_dir(dir).map_err(fail)?;
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(fail)?;
    file.write_all(bytes).map_err(fail)?;
    file.as_file().sync_all().map_err(fail)?;
    file.persist(path).map_err(fail)?;
    Ok(())
}

// ---------------------------------------------------------------- service

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Manager {
    Launchd,
    Systemd,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ServiceState {
    pub installed: bool,
    /// Starts when this user logs in.
    pub at_login: bool,
    pub running: bool,
    pub pid: Option<u32>,
}

/// A service of the current user for one runtime. It never asks for administrator rights.
#[derive(Debug, Clone)]
pub struct Service {
    manager: Manager,
    /// `launchctl` or `systemctl`.
    tool: PathBuf,
    unit: PathBuf,
    name: String,
    /// `gui/501`, or empty.
    domain: String,
    text: String,
    patience: Duration,
}

impl Service {
    /// `war` is the installed CLI. The desktop app passes the one beside itself.
    pub fn new(store: &Store, id: &str, war: &Path) -> Result<Self, Error> {
        let home = env::home_dir().ok_or_else(|| fail("no home directory"))?;
        if cfg!(target_os = "macos") {
            let uid = Command::new("/usr/bin/id")
                .arg("-u")
                .output()
                .map_err(fail)?;
            let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
            let user = uid.parse::<u32>().map_err(fail)?;
            if user == 0 {
                return Err(fail("run this as yourself, not as root"));
            }
            let agents = home.join("Library/LaunchAgents");
            Self::at(
                Manager::Launchd,
                "/bin/launchctl".into(),
                agents,
                store,
                id,
                war,
            )
            .map(|s| Self {
                domain: format!("gui/{user}"),
                ..s
            })
        } else {
            let config = env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(".config"));
            let units = config.join("systemd/user");
            Self::at(Manager::Systemd, "systemctl".into(), units, store, id, war)
        }
    }

    fn at(
        manager: Manager,
        tool: PathBuf,
        units: PathBuf,
        store: &Store,
        id: &str,
        war: &Path,
    ) -> Result<Self, Error> {
        store.file(id, "")?;
        let config = store.dir.parent().ok_or_else(|| fail("no folder"))?;
        // A service starts in another directory.
        let config = std::path::absolute(config).map_err(fail)?;
        let (war, config) = (path_text(war)?, path_text(&config)?);
        let (name, file, text) = match manager {
            Manager::Launchd => {
                let name = format!("com.warroom.runtime.{id}");
                let file = format!("{name}.plist");
                let text = launchd(&name, id, war, config);
                (name, file, text)
            }
            Manager::Systemd => {
                let name = format!("war-room-runtime-{id}.service");
                (name.clone(), name, systemd(id, war, config))
            }
        };
        Ok(Self {
            manager,
            tool,
            unit: units.join(file),
            name,
            domain: String::new(),
            text,
            patience: Duration::from_secs(25),
        })
    }

    pub fn unit_path(&self) -> &Path {
        &self.unit
    }

    /// The exact file that [`Service::enable`] writes.
    pub fn unit_text(&self) -> &str {
        &self.text
    }

    fn target(&self) -> String {
        format!("{}/{}", self.domain, self.name)
    }

    fn call(&self, args: &[&str]) -> Result<Output, Error> {
        let mut command = Command::new(&self.tool);
        if self.manager == Manager::Systemd {
            command.arg("--user");
        }
        command
            .args(args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| fail(format!("cannot run {}: {e}", self.tool.display())))
    }

    fn must(&self, args: &[&str]) -> Result<(), Error> {
        let out = self.call(args)?;
        if out.status.success() {
            return Ok(());
        }
        let why = String::from_utf8_lossy(&out.stderr);
        Err(fail(format!("{} failed: {}", args[0], why.trim())))
    }

    /// `None` if launchd does not know the service.
    fn loaded(&self) -> Result<Option<String>, Error> {
        let out = self.call(&["print", &self.target()])?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned()))
    }

    /// Unloading waits for the process, which first ends its runs.
    fn unload(&self) -> Result<(), Error> {
        if self.loaded()?.is_none() {
            return Ok(());
        }
        // It reports "in progress" for a slow exit. What counts is that the service is gone.
        self.call(&["bootout", &self.target()])?;
        let deadline = Instant::now() + self.patience;
        while self.loaded()?.is_some() {
            if Instant::now() >= deadline {
                return Err(fail("the service did not stop"));
            }
            sleep(Duration::from_millis(200));
        }
        Ok(())
    }

    fn load(&self) -> Result<(), Error> {
        self.must(&["bootstrap", &self.domain, path_text(&self.unit)?])
    }

    fn require_unit(&self) -> Result<(), Error> {
        if self.unit.is_file() {
            return Ok(());
        }
        Err(fail("this runtime has no service; enable it first"))
    }

    /// Installs or updates the service, starts it now and at every login. Safe to repeat.
    pub fn enable(&self) -> Result<(), Error> {
        let changed = fs::read(&self.unit).ok().as_deref() != Some(self.text.as_bytes());
        if changed {
            write(&self.unit, self.text.as_bytes())?;
        }
        match self.manager {
            Manager::Launchd => {
                self.must(&["enable", &self.target()])?;
                if changed {
                    self.unload()?;
                }
                self.start()
            }
            Manager::Systemd => {
                self.must(&["daemon-reload"])?;
                self.must(&["enable", &self.name])?;
                self.must(&[if changed { "restart" } else { "start" }, &self.name])
            }
        }
    }

    /// Stops it, also after the next login. The settings stay.
    pub fn disable(&self) -> Result<(), Error> {
        if !self.unit.is_file() {
            return Ok(());
        }
        match self.manager {
            Manager::Launchd => {
                self.must(&["disable", &self.target()])?;
                self.unload()
            }
            Manager::Systemd => self.must(&["disable", "--now", &self.name]),
        }
    }

    pub fn start(&self) -> Result<(), Error> {
        self.require_unit()?;
        match self.manager {
            Manager::Launchd if self.loaded()?.is_some() => {
                self.must(&["kickstart", &self.target()])
            }
            Manager::Launchd => self.load(),
            Manager::Systemd => self.must(&["start", &self.name]),
        }
    }

    /// Ends active runs. The service starts again at the next login, unless it is disabled.
    pub fn stop(&self) -> Result<(), Error> {
        self.require_unit()?;
        match self.manager {
            Manager::Launchd => self.unload(),
            Manager::Systemd => self.must(&["stop", &self.name]),
        }
    }

    /// Also needed after an update of War Room, because the process keeps the old program.
    pub fn restart(&self) -> Result<(), Error> {
        self.require_unit()?;
        match self.manager {
            Manager::Launchd => {
                self.unload()?;
                self.load()
            }
            Manager::Systemd => self.must(&["restart", &self.name]),
        }
    }

    /// Stops the service and deletes its file.
    pub fn remove(&self) -> Result<(), Error> {
        if !self.unit.is_file() {
            return Ok(());
        }
        match self.manager {
            Manager::Launchd => {
                self.unload()?;
                // launchd keeps a `disabled` entry even after the file is gone.
                self.must(&["enable", &self.target()])?;
            }
            Manager::Systemd => self.must(&["disable", "--now", &self.name])?,
        }
        gone(fs::remove_file(&self.unit))?;
        match self.manager {
            Manager::Launchd => Ok(()),
            Manager::Systemd => self.must(&["daemon-reload"]),
        }
    }

    pub fn state(&self) -> Result<ServiceState, Error> {
        if !self.unit.is_file() {
            return Ok(ServiceState::default());
        }
        let text = |out: Output| String::from_utf8_lossy(&out.stdout).into_owned();
        let (at_login, pid) = match self.manager {
            Manager::Launchd => {
                let disabled = text(self.call(&["print-disabled", &self.domain])?);
                let quoted = format!("\"{}\"", self.name);
                let off = disabled
                    .lines()
                    .filter_map(|l| l.trim().strip_prefix(&quoted))
                    .any(|l| l.contains("disabled") || l.contains("true"));
                let shown = self.loaded()?.unwrap_or_default();
                let pid = shown.lines().find_map(|l| l.trim().strip_prefix("pid = "));
                (!off, pid.and_then(|p| p.parse().ok()))
            }
            Manager::Systemd => {
                let shown =
                    text(self.call(&["show", "--property=MainPID,UnitFileState", &self.name])?);
                let value = |key| shown.lines().find_map(|l| l.strip_prefix(key));
                let pid = value("MainPID=").and_then(|p| p.parse().ok());
                (value("UnitFileState=") == Some("enabled"), pid)
            }
        };
        let pid = pid.filter(|p| *p != 0);
        Ok(ServiceState {
            installed: true,
            at_login,
            running: pid.is_some(),
            pid,
        })
    }
}

/// A clean exit is final: the runtime ends that way when somebody has to fix something first.
fn launchd(name: &str, id: &str, war: &str, config: &str) -> String {
    let xml = |s: &str| {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    };
    let (war, config) = (xml(war), xml(config));
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{name}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{war}</string>
    <string>agent</string>
    <string>runtime</string>
    <string>run</string>
    <string>{id}</string>
    <string>--service</string>
  </array>
  <key>EnvironmentVariables</key>
  <dict><key>WAR_CONFIG_DIR</key><string>{config}</string></dict>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ThrottleInterval</key><integer>30</integer>
  <key>ExitTimeOut</key><integer>20</integer>
  <key>Umask</key><integer>63</integer>
  <key>StandardOutPath</key><string>/dev/null</string>
  <key>StandardErrorPath</key><string>/dev/null</string>
</dict>
</plist>
"#
    )
}

fn systemd(id: &str, war: &str, config: &str) -> String {
    let quoted = |s: &str| {
        s.replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('%', "%%")
    };
    // Only command lines expand `$`.
    let (war, config) = (quoted(war).replace('$', "$$"), quoted(config));
    format!(
        r#"[Unit]
Description=War Room agent runtime {id}
StartLimitIntervalSec=0

[Service]
Type=exec
ExecStart="{war}" agent runtime run {id} --service
Environment="WAR_CONFIG_DIR={config}"
Restart=on-failure
RestartSec=30
KillMode=mixed
TimeoutStopSec=20
UMask=0077

[Install]
WantedBy=default.target
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt as _;

    fn settings(dir: &Path) -> Settings {
        Settings::new(
            "0199f0c0-0000-7000-8000-000000000001",
            Endpoint::parse("wss://war.example").unwrap(),
            "scout",
            &"a".repeat(43),
            Adapter::Codex,
            "/bin/sh".into(),
            dir.into(),
        )
    }

    fn store(dir: &Path) -> Store {
        Store::new(&ConfigStore::at(dir.join("config & 100%")))
    }

    #[test]
    fn settings_stay_private_and_refuse_anything_that_could_become_an_option() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        assert!(store.list().unwrap().is_empty());
        let good = settings(dir.path());
        good.check_local().unwrap();
        let id = store.save(&good).unwrap();
        assert_eq!(store.load(&id).unwrap(), good);
        assert!(store.pause(&id, true).unwrap().paused);
        assert!(store.load(&id).unwrap().paused);
        let path = store.file(&id, ".json").unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode(&path), mode(path.parent().unwrap())), (0o600, 0o700));

        let refused: [fn(&mut Settings); 14] = [
            |s| s.profile = "default".into(),
            |s| s.workspace_id = "$(id)".into(),
            |s| s.identity_id = "short".into(),
            |s| s.model = Some("--dangerously-bypass-approvals-and-sandbox".into()),
            |s| s.model = Some("a b".into()),
            |s| s.executable = "codex".into(),
            |s| s.executable = "/bin/sh\n".into(),
            |s| s.cwd = "/".into(),
            |s| s.max_concurrent = 0,
            |s| s.timeout_secs = 1,
            |s| s.max_runs_per_hour = 1_000,
            |s| s.categories.clear(),
            |s| s.repos = ["/Users/me/app".to_owned()].into(),
            |s| s.label = "a\nb".into(),
        ];
        for (i, change) in refused.iter().enumerate() {
            let mut bad = good.clone();
            change(&mut bad);
            assert!(store.save(&bad).is_err(), "{i}");
        }

        // A file copied to another ID would run with the wrong key's lock.
        let other = "0".repeat(32);
        fs::copy(&path, store.file(&other, ".json").unwrap()).unwrap();
        let all = store.list().unwrap();
        assert_eq!(all.len(), 2);
        assert!(all[0].1.is_err() && all[1].1.is_ok());
        for bad in ["", "../config", &"g".repeat(32)] {
            assert!(store.load(bad).is_err() && store.remove(bad).is_err());
        }
        store.remove(&id).unwrap();
        store.remove(&id).unwrap();
        assert!(store.load(&id).is_err());
    }

    /// A stand-in for launchctl or systemctl that logs its arguments and remembers what is loaded.
    fn service(manager: Manager, dir: &Path) -> Service {
        let tool = dir.join("tool");
        let script = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$*" >>calls
[ "$1" != --user ] || shift
case "$1" in
  bootstrap) [ ! -e loaded ] || exit 5; touch loaded ;;
  bootout) rm -f loaded ;;
  enable) rm -f off ;;
  disable) touch off ;;
  print) [ -e loaded ] || exit 113; echo "	state = running"; echo "	pid = 42" ;;
  print-disabled) if [ -e off ]; then echo "	\"com.warroom.runtime.$ID\" => disabled"; fi ;;
  show) echo MainPID=42; if [ -e off ]; then echo UnitFileState=disabled; else echo UnitFileState=enabled; fi ;;
esac
"#;
        let id = settings(dir).id();
        fs::write(&tool, script.replace("$ID", &id)).unwrap();
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
        let war = Path::new("/Applications/War Room.app/Contents/MacOS/war");
        let units = dir.join("units");
        let service = Service::at(manager, tool, units, &store(dir), &id, war).unwrap();
        Service {
            domain: "gui/501".into(),
            ..service
        }
    }

    fn calls(dir: &Path) -> Vec<String> {
        let path = dir.join("calls");
        let text = fs::read_to_string(&path).unwrap_or_default();
        gone(fs::remove_file(path)).unwrap();
        let verb = |l: &str| {
            l.trim_start_matches("--user ")
                .split(' ')
                .next()
                .map(str::to_owned)
        };
        text.lines()
            .filter_map(verb)
            .filter(|v| !v.starts_with("print") && v != "show")
            .collect()
    }

    #[test]
    fn a_launchd_service_is_replaced_only_when_it_changed() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let service = service(Manager::Launchd, dir);
        assert_eq!(service.state().unwrap(), ServiceState::default());
        assert!(service.start().is_err());
        service.disable().unwrap();
        service.remove().unwrap();
        assert!(calls(dir).is_empty());

        service.enable().unwrap();
        assert_eq!(calls(dir), ["enable", "bootstrap"]);
        let state = service.state().unwrap();
        assert!(state.installed && state.at_login && state.running);
        assert_eq!(state.pid, Some(42));
        service.enable().unwrap();
        assert_eq!(calls(dir), ["enable", "kickstart"]);
        fs::write(&service.unit, "old").unwrap();
        service.enable().unwrap();
        assert_eq!(calls(dir), ["enable", "bootout", "bootstrap"]);
        service.restart().unwrap();
        assert_eq!(calls(dir), ["bootout", "bootstrap"]);
        service.disable().unwrap();
        assert_eq!(calls(dir), ["disable", "bootout"]);
        let state = service.state().unwrap();
        assert!(state.installed && !state.at_login && !state.running);
        service.remove().unwrap();
        assert!(!service.unit.exists() && !dir.join("off").exists());
    }

    #[test]
    fn a_systemd_service_uses_only_the_user_manager() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let service = service(Manager::Systemd, dir);
        service.enable().unwrap();
        service.stop().unwrap();
        service.disable().unwrap();
        let log = fs::read_to_string(dir.join("calls")).unwrap();
        assert!(log.lines().all(|l| l.starts_with("--user ")), "{log}");
        assert_eq!(
            calls(dir),
            ["daemon-reload", "enable", "restart", "stop", "disable"]
        );
        assert!(!service.state().unwrap().at_login);
        service.remove().unwrap();
        assert!(!service.unit.exists());
        assert!(service.unit_text().contains("config & 100%%\"\n"));
        let odd = systemd("id", r#"/a $b "c" %d\e/war"#, "/c $d");
        assert!(odd.contains(r#"ExecStart="/a $$b \"c\" %%d\\e/war" agent"#));
        assert!(odd.contains(r#""WAR_CONFIG_DIR=/c $d""#));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_property_list_is_valid_and_keeps_every_path_intact() {
        let tmp = tempfile::tempdir().unwrap();
        let service = service(Manager::Launchd, tmp.path());
        let path = tmp.path().join("test.plist");
        fs::write(&path, service.unit_text()).unwrap();
        let read = |key: &str| {
            let out = Command::new("/usr/bin/plutil")
                .args(["-extract", key, "raw", "-o", "-"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(out.status.success(), "{key}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
        };
        assert_eq!(
            read("ProgramArguments.0"),
            "/Applications/War Room.app/Contents/MacOS/war"
        );
        assert_eq!(read("ProgramArguments.5"), "--service");
        let config = tmp.path().join("config & 100%");
        assert_eq!(
            read("EnvironmentVariables.WAR_CONFIG_DIR"),
            config.to_str().unwrap()
        );
        assert_eq!(read("KeepAlive.SuccessfulExit"), "false");
    }
}
