//! Finds newer versions of War Room, and installs and opens them when somebody asks. See docs/distribution.md.
//!
//! A bundle comes from the workspace server, or lies on this Mac. Neither is trusted: the installed `war update` decides
//! about each one, and checks it again before it replaces the app. The app that runs goes on until it is relaunched.
//!
//! Check on connection, foregrounding and request. An open app also checks once an hour.

#[cfg(test)]
mod tests;

use std::{
    cmp::Reverse,
    env, fs,
    future::ready,
    io, mem,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Div, Entity, Global, PromptLevel, Role, SharedString, Stateful, Task,
    Window, div, prelude::*, px,
};
use serde_json::Value;
use tokio::{runtime::Handle, task::AbortHandle};
use war_client::{
    Client, Status,
    release::{self, Download},
};
use war_core::Id;
use war_ui::{Button, Icon, IconButton, RADIUS, color};

use crate::{
    app,
    layout_probe::LayoutProbe,
    look::one_line,
    session::{Phase, Session, sentence},
};

/// The same as of `war`, or every update would look installed or missing.
const CURRENT: &str = env!("CARGO_PKG_VERSION");
/// The least time between two checks that only follow a return to the window.
const PAUSE: Duration = Duration::from_secs(60);
const INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How long the bar says that there is nothing to do.
const PASSING: Duration = Duration::from_secs(6);
const MAX_CHARS: usize = 160;

type Version = [u64; 3];

/// A bundle that is newer than this app, if its name is right.
struct Candidate {
    version: Version,
    path: PathBuf,
    /// Deletes the file at the end.
    _download: Option<Download>,
}

enum Step {
    Idle,
    /// `war update` accepts it. `error` is why it could not be installed.
    Found {
        candidate: Candidate,
        error: Option<SharedString>,
    },
    Installing(Version),
    /// In the place of this app, whoever put it there.
    Installed(Version),
}

/// Where things are on this Mac.
struct Places {
    /// The program that verifies and installs.
    war: Option<PathBuf>,
    /// `WAR_UPDATE_BUNDLE`: a bundle, or a folder of them.
    named: Option<PathBuf>,
    /// Without it, bundles are here. macOS asks before an app may read it.
    downloads: Option<PathBuf>,
}

pub struct Updates {
    session: Entity<Session>,
    places: Places,
    step: Step,
    checking: Option<Task<()>>,
    /// Somebody waits for the check.
    asked: bool,
    /// How the last check ended, for when it found nothing.
    said: Option<Result<(), SharedString>>,
    /// A release on the server that `war update` did not accept. It is fetched again only for somebody who asks.
    refused: Option<Version>,
    /// The connection that the last check used.
    connection: Option<Id>,
    checked: Option<Instant>,
    /// The bar is on screen.
    shown: bool,
    hiding: Option<Task<()>>,
    /// Something was still on its way when somebody wanted to relaunch.
    hurry: bool,
    leaving: Option<Task<()>>,
}

struct Shared(Entity<Updates>);
impl Global for Shared {}

/// What there is to say, and the one thing to do about it.
struct Line {
    text: SharedString,
    failed: bool,
    button: Option<Button>,
}

// ---------------------------------------------------------------- the app

/// Only for the app itself. Without this, in tests and in the demo, nothing is ever looked for.
pub fn start(session: &Entity<Session>, cx: &mut App) {
    let places = Places {
        war: beside_this(),
        named: env::var_os("WAR_UPDATE_BUNDLE")
            .filter(|path| !path.is_empty())
            .map(Into::into),
        downloads: env::home_dir().map(|home| home.join("Downloads")),
    };
    // The installer swaps the whole .app. Remember the destination before the
    // old bundle moves, so Relaunch always opens the newly installed copy.
    if let Some(app) = places.war.as_ref().and_then(|war| war.ancestors().nth(3)) {
        cx.set_restart_path(app.to_owned());
    }
    let updates = cx.new(|cx| Updates::new(session.clone(), places, cx));
    cx.set_global(Shared(updates));
}

