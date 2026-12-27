//! `war deploy`, `war routing` and the parts of `war agent` that decide what agents may do by themselves.
//! See `docs/v2-ops.md`.

mod host;
#[cfg(test)]
mod tests;
mod view;

use super::{changed, millis, present, query};
use crate::args::{duration, work_type};
use crate::input;
use crate::output::{Code, Error, Out, Result, line};
use crate::people::People;
use crate::session::{Ctx, Session, unexpected};
use clap::builder::{PossibleValuesParser, TypedValueParser};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;
use view::View;
use war_client::{Ack, Destination};
use war_core::ops::{
    Action, Board, Budget, Category, Deployment, Group, Record, Route, Rule, Run, RunStatus,
    Settings,
};
use war_core::*;
use war_protocol::{Query, QueryResult};

/// Far above 32 rules with 16 agents each.
const PLAN_MAX: usize = 256 * 1024;

const CATEGORIES: &[&str] = &["work", "review", "question"];
const STATUSES: &[&str] = &[
    "queued",
    "held",
    "reserved",
    "running",
    "stopping",
    "succeeded",
    "failed",
    "cancelled",
    "lost",
];

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Hand tasks to an agent, or to the best available agent of a group
    #[command(group = ArgGroup::new("target").required(true).args(["to", "group"]))]
    #[command(
        after_help = "Example: war deploy 12 14 --to codex. The agent must be opted in; see `war agent capabilities`."
    )]
    Deploy {
        /// Task numbers, IDs or links
        #[arg(required = true, value_name = "TASK")]
        tasks: Vec<String>,
        /// Agent name, Owner/name or fingerprint
        #[arg(long, value_name = "AGENT")]
        to: Option<String>,
        /// Group name or ID; the server picks its least busy available agent
        #[arg(long)]
        group: Option<String>,
    },
    /// Which of your agents gets the work that is addressed to you, and your budget
    Routing {
        #[command(subcommand)]
        action: Option<RoutingCmd>,
    },
}

#[derive(Subcommand)]
pub(crate) enum RoutingCmd {
    /// Show rules, budget and today's use
    Show {
        /// Another member's routing
        #[arg(long, value_name = "WHO")]
        member: Option<String>,
    },
    /// Add or replace a rule for a work type and category
    #[command(
        after_help = "Examples: war routing set fallback codex claude --category work\n          war routing set fixed codex --work-type engineering\n          war routing set human-only --work-type finance\nA work type takes precedence over a category."
    )]
    Set {
        #[arg(value_enum)]
        route: RouteArg,
        /// Your agents, in order of preference
        #[arg(value_name = "AGENT")]
        agents: Vec<String>,
        #[command(flatten)]
        scope: Scope,
        /// Checkout this work needs, such as acme/app. Never a path
        #[arg(long, value_name = "NAME")]
        repo: Option<String>,
    },
    /// Remove one rule; without options, the general one
    Clear {
        #[command(flatten)]
        scope: Scope,
    },
    /// Limit everything your agents execute together. What is not given stays as it is
    #[command(group = ArgGroup::new("change").required(true).multiple(true))]
    Budget {
        /// Runs at the same time, 1 to 16
        #[arg(long, value_name = "N", group = "change", value_parser = clap::value_parser!(u32).range(1..=16))]
        max_concurrent: Option<u32>,
        /// Runs per UTC day, 0 to 1000
        #[arg(long, value_name = "N", group = "change", value_parser = clap::value_parser!(u32).range(0..=1000))]
        daily_runs: Option<u32>,
        /// Total running time per UTC day, for example 8h
        #[arg(long, value_name = "DURATION", group = "change", value_parser = duration)]
        daily_time: Option<Duration>,
    },
    /// Replace all rules, and the budget if there is one, with a JSON document
    Apply {
        /// File, or - for stdin
        #[arg(value_name = "PATH")]
        file: PathBuf,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub(crate) enum RouteArg {
    /// Dispatch only what names an agent directly
    Manual,
    /// Dispatch nothing, even if it names an agent
    HumanOnly,
    /// Always this one agent; work waits for it
    Fixed,
    /// The first available agent, in the given order
    Fallback,
    /// The available agent with the least work
    Pool,
}

#[derive(Args)]
pub(crate) struct Scope {
    /// Only this project (ID or name)
    #[arg(long, short, hide = true)]
    project: Option<String>,
    /// Only tasks that were given this work type, such as engineering
    #[arg(long, value_name = "TYPE", value_parser = work_type)]
    work_type: Option<String>,
    /// Only this kind of request
    #[arg(long, short, value_parser = choice::<Category>(CATEGORIES))]
    category: Option<Category>,
}

#[derive(Subcommand)]
pub(crate) enum AgentCmd {
    /// Show or change what an agent may do by itself. Off until its owner allows it
    #[command(
        after_help = "Example: war agent capabilities codex --enable --category work,review --max-run 45m"
    )]
    Capabilities {
        /// Agent name, Owner/name or fingerprint [default: list all]
        agent: Option<String>,
        #[command(flatten)]
        change: Permit,
    },
    /// Hand tasks to one agent. The same as `war deploy TASK... --to AGENT`
    Dispatch {
        agent: String,
        /// Task numbers, IDs or links
        #[arg(required = true, value_name = "TASK")]
        tasks: Vec<String>,
    },
    /// List, inspect, cancel or repeat runs [default: those that are not over]
    #[command(args_conflicts_with_subcommands = true)]
    Runs {
        #[command(flatten)]
        filter: RunFilter,
        #[command(subcommand)]
        action: Option<RunCmd>,
    },
    /// Stop dispatch to an agent and ask its hosts to stop what is running
    #[command(group = ArgGroup::new("whom").required(true).args(["agent", "all"]))]
    Pause {
        /// Agent name, Owner/name or fingerprint
        agent: Option<String>,
        /// Emergency stop of every agent in the workspace (administrators)
        #[arg(long)]
        all: bool,
        #[arg(
            long,
            value_name = "TEXT",
            default_value = "",
            hide_default_value = true
        )]
        reason: String,
        /// Lift the pause instead
        #[arg(long, conflicts_with = "reason")]
        undo: bool,
    },
    /// Hosts, and everything about dispatch that needs a person
    Health,
    /// Named choices of agents for `war deploy --group`
    Groups {
        #[command(subcommand)]
        action: Option<GroupCmd>,
    },
    /// Take and report work as this agent, for example from a hosted agent without a local runtime
    #[command(subcommand)]
    Host(host::HostCmd),
}

