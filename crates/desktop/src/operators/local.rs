//! Agents that this Mac runs by itself: set up, watched and stopped here, without a terminal.
//!
//! The files and the launchd service belong to `war_client::runtime`, which the CLI shares. The Keychain is only opened
//! after the user asks for it. Nothing here runs on the UI thread, and nothing on this Mac changes without a click.

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use gpui::PathPromptOptions;
#[cfg(not(test))]
use war_client::ConfigStore;
use war_client::{
    Endpoint, agent_label as profile_label,
    runtime::{self as rt, Access, Adapter, Phase, Report, Service, ServiceState, Store},
};
use war_identity::IdentityStore;

use super::*;

const HOURLY: [i64; 9] = [1, 2, 5, 10, 20, 30, 60, 90, 120];
const AT_ONCE: [i64; 6] = [1, 2, 3, 4, 6, 8];
const RUNNERS: [(Adapter, &str); 4] = [
    (Adapter::Codex, "Codex"),
    (Adapter::Claude, "Claude"),
    (Adapter::Gemini, "Gemini"),
    (Adapter::Custom, "Other"),
];
const ACCESS: [(Access, &str); 3] = [
    (Access::Inherit, "Runner’s settings"),
    (Access::ReadOnly, "Read only"),
    (Access::Edit, "Edit files"),
];

// ---------------------------------------------------------------- machine

/// An agent key in the Keychain, without its secret.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Key {
    pub profile: String,
    pub id: Id,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Ask {
    Enable,
    Disable,
    Restart,
    Remove,
}

/// What blocks: files, launchd and the Keychain. Tests put their own in place, so that none of them can ever reach the
/// user's services or keys.
pub(super) trait Machine: Send + Sync {
    fn store(&self) -> Store;
    fn keys(&self) -> Result<Vec<Key>, String>;
    fn find(&self, program: &str) -> Option<PathBuf>;
    fn state(&self, id: &str) -> Result<ServiceState, String>;
    fn tell(&self, id: &str, ask: Ask) -> Result<(), String>;
}

#[cfg_attr(test, allow(dead_code))]
struct ThisMac {
    store: Store,
    /// The profile of the person, which never becomes an agent.
    owner: Option<String>,
}

#[cfg_attr(test, allow(dead_code))]
impl ThisMac {
    fn service(&self, id: &str) -> Result<Service, String> {
        let app = std::env::current_exe().and_then(std::fs::canonicalize);
        let war = app.map_err(|e| e.to_string())?.with_file_name("war");
        Service::new(&self.store, id, &war).map_err(|e| e.to_string())
    }
}

impl Machine for ThisMac {
    fn store(&self) -> Store {
        self.store.clone()
    }
    fn keys(&self) -> Result<Vec<Key>, String> {
        let read = || -> Result<Vec<Key>, war_identity::StoreError> {
            let store = IdentityStore::open()?;
            let mut keys = vec![];
            for profile in store.list()? {
                if profile.as_str() == "default" || Some(profile.as_str()) == self.owner.as_deref()
                {
                    continue;
                }
                let key = store.load(&profile)?;
                if key.kind() == ActorKind::Agent {
                    keys.push(Key {
                        profile: profile.as_str().to_owned(),
                        id: key.public().id.clone(),
                    });
                }
            }
            Ok(keys)
        };
        read().map_err(|e| e.to_string())
    }
    fn find(&self, program: &str) -> Option<PathBuf> {
        rt::find_executable(program)
    }
    fn state(&self, id: &str) -> Result<ServiceState, String> {
        self.service(id)?.state().map_err(|e| e.to_string())
    }
    fn tell(&self, id: &str, ask: Ask) -> Result<(), String> {
        let service = self.service(id)?;
        if matches!(ask, Ask::Enable | Ask::Restart) {
            let app = std::env::current_exe().and_then(std::fs::canonicalize);
            let war = app.map_err(|e| e.to_string())?.with_file_name("war");
            if !war.is_file() {
                return Err("This copy of War Room has no war tool. Use the installed app.".into());
            }
        }
        let done = match ask {
            Ask::Enable => service.enable(),
            Ask::Disable => service.disable(),
            Ask::Restart => service.restart(),
            Ask::Remove => service.remove(),
        };
        done.map_err(|e| e.to_string())
    }
}

#[cfg(test)]
pub(super) struct TestMachine(pub Arc<dyn Machine>);
#[cfg(test)]
impl gpui::Global for TestMachine {}

fn machine(session: &Session, cx: &App) -> Option<Arc<dyn Machine>> {
    #[cfg(test)]
    return {
        let _ = session;
        cx.try_global::<TestMachine>().map(|m| m.0.clone())
    };
    #[cfg(not(test))]
    {
        let _ = cx;
        // The demo has no computer.
        if session.is_in_memory() {
            return None;
        }
        let store = Store::new(&ConfigStore::open().ok()?);
        let owner = session.profile().map(|p| p.identity.clone());
        Some(Arc::new(ThisMac { store, owner }))
    }
}

/// One runtime, as its files and launchd describe it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Runtime {
    pub id: String,
    pub settings: Result<rt::Settings, String>,
    pub service: Result<ServiceState, String>,
    pub report: Option<Report>,
}