/// From the menu. The answer appears in the window.
pub fn ask(cx: &mut App) {
    // Later, because the window that passed the action on is still busy with it.
    cx.defer(|cx| {
        if let Some(updates) = global(cx) {
            app::show(cx).detach();
            updates.update(cx, |this, cx| {
                this.shown = true;
                this.check(true, cx);
            });
        }
    });
}

/// Somebody returned to the window, perhaps from building or copying a bundle.
pub fn came_back(cx: &mut App) {
    if let Some(updates) = global(cx) {
        updates.update(cx, |this, cx| this.check_if_due(cx));
    }
}

/// A line below everything else in the window, so that it covers nothing.
pub fn bar(cx: &App) -> Option<impl IntoElement + use<>> {
    let updates = global(cx)?;
    let updates = updates.read(cx);
    // The splash stays alone.
    if !updates.shown || is_opening(updates.session.read(cx)) {
        return None;
    }
    let line = updates.line().filter(|line| !line.text.is_empty())?;
    let bar = div()
        .id("update-bar")
        .layout_probe("update-bar")
        .role(if line.failed {
            Role::Alert
        } else {
            Role::Status
        })
        .aria_label(line.text.clone())
        // A click leaves the keys where they are, such as in a text.
        .capture_any_mouse_down(|_, window, _| window.prevent_default())
        .min_w_0()
        .flex()
        .items_center()
        .min_h(px(44.))
        .pl(px(14.))
        .pr(px(8.))
        .py(px(7.))
        .gap(px(6.))
        .rounded(RADIUS * 1.5)
        .bg(color::FRAME)
        .child(words(&line).mr(px(10.)))
        .children(line.button)
        .child(
            IconButton::new("dismiss-update", Icon::Cross, "Dismiss").on_click(|_, _, cx| {
                if let Some(updates) = global(cx) {
                    updates.update(cx, |this, cx| this.show(false, cx));
                }
            }),
        );
    Some(div().flex_none().flex().px(px(16.)).pb(px(8.)).child(bar))
}

/// Beside the version in the settings.
pub fn controls(cx: &App) -> Vec<AnyElement> {
    let Some(updates) = global(cx) else {
        return vec![];
    };
    let line = updates.read(cx).line();
    let line = line.unwrap_or(Line {
        text: SharedString::default(),
        failed: false,
        button: None,
    });
    // The Settings row stays one line. Hover reveals a long failure in full,
    // and the separate update notice can still show the entire message.
    let text = one_line("update-text", line.text.clone())
        .flex_1()
        .ml(px(6.))
        .text_color(if line.failed {
            color::ACTION
        } else {
            color::MUTED
        });
    let check = || button("Check for updates", |this, _, cx| this.check(true, cx)).quiet();
    vec![
        text.into_any_element(),
        line.button.unwrap_or_else(check).text().into_any_element(),
    ]
}

/// An error is never cut.
fn words(line: &Line) -> Stateful<Div> {
    if line.failed {
        let text = div().id("update-text").min_w_0();
        text.text_color(color::ACTION).child(line.text.clone())
    } else {
        one_line("update-text", line.text.clone())
    }
}

/// It keeps the keyboard focus from one step to the next, because the ID is always the same.
fn button(
    label: &'static str,
    run: fn(&mut Updates, &mut Window, &mut Context<Updates>),
) -> Button {
    Button::new("update", label).on_click(move |_, window, cx| {
        if let Some(updates) = global(cx) {
            updates.update(cx, |this, cx| run(this, window, cx));
        }
    })
}

fn global(cx: &App) -> Option<Entity<Updates>> {
    cx.try_global::<Shared>().map(|shared| shared.0.clone())
}

fn is_opening(session: &Session) -> bool {
    *session.phase() == Phase::Starting && !matches!(session.status(), Status::Offline { .. })
}