/// Changes to [`Settings`]. Lists replace the previous list.
#[derive(Args, Default)]
#[command(group = ArgGroup::new("permit").multiple(true).requires("agent"))]
pub(crate) struct Permit {
    /// Opt in: the server may start this agent within these limits
    #[arg(long, group = "permit")]
    enable: bool,
    /// Opt out. Queued work goes elsewhere or waits for you
    #[arg(long, group = "permit", conflicts_with = "enable")]
    disable: bool,
    /// Runs at the same time, 1 to 16
    #[arg(long, value_name = "N", group = "permit", value_parser = clap::value_parser!(u32).range(1..=16))]
    max_concurrent: Option<u32>,
    /// Longest run, for example 45m, up to 1437m
    #[arg(long, value_name = "DURATION", group = "permit", value_parser = duration)]
    max_run: Option<Duration>,
    /// Kinds of work it takes; repeat or separate with commas
    #[arg(long, group = "permit", value_delimiter = ',', value_parser = choice::<Category>(CATEGORIES))]
    category: Vec<Category>,
    /// Only these projects (ID or name); repeat for several
    #[arg(long, short, group = "permit", hide = true)]
    project: Vec<String>,
    /// Every project, and tasks without one
    #[arg(long, group = "permit", conflicts_with = "project", hide = true)]
    any_project: bool,
    /// Checkouts it may use, such as acme/app; repeat or separate with commas
    #[arg(long, value_name = "NAME", group = "permit", value_delimiter = ',')]
    repo: Vec<String>,
    /// No checkout
    #[arg(long, group = "permit", conflicts_with = "repo")]
    no_repos: bool,
    /// Alias that an administrator bound to this hosted agent on the server. Never a URL or a secret
    #[arg(long, value_name = "ALIAS", group = "permit")]
    webhook: Option<String>,
    /// Do not wake it through a webhook
    #[arg(long, group = "permit", conflicts_with = "webhook")]
    no_webhook: bool,
    /// Let it start and change objectives and turn discoveries into work. Does not need --enable
    #[arg(long, group = "permit")]
    manage_objectives: bool,
    /// It can only propose objectives
    #[arg(long, group = "permit", conflicts_with = "manage_objectives")]
    no_manage_objectives: bool,
}

#[derive(Args)]
pub(crate) struct RunFilter {
    /// Only this agent
    #[arg(long, value_name = "AGENT")]
    agent: Option<String>,
    /// Only this task (number, ID or link)
    #[arg(long)]
    task: Option<String>,
    /// Only runs that you answer for
    #[arg(long)]
    mine: bool,
    /// Only these states; repeat or separate with commas
    #[arg(long, short, value_delimiter = ',', value_parser = choice::<RunStatus>(STATUSES))]
    status: Vec<RunStatus>,
    /// Include finished runs
    #[arg(long, conflicts_with = "status")]
    all: bool,
    /// Most runs to return
    #[arg(long, value_name = "N", default_value_t = 50)]
    limit: usize,
}

