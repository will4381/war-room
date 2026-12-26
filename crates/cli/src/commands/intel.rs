//! `war pr`, `war briefing` and `war recap`.

mod gh;

use super::{body_of, change, held, inbox, local_now, millis, present, query};
use crate::args::{Body, Description, PriorityArg};
use crate::output::{Code, Error, Out, Result, line, quote, table};
use crate::session::{Ctx, Session, unexpected};
use crate::{input, render};
use clap::{Args, Subcommand};
use serde_json::{Value, json};
use std::cmp::Ordering;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use war_core::intel::{
    Action, Attention, Board, Briefing, Concern, Convert, PrRef, PrState, Publish, PullRequest,
    Recap, Reference, Report, Section, last_action, recap_tasks, summarize,
};
use war_core::*;
use war_protocol::{Query, QueryResult};

/// GitHub's own output for a large pull request, with every review and check.
const REPORT_MAX: usize = 4 * 1024 * 1024;
/// Activity read for one recap: 10 pages of 500.
const RECAP_PAGES: usize = 10;

#[derive(Subcommand)]
pub(crate) enum Cmd {
    /// Pull requests as agents last reported them. Never live, and never merged from here
    Pr {
        #[command(subcommand)]
        action: PrCmd,
    },
    /// Recurring, versioned briefings on a task
    Briefing {
        #[command(subcommand)]
        action: BriefingCmd,
    },
    /// What happened since you left, and what needs you now
    Recap {
        /// Activity sequence of your last recap [default: your last recorded action]
        #[arg(long, value_name = "SEQ")]
        since: Option<i64>,
    },
}

#[derive(Subcommand)]
pub(crate) enum PrCmd {
    /// Record what you saw on GitHub, as JSON, on a task you take part in
    Report(ReportArgs),
    /// Reported pull requests that are open, or all that are still remembered
    List {
        /// Only those of this task
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        all: bool,
    },
    Show {
        /// OWNER/NAME#NUMBER or a github.com link
        pr: PrRef,
    },
}

#[derive(Args)]
pub(crate) struct ReportArgs {
    /// Task number or ID
    task: String,
    /// JSON file, or - for stdin
    #[arg(long, short, default_value = "-", value_name = "PATH")]
    file: PathBuf,
    /// The input is what `gh pr view NUMBER --json
    /// url,title,state,isDraft,headRefOid,mergeable,statusCheckRollup,reviews` printed
    #[arg(long)]
    gh: bool,
    /// A pull request that has to merge first. Repeatable; replaces the recorded ones
    #[arg(long, value_name = "PR")]
    depends_on: Vec<PrRef>,
}

#[derive(Subcommand)]
pub(crate) enum BriefingCmd {
    /// Submit the next version to a task that serves as the series
    Publish(PublishArgs),
    /// The latest version of every series
    List {
        /// Include recent earlier versions
        #[arg(long)]
        all: bool,
    },
    Show {
        /// Briefing ID, or its task for the latest version
        briefing: String,
    },
    /// Create a task from a briefing
    Convert(ConvertArgs),
}

#[derive(Args)]
pub(crate) struct PublishArgs {
    /// Task number or ID
    task: String,
    #[command(flatten)]
    body: Body,
    #[arg(long, default_value = "", hide_default_value = true)]
    title: String,
    /// One line for lists
    #[arg(long, default_value = "", hide_default_value = true)]
    summary: String,
    /// It covers activity after this sequence: `until` of the previous edition
    #[arg(long, value_name = "SEQ", requires = "until")]
    since: Option<i64>,
    /// It covers activity up to this sequence: `until` of the recap it was written from
    #[arg(long, value_name = "SEQ", requires = "since")]
    until: Option<i64>,
    /// O3, F3, D3, #12, OWNER/NAME#7, or objective:ID, discovery:ID, decision:ID, task:ID. Repeatable
    #[arg(long = "ref", value_name = "REF")]
    refs: Vec<String>,
}