fn gather(machine: &dyn Machine) -> Result<Vec<Runtime>, String> {
    let store = machine.store();
    let list = store.list().map_err(|e| e.to_string())?;
    let look = |(id, settings): (String, Result<rt::Settings, war_client::Error>)| Runtime {
        settings: settings.map_err(|e| e.to_string()),
        service: machine.state(&id),
        // An unreadable report says as little as none.
        report: store.report(&id).ok().flatten(),
        id,
    };
    Ok(list.into_iter().map(look).collect())
}

/// Stops everything, also what another workspace uses and what has damaged settings. Goes on after a failure.
fn stop_all(machine: &dyn Machine) -> Result<(), String> {
    let store = machine.store();
    let mut failed = vec![];
    let all = store.list().map_err(|e| e.to_string())?;
    // First nothing new, everywhere. Then end what runs, which can take a while for each.
    for (id, settings) in &all {
        if settings.is_ok()
            && let Err(e) = store.pause(id, true)
        {
            failed.push(e.to_string());
        }
    }
    for (id, _) in &all {
        if let Err(e) = machine.tell(id, Ask::Disable) {
            failed.push(e);
        }
        let report = store.report(id).ok().flatten();
        if machine.state(id).is_ok_and(|s| s.running) {
            failed.push("a runtime is still running".into());
        } else if report.is_some_and(|r| r.is_fresh(clock())) {
            // Somebody started it by hand. It takes nothing new, but only they can end it.
            failed.push("a runtime outside the service is paused, and still open".into());
        }
    }
    failed.sort();
    failed.dedup();
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("; ")),
    }
}

/// The local clock, which the runtime also writes in its reports.
fn clock() -> Millis {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as Millis)
}

impl Runtime {
    fn is_running(&self) -> bool {
        self.service.as_ref().is_ok_and(|s| s.running) || self.fresh(clock()).is_some()
    }
    fn fresh(&self, now: Millis) -> Option<&Report> {
        self.report.as_ref().filter(|r| r.is_fresh(now))
    }
    fn active(&self, now: Millis) -> usize {
        self.fresh(now).map_or(0, |r| r.active.len())
    }

    /// Whether it is running, from launchd and from its own fresh report, which can disagree.
    pub(super) fn words(&self, now: Millis) -> (Status, String) {
        if let Err(why) = &self.settings {
            return (Status::Failed, format!("Damaged settings: {why}"));
        }
        let paused = self.settings.as_ref().is_ok_and(|s| s.paused);
        let service = match &self.service {
            Ok(service) => service,
            Err(why) => return (Status::Failed, format!("launchd did not answer: {why}")),
        };
        if let Some(report) = self.fresh(now) {
            let outside = if service.running {
                ""
            } else {
                " outside the service"
            };
            return match (report.phase, report.active.len()) {
                (_, 0) if paused => (Status::Blocked, format!("Paused{outside}")),
                (_, n) if paused => (
                    Status::Working,
                    format!("Paused, {n} still running{outside}"),
                ),
                (_, n @ 1..) => (Status::Working, format!("Running {n}{outside}")),
                (Phase::Connecting, _) => (Status::Queued, format!("Connecting{outside}")),
                _ => (Status::Idle, format!("Ready for work{outside}")),
            };
        }
        if service.running {
            return (Status::Queued, "Started, no report yet".into());
        }
        let failed = self.report.as_ref().filter(|r| r.phase == Phase::Failed);
        match failed.and_then(|r| r.error.as_ref()) {
            Some(why) => (Status::Failed, format!("Stopped: {why}")),
            None if service.at_login => (Status::Failed, "Not running".into()),
            None => (Status::Idle, "Off".into()),
        }
    }
}

// ---------------------------------------------------------------- view

/// What is chosen for an agent before anything is written.
pub(super) struct Setup {
    pub key: Key,
    label: SharedString,
    pub adapter: Adapter,
    /// Where each known runner was found.
    found: Vec<(Adapter, PathBuf)>,
    pub program: Option<PathBuf>,
    pub folder: Option<PathBuf>,
    pub access: Access,
    pub(super) model: Entity<Input>,
    share_model: bool,
    /// How the workspace sees this computer. Its real name stays here.
    shown_as: Entity<Input>,
    repos: Entity<Input>,
    at_once: i64,
    minutes: i64,
    hourly: i64,
    /// It exists already. Whether it is running decides about the restart.
    before: Option<(rt::Settings, bool)>,
    _kept: Arc<()>,
}

pub(super) struct Check {
    pub name: &'static str,
    good: bool,
    text: String,
}

type Found = (Vec<Key>, Vec<(Adapter, PathBuf)>);

pub(super) struct Local {
    machine: Option<Arc<dyn Machine>>,
    /// One job at a time, so that a late start can never follow a stop.
    turn: Arc<Mutex<()>>,
    pub runtimes: Vec<Runtime>,
    error: Option<String>,
    looking: bool,
    /// What is being done, for people to read.
    pub busy: Option<&'static str>,
    /// More than one only while a stop waits for what came before it.
    jobs: usize,
    pub keys: Option<Found>,
    pub setup: Option<Setup>,
    pub checks: Option<(String, Vec<Check>)>,
}