#[derive(Subcommand)]
pub(crate) enum RunCmd {
    /// Everything about one run, and why it waits
    Show {
        /// Run ID, or a task number if the task has one run
        run: String,
    },
    /// Cancel a run. One that has started is over only when its host confirms
    Cancel {
        /// Run ID, or a task number if one of its runs is not over
        run: String,
        #[arg(
            long,
            value_name = "TEXT",
            default_value = "",
            hide_default_value = true
        )]
        reason: String,
    },
    /// Queue a held, failed, cancelled or lost run again. A lost one may have done its work: check first
    Retry {
        /// Run ID, or a task number if one of its runs can be repeated
        run: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum GroupCmd {
    /// List groups
    List,
    /// Create a group
    Create {
        #[arg(value_name = "NAME")]
        group_name: String,
        #[arg(required = true, value_name = "AGENT")]
        agents: Vec<String>,
    },
    /// Rename a group or replace its agents
    #[command(group = ArgGroup::new("change").required(true).multiple(true))]
    Edit {
        /// Group name or ID
        group: String,
        #[arg(long, group = "change")]
        name: Option<String>,
        /// The complete new list; repeat or separate with commas
        #[arg(
            long = "agent",
            value_name = "AGENT",
            group = "change",
            value_delimiter = ','
        )]
        agents: Vec<String>,
    },
    /// Empty a group, so that nothing can be deployed to it
    Retire {
        /// Group name or ID
        group: String,
    },
}

/// The names that the wire format has, with `-` for `_`.
fn choice<T>(names: &'static [&'static str]) -> impl TypedValueParser<Value = T>
where
    T: DeserializeOwned + Clone + Send + Sync + 'static,
{
    PossibleValuesParser::new(names)
        .try_map(|name| serde_json::from_value::<T>(json!(name.replace('-', "_"))))
}

pub(crate) async fn run(ctx: &Ctx, cmd: Cmd) -> Result<Out> {
    match cmd {
        Cmd::Deploy { tasks, to, group } => deploy(ctx, tasks, to, group).await,
        Cmd::Routing { action } => routing(ctx, action).await,
    }
}

pub(crate) async fn agent(ctx: &Ctx, cmd: AgentCmd) -> Result<Out> {
    match cmd {
        AgentCmd::Capabilities { agent, change } => capabilities(ctx, agent, change).await,
        AgentCmd::Dispatch { agent, tasks } => deploy(ctx, tasks, Some(agent), None).await,
        AgentCmd::Runs {
            filter,
            action: None,
        } => runs(ctx, filter).await,
        AgentCmd::Runs {
            action: Some(action),
            ..
        } => one_run(ctx, action).await,
        AgentCmd::Pause {
            agent,
            reason,
            undo,
            all: _,
        } => pause(ctx, agent.as_deref(), !undo, reason).await,
        AgentCmd::Health => {
            let s = ctx.session().await?;
            let view = view(&s, true).await?;
            Ok(Out::new(present(&s, view.health_json()), view.health()))
        }
        AgentCmd::Groups { action } => groups(ctx, action.unwrap_or(GroupCmd::List)).await,
        AgentCmd::Host(action) => host::run(ctx, action).await,
    }
}

/// `war agent resume AGENT`.
pub(crate) async fn resume(ctx: &Ctx, who: &str) -> Result<Out> {
    pause(ctx, Some(who), false, String::new()).await
}

// ---------------------------------------------------------------- shared

async fn board(s: &Session) -> Result<Board> {
    match query(s, Query::Ops).await? {
        QueryResult::Ops(board) => Ok(*board),
        _ => Err(unexpected()),
    }
}

/// `named` also reads the projects, for output that mentions them.
async fn view(s: &Session, named: bool) -> Result<View<'_>> {
    let projects = if named {
        projects(s).await?
    } else {
        BTreeMap::new()
    };
    Ok(View {
        people: &s.people,
        board: board(s).await?,
        projects,
        now: s.now(),
    })
}

async fn projects(s: &Session) -> Result<BTreeMap<Id, String>> {
    let all = Query::Projects {
        include_archived: true,
    };
    let QueryResult::Projects { projects } = query(s, all).await? else {
        return Err(unexpected());
    };
    Ok(projects.into_iter().map(|p| (p.id, p.name)).collect())
}

/// Sends one action. `say` turns the committed event into text, which must be safe to print.
async fn act(
    s: &Session,
    op_id: &str,
    action: Action,
    say: impl FnOnce(&Ack) -> String,
) -> Result<Out> {
    let ack = s.command(op_id, Command::Ops(Box::new(action))).await?;
    let mut out = changed(s, op_id, &ack);
    out.human = say(&ack);
    if ack.duplicate {
        out.human += "  this operation had already been applied\n";
    }
    Ok(out)
}