impl Updates {
    fn new(session: Entity<Session>, places: Places, cx: &mut Context<Self>) -> Self {
        // Nothing else would delete a downloaded bundle.
        cx.on_app_quit(|this, _| {
            (this.checking, this.step) = (None, Step::Idle);
            ready(())
        })
        .detach();
        let mut this = Self {
            session,
            places,
            step: Step::Idle,
            checking: None,
            asked: false,
            said: None,
            refused: None,
            connection: None,
            checked: None,
            shown: false,
            hiding: None,
            hurry: false,
            leaving: None,
        };
        // A build that cannot be updated never looks by itself.
        if this.places.war.is_some() {
            cx.observe(&this.session, |this, _, cx| this.session_changed(cx))
                .detach();
            this.session_changed(cx);
            // A release can arrive while the same window and connection stay open.
            // A weak handle lets a closed app and its pending download go away.
            cx.spawn(async move |updates, cx| {
                loop {
                    cx.background_executor().timer(INTERVAL).await;
                    if updates
                        .update(cx, |this, cx| this.check_if_due(cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }
        this
    }

    fn line(&self) -> Option<Line> {
        let line = |text: String, button| Line {
            text: text.into(),
            failed: false,
            button,
        };
        let failed = |why: &SharedString, button| Line {
            text: why.clone(),
            failed: true,
            button: Some(button),
        };
        Some(match &self.step {
            Step::Idle if self.checking.is_some() && self.asked => line("Checking…".into(), None),
            Step::Idle => match self.said.as_ref()? {
                Ok(()) => line("Up to date".into(), None),
                Err(why) => failed(
                    why,
                    button("Retry", |this, _, cx| this.check(true, cx)).quiet(),
                ),
            },
            Step::Found {
                candidate,
                error: None,
            } => line(
                format!("{} is available", name(candidate.version)),
                Some(button("Install", |this, _, cx| this.install(cx))),
            ),
            Step::Found {
                error: Some(why), ..
            } => failed(why, button("Retry", |this, _, cx| this.install(cx))),
            Step::Installing(version) => {
                line(name(*version), Some(button("Installing…", |_, _, _| {})))
            }
            Step::Installed(version) => {
                let text = if self.hurry {
                    "Still sending. Relaunch when it is done".into()
                } else {
                    format!("{} is installed", name(*version))
                };
                line(text, Some(button("Relaunch", Self::relaunch)))
            }
        })
    }

    fn show(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        // The bar and the settings are parts of other views.
        cx.refresh_windows();
    }

    // ------------------------------------------------------------ checking

    fn check_if_due(&mut self, cx: &mut Context<Self>) {
        let now = cx.background_executor().now();
        if self.checked.is_some_and(|at| now - at >= PAUSE)
            && self.checking.is_none()
            && !matches!(self.step, Step::Installing(_) | Step::Installed(_))
        {
            self.check(false, cx);
        }
    }

    /// Check right away after signing in or reconnecting.
    fn session_changed(&mut self, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        let connection = session.connection();
        let first = self.checked.is_none() && !is_opening(session);
        if self.hurry && !session.is_busy() {
            self.hurry = false;
            cx.refresh_windows();
        }
        if connection == self.connection && !first {
            return;
        }
        self.connection = connection;
        // The old connection cannot answer any more, and a check would keep it open.
        let stopped = self.checking.take().is_some();
        if first || stopped || self.connection.is_some() {
            self.check(stopped && self.asked, cx);
        }
    }

    fn check(&mut self, asked: bool, cx: &mut Context<Self>) {
        cx.refresh_windows();
        let Some(war) = self.places.war.clone() else {
            let why = "This build was not installed, so it cannot update itself.";
            self.said = Some(Err(why.into()));
            return;
        };
        let done = matches!(self.step, Step::Installing(_) | Step::Installed(_));
        // Somebody who asks gets a more thorough check than the one that may be on its way.
        if done || self.checking.is_some() && (self.asked || !asked) {
            return;
        }
        self.asked = asked;
        self.checked = Some(cx.background_executor().now());
        self.hiding = None;

        let session = self.session.read(cx);
        let first_look = self.places.named.is_none() && asked;
        let downloads = self.places.downloads.clone();
        let downloads = downloads.filter(|_| asked || session.prefs.downloads);
        let folder = self.places.named.clone().or(downloads);
        let server = session.release_client().ok_or(if session.is_online() {
            "Only a person’s key can get updates from the server."
        } else {
            "Offline. War Room looks for updates when it is connected."
        });
        // What was found before is still there.
        let mut floor = match &self.step {
            Step::Found { candidate, .. } => candidate.version,
            _ => current(),
        };
        let refused = self.refused.filter(|_| !asked).unwrap_or_default();
        self.checking = Some(cx.spawn(async move |this, cx| {
            // First what is on this Mac, so that it does not wait for a server.
            let program = war.clone();
            let local = cx
                .background_spawn(async move { look(&program, folder.as_deref(), floor) })
                .await;
            if let Some(version) = local.installed {
                this.update(cx, |this, cx| this.installed(version, cx)).ok();
                return;
            }
            let mut problem = local.problem;
            if let Some(candidate) = local.found {
                floor = candidate.version;
                this.update(cx, |this, cx| this.found(candidate, None, cx))
                    .ok();
            }
            if first_look && local.read {
                this.update(cx, |this, cx| {
                    this.session.update(cx, |session, cx| {
                        session.edit_prefs(|prefs| prefs.downloads = true, cx)
                    })
                })
                .ok();
            }

            let fetched = match server {
                Ok((runtime, client)) => fetch(runtime, client, floor.max(refused)).await,
                Err(why) => Err(why.into()),
            };
            let mut refused = None;
            match fetched {
                Ok(None) => {}
                Ok(Some(candidate)) => {
                    let (candidate, verdict) = cx
                        .background_spawn(async move {
                            let verdict = verify(&war, &candidate);
                            (candidate, verdict)
                        })
                        .await;
                    match verdict {
                        Ok(()) => {
                            this.update(cx, |this, cx| this.found(candidate, None, cx))
                                .ok();
                        }
                        Err(why) => {
                            refused = Some(candidate.version);
                            problem = problem.or(Some(why));
                        }
                    }
                }
                Err(why) => problem = problem.or(Some(why)),
            }
            this.update(cx, |this, cx| {
                this.refused = refused.or(this.refused);
                this.ended(problem, cx);
            })
            .ok();
        }));
    }

    fn ended(&mut self, problem: Option<SharedString>, cx: &mut Context<Self>) {
        self.checking = None;
        let passing = matches!(self.step, Step::Idle) && problem.is_none();
        self.said = Some(problem.map_or(Ok(()), Err));
        self.hiding = passing.then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(PASSING).await;
                this.update(cx, |this, cx| this.show(false, cx)).ok();
            })
        });
        cx.refresh_windows();
    }

    fn found(&mut self, candidate: Candidate, error: Option<SharedString>, cx: &mut Context<Self>) {
        self.step = Step::Found { candidate, error };
        self.show(true, cx);
    }

    fn installed(&mut self, version: Version, cx: &mut Context<Self>) {
        self.checking = None;
        // Final. `war` is the new one now, so it would not find this version again.
        self.step = Step::Installed(version);
        self.show(true, cx);
    }

    // ------------------------------------------------------------ installing

    fn install(&mut self, cx: &mut Context<Self>) {
        let Some(war) = self.places.war.clone() else {
            return;
        };
        let candidate = match mem::replace(&mut self.step, Step::Idle) {
            Step::Found { candidate, .. } => candidate,
            // Pressed twice.
            other => return self.step = other,
        };
        self.checking = None;
        self.step = Step::Installing(candidate.version);
        self.show(true, cx);
        let installing = cx.background_spawn(async move {
            let result = install(&war, &candidate);
            // Without the file, only a new check can lead anywhere.
            (candidate.path.is_file().then_some(candidate), result)
        });
        cx.spawn(async move |this, cx| {
            let (candidate, result) = installing.await;
            this.update(cx, |this, cx| match (result, candidate) {
                (Ok(version), _) => this.installed(version, cx),
                (Err(why), Some(candidate)) => this.found(candidate, Some(why), cx),
                (Err(why), None) => {
                    (this.step, this.said) = (Step::Idle, Some(Err(why)));
                    this.show(true, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Quits, and opens the new version. What is on its way arrives first, and drafts are lost only with consent.
    /// The session writes the preferences when the app quits.
    fn relaunch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.leaving.is_some() {
            return;
        }
        let session = self.session.read(cx);
        self.hurry = session.is_busy();
        cx.refresh_windows();
        if self.hurry {
            return;
        }
        if !self.session.read(cx).has_unsent() {
            return cx.restart();
        }
        let answer = window.prompt(
            PromptLevel::Warning,
            "Relaunch and discard your drafts?",
            Some("What you have written but not sent will be lost."),
            &["Cancel", "Discard and Relaunch"],
            cx,
        );
        self.leaving = Some(cx.spawn(async move |this, cx| {
            let discard = answer.await == Ok(1);
            this.update(cx, |this, cx| {
                this.leaving = None;
                this.hurry = discard && this.session.read(cx).is_busy();
                cx.refresh_windows();
                if discard && !this.hurry {
                    cx.restart();
                }
            })
            .ok();
        }));
    }
}

// ---------------------------------------------------------------- bundles

/// What one look at this Mac tells. It blocks for as long as the programs run.
#[derive(Default)]
struct Local {
    installed: Option<Version>,
    found: Option<Candidate>,
    /// Why there may be more than was found.
    problem: Option<SharedString>,
    /// The folder could be read.
    read: bool,
}

fn look(war: &Path, folder: Option<&Path>, floor: Version) -> Local {
    let mut local = Local {
        installed: installed(war),
        ..Local::default()
    };
    let Some(folder) = folder.filter(|_| local.installed.is_none()) else {
        return local;
    };
    match bundles(folder, floor) {
        Ok(candidates) => {
            local.read = true;
            for candidate in candidates {
                match verify(war, &candidate) {
                    Ok(()) => {
                        local.found = Some(candidate);
                        break;
                    }
                    Err(why) => local.problem = local.problem.or(Some(why)),
                }
            }
        }
        Err(error) => {
            eprintln!("war-desktop: {}: {error}", folder.display());
            let place = folder.file_name().unwrap_or(folder.as_os_str());
            let why = match error.kind() {
                io::ErrorKind::PermissionDenied => "macOS does not let War Room read",
                _ => "Could not read",
            };
            local.problem = Some(short(&format!("{why} {}", place.display())));
        }
    }
    local
}

/// The newest first. The name is only a hint: `war update` compares it with the signed version.
fn bundles(folder: &Path, floor: Version) -> io::Result<Vec<Candidate>> {
    let paths = if fs::metadata(folder)?.is_dir() {
        let entries = fs::read_dir(folder)?.map(|entry| Ok(entry?.path()));
        entries.collect::<io::Result<Vec<_>>>()?
    } else {
        vec![folder.to_owned()]
    };
    let suffix = format!("-{}.warroom", release::target());
    let candidate = |path: PathBuf| {
        let name = path.file_name()?.to_str()?;
        let version = name.strip_prefix("war-room-")?.strip_suffix(&suffix)?;
        let version = release::parse_version(version)?;
        (version > floor).then_some(Candidate {
            version,
            path,
            _download: None,
        })
    };
    let mut candidates: Vec<_> = paths.into_iter().filter_map(candidate).collect();
    candidates.sort_by_key(|candidate| Reverse(candidate.version));
    Ok(candidates)
}

/// Gets the server's release if it is newer than `floor`. To drop this is to stop, and lets go of the connection.
async fn fetch(
    runtime: Handle,
    client: Client,
    floor: Version,
) -> Result<Option<Candidate>, SharedString> {
    struct Stop(AbortHandle);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.abort();
        }
    }
    let floor = number(floor);
    let download = runtime.spawn(async move { release::download(&client, &floor).await });
    let _stop = Stop(download.abort_handle());
    let download = match download.await {
        Ok(download) => download.map_err(|why| short(&why))?,
        Err(_) => return Err("The download stopped.".into()),
    };
    Ok(download.and_then(|download| {
        Some(Candidate {
            version: release::parse_version(download.version())?,
            path: download.path().to_owned(),
            _download: Some(download),
        })
    }))
}

/// Has the installed `war` check the bundle: its signature, its contents, and whose code it is. Nothing changes.
fn verify(war: &Path, candidate: &Candidate) -> Result<(), SharedString> {
    let report = run(war, candidate, true)?;
    let version = number(candidate.version);
    if report["update_available"] == true && report["latest"] == version {
        Ok(())
    } else {
        Err(format!("{} is not an update.", name(candidate.version)).into())
    }
}

/// Has the installed `war` check the bundle once more, and replace the app with it in one step.
fn install(war: &Path, candidate: &Candidate) -> Result<Version, SharedString> {
    let report = run(war, candidate, false);
    // What is there counts, and not what was said. Somebody can have run `war update` in a terminal meanwhile.
    installed(war).ok_or_else(|| match report {
        Err(why) => why,
        Ok(_) => "The update was not installed.".into(),
    })
}

fn run(war: &Path, candidate: &Candidate, check: bool) -> Result<Value, SharedString> {
    let mut command = Command::new(war);
    command
        .args(["--json", "update"])
        .args(check.then_some("--check"))
        .env("WAR_UPDATE_BUNDLE", &candidate.path)
        .stdin(Stdio::null());
    let output = command
        .output()
        .map_err(|error| short(&format!("cannot run war: {error}")))?;
    let said = if output.status.success() {
        output.stdout
    } else {
        output.stderr
    };
    let last = said
        .split(|byte| *byte == b'\n')
        .rfind(|line| !line.is_empty());
    let mut answer: Value = serde_json::from_slice(last.unwrap_or_default()).unwrap_or_default();
    if answer["ok"] == true {
        return Ok(answer["data"].take());
    }
    let why = answer["error"]["message"].as_str();
    let why = why.unwrap_or("the update could not be checked");
    // All of it, which is more than people want to read.
    eprintln!("war-desktop: {}: {why:?}", candidate.path.display());
    if !check && why.contains("Operation not permitted") {
        return Err(
            "Allow War Room in System Settings, Privacy & Security, App Management.".into(),
        );
    }
    let path = candidate.path.display().to_string();
    Err(short(&why.replace(&path, &name(candidate.version))))
}

/// The version in the place of this app, if it is newer than the one that runs.
fn installed(war: &Path) -> Option<Version> {
    let mut command = Command::new(war);
    let output = command
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .ok()?;
    let said = String::from_utf8(output.stdout).ok()?;
    let version = release::parse_version(said.trim_end().strip_prefix("war ")?)?;
    (output.status.success() && version > current()).then_some(version)
}

/// The `war` of the same installed app. A development build has none, and cannot be updated.
fn beside_this() -> Option<PathBuf> {
    let war = fs::canonicalize(env::current_exe().ok()?)
        .ok()?
        .with_file_name("war");
    let app = war.ancestors().nth(3)?;
    let installed = app.extension()? == "app" && app.join("Contents/MacOS/war") == war;
    (installed && war.is_file()).then_some(war)
}

fn current() -> Version {
    // Nothing is newer than an unknown version.
    release::parse_version(CURRENT).unwrap_or([u64::MAX; 3])
}

fn number([major, minor, patch]: Version) -> String {
    format!("{major}.{minor}.{patch}")
}

fn name(version: Version) -> String {
    format!("War Room {}", number(version))
}

/// The first statement of an error as one sentence. A server or a system program wrote it, so no character of it may
/// hide or reorder others.
fn short(why: &str) -> SharedString {
    let odd = |c: char| {
        c.is_control()
            || matches!(c, '\u{61c}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    let why = why.split("; ").next().unwrap_or_default();
    let why = why.replace(odd, " ");
    let mut why = why.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = why.char_indices().nth(MAX_CHARS) {
        why.truncate(end);
        why.push('…');
    }
    sentence(&why)
}
