//! `war agent runtime`: an optional background host for one local agent. See `docs/v2-runtime.md`.

pub(super) mod host;
mod process;

use super::{agent_key, wake};
use crate::output::{Code, Error, Out, Result, line, table};
use crate::session::{Ctx, unexpected};
use clap::{Args, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use war_client::{
    Mode, Start,
    runtime::{self, Service, Settings, Store, find_executable},
};
use war_core::{ActorKind, is_valid_op_id, ops::Category};
use war_protocol::{Query, QueryResult};

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Run a local agent in the background when War Room dispatches work to it
    #[command(subcommand)]
    Runtime(Cmd),
}

#[derive(Subcommand)]
pub enum Cmd {
    /// Set up this machine for one agent and start it now and at every login. Repeat it to change options
    #[command(
        after_help = "Example: war --profile=scout --workspace=ID agent runtime install codex --cwd ~/code/app. \
        Each run can use model credits. The runner keeps its own sandbox and approvals."
    )]
    Install(Box<Install>),
    /// List the runtimes on this machine
    List,
    /// Show the settings, the service and recent runs
    Status(Pick),
    /// Check everything that a run needs, without starting an agent
    Doctor(Pick),
    /// Start now and at every login
    Enable(Pick),
    /// Stop now and stay off. Keeps the settings
    Disable(Pick),
    /// Start the service until the next logout
    Start(Pick),
    /// End active runs and stop until the next login
    Stop(Pick),
    /// End active runs and start again, for example after an update
    Restart(Pick),
    /// Take no new work on this machine. Active runs finish
    Pause(Pick),
    /// Take new work again
    Resume(Pick),
    /// Stop and delete the service, the settings and the logs
    Uninstall(Pick),
    /// Run in the foreground until Ctrl-C, printing JSON lines
    Run {
        #[command(flatten)]
        pick: Pick,
        /// Started by launchd or systemd: print nothing, and end cleanly if only a person can help
        #[arg(long, hide = true)]
        service: bool,
    },
}