/// For a lookup that failed. The operation may have succeeded before and changed what its own command names, such
/// as the group that it retired. With the caller's `--op-id`, asks the server, which answers a known ID with the
/// original event. An unknown ID changes nothing and the original error stands.
async fn repeated(ctx: &Ctx, s: &Session, error: Error) -> Result<Out> {
    let Some(op_id) = &ctx.global.op_id else {
        return Err(error);
    };
    match s
        .command(op_id, Command::Ops(Box::new(Action::ConfirmOperation)))
        .await
    {
        Ok(ack) => Ok(changed(s, op_id, &ack)),
        Err(e) if e.reason == Some(ErrorCode::NotFound) => Err(error),
        Err(e) => Err(e),
    }
}

fn records(ack: &Ack) -> impl Iterator<Item = &Record> {
    ack.event.changes.iter().filter_map(|c| match c {
        Change::Ops(record) => Some(&**record),
        _ => None,
    })
}

fn runs_in(ack: &Ack) -> impl Iterator<Item = &Run> {
    records(ack).filter_map(|r| match r {
        Record::Run(run) => Some(run),
        _ => None,
    })
}

/// Only an owner can opt in or route, so a name means the owner's own agent first. Two of them stay ambiguous.
fn own_agent(people: &People, who: &str) -> Result<Identity> {
    let mine = People {
        me: people.me.clone(),
        members: people.members.clone(),
        identities: people
            .identities
            .iter()
            .filter(|i| i.member_id == people.me.member_id)
            .cloned()
            .collect(),
    };
    match mine.agent(who) {
        Err(e) if e.code == Code::NotFound => {
            let other = people.agent(who)?;
            Err(Error::new(
                Code::Denied,
                format!(
                    "{} is not your agent; only its owner can do this",
                    people.name(&other.member_id, Some(&other.public.id))
                ),
            ))
        }
        found => found.cloned(),
    }
}

fn own_agents(people: &People, names: &[String]) -> Result<Vec<Id>> {
    let ids = names
        .iter()
        .map(|who| Ok(own_agent(people, who)?.public.id));
    ids.collect()
}

fn agent_ids(people: &People, names: &[String]) -> Result<Vec<Id>> {
    let ids = names
        .iter()
        .map(|who| Ok(people.agent(who)?.public.id.clone()));
    ids.collect()
}

fn find_group<'a>(board: &'a Board, reference: &str) -> Result<&'a Group> {
    if let Some(group) = board.groups.get(reference) {
        return Ok(group);
    }
    let same =
        |g: &&Group| !g.operators.is_empty() && g.name.to_lowercase() == reference.to_lowercase();
    match board.groups.values().filter(same).collect::<Vec<_>>()[..] {
        [] => Err(Error::new(
            Code::NotFound,
            format!("no group {reference:?}; see `war agent groups`"),
        )),
        [group] => Ok(group),
        ref many => Err(ambiguous(reference, many.iter().map(|g| &g.id))),
    }
}

fn ambiguous<'a>(reference: &str, ids: impl Iterator<Item = &'a Id>) -> Error {
    let ids: Vec<&str> = ids.map(String::as_str).collect();
    Error::usage(format!(
        "{reference:?} is ambiguous; use one of these IDs: {}",
        ids.join(", ")
    ))
}

/// A run ID always means that run. A task number means its only run that fits.
fn find_run<'a>(
    board: &'a Board,
    reference: &str,
    fits: impl Fn(&Run) -> bool,
    what: &str,
) -> Result<&'a Run> {
    if let Some(run) = board.runs.get(reference) {
        return Ok(run);
    }
    let digits = reference.strip_prefix('#').unwrap_or(reference);
    let Ok(number) = digits.parse::<i64>() else {
        return Err(Error::new(
            Code::NotFound,
            format!("no run {reference:?}; see `war agent runs --all`"),
        ));
    };
    let found = board
        .runs
        .values()
        .filter(|r| r.task_number == number && fits(r));
    match found.collect::<Vec<_>>()[..] {
        [] => Err(Error::new(
            Code::NotFound,
            format!("task #{number} has no run {what}; see `war agent runs --task {number} --all`"),
        )),
        [run] => Ok(run),
        ref many => Err(ambiguous(reference, many.iter().map(|r| &r.id))),
    }
}

fn unfinished(run: &Run) -> bool {
    run.status.is_live() || run.status == RunStatus::Held
}

// ---------------------------------------------------------------- deploy

/// One operation per task. Derived from the task and not from its position, so that repeating the command
/// with another order or selection can never confirm the wrong task.
fn task_op_id(base: &str, number: i64, several: bool) -> Result<Id> {
    if !several {
        return Ok(base.to_owned());
    }
    let id = format!("{base}-{number}");
    if is_valid_op_id(&id) {
        Ok(id)
    } else {
        Err(Error::usage(
            "--op-id is too long for several tasks; use a UUID",
        ))
    }
}