#[derive(Args)]
pub(crate) struct ConvertArgs {
    /// Briefing ID, or its task for the latest version
    briefing: String,
    /// Title of the new task
    title: String,
    /// The reference of the briefing that this is about. Each can become a task once
    #[arg(long = "ref", value_name = "REF")]
    reference: Option<String>,
    #[command(flatten)]
    description: Description,
    /// Project ID or name
    #[arg(long, short)]
    project: Option<String>,
    /// Participant name, ID or `me`
    #[arg(long, short, value_name = "WHO")]
    assignee: Option<String>,
    #[arg(long, value_enum, default_value_t = PriorityArg::Normal)]
    priority: PriorityArg,
}

pub(crate) async fn run(ctx: &Ctx, cmd: Cmd) -> Result<Out> {
    match cmd {
        Cmd::Pr { action } => match action {
            PrCmd::Report(args) => report(ctx, args).await,
            PrCmd::List { task, all } => list_prs(ctx, task, all).await,
            PrCmd::Show { pr } => show_pr(ctx, pr).await,
        },
        Cmd::Briefing { action } => match action {
            BriefingCmd::Publish(args) => publish(ctx, args).await,
            BriefingCmd::List { all } => list_briefings(ctx, all).await,
            BriefingCmd::Show { briefing } => show_briefing(ctx, &briefing).await,
            BriefingCmd::Convert(args) => convert(ctx, args).await,
        },
        Cmd::Recap { since } => recap(ctx, since).await,
    }
}

async fn send(ctx: &Ctx, s: &Session, action: Action) -> Result<Out> {
    change(ctx, s, Command::Intel(Box::new(action))).await
}

async fn board(s: &Session) -> Result<Board> {
    match query(s, Query::Intel).await? {
        QueryResult::Intel(board) => Ok(*board),
        _ => Err(unexpected()),
    }
}

async fn strategy(s: &Session) -> Result<strategy::Board> {
    match query(s, Query::Strategy).await? {
        QueryResult::Strategy(board) => Ok(*board),
        _ => Err(unexpected()),
    }
}

// ---------------------------------------------------------------- pull requests