impl Local {
    pub fn new(session: &Session, cx: &App) -> Self {
        Self {
            machine: machine(session, cx),
            turn: Arc::default(),
            runtimes: vec![],
            error: None,
            looking: false,
            busy: None,
            jobs: 0,
            keys: None,
            setup: None,
            checks: None,
        }
    }

    pub fn leave(&mut self) -> bool {
        self.setup.take().is_some() || self.checks.take().is_some() || self.keys.take().is_some()
    }

    fn heard(&mut self, list: Result<Vec<Runtime>, String>) -> bool {
        let (list, error) = match list {
            Ok(list) => (list, None),
            Err(why) => (self.runtimes.clone(), Some(why)),
        };
        let changed = (&self.runtimes, &self.error) != (&list, &error);
        (self.runtimes, self.error) = (list, error);
        changed
    }
}

fn server(session: &Session) -> Option<Endpoint> {
    #[cfg(feature = "demo")]
    if session.demo().is_some() {
        return Endpoint::parse("wss://demo.invalid").ok();
    }
    session.endpoint().cloned()
}

impl Operators {
    /// Reads the state of this Mac again.
    pub(super) fn look_local(&mut self, cx: &mut Context<Self>) {
        let Some(machine) = self.local.machine.clone() else {
            return;
        };
        if self.local.looking || self.local.busy.is_some() {
            return;
        }
        self.local.looking = true;
        let look = cx.background_spawn(async move { gather(&*machine) });
        cx.spawn(async move |this, cx| {
            let list = look.await;
            this.update(cx, |this, cx| {
                this.local.looking = false;
                // A job that began meanwhile knows better.
                if this.local.busy.is_none() && this.local.heard(list) {
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Does one thing on this Mac, to the end, even if the page is closed meanwhile.
    fn job<T: Send + 'static>(
        &mut self,
        what: &'static str,
        work: impl FnOnce(&dyn Machine) -> Result<T, String> + Send + 'static,
        then: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(machine) = self.local.machine.clone() else {
            return;
        };
        self.local.busy = Some(what);
        self.local.jobs += 1;
        let turn = self.local.turn.clone();
        let scope = self.session.read(cx).scope();
        let work = cx.background_spawn(async move {
            let _turn = turn.lock().unwrap_or_else(|e| e.into_inner());
            (work(&*machine), gather(&*machine))
        });
        cx.spawn(async move |this, cx| {
            let (result, list) = work.await;
            this.update(cx, |this, cx| {
                this.local.jobs -= 1;
                if this.local.jobs == 0 {
                    this.local.busy = None;
                }
                this.local.heard(list);
                cx.notify();
                match result {
                    Err(why) => this.say(Notice::error(sentence(&why)), cx),
                    // Another workspace is open now, and `then` may speak to it.
                    Ok(_) if this.session.read(cx).scope() != scope => {}
                    Ok(value) => then(this, value, cx),
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Never waits for the interface: it may follow anything that is still going on.
    pub(super) fn stop_this_mac(&mut self, cx: &mut Context<Self>) {
        self.local.setup = None;
        self.job(
            "Stopping every agent on this Mac…",
            stop_all,
            |this, (), cx| this.say(Notice::info("Every agent on this Mac is stopped."), cx),
            cx,
        );
    }

    fn find_keys(&mut self, cx: &mut Context<Self>) {
        self.job(
            "Checking local agent keys…",
            |machine| {
                let find = |(adapter, _): (Adapter, _)| {
                    let program = machine.find(adapter.as_str())?;
                    (adapter != Adapter::Custom).then_some((adapter, program))
                };
                Ok((
                    machine.keys()?,
                    RUNNERS.into_iter().filter_map(find).collect(),
                ))
            },
            |this, found, _| this.local.keys = Some(found),
            cx,
        );
    }

    pub(super) fn set_up(
        &mut self,
        key: Key,
        before: Option<(rt::Settings, bool)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let found = self.local.keys.as_ref().map(|k| k.1.clone());
        let found = found.unwrap_or_default();
        let named = RUNNERS
            .iter()
            .map(|r| r.0)
            .find(|a| key.profile.contains(a.as_str()));
        let adapter = before.as_ref().map(|(s, _)| s.adapter);
        let adapter = adapter.or(named).or(found.first().map(|f| f.0));
        let adapter = adapter.unwrap_or(Adapter::Codex);
        let old = before.as_ref().map(|(s, _)| s);
        let mut text = |label: &'static str, hint: &'static str, now: Option<String>| {
            let input = cx.new(|cx| Input::new(hint, window, cx).label(label));
            input.update(cx, |input, cx| input.set_text(now.unwrap_or_default(), cx));
            cx.subscribe_in(&input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::Escape) {
                    this.leave(window, cx);
                }
            })
            .detach();
            input
        };
        let model = text(
            "Model",
            "Runner’s default",
            old.and_then(|s| s.model.clone()),
        );
        let shown_as = old.map_or("Mac".into(), |s| s.label.clone());
        let shown_as = text("Shown as", "Mac", Some(shown_as));
        let repos = old.map(|s| join(&s.repos));
        let repos = text("Repositories", "Optional, such as acme/app", repos);
        // Consent is specific to the name shown when the owner ticked the box.
        cx.subscribe(&model, |this, _, event, cx| {
            if matches!(event, InputEvent::Changed)
                && let Some(setup) = &mut this.local.setup
            {
                setup.share_model = false;
                cx.notify();
            }
        })
        .detach();
        let label = match self.state(cx).identities.get(&key.id) {
            Some(identity) => identity.label.clone(),
            None => profile_label(&key.profile),
        };
        let place = |a: Adapter| found.iter().find(|f| f.0 == a).map(|f| f.1.clone());
        self.local.setup = Some(Setup {
            label: label.into(),
            adapter,
            program: old.map(|s| s.executable.clone()).or_else(|| place(adapter)),
            folder: old.map(|s| s.cwd.clone()),
            access: old.map(|s| s.access).unwrap_or_default(),
            model,
            share_model: old.is_some_and(|s| s.share_model),
            shown_as,
            repos,
            at_once: old.map_or(1, |s| s.max_concurrent.into()),
            minutes: old.map_or(30, |s| s.timeout_secs as i64 / 60),
            hourly: old.map_or(10, |s| s.max_runs_per_hour.into()),
            key,
            found,
            before,
            _kept: self.session.read(cx).protect_form(),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn choose_path(&self, folder: bool, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: !folder,
            directories: folder,
            multiple: false,
            prompt: Some(
                if folder {
                    "Choose folder"
                } else {
                    "Choose program"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let chosen = paths.await;
            this.update(cx, |this, cx| {
                let Some(setup) = &mut this.local.setup else {
                    return;
                };
                match chosen {
                    Ok(Ok(Some(mut paths))) => match folder {
                        true => setup.folder = paths.pop(),
                        false => setup.program = paths.pop(),
                    },
                    Ok(Ok(None)) => {}
                    _ => this.say(Notice::error("Couldn’t open the file picker."), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The approval: writes the settings, starts the service and allows automatic runs, in this order. Every step before
    /// a failure is harmless by itself, because the server sends nothing to an agent that is not allowed.
    pub(super) fn turn_on(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let (Some(setup), Some(endpoint)) = (&self.local.setup, server(session)) else {
            return;
        };
        let (Some(program), Some(folder)) = (setup.program.clone(), setup.folder.clone()) else {
            return;
        };
        let state = self.state(cx);
        let Some(workspace) = &state.workspace else {
            return;
        };
        let mut settings = match &setup.before {
            // What this page does not show stays as the CLI left it.
            Some((before, _)) => before.clone(),
            None => rt::Settings::new(
                &workspace.id,
                endpoint,
                &setup.key.profile,
                &setup.key.id,
                setup.adapter,
                program.clone(),
                folder.clone(),
            ),
        };
        (settings.adapter, settings.executable, settings.cwd) = (setup.adapter, program, folder);
        settings.label = setup.shown_as.read(cx).text().trim().to_owned();
        settings.repos = names(setup.repos.read(cx).text());
        let model = setup.model.read(cx).text().trim().to_owned();
        settings.model = Some(model).filter(|m| !m.is_empty());
        settings.share_model = setup.share_model && settings.model.is_some();
        settings.access = setup.access;
        settings.max_concurrent = setup.at_once as u32;
        settings.timeout_secs = setup.minutes as u64 * 60;
        settings.max_runs_per_hour = setup.hourly as u32;
        let running = setup.before.as_ref().map(|(_, running)| *running);
        let repos = settings.repos.clone();
        let id = setup.key.id.clone();
        let (at_once, limit) = (settings.max_concurrent, setup.minutes * MINUTE);
        self.job(
            if running.is_some() {
                "Saving…"
            } else {
                "Turning on…"
            },
            move |machine| {
                settings.check_local().map_err(|e| e.to_string())?;
                let runtime = machine.store().save(&settings).map_err(|e| e.to_string())?;
                match running {
                    None => machine.tell(&runtime, Ask::Enable),
                    Some(true) => machine.tell(&runtime, Ask::Restart),
                    Some(false) => Ok(()),
                }
            },
            move |this, (), cx| {
                (this.local.setup, this.local.keys) = (None, None);
                // A change of local settings says nothing about the permission in the workspace.
                if running.is_some() {
                    return;
                }
                let state = this.state(cx);
                let known = state.ops.operators.get(&id).map(|o| o.settings.clone());
                if known.as_ref().is_some_and(|s| s.enabled) {
                    return;
                }
                let settings = Settings {
                    enabled: true,
                    ..known.unwrap_or(Settings {
                        max_concurrent: at_once,
                        max_run_ms: limit.min(ops::RUN_MAX_MS),
                        repos,
                        ..Settings::default()
                    })
                };
                let action = Action::ConfigureOperator {
                    operator: id,
                    settings,
                };
                this.act(
                    action,
                    Some("It starts work as soon as something is assigned."),
                    cx,
                );
            },
            cx,
        );
    }

    fn ask_service(&mut self, id: String, what: &'static str, ask: Ask, cx: &mut Context<Self>) {
        self.job(
            what,
            move |machine| {
                let store = machine.store();
                if ask == Ask::Enable {
                    // To turn it on is to want work from it.
                    store.pause(&id, false).map_err(|e| e.to_string())?;
                }
                machine.tell(&id, ask)?;
                if ask == Ask::Remove {
                    store.remove(&id).map_err(|e| e.to_string())?;
                }
                Ok(())
            },
            |_, (), _| {},
            cx,
        );
    }

    fn pause_local(&mut self, id: String, paused: bool, cx: &mut Context<Self>) {
        self.job(
            if paused { "Pausing…" } else { "Resuming…" },
            move |machine| {
                let store = machine.store();
                store
                    .pause(&id, paused)
                    .map(drop)
                    .map_err(|e| e.to_string())
            },
            |_, (), _| {},
            cx,
        );
    }

    /// Looks at everything that has to be right on this Mac. It opens the Keychain, so only on request.
    pub(super) fn diagnose(&mut self, runtime: &Runtime, cx: &mut Context<Self>) {
        let runtime = runtime.clone();
        let id = runtime.id.clone();
        self.job(
            "Checking…",
            move |machine| Ok(checks(machine, &runtime)),
            move |this, checks, _| this.local.checks = Some((id, checks)),
            cx,
        );
    }

    // ------------------------------------------------------------ rows

    pub(super) fn this_mac(&self, state: &State, cx: &Context<Self>) -> Div {
        let local = &self.local;
        let session = self.session.read(cx);
        let here = |runtime: &&Runtime| match &runtime.settings {
            Ok(s) => {
                let workspace = state
                    .workspace
                    .as_ref()
                    .is_some_and(|w| w.id == s.workspace_id);
                workspace && server(session).is_some_and(|e| e == s.endpoint)
            }
            // Nobody can tell which workspace it was for.
            Err(_) => true,
        };
        let (shown, others): (Vec<_>, Vec<_>) = local.runtimes.iter().partition(here);
        let on = |r: &Runtime| r.is_running() || r.service.as_ref().is_ok_and(|s| s.at_login);
        let running = local.runtimes.iter().any(on);
        let idle = local.busy.is_none();
        let available = local.machine.is_some() && session.me().is_human();
        let heading = self
            .heading("This Mac", local.busy.unwrap_or_default())
            .when(!local.runtimes.is_empty(), |el| {
                el.child(
                    self.risky(
                        "stop-mac",
                        "Stop all here",
                        "Stop all agents on this Mac",
                        |this, _, cx| this.stop_this_mac(cx),
                        cx,
                    )
                    .disabled(!running && idle),
                )
            })
            .when(available && local.setup.is_none(), |el| {
                el.child(match local.keys {
                    Some(_) => self.cancel(cx),
                    None => self
                        .button(
                            "find",
                            "Set up an agent",
                            |this, window, cx| {
                                window.focus(&this.focus, cx);
                                this.find_keys(cx);
                            },
                            cx,
                        )
                        .disabled(!idle),
                })
            });
        div()
            .child(heading)
            .when_some(local.error.as_ref().filter(|_| idle), |el, why| {
                el.child(crate::settings::warning("runtime-error", why.clone()))
            })
            .children(self.setup_rows(state, cx))
            .children(shown.iter().enumerate().map(|(index, runtime)| {
                self.runtime(state, runtime, cx)
                    .when(index == 0, |el| el.layout_probe("runtime-row"))
            }))
            .when(
                shown.is_empty() && local.setup.is_none() && local.keys.is_none(),
                |el| {
                    el.child(quiet_row(match available {
                        true => "No agent runs here on its own.",
                        false => "Not available here.",
                    }))
                },
            )
            .when(!others.is_empty(), |el| {
                let words = match others.len() {
                    1 => "1 more in another workspace".to_owned(),
                    n => format!("{n} more in other workspaces"),
                };
                el.child(quiet_row(words))
            })
    }

    fn runtime(&self, state: &State, runtime: &Runtime, cx: &Context<Self>) -> Stateful<Div> {
        let session = self.session.read(cx);
        let now = clock();
        let row_id = SharedString::from(format!("runtime-{}", runtime.id));
        let open = self.open.as_ref() == Some(&row_id);
        let (mark, words) = runtime.words(now);
        let settings = runtime.settings.as_ref().ok();
        let key = settings.and_then(|s| state.identities.get(&s.identity_id));
        let name = match (key, settings) {
            (Some(key), _) => key.label.clone(),
            (None, Some(s)) => profile_label(&s.profile),
            (None, None) => "Unknown agent".into(),
        };
        let face = settings.map_or(Face::Nobody, |s| Face::Agent(s.identity_id.clone()));
        let folder = settings.and_then(|s| s.cwd.file_name());
        let folder = folder.map(|f| f.to_string_lossy().into_owned());
        div()
            .id(row_id.clone())
            .role(gpui::Role::ListItem)
            .aria_label(format!("{name} on this Mac: {words}"))
            .child(
                setting_row()
                    .child(face.draw(session, MEDIUM).mr(px(4.)))
                    .child(
                        one_line("name", name.clone())
                            .flex_1()
                            .min_w(px(68.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .children(folder.map(|f| cell("folder", f, px(130.)).text_color(color::MUTED)))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .min_w(px(190.))
                            .max_w(gpui::relative(0.5))
                            .child(status("state", mark))
                            .child(one_line("words", words).text_color(tint(mark))),
                    )
                    .child(self.opener(row_id, &format!("{name} on this Mac"), cx)),
            )
            .when(open, |el| {
                el.children(self.runtime_details(runtime, now, cx))
            })
    }

    fn runtime_details(
        &self,
        runtime: &Runtime,
        now: Millis,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let mut rows = vec![];
        let idle = self.local.busy.is_none();
        let id = runtime.id.clone();
        let running = runtime.is_running();
        let active = runtime.active(now);
        let service = runtime.service.clone().unwrap_or_default();
        let remove = {
            let id = id.clone();
            self.risky(
                format!("remove-{id}"),
                "Remove",
                if active > 0 {
                    "Remove and stop runs"
                } else {
                    "Remove from this Mac"
                },
                move |this, _, cx| this.ask_service(id.clone(), "Removing…", Ask::Remove, cx),
                cx,
            )
            .disabled(!idle)
        };

        let Ok(settings) = &runtime.settings else {
            let words = "Remove it, then set the agent up again.";
            rows.push(
                line("Settings")
                    .child(value("damaged", words))
                    .child(remove)
                    .into_any_element(),
            );
            return rows;
        };

        let words = match (&runtime.service, service.pid) {
            (Err(why), _) => why.clone(),
            (Ok(s), Some(pid)) if s.at_login => format!("Starts at login · Process {pid}"),
            (Ok(_), Some(pid)) => format!("Process {pid}"),
            (Ok(s), None) if s.at_login => "Starts at login · Not running".into(),
            _ => "Off".into(),
        };
        let (to, again) = (id.clone(), id.clone());
        let on = service.at_login || running;
        rows.push(
            line("Service")
                .child(value("service", words))
                .when(service.running, |el| {
                    el.child(
                        self.risky(
                            format!("restart-{id}"),
                            "Restart",
                            if active > 0 {
                                "Restart and stop runs"
                            } else {
                                "Restart now"
                            },
                            move |this, _, cx| {
                                this.ask_service(again.clone(), "Restarting…", Ask::Restart, cx)
                            },
                            cx,
                        )
                        .disabled(!idle),
                    )
                })
                .child(match on {
                    true => self
                        .risky(
                            format!("off-{id}"),
                            "Turn off",
                            if active > 0 {
                                "Turn off and stop runs"
                            } else {
                                "Turn off now"
                            },
                            move |this, _, cx| {
                                this.ask_service(to.clone(), "Turning off…", Ask::Disable, cx)
                            },
                            cx,
                        )
                        .disabled(!idle),
                    false => self
                        .risky(
                            format!("on-{id}"),
                            "Turn on",
                            "Run without asking",
                            move |this, _, cx| {
                                this.ask_service(to.clone(), "Turning on…", Ask::Enable, cx)
                            },
                            cx,
                        )
                        .disabled(!idle),
                })
                .into_any_element(),
        );

        let paused = settings.paused;
        let to = id.clone();
        let words = match (paused, active) {
            (true, 0) => "Paused on this Mac".to_owned(),
            (true, n) => format!("Paused on this Mac. {n} still running."),
            (false, _) => "Takes work".into(),
        };
        rows.push(
            line("Intake")
                .child(value("intake", words))
                .child(
                    self.button(
                        "pause",
                        if paused { "Resume" } else { "Pause new work" },
                        move |this, window, cx| {
                            // It is disabled until this is done, and would lose the keys anyway.
                            window.focus(&this.focus, cx);
                            this.pause_local(to.clone(), !paused, cx);
                        },
                        cx,
                    )
                    .disabled(!idle),
                )
                .into_any_element(),
        );

        let runner = RUNNERS
            .iter()
            .find(|r| r.0 == settings.adapter)
            .map_or("", |r| r.1);
        let access = ACCESS
            .iter()
            .find(|a| a.0 == settings.access)
            .map_or("", |a| a.1);
        let mut words = vec![runner.to_owned()];
        words.extend(settings.model.clone());
        words.push(access.into());
        words.push(format!("{} at once", settings.max_concurrent));
        words.push(span(settings.timeout_secs as Millis * 1000));
        words.push(format!("{} an hour", settings.max_runs_per_hour));
        let before = (settings.clone(), service.running);
        rows.push(
            line("Runner")
                .child(value("runner", words.join(" · ")))
                .child(
                    self.button(
                        "change",
                        "Change…",
                        move |this, window, cx| {
                            let (settings, _) = &before;
                            let key = Key {
                                profile: settings.profile.clone(),
                                id: settings.identity_id.clone(),
                            };
                            this.open = None;
                            this.set_up(key, Some(before.clone()), window, cx);
                        },
                        cx,
                    )
                    .disabled(!idle),
                )
                .into_any_element(),
        );
        rows.push(
            line("Folder")
                .child(value("folder-path", settings.cwd.display().to_string()))
                .into_any_element(),
        );

        let words = match &runtime.report {
            None => "None yet".to_owned(),
            Some(r) => {
                let mut words = format!("{} · War Room {}", time::short(r.updated_at), r.version);
                if let Some(why) = &r.error {
                    words = format!("{words} · {why}");
                }
                words
            }
        };
        let logs = self
            .local
            .machine
            .as_ref()
            .and_then(|m| m.store().logs(&id).ok());
        let probe = runtime.clone();
        rows.push(
            line("Last report")
                .child(value("report", words))
                .children(logs.filter(|_| runtime.report.is_some()).map(|logs| {
                    self.button(
                        "logs",
                        "Show logs",
                        move |_, _, cx| cx.reveal_path(&logs),
                        cx,
                    )
                }))
                .child(
                    self.button(
                        "check",
                        "Check",
                        move |this, window, cx| {
                            window.focus(&this.focus, cx);
                            this.diagnose(&probe, cx);
                        },
                        cx,
                    )
                    .disabled(!idle),
                )
                .into_any_element(),
        );
        if let Some((_, checks)) = self.local.checks.as_ref().filter(|c| c.0 == id) {
            rows.extend(checks.iter().map(|check| {
                let mark = if check.good {
                    Status::Done
                } else {
                    Status::Failed
                };
                line(check.name)
                    .child(status("mark", mark))
                    .child(value("check", check.text.clone()).text_color(tint(mark)))
                    .into_any_element()
            }));
            rows.push(self.server_check(settings, cx).into_any_element());
        }
        rows.push(
            line("")
                .child(div().flex_1())
                .child(remove)
                .into_any_element(),
        );
        rows
    }

    /// The other half of the diagnosis: what the workspace knows about this agent.
    fn server_check(&self, settings: &rt::Settings, cx: &Context<Self>) -> Stateful<Div> {
        let state = self.state(cx);
        let id = &settings.identity_id;
        let current = self.facts.states.get(id).copied();
        let (mark, words) = match current {
            None => (
                Status::Failed,
                "The workspace does not know this key.".into(),
            ),
            Some(current) => operator_words(&state.ops, id, current),
        };
        let good = !matches!(
            current,
            None | Some(
                OperatorState::Disabled
                    | OperatorState::Offline
                    | OperatorState::Revoked
                    | OperatorState::Unresponsive
            )
        ) && mark != Status::Failed;
        let mark = if good { Status::Done } else { Status::Failed };
        line("Workspace")
            .child(status("workspace-mark", mark))
            .child(value("workspace-check", words).text_color(tint(mark)))
    }

    fn setup_rows(&self, state: &State, cx: &Context<Self>) -> Option<Div> {
        let Some(setup) = &self.local.setup else {
            let (keys, _) = self.local.keys.as_ref()?;
            return Some(self.key_rows(state, keys, cx));
        };
        let idle = self.local.busy.is_none();
        let path = |path: &Option<PathBuf>, none: &'static str| match path {
            Some(path) => tidy(path),
            None => none.into(),
        };
        let program = path(&setup.program, "Not found on this Mac");
        let ready = setup.program.is_some() && setup.folder.is_some();
        let restarts = setup.before.as_ref().is_some_and(|(_, running)| *running);
        let (words, label) = match (&setup.before, restarts) {
            (None, _) => (
                "Starts at login and runs assigned work here without asking.",
                "Turn on",
            ),
            (_, true) => ("Restarts now. That stops its runs.", "Save and restart"),
            _ => ("Applies when it is turned on.", "Save"),
        };
        let stepper = |id: &'static str,
                       name: &'static str,
                       value: (i64, &[i64]),
                       shown: String,
                       set: fn(&mut Setup, i64)| {
            let change = move |this: &mut Self, n: i64, _: &mut Context<Self>| {
                if let Some(setup) = &mut this.local.setup {
                    set(setup, n);
                }
            };
            self.stepper(id, name, value, shown, change, cx)
        };
        let choices = |id: &'static str| {
            div()
                .id(id)
                .role(gpui::Role::TabList)
                .flex()
                .flex_none()
                .gap(px(4.))
        };
        Some(
            div()
                .layout_probe("local-setup")
                .child(
                    line("Agent")
                        .child(value("agent", setup.label.clone()).font_weight(FontWeight::MEDIUM)),
                )
                .child(
                    line("Runner").child(choices("runners").children(RUNNERS.map(
                        |(adapter, name)| {
                            war_ui::text_tab(name, name, setup.adapter == adapter).on_click(
                                cx.listener(move |this, _, _, cx| {
                                    if let Some(setup) = &mut this.local.setup
                                        && setup.adapter != adapter
                                    {
                                        let found = setup.found.iter().find(|f| f.0 == adapter);
                                        setup.program = found.map(|f| f.1.clone());
                                        setup.adapter = adapter;
                                        setup.model.update(cx, |input, cx| input.set_text("", cx));
                                        setup.share_model = false;
                                    }
                                    cx.notify();
                                }),
                            )
                        },
                    ))),
                )
                .child(
                    line("Program")
                        .child(value("program", program).text_color(match setup.program {
                            Some(_) => color::MUTED,
                            None => color::ACTION,
                        }))
                        .child(self.button(
                            "choose-program",
                            "Choose program…",
                            |this, _, cx| this.choose_path(false, cx),
                            cx,
                        )),
                )
                .child(
                    line("Folder")
                        .child(
                            value(
                                "cwd",
                                path(&setup.folder, "Where it works, such as a checkout"),
                            )
                            .text_color(match setup.folder {
                                Some(_) => color::TEXT,
                                None => color::MUTED,
                            }),
                        )
                        .child(self.button(
                            "choose-folder",
                            "Choose folder…",
                            |this, _, cx| this.choose_path(true, cx),
                            cx,
                        )),
                )
                .child(line("Access").child(choices("access").children(ACCESS.map(
                    |(access, name)| {
                        war_ui::text_tab(name, name, setup.access == access).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(setup) = &mut this.local.setup {
                                    setup.access = access;
                                }
                                cx.notify();
                            },
                        ))
                    },
                ))))
                .child(
                    line("Model")
                        .child(field().flex_1().child(setup.model.clone()))
                        .when(!setup.model.read(cx).text().trim().is_empty(), |row| {
                            row.child(
                                checkbox("share-model", setup.share_model, "Show in workspace")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(setup) = &mut this.local.setup {
                                            setup.share_model = !setup.share_model;
                                            cx.notify();
                                        }
                                    })),
                            )
                        }),
                )
                .child(line("Shown as").child(field().flex_1().child(setup.shown_as.clone())))
                .child(line("Repositories").child(field().flex_1().child(setup.repos.clone())))
                .child(line("Runs at once").child(stepper(
                    "at-once",
                    "runs at once",
                    (setup.at_once, &AT_ONCE),
                    setup.at_once.to_string(),
                    |s, n| s.at_once = n,
                )))
                .child(line("Time per run").child(stepper(
                    "time",
                    "time for each run",
                    (setup.minutes, &MINUTES),
                    span(setup.minutes * MINUTE),
                    |s, n| s.minutes = n,
                )))
                .child(line("Runs per hour").child(stepper(
                    "hourly",
                    "runs an hour",
                    (setup.hourly, &HOURLY),
                    setup.hourly.to_string(),
                    |s, n| s.hourly = n,
                )))
                .child(
                    setting_row()
                        .id("setup-consent")
                        .child(one_line("consent", words).flex_1())
                        .child(self.cancel(cx))
                        .child(
                            self.button(
                                "turn-on",
                                label,
                                |this, window, cx| {
                                    window.focus(&this.focus, cx);
                                    this.turn_on(cx);
                                },
                                cx,
                            )
                            .primary()
                            .disabled(!ready || !idle),
                        ),
                ),
        )
    }

    /// Agents whose key is both in this Keychain and in this workspace, and that have no runtime yet.
    fn key_rows(&self, state: &State, keys: &[Key], cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let now = session.now();
        let mine = |key: &&Key| {
            let known = state.identities.get(&key.id);
            known.is_some_and(|i| {
                i.kind == ActorKind::Agent
                    && i.member_id == session.me().member_id
                    && i.is_active(now)
            }) && !self.local.runtimes.iter().any(|r| {
                r.settings.as_ref().is_ok_and(|s| {
                    s.identity_id == key.id
                        && state
                            .workspace
                            .as_ref()
                            .is_some_and(|w| w.id == s.workspace_id)
                })
            })
        };
        let keys: Vec<_> = keys.iter().filter(mine).collect();
        div()
            .when(keys.is_empty(), |el| {
                el.child(quiet_row(
                    "No other agent on this Mac is in this workspace. Add one in Settings, Agents.",
                ))
            })
            .children(keys.into_iter().map(|key| {
                let label = state.identities[&key.id].label.clone();
                let to = key.clone();
                setting_row()
                    .id(SharedString::from(format!("key-{}", key.id)))
                    .child(Face::Agent(key.id.clone()).draw(session, MEDIUM).mr(px(4.)))
                    .child(value("name", label.clone()))
                    .child(
                        self.button(
                            "set-up",
                            "Set up",
                            move |this, window, cx| this.set_up(to.clone(), None, window, cx),
                            cx,
                        )
                        .aria_label(format!("Set up {label}")),
                    )
            }))
    }
}

/// `~/Projects/app`
fn tidy(path: &Path) -> String {
    let home = std::env::home_dir();
    match home.as_ref().and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn checks(machine: &dyn Machine, runtime: &Runtime) -> Vec<Check> {
    let check = |name, result: Result<String, String>| Check {
        name,
        good: result.is_ok(),
        text: result.unwrap_or_else(|why| sentence(&why).to_string()),
    };
    let settings = runtime.settings.clone();
    let place = settings.clone().and_then(|s| {
        s.check_local().map_err(|e| e.to_string())?;
        Ok("The program and the folder are there.".into())
    });
    let key = settings.and_then(|s| {
        let keys = machine.keys()?;
        match keys.iter().find(|k| k.profile == s.profile) {
            Some(key) if key.id == s.identity_id => Ok("The key is in the Keychain.".into()),
            Some(_) => Err("The key was replaced. Set the agent up again.".to_owned()),
            None => Err("The key is not in the Keychain.".into()),
        }
    });
    let service = machine
        .state(&runtime.id)
        .and_then(|s| match (s.running, s.at_login) {
            (true, true) => Ok("Running, and starts at login.".into()),
            (true, false) => Err("Running, but it will not start at login.".to_owned()),
            (false, _) => Err("Not running.".into()),
        });
    let report = match machine.store().report(&runtime.id) {
        Err(e) => Err(e.to_string()),
        Ok(None) => Err("It has never reported.".into()),
        Ok(Some(r)) if r.is_fresh(clock()) => {
            Ok(format!("Reported {}.", time::short(r.updated_at)))
        }
        Ok(Some(r)) => Err(match r.error {
            Some(why) => why,
            None => format!("Silent since {}.", time::short(r.updated_at)),
        }),
    };
    vec![
        check("Files", place),
        check("Key", key),
        check("Process", service),
        check("Report", report),
    ]
}