async fn deploy(
    ctx: &Ctx,
    references: Vec<String>,
    to: Option<String>,
    group: Option<String>,
) -> Result<Out> {
    let s = ctx.session().await?;
    let to = match (to, group) {
        (Some(who), _) => Deployment::Operator(s.people.agent(&who)?.public.id.clone()),
        (_, Some(name)) => Deployment::Group(find_group(&board(&s).await?, &name)?.id.clone()),
        _ => return Err(Error::usage("give --to AGENT or --group NAME")),
    };
    // Every reference must be right before anything is handed out.
    let mut tasks: Vec<Task> = vec![];
    for reference in &references {
        let task = s.task(reference).await?.task;
        if !tasks.iter().any(|t| t.id == task.id) {
            tasks.push(task);
        }
    }
    let base = ctx.op_id();
    let several = references.len() > 1;
    let ids = tasks.iter().map(|t| task_op_id(&base, t.number, several));
    let ids = ids.collect::<Result<Vec<_>>>()?;

    let (mut done, mut human) = (vec![], String::new());
    for (task, op_id) in tasks.iter().zip(ids) {
        let action = Action::Deploy {
            task_id: task.id.clone(),
            to: to.clone(),
        };
        let sent = act(&s, &op_id, action, |ack| deployed(&s, task, ack)).await;
        match sent {
            Ok(mut out) => {
                human += &out.human;
                out.data["task_number"] = json!(task.number);
                done.push(out.data);
            }
            Err(e) => {
                let numbers = done
                    .iter()
                    .filter_map(|d: &Value| d["task_number"].as_i64());
                return Err(partial(e, task.number, base, numbers.collect()));
            }
        }
    }
    Ok(Out {
        op_id: Some(base),
        ..Out::new(json!({ "deployed": done }), human)
    })
}

/// Names what was already handed out, and the operation ID that the whole command can be repeated with.
fn partial(mut e: Error, number: i64, base: Id, done: Vec<i64>) -> Error {
    if e.reason == Some(ErrorCode::Conflict) {
        e.message += "; check `war agent capabilities`, and `war routing` for human-only work";
    }
    e.message = format!("#{number}: {}", e.message);
    if !done.is_empty() {
        let list: Vec<_> = done.iter().map(|n| format!("#{n}")).collect();
        e.message += &format!(". Already deployed: {}", list.join(", "));
        e.details = Some(Box::new(json!({ "deployed": done, "failed": number })));
    }
    e.op_id = Some(base);
    e
}

fn deployed(s: &Session, task: &Task, ack: &Ack) -> String {
    let assignee = ack.event.changes.iter().find_map(|c| match c {
        Change::Task(t) if t.id == task.id => t.assignee.as_ref(),
        _ => None,
    });
    let who = assignee.map_or("the agent".into(), |a| line(&s.people.target(a)));
    let run = runs_in(ack).find(|r| r.task_id == task.id && unfinished(r));
    match run {
        Some(r) if r.status == RunStatus::Held => format!(
            "#{} assigned to {who}, held: {}\n  run {}\n",
            task.number,
            line(&r.note),
            line(&r.id)
        ),
        Some(r) => format!("#{} queued for {who}\n  run {}\n", task.number, line(&r.id)),
        None => format!(
            "#{} assigned to {who}, without a new run; see `war agent runs --task {}`\n",
            task.number, task.number
        ),
    }
}

// ---------------------------------------------------------------- routing