#[derive(Args)]
pub struct Pick {
    /// Runtime ID [default: the one that matches --profile and --workspace]
    #[arg(value_name = "RUNTIME")]
    id: Option<String>,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Adapter {
    Codex,
    Claude,
    Gemini,
    /// Your own program. It gets the prompt on stdin, IDs in WAR_* variables and no arguments
    Custom,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Access {
    /// Whatever the runner's own configuration allows
    Inherit,
    /// The runner's read-only or plan mode
    ReadOnly,
    /// Edit files in the folder without asking
    Edit,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Allow {
    /// Assigned tasks, requested changes and answers
    Work,
    Review,
    Question,
}

#[derive(Args)]
pub struct Install {
    #[arg(value_enum)]
    adapter: Adapter,
    /// Find the agent's key by its fingerprint instead of --profile (requires --endpoint)
    #[arg(long = "id", value_name = "FINGERPRINT")]
    key: Option<String>,
    /// Program to start [default: found by name]
    #[arg(long, value_name = "PATH", required_if_eq("adapter", "custom"))]
    exec: Option<PathBuf>,
    /// Trusted checkout in which the agent works [default: the current directory]
    #[arg(long, value_name = "PATH")]
    cwd: Option<PathBuf>,
    /// Model name for the runner. Empty for the runner's own default
    #[arg(long, value_name = "NAME")]
    model: Option<String>,
    /// Report this model name to workspace members. Off by default. Use --share-model=false to stop reporting.
    #[arg(long, num_args = 0..=1, require_equals = true, default_missing_value = "true")]
    share_model: Option<bool>,
    #[arg(long, value_enum)]
    access: Option<Access>,
    /// Requests that may start the agent on this machine [default: all that its owner enabled]
    #[arg(long, value_enum, value_delimiter = ',')]
    allow: Vec<Allow>,
    /// Runs at the same time [default: 1]
    #[arg(long, value_name = "N")]
    max_concurrent: Option<u32>,
    /// Most time for one run, for example 45m [default: 30m]
    #[arg(long, value_name = "DURATION", value_parser = crate::args::duration)]
    max_time: Option<Duration>,
    /// Runs started within any hour [default: 10]
    #[arg(long, value_name = "N")]
    max_per_hour: Option<u32>,
    /// Repository available here, such as acme/app. Members can see it
    #[arg(long, value_name = "NAME", value_delimiter = ',')]
    repo: Vec<String>,
    /// Name of this machine that members see [default: Mac or Linux]
    #[arg(long, value_name = "TEXT")]
    label: Option<String>,
    /// Save the settings without installing or starting a service
    #[arg(long)]
    no_service: bool,
}

pub(crate) async fn agent(ctx: &Ctx, cmd: AgentCmd) -> Result<Out> {
    let AgentCmd::Runtime(cmd) = cmd;
    let reads = matches!(cmd, Cmd::List | Cmd::Status(_) | Cmd::Doctor(_));
    if !reads && std::env::var_os("WAR_INBOX_KIND").is_some() {
        return Err(Error::new(
            Code::Denied,
            "an agent cannot change the runtime that started it",
        ));
    }
    let store = Store::new(&ctx.config);
    match cmd {
        Cmd::Install(args) => install(ctx, &store, *args),
        Cmd::List => list(&store),
        Cmd::Status(pick) => status(&store, &find(ctx, &store, pick)?.0),
        Cmd::Doctor(pick) => {
            let (id, settings) = find(ctx, &store, pick)?;
            doctor(ctx, &store, &id, &settings).await
        }
        Cmd::Enable(pick) => control(ctx, &store, pick, Service::enable),
        Cmd::Disable(pick) => control(ctx, &store, pick, Service::disable),
        Cmd::Start(pick) => control(ctx, &store, pick, Service::start),
        Cmd::Stop(pick) => control(ctx, &store, pick, Service::stop),
        Cmd::Restart(pick) => control(ctx, &store, pick, Service::restart),
        Cmd::Pause(pick) => pause(ctx, &store, pick, true),
        Cmd::Resume(pick) => pause(ctx, &store, pick, false),
        Cmd::Uninstall(pick) => uninstall(ctx, &store, pick),
        Cmd::Run { pick, service } => {
            let (id, _) = find(ctx, &store, pick)?;
            if let Err(e) = host::run(ctx, store.clone(), id.clone(), service).await {
                // A conflict means that another process runs, and the status is about that one.
                if e.code != Code::Conflict {
                    failed(&store, &id, &e)?;
                }
                // A failure makes the service manager start again. That does not help here.
                if !(service && matches!(e.code, Code::Denied | Code::Usage)) {
                    return Err(e);
                }
            }
            Ok(Out::new(json!({ "id": id, "stopped": true }), ""))
        }
    }
}

/// A service has no terminal, so this is the only place where a person can see why it ended.
fn failed(store: &Store, id: &str, error: &Error) -> Result<()> {
    let report = store.report(id).ok().flatten();
    let report = runtime::Report {
        version: env!("CARGO_PKG_VERSION").into(),
        pid: std::process::id(),
        phase: runtime::Phase::Failed,
        updated_at: super::local_now(),
        error: Some(error.message.clone()),
        active: report.as_ref().map_or(vec![], |r| r.active.clone()),
        recent: report.map_or(vec![], |r| r.recent),
    };
    Ok(store.save_report(id, &report)?)
}

/// Never guesses between two agents.
fn find(ctx: &Ctx, store: &Store, pick: Pick) -> Result<(String, Settings)> {
    if let Some(id) = pick.id {
        let settings = store.load(&id)?;
        return Ok((id, settings));
    }
    let (profile, workspace) = (&ctx.global.profile, &ctx.global.workspace);
    let mut found = store.list()?;
    found.retain(|(_, settings)| {
        settings.as_ref().is_ok_and(|s| {
            profile.as_ref().is_none_or(|p| *p == s.profile)
                && workspace.as_ref().is_none_or(|w| *w == s.workspace_id)
        })
    });
    match (found.pop(), found.is_empty()) {
        (Some((id, settings)), true) => Ok((id, settings?)),
        (None, _) => Err(Error::new(
            Code::NotConfigured,
            "no matching runtime on this machine; see `war agent runtime install --help`",
        )),
        _ => Err(Error::usage(
            "several runtimes match; name one from `war agent runtime list`",
        )),
    }
}

fn service(store: &Store, id: &str) -> Result<Service> {
    let war = std::env::current_exe().map_err(|e| Error::new(Code::Internal, e.to_string()))?;
    Ok(Service::new(store, id, &war)?)
}

fn install(ctx: &Ctx, store: &Store, args: Install) -> Result<Out> {
    let (place, key) = match &args.key {
        Some(id) => agent_key(ctx, id)?,
        None => {
            wake::Listener::validate_scope(ctx)?;
            let place = ctx.place()?;
            let key = crate::session::keys()?.load(&place.identity)?;
            (place, key)
        }
    };
    if key.kind() != ActorKind::Agent || !is_valid_op_id(&place.workspace_id) {
        return Err(Error::new(
            Code::Denied,
            "a runtime needs this workspace's delegated agent key",
        ));
    }
    let adapter = match args.adapter {
        Adapter::Codex => runtime::Adapter::Codex,
        Adapter::Claude => runtime::Adapter::Claude,
        Adapter::Gemini => runtime::Adapter::Gemini,
        Adapter::Custom => runtime::Adapter::Custom,
    };
    let here = |path: PathBuf| {
        std::path::absolute(&path).map_err(|e| Error::usage(format!("{}: {e}", path.display())))
    };
    let executable = match args.exec {
        Some(path) => here(path)?,
        None => find_executable(adapter.as_str()).ok_or_else(|| {
            let name = adapter.as_str();
            Error::new(
                Code::NotConfigured,
                format!("{name} is not installed; use --exec PATH"),
            )
        })?,
    };
    let mut settings = Settings::new(
        &place.workspace_id,
        place.endpoint,
        place.identity.as_str(),
        &key.public().id,
        adapter,
        executable,
        // The real folder: a link that changes later must not move the agent somewhere else.
        here(args.cwd.clone().unwrap_or_else(|| ".".into()))?
            .canonicalize()
            .map_err(|e| Error::usage(format!("--cwd: {e}")))?,
    );
    // Options that are not repeated keep their values. That includes the name of this host.
    if let Ok(old) = store.load(&settings.id()) {
        let cwd = if args.cwd.is_some() {
            settings.cwd.clone()
        } else {
            old.cwd.clone()
        };
        // Another runner does not know the old one's models.
        let model = old.model.clone().filter(|_| old.adapter == adapter);
        settings = Settings {
            endpoint: settings.endpoint,
            profile: settings.profile,
            adapter,
            executable: settings.executable,
            cwd,
            share_model: old.share_model && model.is_some(),
            model,
            ..old
        };
    }
    if let Some(model) = args.model {
        let model = Some(model).filter(|m| !m.is_empty());
        settings.share_model &= settings.model == model;
        settings.model = model;
    }
    if let Some(share) = args.share_model {
        if share && settings.model.is_none() {
            return Err(Error::usage("set --model before sharing its name"));
        }
        settings.share_model = share;
    }
    if let Some(access) = args.access {
        settings.access = match access {
            Access::Inherit => runtime::Access::Inherit,
            Access::ReadOnly => runtime::Access::ReadOnly,
            Access::Edit => runtime::Access::Edit,
        };
    }
    if !args.allow.is_empty() {
        let category = |a: &Allow| match a {
            Allow::Work => Category::Work,
            Allow::Review => Category::Review,
            Allow::Question => Category::Question,
        };
        settings.categories = args.allow.iter().map(category).collect();
    }
    if !args.repo.is_empty() {
        settings.repos = args.repo.into_iter().collect::<BTreeSet<_>>();
    }
    settings.label = args.label.unwrap_or(settings.label);
    settings.max_concurrent = args.max_concurrent.unwrap_or(settings.max_concurrent);
    settings.timeout_secs = args.max_time.map_or(settings.timeout_secs, |d| d.as_secs());
    settings.max_runs_per_hour = args.max_per_hour.unwrap_or(settings.max_runs_per_hour);
    settings
        .check_local()
        .map_err(|e| Error::usage(e.to_string()))?;
    let id = store.save(&settings)?;
    if !args.no_service {
        service(store, &id)?.enable()?;
    }
    status(store, &id)
}

fn list(store: &Store) -> Result<Out> {
    let mut rows = Vec::new();
    let mut data = Vec::new();
    for (id, settings) in store.list()? {
        match settings {
            Ok(s) => {
                let row = describe(store, &id, &s)?;
                rows.push(vec![
                    id,
                    s.profile,
                    s.adapter.as_str().into(),
                    row["state"].as_str().unwrap_or_default().into(),
                    s.cwd.display().to_string(),
                ]);
                data.push(row);
            }
            Err(e) => {
                rows.push(vec![
                    id.clone(),
                    String::new(),
                    String::new(),
                    "damaged".into(),
                    e.to_string(),
                ]);
                data.push(json!({ "id": id, "state": "damaged", "error": e.to_string() }));
            }
        }
    }
    let human = if rows.is_empty() {
        "No runtimes on this machine.\n".to_owned()
    } else {
        table(&["RUNTIME", "AGENT", "RUNNER", "STATE", "FOLDER"], &rows)
    };
    Ok(Out::new(json!({ "runtimes": data }), human))
}

/// `state` is what a person wants to know first. A foreground run counts as well as the service.
fn describe(store: &Store, id: &str, settings: &Settings) -> Result<Value> {
    let service = service(store, id)?.state()?;
    let report = store.report(id)?;
    let fresh = report.as_ref().filter(|r| r.is_fresh(super::local_now()));
    let state = match (fresh, &report) {
        (Some(r), _) => json!(r.phase),
        (None, Some(r)) if r.phase == runtime::Phase::Failed => json!("failed"),
        (None, _) if service.running => json!("starting"),
        _ => json!("stopped"),
    };
    Ok(json!({
        "id": id, "state": state, "settings": settings, "service": service, "report": report,
        "logs": store.logs(id)?,
    }))
}

fn status(store: &Store, id: &str) -> Result<Out> {
    let settings = store.load(id)?;
    let data = describe(store, id, &settings)?;
    let s = &settings;
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let service = &data["service"];
    let mut human = format!(
        "runtime     {id}\nstate       {}{}\nagent       {} in {}\nrunner      {} ({})\nfolder      {}\n\
         limits      {} at once, {} each, {} per hour\nservice     {}\n",
        word(&data["state"]),
        if s.paused { ", paused here" } else { "" },
        line(&s.profile),
        line(&s.workspace_id),
        s.adapter.as_str(),
        line(&s.executable.display().to_string()),
        line(&s.cwd.display().to_string()),
        s.max_concurrent,
        minutes(s.timeout_secs),
        s.max_runs_per_hour,
        match (&service["installed"], &service["at_login"]) {
            (Value::Bool(true), Value::Bool(true)) => "starts at login",
            (Value::Bool(true), _) => "disabled",
            _ => "not installed",
        },
    );
    if let Some(model) = &s.model {
        let visibility = if s.share_model {
            "shared with workspace"
        } else {
            "local only"
        };
        human += &format!("model       {model} ({visibility})\n");
    }
    if let Some(report) = store.report(id)? {
        if let Some(error) = &report.error {
            human += &format!("problem     {}\n", line(error));
        }
        for run in &report.active {
            human += &format!(
                "running     #{} since {}\n",
                run.task_number,
                crate::render::when(run.started_at, super::local_now())
            );
        }
        for run in report.recent.iter().take(5) {
            human += &format!(
                "recent      #{} {}\n",
                run.task_number,
                line(run.outcome.as_deref().unwrap_or_default())
            );
        }
    }
    Ok(Out::new(data, human))
}

fn control(
    ctx: &Ctx,
    store: &Store,
    pick: Pick,
    action: fn(&Service) -> std::result::Result<(), war_client::Error>,
) -> Result<Out> {
    let (id, _) = find(ctx, store, pick)?;
    action(&service(store, &id)?)?;
    status(store, &id)
}

fn pause(ctx: &Ctx, store: &Store, pick: Pick, paused: bool) -> Result<Out> {
    let (id, _) = find(ctx, store, pick)?;
    store.pause(&id, paused)?;
    status(store, &id)
}

fn uninstall(ctx: &Ctx, store: &Store, pick: Pick) -> Result<Out> {
    // An ID also removes settings that cannot be read any more.
    let id = match pick.id {
        Some(id) => id,
        None => find(ctx, store, pick)?.0,
    };
    service(store, &id)?.remove()?;
    store.remove(&id)?;
    Ok(Out::new(
        json!({ "id": id, "removed": true }),
        "Removed. The agent keeps its key and its access to the workspace.\n",
    ))
}

async fn doctor(ctx: &Ctx, store: &Store, id: &str, s: &Settings) -> Result<Out> {
    let mut checks: Vec<(&str, std::result::Result<String, String>)> = Vec::new();
    checks.push((
        "runner and folder",
        s.check_local()
            .map(|()| s.cwd.display().to_string())
            .map_err(|e| e.to_string()),
    ));
    if s.adapter == runtime::Adapter::Codex {
        let inside = s.cwd.ancestors().any(|dir| dir.join(".git").exists());
        checks.push((
            "git repository",
            inside
                .then(String::new)
                .ok_or("Codex refuses to run outside a git repository".into()),
        ));
    }
    checks.push((
        "service",
        match service(store, id).and_then(|service| Ok(service.state()?)) {
            Ok(state) if state.running => Ok("running".into()),
            Ok(state) if !state.installed => Err("not installed; use `enable`".into()),
            Ok(_) => Err("not running; use `start`".into()),
            Err(e) => Err(e.message),
        },
    ));
    let report = store.report(id)?;
    if let Some(error) = report.as_ref().and_then(|r| r.error.clone()) {
        checks.push(("last report", Err(error)));
    }
    if s.paused {
        checks.push(("local pause", Err("paused here; use `resume`".into())));
    }
    let online = async {
        let (place, key) = host::open_key(s)?;
        let client = ctx
            .connect(&place, key, Start::Authenticate, Mode::Once)
            .await?;
        let QueryResult::Ops(board) = client.query(Query::Ops).await? else {
            return Err(unexpected());
        };
        Ok((board, client.server_now()))
    };
    match online.await {
        Err(e) => checks.push(("sign-in", Err(e.message))),
        Ok((board, now)) => {
            checks.push(("sign-in", Ok(String::new())));
            let operator = board.operators.get(&s.identity_id);
            checks.push((
                "opted in",
                match operator {
                    Some(o) if !o.settings.enabled => Err("its owner turned dispatch off".into()),
                    Some(o) if o.paused.is_some() => Err("paused in the workspace".into()),
                    Some(_) if board.control.paused.is_some() => {
                        Err("all agents are paused".into())
                    }
                    Some(_) => Ok(String::new()),
                    None => Err("its owner has not enabled dispatch for this agent".into()),
                },
            ));
            let host = board.host(&s.identity_id, &s.host_id);
            checks.push((
                "host",
                match host {
                    Some(h) if h.is_online(now) => Ok("online".into()),
                    Some(_) => Err("the server has not heard from it".into()),
                    None => Err("never registered".into()),
                },
            ));
        }
    }
    let failed = checks.iter().filter(|(_, result)| result.is_err()).count();
    let mut human = String::new();
    let mut rows = Vec::new();
    for (name, result) in &checks {
        let (ok, detail) = match result {
            Ok(detail) => (true, detail),
            Err(detail) => (false, detail),
        };
        human += &format!(
            "{} {name:<18} {}\n",
            if ok { "ok  " } else { "FAIL" },
            line(detail)
        );
        rows.push(json!({ "check": name, "ok": ok, "detail": detail }));
    }
    let data = json!({ "id": id, "checks": rows });
    if failed == 0 {
        return Ok(Out::new(data, human));
    }
    Err(Error {
        details: Some(Box::new(data)),
        ..Error::new(
            Code::NotConfigured,
            format!("{failed} checks failed\n{}", human.trim_end()),
        )
    })
}

fn minutes(secs: u64) -> String {
    match (secs / 60, secs % 60) {
        (m, 0) => format!("{m} min"),
        (m, s) => format!("{m} min {s} s"),
    }
}