/// Milliseconds since the input was written. Zero for stdin, which is taken to be fresh.
fn age(path: &Path) -> i64 {
    std::fs::metadata(path)
        .ok()
        .filter(|m| path != Path::new("-") && m.is_file())
        .and_then(|m| m.modified().ok())
        .and_then(|at| at.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map_or(0, |at| (local_now() - millis(at)).max(0))
}

/// The documented JSON: a `Report` without `task_id`.
fn parse(text: &str, task_id: Id) -> Result<Report> {
    let bad = |e: serde_json::Error| Error::usage(format!("not a pull request report: {e}"));
    let mut value: Value = serde_json::from_str(text).map_err(bad)?;
    let Some(fields) = value.as_object_mut() else {
        return Err(Error::usage("a pull request report is a JSON object"));
    };
    if fields.insert("task_id".into(), json!(task_id)).is_some() {
        return Err(Error::usage(
            "name the task as an argument, not in the JSON",
        ));
    }
    serde_json::from_value(value).map_err(bad)
}

async fn report(ctx: &Ctx, args: ReportArgs) -> Result<Out> {
    let age = age(&args.file);
    let text = input::read(&args.file, REPORT_MAX)?;
    let read = if args.gh { gh::parse } else { parse };
    // Bad input must not cost a connection. The task is filled in below.
    let mut report = read(&text, String::new())?;
    if !args.depends_on.is_empty() {
        report.depends_on = Some(args.depends_on);
    }
    let s = ctx.session().await?;
    report.task_id = s.task_id(&args.task).await?;
    // The server's clock decides, so that a wrong local clock cannot date a report.
    report.verified_at = report.verified_at.or(Some(s.now() - age));
    send(ctx, &s, Action::Report(report)).await
}

/// Adds what follows from the record, so that JSON readers need not work it out.
fn pr_json(s: &Session, board: &Board, p: &PullRequest) -> Value {
    let mut value = present(s, p);
    value["url"] = json!(p.pr.url());
    value["concerns"] = json!(p.concerns(board, s.now()));
    for (row, review) in value["reviews"]
        .as_array_mut()
        .into_iter()
        .flatten()
        .zip(&p.reviews)
    {
        row["stale"] = json!(p.is_stale(review));
    }
    value
}

fn concerns(list: &[Concern]) -> String {
    let words: Vec<_> = list.iter().map(render::word).collect();
    words.join(", ")
}

async fn list_prs(ctx: &Ctx, task: Option<String>, all: bool) -> Result<Out> {
    let s = ctx.session().await?;
    let task_id = match &task {
        Some(task) => Some(s.task_id(task).await?),
        None => None,
    };
    let board = board(&s).await?;
    let mut rows: Vec<_> = board
        .pull_requests
        .values()
        .filter(|p| all || p.state.is_open())
        .filter(|p| task_id.as_ref().is_none_or(|id| p.task_id == *id))
        .collect();
    rows.sort_by_key(|p| std::cmp::Reverse(p.reported_at));
    let cells: Vec<_> = rows
        .iter()
        .map(|p| {
            vec![
                p.pr.to_string(),
                render::word(p.state),
                p.head_sha[..p.head_sha.len().min(7)].to_owned(),
                render::when(p.verified_at, s.now()),
                s.people.actor(&p.reported_by),
                concerns(&p.concerns(&board, s.now())),
                snippet(&p.title, 60),
            ]
        })
        .collect();
    let human = if cells.is_empty() {
        "No reported pull requests.\n".to_owned()
    } else {
        table(
            &["PR", "STATE", "HEAD", "VERIFIED", "BY", "CONCERNS", "TITLE"],
            &cells,
        ) + "As last reported, not live.\n"
    };
    let data: Vec<_> = rows.iter().map(|p| pr_json(&s, &board, p)).collect();
    Ok(Out::new(json!({ "pull_requests": data }), human))
}

async fn show_pr(ctx: &Ctx, pr: PrRef) -> Result<Out> {
    let s = ctx.session().await?;
    let board = board(&s).await?;
    let p = board
        .pull_request(&pr)
        .ok_or_else(|| Error::new(Code::NotFound, format!("nobody reported {pr}")))?;
    let human = pr_text(p, &board, |a| s.people.actor(a), s.now());
    Ok(Out::new(pr_json(&s, &board, p), human))
}

fn pr_text(p: &PullRequest, board: &Board, name: impl Fn(&Actor) -> String, now: Millis) -> String {
    let mut out = format!(
        "{} {}\n  {}\n  {} at {}\n  verified {} from {}, reported by {}. Not live.\n",
        p.pr,
        line(&p.title),
        p.pr.url(),
        render::word(p.state),
        line(&p.head_sha),
        render::when(p.verified_at, now),
        line(&p.source),
        line(&name(&p.reported_by)),
    );
    if p.restored {
        out.push_str("  from a restored backup: nobody has verified it here\n");
    }
    let _ = writeln!(out, "  merge: {}", render::word(p.mergeable));
    match (&p.checks, p.checks_at) {
        (Some(c), Some(at)) => {
            let _ = writeln!(
                out,
                "  checks {}: {} passed, {} failed, {} pending, {} skipped",
                render::when(at, now),
                c.passed,
                c.failed,
                c.pending,
                c.skipped
            );
            for name in &c.failing {
                let _ = writeln!(out, "    failed: {}", line(name));
            }
        }
        _ => out.push_str("  checks: not reported for this commit\n"),
    }
    match p.reviews_at {
        None => out.push_str("  reviews: not reported\n"),
        Some(at) => {
            let _ = writeln!(
                out,
                "  reviews {}: {}",
                render::when(at, now),
                p.reviews.len()
            );
        }
    }
    for r in &p.reviews {
        let stale = if p.is_stale(r) {
            " (stale: an earlier commit)"
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "    {} {}{stale}",
            line(&r.reviewer),
            render::word(r.verdict)
        );
    }
    for dep in &p.depends_on {
        let state = match board.pull_request(dep) {
            Some(d) if d.state == PrState::Merged => "reported merged".into(),
            Some(d) => format!("reported {}", render::word(d.state)),
            None => "not reported".into(),
        };
        let _ = writeln!(out, "  depends on {dep}: {state}");
    }
    let list = p.concerns(board, now);
    if !list.is_empty() {
        let _ = writeln!(out, "  concerns: {}", concerns(&list));
    }
    out
}

// ---------------------------------------------------------------- briefings

/// Short names cost the strategy board, so it is read at most once, and only if one is used.
async fn references(s: &Session, names: &[String]) -> Result<Vec<Reference>> {
    let short = |name: &str| {
        let (kind, number) = name.split_at_checked(1)?;
        Some((kind.to_ascii_uppercase(), number.parse::<u32>().ok()?))
            .filter(|(kind, _)| matches!(kind.as_str(), "O" | "F" | "D"))
    };
    let known = match names.iter().any(|n| short(n).is_some()) {
        true => strategy(s).await?,
        false => Default::default(),
    };
    let mut refs = vec![];
    for name in names {
        let found = if let Some((kind, number)) = short(name) {
            match kind.as_str() {
                "O" => known
                    .objectives
                    .values()
                    .find(|r| r.number == number)
                    .map(|r| Reference::Objective(r.id.clone())),
                "F" => known
                    .discoveries
                    .values()
                    .find(|r| r.number == number)
                    .map(|r| Reference::Discovery(r.id.clone())),
                _ => known
                    .decisions
                    .values()
                    .find(|r| r.number == number)
                    .map(|r| Reference::Decision(r.id.clone())),
            }
            .ok_or_else(|| Error::new(Code::NotFound, format!("{name} not found")))?
        } else if let Some(typed) = typed(name)? {
            typed
        } else {
            Reference::Task(s.task(name).await?.task.id)
        };
        refs.push(found);
    }
    Ok(refs)
}

/// References that need no lookup. `None`: a task number, ID or War Room link.
fn typed(name: &str) -> Result<Option<Reference>> {
    if let Some((kind, id)) = name.split_once(':')
        && is_valid_id(id)
    {
        let id = id.to_owned();
        return match kind {
            "objective" => Ok(Some(Reference::Objective(id))),
            "discovery" => Ok(Some(Reference::Discovery(id))),
            "decision" => Ok(Some(Reference::Decision(id))),
            "task" => Ok(Some(Reference::Task(id))),
            _ => Err(Error::usage(format!("unknown reference {name:?}"))),
        };
    }
    let pull_request =
        name.starts_with("https://github.com/") || (name.contains('/') && !name.contains("://"));
    if pull_request {
        return Ok(Some(Reference::PullRequest(name.parse()?)));
    }
    Ok(None)
}

/// As `--ref` accepts it again.
fn reference(r: &Reference) -> String {
    match r {
        Reference::Objective(id) => format!("objective:{id}"),
        Reference::Discovery(id) => format!("discovery:{id}"),
        Reference::Decision(id) => format!("decision:{id}"),
        Reference::Task(id) => format!("task:{id}"),
        Reference::PullRequest(pr) => pr.to_string(),
    }
}

async fn publish(ctx: &Ctx, args: PublishArgs) -> Result<Out> {
    let body = args.body.read(limits::SUBMISSION_BODY_MAX)?;
    let s = ctx.session().await?;
    let task = s.task(&args.task).await?.task;
    let refs = references(&s, &args.refs).await?;
    let claim_id = held(&s, task.active_claim(s.now()));
    send(
        ctx,
        &s,
        Action::Publish(Publish {
            task_id: task.id,
            claim_id,
            title: args.title,
            body,
            summary: args.summary,
            since: args.since,
            until: args.until,
            refs,
        }),
    )
    .await
}

async fn list_briefings(ctx: &Ctx, all: bool) -> Result<Out> {
    let s = ctx.session().await?;
    let board = board(&s).await?;
    let mut rows = board.latest_briefings();
    if all {
        rows = board.briefings.values().collect();
        rows.sort_by_key(|b| std::cmp::Reverse(b.published_at));
    }
    let cells: Vec<_> = rows
        .iter()
        .map(|b| {
            vec![
                b.id.clone(),
                format!("v{}", b.version),
                render::when(b.published_at, s.now()),
                s.people.actor(&b.author),
                snippet(&b.title, 60),
                snippet(&b.summary, 80),
            ]
        })
        .collect();
    let human = if cells.is_empty() {
        "No briefings.\n".into()
    } else {
        table(&["ID", "VERSION", "WHEN", "BY", "TITLE", "SUMMARY"], &cells)
    };
    Ok(Out::new(json!({ "briefings": present(&s, &rows) }), human))
}

async fn find_briefing(s: &Session, name: &str) -> Result<Briefing> {
    let board = board(s).await?;
    if let Some(b) = board.briefing(name) {
        return Ok(b.clone());
    }
    let task = s.task(name).await?.task;
    board
        .latest_briefings()
        .into_iter()
        .find(|b| b.task_id == task.id)
        .cloned()
        .ok_or_else(|| {
            Error::new(
                Code::NotFound,
                format!("#{} has no recent briefing", task.number),
            )
        })
}

async fn show_briefing(ctx: &Ctx, name: &str) -> Result<Out> {
    let s = ctx.session().await?;
    let b = find_briefing(&s, name).await?;
    let (_, markdown) = body_of(&s, b.id.clone()).await?;
    let mut human = format!(
        "{} v{}\n  {} by {}, id {}\n",
        line(&b.title),
        b.version,
        render::when(b.published_at, s.now()),
        line(&s.people.actor(&b.author)),
        line(&b.id)
    );
    if let (Some(since), Some(until)) = (b.since, b.until) {
        let _ = writeln!(human, "  covers activity after {since}, up to {until}");
    }
    human += &quote(&markdown);
    for r in &b.refs {
        let task = b
            .converted
            .iter()
            .find(|c| c.reference.as_ref() == Some(r))
            .map_or(String::new(), |c| format!(" -> task {}", line(&c.task_id)));
        let _ = writeln!(human, "  ref {}{task}", line(&reference(r)));
    }
    for c in b.converted.iter().filter(|c| c.reference.is_none()) {
        let _ = writeln!(human, "  -> task {}", line(&c.task_id));
    }
    let mut data = present(&s, &b);
    data["markdown"] = json!(markdown);
    Ok(Out::new(data, human))
}

async fn convert(ctx: &Ctx, args: ConvertArgs) -> Result<Out> {
    let body = args.description.read()?.unwrap_or_default();
    let s = ctx.session().await?;
    let briefing = find_briefing(&s, &args.briefing).await?;
    let reference = references(&s, args.reference.as_slice()).await?.pop();
    let project_id = match &args.project {
        Some(project) => Some(s.project_id(project).await?),
        None => None,
    };
    let assignee = args
        .assignee
        .map(|who| s.people.resolve(&who))
        .transpose()?;
    send(
        ctx,
        &s,
        Action::Convert(Convert {
            briefing_id: briefing.id,
            reference,
            title: args.title,
            body,
            project_id,
            priority: args.priority.into(),
            assignee,
        }),
    )
    .await
}

// ---------------------------------------------------------------- recap

async fn recap(ctx: &Ctx, since: Option<i64>) -> Result<Out> {
    let s = ctx.session().await?;
    let me = &s.people.me;
    let mut state = State {
        seq: s.welcome.seq,
        ..State::default()
    };
    // Newest first, until the start of the recap or a limit that `complete` reports.
    // Freeze the upper bound so pages and the heartbeat ranges between them
    // all belong to the same prefix of the log.
    let (mut since, mut before) = (since, Some(state.seq.saturating_add(1)));
    for _ in 0..RECAP_PAGES {
        let page = Query::Activity {
            before_seq: before,
            task_id: None,
            project_id: None,
            limit: Some(limits::QUERY_LIMIT_MAX),
        };
        let QueryResult::Activity { activity, next } = query(&s, page).await? else {
            return Err(unexpected());
        };
        let mut rows = activity;
        rows.sort_by_key(|a| std::cmp::Reverse(a.seq));
        for a in rows {
            state.seq = state.seq.max(a.seq);
            state.activity.push_front(a);
        }
        since = since.or_else(|| last_action(&state, me));
        let reached = |since: i64| state.activity.front().is_some_and(|a| a.seq <= since + 1);
        if next.is_none() || since.is_some_and(reached) {
            break;
        }
        before = next;
    }

    state.index_timeline();
    state.intel = board(&s).await?;
    state.strategy = strategy(&s).await?;
    let QueryResult::Ops(ops) = query(&s, Query::Ops).await? else {
        return Err(unexpected());
    };
    state.ops = *ops;
    let (mut items, mut after) = (vec![], None);
    loop {
        let page = inbox::page(&s.client, false, Some(limits::QUERY_LIMIT_MAX), after).await?;
        items.extend(page.items);
        after = page.next;
        if after.is_none() {
            break;
        }
    }
    load_tasks(&s, &mut state).await?;

    let recap = summarize(&state, items, me, since.unwrap_or(0), s.now());
    let human = recap_text(&recap, |a| s.people.actor(a), s.now());
    Ok(Out::new(present(&s, &recap), human))
}

/// The tasks that decide whether a pull request or run is the reader's business.
async fn load_tasks(s: &Session, state: &mut State) -> Result<()> {
    let mut wanted = recap_tasks(state, &s.people.me, s.now());
    let mut before_number = None;
    while !wanted.is_empty() {
        let filter = TaskFilter {
            before_number,
            limit: Some(limits::QUERY_LIMIT_MAX),
            ..TaskFilter::default()
        };
        let QueryResult::Tasks { tasks, next } = query(s, Query::Tasks(filter)).await? else {
            return Err(unexpected());
        };
        for task in tasks {
            if wanted.remove(&task.id) {
                state.put(Change::Task(task));
            }
        }
        if next.is_none() {
            break;
        }
        before_number = next;
    }
    Ok(())
}

fn recap_text(r: &Recap, name: impl Fn(&Actor) -> String, now: Millis) -> String {
    let mut out = match r.since.cmp(&r.until) {
        Ordering::Less => format!("Activity {} to {}\n", r.since + 1, r.until),
        Ordering::Equal => format!("Nothing new since {}\n", r.since),
        Ordering::Greater => format!(
            "PARTIAL HISTORY: this workspace is only at {}. Was it restored since {}?\n",
            r.until, r.since
        ),
    };
    if !r.complete && r.since < r.until {
        let _ = writeln!(
            out,
            "PARTIAL HISTORY: only activity from {} is covered without gaps.",
            r.covered_from
        );
    }
    let _ = writeln!(out, "\nNeeds you ({})", r.attention_total);
    for a in &r.attention {
        let text = match a {
            Attention::Inbox(i) => format!(
                "#{} {}: {} ({})",
                i.task_number,
                render::word(i.kind),
                i.title,
                render::when(i.at, now)
            ),
            Attention::Strategy(w) => {
                let kind = render::word(w.kind);
                let letter = match kind.as_str() {
                    "vote" | "disagreement" => 'D',
                    "proposal" => 'O',
                    _ => 'I',
                };
                format!("{letter}{} {kind}: {}", w.number, w.title)
            }
            Attention::Run {
                run_id,
                task_number,
                status,
                note,
                at,
                ..
            } => format!(
                "#{task_number} run {}: {note} ({}, run {run_id})",
                render::word(status),
                render::when(*at, now)
            ),
            Attention::PullRequest {
                pr,
                title,
                concerns: list,
                verified_at,
                ..
            } => format!(
                "{pr} {title}: {} (as of {})",
                concerns(list),
                render::when(*verified_at, now)
            ),
        };
        let _ = writeln!(out, "  {}", line(&text));
    }
    if r.attention.len() < r.attention_total {
        let _ = writeln!(out, "  and {} more", r.attention_total - r.attention.len());
    }
    for (title, section) in [
        ("Updates", &r.updates),
        ("Operators", &r.operators),
        ("Strategy", &r.strategy),
    ] {
        section_text(&mut out, title, section, &name, now);
    }
    let _ = writeln!(out, "\nNext time: war recap --since {}", r.until);
    out
}

fn section_text(
    out: &mut String,
    title: &str,
    section: &Section,
    name: &impl Fn(&Actor) -> String,
    now: Millis,
) {
    if section.total == 0 {
        return;
    }
    let _ = writeln!(out, "\n{title} ({})", section.total);
    for u in &section.items {
        let a = &u.latest;
        let more = match u.events {
            1 => String::new(),
            n => format!(", latest of {n}"),
        };
        let text = format!(
            "{}: {} by {} ({}{more})",
            a.detail,
            render::word(a.kind),
            name(&a.actor),
            render::when(a.at, now)
        );
        let _ = writeln!(out, "  {}", line(&text));
    }
    if section.items.len() < section.total {
        let _ = writeln!(out, "  and {} more", section.total - section.items.len());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "3f1c0d5e8a7b6c4d2e1f0a9b8c7d6e5f4a3b2c1d";

    #[test]
    fn the_documented_report_is_read_and_typing_errors_are_not_ignored() {
        let docs = include_str!("../../../../docs/v2-intel.md");
        let example = docs.split("```json").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let report = parse(example, "t".into()).unwrap();
        assert_eq!((report.task_id.as_str(), report.number), ("t", 42));
        assert_eq!(report.head_sha, HEAD);
        assert!(docs.contains(gh::FIELDS));

        let misspelt = example.replace("\"checks\"", "\"check\"");
        assert_eq!(parse(&misspelt, "t".into()).unwrap_err().code, Code::Usage);
        let task = example.replacen('{', "{ \"task_id\": \"x\",", 1);
        assert_eq!(parse(&task, "t".into()).unwrap_err().code, Code::Usage);
        assert!(parse("[]", "t".into()).is_err());
    }

    #[test]
    fn references_read_back_as_printed() {
        for name in [
            "objective:abc",
            "discovery:abc",
            "decision:abc",
            "task:abc",
            "acme/api#7",
        ] {
            assert_eq!(reference(&typed(name).unwrap().unwrap()), name);
        }
        for task in ["12", "#12", "war://acme/tasks/12"] {
            assert_eq!(typed(task).unwrap(), None, "{task}");
        }
        assert!(typed("objektive:abc").is_err());
        assert!(typed("https://github.com/acme/api").is_err());
    }

    #[test]
    fn a_shown_pull_request_admits_what_is_old_or_unknown() {
        let actor = Actor {
            member_id: "m".into(),
            identity_id: "i".into(),
            kind: ActorKind::Agent,
        };
        let p = PullRequest {
            slot: 0,
            pr: "acme/api#7".parse().unwrap(),
            task_id: "t".into(),
            title: "Retry\u{1b}[2J".into(),
            state: PrState::Ready,
            head_sha: HEAD.into(),
            mergeable: Default::default(),
            checks: None,
            checks_at: None,
            reviews: vec![war_core::intel::PrReview {
                reviewer: "kim".into(),
                verdict: Verdict::Approved,
                sha: "a".repeat(40),
            }],
            reviews_at: Some(0),
            depends_on: vec!["acme/api#6".parse().unwrap()],
            verified_at: 0,
            source: "gh pr view".into(),
            reported_at: 0,
            reported_by: actor,
            restored: false,
        };
        let out = pr_text(&p, &Board::default(), |_| "scout".into(), 7_200_000);
        for part in [
            "verified 2h ago from gh pr view, reported by scout. Not live.",
            "checks: not reported",
            "kim approved (stale",
            "depends on acme/api#6: not reported",
            "concerns: stale reviews, waiting on dependency",
        ] {
            assert!(out.contains(part), "{part}\n{out}");
        }
        assert!(!out.contains('\u{1b}'));
    }
}