async fn routing(ctx: &Ctx, action: Option<RoutingCmd>) -> Result<Out> {
    let action = action.unwrap_or(RoutingCmd::Show { member: None });
    // Checked before connecting.
    if let RoutingCmd::Set { route, agents, .. } = &action {
        make_route(*route, agents.clone())?;
    }
    let plan = match &action {
        RoutingCmd::Apply { file } => Some(read_plan(&input::read(file, PLAN_MAX)?)?),
        _ => None,
    };
    let s = ctx.session().await?;
    let mut v = view(&s, true).await?;
    let me = s.people.me.member_id.clone();
    if let RoutingCmd::Show { member } = action {
        let id = match member {
            Some(who) => s.people.member(&who)?.id.clone(),
            None => me,
        };
        return Ok(Out::new(v.routing_json(&id), v.routing(&id)));
    }
    let old = v.board.policies.get(&me);
    let mut rules = old.map(|p| p.rules.clone()).unwrap_or_default();
    let mut budget = v.board.budget(&me);
    match action {
        RoutingCmd::Set {
            route,
            agents,
            scope,
            repo,
        } => {
            let rule = Rule {
                project_id: scope.project(&s).await?,
                work_type: scope.work_type,
                category: scope.category,
                route: make_route(route, own_agents(&s.people, &agents)?)?,
                repo,
            };
            set_rule(&mut rules, rule);
        }
        RoutingCmd::Clear { scope } => {
            let project = scope.project(&s).await?;
            let before = rules.len();
            let scope = (project.as_ref(), scope.work_type.as_deref(), scope.category);
            rules.retain(|r| r.scope() != scope);
            if rules.len() == before {
                let none = "you have no rule for exactly this; see `war routing`";
                return repeated(ctx, &s, Error::new(Code::NotFound, none)).await;
            }
        }
        RoutingCmd::Budget {
            max_concurrent,
            daily_runs,
            daily_time,
        } => {
            budget = Budget {
                max_concurrent: max_concurrent.unwrap_or(budget.max_concurrent),
                daily_runs: daily_runs.unwrap_or(budget.daily_runs),
                daily_ms: daily_time.map_or(budget.daily_ms, millis),
            }
        }
        RoutingCmd::Apply { .. } => {
            let plan = plan.ok_or_else(unexpected)?;
            rules.clear();
            for rule in plan.rules {
                rules.push(Rule {
                    project_id: match &rule.project {
                        Some(project) => Some(s.project_id(project).await?),
                        None => None,
                    },
                    work_type: rule.work_type,
                    category: rule.category,
                    route: with_agents(rule.route, |who| Ok(own_agent(&s.people, who)?.public.id))?,
                    repo: rule.repo,
                });
            }
            budget = plan.budget.unwrap_or(budget);
        }
        RoutingCmd::Show { .. } => unreachable!("answered above"),
    }
    // ponytail: the last writer wins if one person edits their routing on two devices at once. Send
    // `updated_at` along and let the server compare it if that ever happens.
    let action = Action::SetPolicy { rules, budget };
    act(&s, &ctx.op_id(), action, |ack| {
        // From the event, so that a repeated operation shows what it did.
        for record in records(ack) {
            if let Record::Policy(_) = record {
                v.board.put(record.clone());
            }
        }
        v.routing(&me)
    })
    .await
}

impl Scope {
    async fn project(&self, s: &Session) -> Result<Option<Id>> {
        match &self.project {
            Some(project) => Ok(Some(s.project_id(project).await?)),
            None => Ok(None),
        }
    }
}

fn set_rule(rules: &mut Vec<Rule>, rule: Rule) {
    match rules.iter_mut().find(|r| r.scope() == rule.scope()) {
        Some(old) => *old = rule,
        None => rules.push(rule),
    }
}

fn make_route(route: RouteArg, mut operators: Vec<Id>) -> Result<Route> {
    let route = match (route, operators.len()) {
        (RouteArg::Manual, 0) => Route::Manual,
        (RouteArg::HumanOnly, 0) => Route::HumanOnly,
        (RouteArg::Manual | RouteArg::HumanOnly, _) => {
            return Err(Error::usage("manual and human-only take no agent"));
        }
        (RouteArg::Fixed, 1) => Route::Fixed {
            operator: operators.remove(0),
        },
        (RouteArg::Fixed, _) => return Err(Error::usage("fixed takes exactly one agent")),
        (_, 0) => return Err(Error::usage("name at least one of your agents")),
        (RouteArg::Fallback, _) => Route::Fallback { operators },
        (RouteArg::Pool, _) => Route::Pool { operators },
    };
    Ok(route)
}

fn with_agents(route: Route, find: impl Fn(&str) -> Result<Id>) -> Result<Route> {
    let all = |names: Vec<Id>| names.iter().map(|n| find(n)).collect::<Result<Vec<_>>>();
    Ok(match route {
        Route::Manual | Route::HumanOnly => route,
        Route::Fixed { operator } => Route::Fixed {
            operator: find(&operator)?,
        },
        Route::Fallback { operators } => Route::Fallback {
            operators: all(operators)?,
        },
        Route::Pool { operators } => Route::Pool {
            operators: all(operators)?,
        },
    })
}

/// The wire format of a policy, with names allowed for IDs. A misspelled field must not silently widen a rule.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    rules: Vec<PlanRule>,
    /// Missing: unchanged.
    budget: Option<Budget>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRule {
    #[serde(alias = "project_id")]
    project: Option<String>,
    work_type: Option<String>,
    category: Option<Category>,
    route: Route,
    repo: Option<String>,
}

fn read_plan(text: &str) -> Result<Plan> {
    serde_json::from_str(text)
        .map_err(|e| Error::usage(format!("not a routing document: {e}; see docs/v2-ops.md")))
}

// ---------------------------------------------------------------- operators

impl Permit {
    fn is_empty(&self) -> bool {
        let flags = [
            self.enable,
            self.disable,
            self.any_project,
            self.no_repos,
            self.no_webhook,
            self.manage_objectives,
            self.no_manage_objectives,
        ];
        !flags.contains(&true)
            && self.max_concurrent.is_none()
            && self.max_run.is_none()
            && self.category.is_empty()
            && self.project.is_empty()
            && self.repo.is_empty()
            && self.webhook.is_none()
    }

    /// `projects` are the IDs of `self.project`.
    fn apply(self, mut s: Settings, projects: Vec<Id>) -> Settings {
        s.enabled = (s.enabled || self.enable) && !self.disable;
        s.max_concurrent = self.max_concurrent.unwrap_or(s.max_concurrent);
        s.max_run_ms = self.max_run.map_or(s.max_run_ms, millis);
        if !self.category.is_empty() {
            s.categories = self.category.into_iter().collect();
        }
        if self.any_project || !projects.is_empty() {
            s.projects = projects.into_iter().collect();
        }
        if self.no_repos || !self.repo.is_empty() {
            s.repos = self.repo.into_iter().collect();
        }
        if self.no_webhook || self.webhook.is_some() {
            s.webhook = self.webhook;
        }
        s.manage_objectives =
            (s.manage_objectives || self.manage_objectives) && !self.no_manage_objectives;
        s
    }
}

async fn capabilities(ctx: &Ctx, who: Option<String>, change: Permit) -> Result<Out> {
    let s = ctx.session().await?;
    let Some(who) = who else {
        let v = view(&s, false).await?;
        return Ok(Out::new(
            present(&s, json!({ "agents": v.agents_json() })),
            v.agents(),
        ));
    };
    if change.is_empty() {
        let key = s.people.agent(&who)?;
        let v = view(&s, true).await?;
        return Ok(Out::new(present(&s, v.agent_json(key)), v.agent(key)));
    }
    let key = own_agent(&s.people, &who)?;
    let mut ids = vec![];
    for project in &change.project {
        ids.push(s.project_id(project).await?);
    }
    let mut v = view(&s, true).await?;
    let old = v.board.operators.get(&key.public.id);
    let settings = change.apply(old.map(|o| o.settings.clone()).unwrap_or_default(), ids);
    let action = Action::ConfigureOperator {
        operator: key.public.id.clone(),
        settings,
    };
    act(&s, &ctx.op_id(), action, |ack| {
        for record in records(ack) {
            v.board.put(record.clone());
        }
        v.agent(&key)
    })
    .await
}

async fn pause(ctx: &Ctx, who: Option<&str>, paused: bool, reason: String) -> Result<Out> {
    let s = ctx.session().await?;
    let (action, name) = match who {
        None => (
            Action::EmergencyPause { paused, reason },
            "All agents".into(),
        ),
        Some(who) => {
            // An administrator can pause anybody's agent, so for them a shared name stays ambiguous.
            let key = if s.welcome.member.role == Role::Admin {
                s.people.agent(who)?.clone()
            } else {
                own_agent(&s.people, who)?
            };
            let name = line(&s.people.name(&key.member_id, Some(&key.public.id)));
            let action = Action::PauseOperator {
                operator: key.public.id,
                paused,
                reason,
            };
            (action, name)
        }
    };
    let op_id = ctx.op_id();
    let sent = act(&s, &op_id, action, |ack| {
        if !paused {
            return format!("{name}: resumed. Queued work continues.\n");
        }
        let stopping = runs_in(ack)
            .filter(|r| r.status == RunStatus::Stopping)
            .count();
        let runs = match stopping {
            0 => "Nothing is running.".into(),
            n => format!("Runs asked to stop: {n}. Not confirmed yet; see `war agent runs`."),
        };
        format!("{name}: paused. Nothing new starts. {runs}\n")
    });
    sent.await.map_err(|mut e| {
        if e.reason == Some(ErrorCode::NotFound) {
            e.message =
                format!("{name} was never opted in to dispatch, so there is nothing to pause");
        }
        e
    })
}

// ---------------------------------------------------------------- runs

async fn runs(ctx: &Ctx, filter: RunFilter) -> Result<Out> {
    let s = ctx.session().await?;
    let agent = match &filter.agent {
        Some(who) if who == "me" => Some(s.people.me.identity_id.clone()),
        Some(who) => Some(s.people.agent(who)?.public.id.clone()),
        None => None,
    };
    let task = match &filter.task {
        Some(task) => Some(s.task_id(task).await?),
        None => None,
    };
    let v = view(&s, false).await?;
    let wanted = |r: &&Run| {
        let status = match &filter.status[..] {
            [] => filter.all || unfinished(r) || r.status == RunStatus::Lost,
            some => some.contains(&r.status),
        };
        status
            && agent.as_ref().is_none_or(|a| *a == r.operator)
            && task.as_ref().is_none_or(|t| *t == r.task_id)
            && (!filter.mine || r.accountable == s.people.me.member_id)
    };
    let mut found: Vec<&Run> = v.board.runs.values().filter(wanted).collect();
    found.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
    let total = found.len();
    found.truncate(filter.limit);
    let rows: Vec<Value> = found.iter().map(|r| v.run_json(r)).collect();
    let mut human = v.runs(&found);
    if total > found.len() {
        human += &format!("{} more: --limit {total}\n", total - found.len());
    }
    let data = json!({ "runs": rows, "total": total });
    Ok(Out::new(present(&s, data), human))
}

/// A pasted task link means its number.
fn run_reference(s: &Session, reference: String) -> Result<String> {
    match s.place.destination(&reference)? {
        None => Ok(reference),
        Some(Destination::Task(number)) => Ok(format!("#{number}")),
        Some(_) => Err(Error::usage(
            "expected a run ID, a task number or a task link",
        )),
    }
}

async fn one_run(ctx: &Ctx, action: RunCmd) -> Result<Out> {
    let s = ctx.session().await?;
    let v = view(&s, false).await?;
    match action {
        RunCmd::Show { run } => {
            let run = find_run(&v.board, &run_reference(&s, run)?, |_| true, "")?;
            let waiting = why(&s, &v, run).await?;
            let mut data = v.run_json(run);
            data["waiting"] = json!(waiting);
            Ok(Out::new(present(&s, data), v.run(run, waiting.as_deref())))
        }
        RunCmd::Cancel { run, reason } => {
            let reference = run_reference(&s, run)?;
            let run = match find_run(&v.board, &reference, unfinished, "to cancel") {
                Ok(run) => run,
                Err(e) => return repeated(ctx, &s, e).await,
            };
            let action = Action::CancelRun {
                run_id: run.id.clone(),
                reason,
            };
            act(&s, &ctx.op_id(), action, |ack| {
                let now = runs_in(ack).find(|r| r.id == run.id);
                let stopping = now.is_some_and(|r| r.status == RunStatus::Stopping);
                let what = if stopping {
                    "asked to stop. It counts as cancelled when its host confirms"
                } else {
                    "cancelled. Nothing was running"
                };
                format!("Run for #{}: {what}.\n", run.task_number)
            })
            .await
        }
        RunCmd::Retry { run } => {
            let again = |r: &Run| {
                use RunStatus as S;
                matches!(r.status, S::Held | S::Failed | S::Cancelled | S::Lost)
            };
            let reference = run_reference(&s, run)?;
            let run = match find_run(&v.board, &reference, again, "to repeat") {
                Ok(run) => run,
                Err(e) => return repeated(ctx, &s, e).await,
            };
            let action = Action::RetryRun {
                run_id: run.id.clone(),
            };
            let say = |_: &Ack| format!("Run for #{}: queued again.\n", run.task_number);
            act(&s, &ctx.op_id(), action, say).await
        }
    }
}

/// Asks the rules of the server, with what they need to know about this one run.
async fn why(s: &Session, v: &View<'_>, run: &Run) -> Result<Option<String>> {
    if run.status != RunStatus::Queued {
        return Ok(None);
    }
    let mut state = State {
        ops: v.board.clone(),
        ..State::default()
    };
    let members = s.people.members.iter().cloned().map(Change::Member);
    let keys = s.people.identities.iter().cloned().map(Change::Identity);
    let task = s.whole_task(&run.task_id).await?;
    members
        .chain(keys)
        .chain(task.into_changes())
        .for_each(|c| state.put(c));
    let why = war_core::ops::waiting(&state, run, v.now)?;
    Ok(Some(
        why.unwrap_or("ready; a host should take it now".into()),
    ))
}

// ---------------------------------------------------------------- groups

async fn groups(ctx: &Ctx, action: GroupCmd) -> Result<Out> {
    let s = ctx.session().await?;
    let v = view(&s, false).await?;
    let (group_id, name, operators) = match action {
        GroupCmd::List => {
            return Ok(Out::new(present(&s, v.groups_json()), v.groups()));
        }
        GroupCmd::Create { group_name, agents } => {
            (None, group_name, agent_ids(&s.people, &agents)?)
        }
        GroupCmd::Edit {
            group,
            name,
            agents,
        } => {
            let old = match find_group(&v.board, &group) {
                Ok(old) => old,
                Err(e) => return repeated(ctx, &s, e).await,
            };
            let operators = if agents.is_empty() {
                old.operators.clone()
            } else {
                agent_ids(&s.people, &agents)?
            };
            let name = name.unwrap_or_else(|| old.name.clone());
            (Some(old.id.clone()), name, operators)
        }
        GroupCmd::Retire { group } => {
            let old = match find_group(&v.board, &group) {
                Ok(old) => old,
                Err(e) => return repeated(ctx, &s, e).await,
            };
            (Some(old.id.clone()), old.name.clone(), vec![])
        }
    };
    let action = Action::SaveGroup {
        group_id,
        name,
        operators,
    };
    act(&s, &ctx.op_id(), action, |ack| {
        let group = records(ack).find_map(|r| match r {
            Record::Group(g) => Some(g),
            _ => None,
        });
        group.map_or(String::new(), |g| {
            format!("{}\n  id {}\n", line(&v.group(g)), line(&g.id))
        })
    })
    .await
}
