//! Engineering intelligence: pull requests as agents reported them, briefings
//! and the return-to-session recap. Nothing here talks to GitHub. A record says
//! who saw what and when, never what is true now. See `docs/v2-intel.md`.

mod recap;
#[cfg(test)]
mod tests;

pub use recap::{
    Attention, Recap, Section, Update, last_action, recap, recap_tasks, requests, summarize,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::rules::{Access, Decision, Op};
use crate::state::Store;
use crate::types::*;

/// Bounds. A full board fits one reply (2 MiB) even if every quote is escaped.
pub mod bounds {
    pub const PULL_REQUESTS: u32 = 120;
    pub const BRIEFINGS: u32 = 60;
    /// Versions of one briefing series kept on the board. The task keeps them all.
    pub const VERSIONS: usize = 4;
    pub const REVIEWS: usize = 20;
    pub const FAILING: usize = 10;
    pub const DEPENDENCIES: usize = 10;
    pub const REFS: usize = 30;
    pub const CONVERTED: usize = 15;
    pub const SUMMARY: usize = 500;
    /// Clock difference that a report may have.
    pub const SKEW_MS: i64 = 60_000;
    /// Reports older than this are called outdated.
    pub const OUTDATED_MS: i64 = 24 * 60 * 60_000;
}

// ---------------------------------------------------------------- pull requests

/// A pull request on github.com. `repo` is `owner/name` in lower case.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrRef {
    pub repo: String,
    pub number: u32,
}

impl PrRef {
    pub fn new(repo: &str, number: u32) -> Result<Self> {
        let part = |s: &str, max: usize| {
            (1..=max).contains(&s.len())
                && !matches!(s, "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        match repo.split_once('/') {
            Some((owner, name)) if part(owner, 39) && part(name, 100) && number > 0 => Ok(Self {
                repo: repo.to_ascii_lowercase(),
                number,
            }),
            _ => Err(DomainError::invalid(
                "name a pull request as owner/name#number",
            )),
        }
    }
    /// Built from checked parts, so a report cannot plant a link to elsewhere.
    pub fn url(&self) -> String {
        format!("https://github.com/{}/pull/{}", self.repo, self.number)
    }
}

impl fmt::Display for PrRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.repo, self.number)
    }
}

/// `owner/name#12` or `https://github.com/owner/name/pull/12`.
impl FromStr for PrRef {
    type Err = DomainError;
    fn from_str(text: &str) -> Result<Self> {
        let parts = match text.strip_prefix("https://github.com/") {
            Some(path) => path.trim_end_matches('/').split_once("/pull/"),
            None => text.split_once('#'),
        };
        let (repo, number) = parts.unwrap_or_default();
        Self::new(repo, number.parse().unwrap_or(0))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrState {
    Draft,
    Ready,
    Merged,
    Closed,
}

impl PrState {
    pub fn is_open(self) -> bool {
        matches!(self, Self::Draft | Self::Ready)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mergeable {
    /// Not reported, or GitHub had not worked it out.
    #[default]
    Unknown,
    Clean,
    Conflicting,
}

/// Check results for the head commit of the same report.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Checks {
    pub passed: u32,
    pub failed: u32,
    pub pending: u32,
    pub skipped: u32,
    /// Names of failed checks, at most `bounds::FAILING`.
    pub failing: Vec<String>,
}

/// One reviewer's latest review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrReview {
    /// GitHub login. Not a War Room identity.
    pub reviewer: String,
    pub verdict: Verdict,
    /// The commit that was reviewed.
    pub sha: String,
}

/// The newest accepted report of one pull request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    /// Storage position, reused once the pull request is finished. Not an identity.
    pub slot: u32,
    pub pr: PrRef,
    pub task_id: Id,
    pub title: String,
    pub state: PrState,
    pub head_sha: String,
    pub mergeable: Mergeable,
    /// For `head_sha`. `None`: unknown.
    pub checks: Option<Checks>,
    /// When the reporter saw `checks`. Older than `verified_at` if a later report left them out.
    pub checks_at: Option<Millis>,
    pub reviews: Vec<PrReview>,
    /// `None`: reviews were never reported.
    pub reviews_at: Option<Millis>,
    pub depends_on: Vec<PrRef>,
    /// When the reporter says it looked.
    pub verified_at: Millis,
    /// What the reporter says it looked at, for example `gh pr view`.
    pub source: String,
    /// Server time and authenticated author of the report.
    pub reported_at: Millis,
    pub reported_by: Actor,
    /// Came from a backup file. Nothing here vouches for it until someone reports again.
    #[serde(default)]
    pub restored: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Concern {
    Conflicts,
    ChecksFailing,
    /// Requested on the current head.
    ChangesRequested,
    /// A review is of an earlier commit and no longer counts.
    StaleReviews,
    /// A dependency has not been reported as merged.
    WaitingOnDependency,
    /// Nobody has looked for a day, or since the workspace was restored.
    Outdated,
}

impl Concern {
    /// Someone has to do something, rather than wait or look again.
    pub fn is_actionable(self) -> bool {
        !matches!(self, Self::WaitingOnDependency | Self::Outdated)
    }
}

impl PullRequest {
    pub fn is_stale(&self, review: &PrReview) -> bool {
        review.sha != self.head_sha
    }
    /// Reviews of the reported head. Only these say anything about the current code.
    pub fn current_reviews(&self) -> impl Iterator<Item = &PrReview> {
        self.reviews.iter().filter(|r| !self.is_stale(r))
    }
    /// What the last reports suggest needs a look. Empty does not mean that it can be merged.
    pub fn concerns(&self, board: &Board, now: Millis) -> Vec<Concern> {
        if !self.state.is_open() {
            return vec![];
        }
        let merged = |dep: &PrRef| {
            board
                .pull_request(dep)
                .is_some_and(|p| !p.restored && p.state == PrState::Merged)
        };
        [
            (self.mergeable == Mergeable::Conflicting, Concern::Conflicts),
            (
                self.checks.as_ref().is_some_and(|c| c.failed > 0),
                Concern::ChecksFailing,
            ),
            (
                self.current_reviews()
                    .any(|r| r.verdict == Verdict::ChangesRequested),
                Concern::ChangesRequested,
            ),
            (
                self.reviews.iter().any(|r| self.is_stale(r)),
                Concern::StaleReviews,
            ),
            (
                !self.depends_on.iter().all(merged),
                Concern::WaitingOnDependency,
            ),
            (
                self.restored || now - self.verified_at > bounds::OUTDATED_MS,
                Concern::Outdated,
            ),
        ]
        .into_iter()
        .filter_map(|(is, concern)| is.then_some(concern))
        .collect()
    }

    /// One line on what changed since `old`. `None`: the same facts were seen again.
    fn news(&self, old: Option<&Self>) -> Option<String> {
        let sha = &self.head_sha[..7];
        let state = format!("{:?}", self.state).to_lowercase();
        let Some(old) = old else {
            return Some(format!("reported {state} at {sha}"));
        };
        let mut news = vec![];
        if self.state != old.state {
            news.push(state);
        }
        if self.head_sha != old.head_sha {
            news.push(format!("head moved to {sha}"));
            match self.reviews.iter().filter(|r| self.is_stale(r)).count() {
                0 => {}
                1 => news.push("1 review is stale".into()),
                n => news.push(format!("{n} reviews are stale")),
            }
        }
        if self.checks != old.checks
            && let Some(c) = &self.checks
        {
            news.push(format!(
                "checks {} passed, {} failed, {} pending",
                c.passed, c.failed, c.pending
            ));
        }
        if self.mergeable != old.mergeable {
            match self.mergeable {
                Mergeable::Conflicting => news.push("has conflicts".into()),
                Mergeable::Clean if old.mergeable == Mergeable::Conflicting => {
                    news.push("conflicts resolved".into());
                }
                _ => {}
            }
        }
        if self.reviews != old.reviews {
            let count = |verdict| {
                self.current_reviews()
                    .filter(|r| r.verdict == verdict)
                    .count()
            };
            news.push(format!(
                "reviews of {sha}: {} approved, {} requested changes",
                count(Verdict::Approved),
                count(Verdict::ChangesRequested)
            ));
        }
        if self.depends_on != old.depends_on {
            news.push("dependencies changed".into());
        }
        if (&self.title, &self.task_id) != (&old.title, &old.task_id) {
            news.push("title or task changed".into());
        }
        if news.is_empty() && old.restored {
            news.push(format!("verified again at {sha}"));
        }
        (!news.is_empty()).then(|| news.join("; "))
    }
}

// ---------------------------------------------------------------- briefings

/// A record that a briefing talks about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reference {
    Objective(Id),
    Discovery(Id),
    Decision(Id),
    Task(Id),
    PullRequest(PrRef),
}

/// Work that came out of a briefing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Converted {
    pub task_id: Id,
    pub reference: Option<Reference>,
    pub by: Actor,
    pub at: Millis,
}

/// One version of a briefing. A series is a task and the text is a submission
/// to it, so reading, review, comments and old versions work as for any task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Briefing {
    /// Storage position, reused for newer versions. Not an identity.
    pub slot: u32,
    /// The submission that holds the Markdown.
    pub id: Id,
    pub task_id: Id,
    /// The submission's version.
    pub version: u32,
    pub title: String,
    pub summary: String,
    pub author: Actor,
    pub published_at: Millis,
    /// The author's claim: it covers events after `since`, up to and including `until`. Both or
    /// neither. The next edition starts at `until`, not at the sequence of publication, or what
    /// happened while this one was written would never be covered.
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub refs: Vec<Reference>,
    pub converted: Vec<Converted>,
    /// Came from a backup file, with the coverage removed: it counted other events.
    #[serde(default)]
    pub restored: bool,
}

// ---------------------------------------------------------------- actions and records

/// What a reporter saw at `verified_at`.
///
/// Leaving out `checks`, `reviews` or `depends_on` means "did not look": earlier
/// values stay, with their own time, except that checks never survive a new head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub task_id: Id,
    pub repo: String,
    pub number: u32,
    pub title: String,
    pub state: PrState,
    /// Full commit ID.
    pub head_sha: String,
    #[serde(default)]
    pub mergeable: Mergeable,
    #[serde(default)]
    pub checks: Option<Checks>,
    /// The latest review of each reviewer.
    #[serde(default)]
    pub reviews: Option<Vec<PrReview>>,
    #[serde(default)]
    pub depends_on: Option<Vec<PrRef>>,
    /// Defaults to now.
    #[serde(default)]
    pub verified_at: Option<Millis>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Publish {
    /// The series.
    pub task_id: Id,
    #[serde(default)]
    pub claim_id: Option<Id>,
    /// Empty: the task title.
    #[serde(default)]
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub since: Option<i64>,
    #[serde(default)]
    pub until: Option<i64>,
    #[serde(default)]
    pub refs: Vec<Reference>,
}

/// Creates an ordinary task from a briefing, with the caller's own rights.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Convert {
    pub briefing_id: Id,
    /// One of the briefing's references. Each can become a task once.
    #[serde(default)]
    pub reference: Option<Reference>,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub project_id: Option<Id>,
    #[serde(default)]
    pub priority: Priority,
    #[serde(default)]
    pub assignee: Option<Target>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Report(Report),
    Publish(Publish),
    Convert(Convert),
}

// Always boxed by `Change`.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Record {
    PullRequest(PullRequest),
    Briefing(Briefing),
}

impl Record {
    pub fn key(&self) -> String {
        match self {
            Self::PullRequest(p) => format!("pr:{}", p.slot),
            Self::Briefing(b) => format!("briefing:{}", b.slot),
        }
    }

    /// Every stored record passes this, restored ones too: size and shape, not authority.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::PullRequest(p) => {
                at_most(p.slot as usize + 1, bounds::PULL_REQUESTS as usize, "slots")?;
                ids([&p.task_id])?;
                times([
                    Some(p.reported_at),
                    Some(p.verified_at),
                    p.checks_at,
                    p.reviews_at,
                ])?;
                if p.checks.is_some() != p.checks_at.is_some()
                    || (p.reviews_at.is_none() && !p.reviews.is_empty())
                {
                    return Err(DomainError::invalid("checks and reviews need their time"));
                }
                actor(&p.reported_by)?;
                line("title", &p.title, limits::TITLE_MAX)?;
                line("source", &p.source, limits::NAME_MAX)?;
                normal(&p.pr)?;
                sha(&p.head_sha)?;
                if let Some(c) = &p.checks {
                    at_most(c.failing.len(), bounds::FAILING, "names of failing checks")?;
                    if c.failing.len() > c.failed as usize {
                        return Err(DomainError::invalid(
                            "more failing checks are named than failed",
                        ));
                    }
                    for name in &c.failing {
                        line("check name", name, 100)?;
                    }
                }
                at_most(p.reviews.len(), bounds::REVIEWS, "reviews")?;
                let mut seen = BTreeSet::new();
                for r in &p.reviews {
                    sha(&r.sha)?;
                    // Apps review as `name[bot]`.
                    line("reviewer", &r.reviewer, 60)?;
                    if !seen.insert(r.reviewer.to_lowercase()) {
                        return Err(DomainError::invalid(
                            "report only the latest review of each reviewer",
                        ));
                    }
                }
                at_most(p.depends_on.len(), bounds::DEPENDENCIES, "dependencies")?;
                p.depends_on.iter().try_for_each(normal)?;
                if p.depends_on.contains(&p.pr) {
                    return Err(DomainError::invalid(
                        "a pull request cannot depend on itself",
                    ));
                }
                Ok(())
            }
            Self::Briefing(b) => {
                at_most(b.slot as usize + 1, bounds::BRIEFINGS as usize, "slots")?;
                ids([&b.id, &b.task_id])?;
                times([Some(b.published_at), b.since, b.until])?;
                if b.since.is_some() != b.until.is_some() || b.since > b.until {
                    return Err(DomainError::invalid(
                        "a briefing covers a range: give since and until, in order",
                    ));
                }
                actor(&b.author)?;
                line("title", &b.title, limits::TITLE_MAX)?;
                if !b.summary.is_empty() {
                    line("summary", &b.summary, bounds::SUMMARY)?;
                }
                at_most(b.refs.len(), bounds::REFS, "references")?;
                at_most(
                    b.converted.len(),
                    bounds::CONVERTED,
                    "tasks from one briefing",
                )?;
                b.refs.iter().try_for_each(reference)?;
                for c in &b.converted {
                    ids([&c.task_id])?;
                    times([Some(c.at)])?;
                    actor(&c.by)?;
                    c.reference.iter().try_for_each(reference)?;
                }
                Ok(())
            }
        }
    }
}

/// Current records by slot. Use the lookups below: slots are reused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Board {
    #[serde(default)]
    pub pull_requests: BTreeMap<u32, PullRequest>,
    #[serde(default)]
    pub briefings: BTreeMap<u32, Briefing>,
}

impl Board {
    pub fn put(&mut self, record: Record) {
        match record {
            Record::PullRequest(r) => drop(self.pull_requests.insert(r.slot, r)),
            Record::Briefing(r) => drop(self.briefings.insert(r.slot, r)),
        }
    }
    pub fn pull_request(&self, pr: &PrRef) -> Option<&PullRequest> {
        self.pull_requests.values().find(|p| p.pr == *pr)
    }
    pub fn pull_requests_for(&self, task_id: &str) -> impl Iterator<Item = &PullRequest> {
        self.pull_requests
            .values()
            .filter(move |p| p.task_id == task_id)
    }
    pub fn briefing(&self, id: &str) -> Option<&Briefing> {
        self.briefings.values().find(|b| b.id == id)
    }
    /// The newest version of every series, newest first.
    pub fn latest_briefings(&self) -> Vec<&Briefing> {
        let mut latest: BTreeMap<&str, &Briefing> = BTreeMap::new();
        for b in self.briefings.values() {
            let entry = latest.entry(&b.task_id).or_insert(b);
            if b.version > entry.version {
                *entry = b;
            }
        }
        let mut rows: Vec<_> = latest.into_values().collect();
        rows.sort_by_key(|b| std::cmp::Reverse(b.published_at));
        rows
    }
}

// ---------------------------------------------------------------- validation

/// One line of display text, already trimmed.
fn line(what: &str, text: &str, max: usize) -> Result<()> {
    if text.is_empty()
        || text.len() > max
        || text.trim() != text
        || text.chars().any(char::is_control)
    {
        return Err(DomainError::invalid(format!(
            "{what} must be 1 to {max} bytes on one line"
        )));
    }
    Ok(())
}

fn sha(value: &str) -> Result<()> {
    if matches!(value.len(), 40 | 64)
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        Ok(())
    } else {
        Err(DomainError::invalid(
            "commits must be full lower-case SHAs of 40 or 64 digits",
        ))
    }
}

fn at_most(count: usize, max: usize, what: &str) -> Result<()> {
    if count <= max {
        return Ok(());
    }
    Err(DomainError::new(
        ErrorCode::LimitExceeded,
        format!("too many {what}; the limit is {max}"),
    ))
}

fn ids<const N: usize>(values: [&Id; N]) -> Result<()> {
    if values.iter().all(|id| is_valid_id(id)) {
        Ok(())
    } else {
        Err(DomainError::invalid("malformed ID"))
    }
}

/// Keeps arithmetic on times and sequences from a backup from overflowing.
fn times<const N: usize>(values: [Option<i64>; N]) -> Result<()> {
    if values.into_iter().flatten().all(|v| v >= 0) {
        Ok(())
    } else {
        Err(DomainError::invalid("malformed time or sequence"))
    }
}

fn actor(a: &Actor) -> Result<()> {
    ids([&a.member_id, &a.identity_id])
}

fn normal(pr: &PrRef) -> Result<()> {
    if PrRef::new(&pr.repo, pr.number)? == *pr {
        Ok(())
    } else {
        Err(DomainError::invalid("repository names must be lower case"))
    }
}

fn reference(r: &Reference) -> Result<()> {
    match r {
        Reference::PullRequest(pr) => normal(pr),
        Reference::Objective(id)
        | Reference::Discovery(id)
        | Reference::Decision(id)
        | Reference::Task(id) => ids([id]),
    }
}

/// Lower-cases what a caller typed, so that it matches stored records.
fn normalize(r: Reference) -> Result<Reference> {
    Ok(match r {
        Reference::PullRequest(pr) => Reference::PullRequest(PrRef::new(&pr.repo, pr.number)?),
        other => other,
    })
}

// ---------------------------------------------------------------- rules

/// Whether the task is `actor`'s business: as creator, assignee, worker or claimant, or as the owner of one.
fn involves(task: &Task, actor: &Actor) -> bool {
    let mine = |a: &Actor| a.as_target().includes(actor);
    mine(&task.creator)
        || task.assignee.as_ref().is_some_and(|t| t.includes(actor))
        || task.worker.as_ref().is_some_and(mine)
        || task.claim.as_ref().is_some_and(|c| mine(&c.holder))
}

/// For a backup file, which nobody has authenticated. Well-formed records come back marked as
/// restored: pull requests count as outdated and give way to any new report, and briefings lose
/// the sequences of the old history. Actors stay as the file names them.
pub fn restored(mut record: Record) -> Result<Record> {
    match &mut record {
        Record::PullRequest(p) => p.restored = true,
        Record::Briefing(b) => {
            b.restored = true;
            (b.since, b.until) = (None, None);
        }
    }
    record.validate()?;
    Ok(record)
}

/// Evaluates one action of an authenticated caller. Pure; commit the decision atomically.
pub fn decide(store: &impl Store, op: &Op, access: &Access, action: Action) -> Result<Decision> {
    match action {
        Action::Report(report) => self::report(store, op, access, report),
        Action::Publish(publish) => self::publish(store, op, access, publish),
        Action::Convert(convert) => self::convert(store, op, access, convert),
    }
}

fn intel(record: Record) -> Result<Change> {
    record.validate()?;
    Ok(Change::Intel(Box::new(record)))
}

fn find_task(store: &impl Store, id: &str) -> Result<Task> {
    store
        .task(id)?
        .ok_or_else(|| DomainError::not_found("task"))
}

/// Closed tasks are fine: pull requests are often merged after the work is accepted.
fn reportable(store: &impl Store, access: &Access, id: &str) -> Result<Task> {
    let task = find_task(store, id)?;
    if involves(&task, &access.actor) || access.is_admin() {
        Ok(task)
    } else {
        Err(DomainError::forbidden(
            "only participants of the linked task can report its pull requests",
        ))
    }
}

fn report(store: &impl Store, op: &Op, access: &Access, r: Report) -> Result<Decision> {
    if !access.can(Capability::Work) {
        return Err(DomainError::forbidden("agent lacks the Work capability"));
    }
    let task = reportable(store, access, &r.task_id)?;
    let board = store.intel()?;
    let pr = PrRef::new(&r.repo, r.number)?;
    let verified_at = r.verified_at.unwrap_or(op.now);
    if verified_at < 0 || verified_at > op.now + bounds::SKEW_MS {
        return Err(DomainError::invalid(
            "verified_at is in the future; check the clock of the reporting machine",
        ));
    }
    let verified_at = verified_at.min(op.now);

    let old = board.pull_request(&pr);
    if let Some(old) = old {
        // Taking a pull request away from a task needs a say in that task too.
        if old.task_id != r.task_id && store.task(&old.task_id)?.is_some() {
            reportable(store, access, &old.task_id)?;
        }
        // A date from a backup must not lock out new observations.
        if verified_at < old.verified_at && !old.restored {
            return Err(DomainError::conflict(
                "a newer observation of this pull request is already recorded",
            ));
        }
    }
    let slot = match old {
        Some(old) => old.slot,
        None => free_pr_slot(store, &board)?,
    };
    // Restore preserves history, never independent verification. Only fields
    // observed since restore may outlive a partial report.
    let observed = old.filter(|p| !p.restored);
    let (checks, checks_at) = match (r.checks, observed) {
        (Some(checks), _) => (Some(checks), Some(verified_at)),
        (None, Some(old)) if old.head_sha == r.head_sha => (old.checks.clone(), old.checks_at),
        _ => (None, None),
    };
    // Kept across a new head on purpose: they show as stale instead of vanishing.
    let (reviews, reviews_at) = match (r.reviews, observed) {
        (Some(reviews), _) => (reviews, Some(verified_at)),
        (None, Some(old)) => (old.reviews.clone(), old.reviews_at),
        (None, None) => (vec![], None),
    };
    let depends_on = match r.depends_on {
        Some(deps) => deps
            .iter()
            .map(|d| PrRef::new(&d.repo, d.number))
            .collect::<Result<BTreeSet<_>>>()?
            .into_iter()
            .collect(),
        None => observed.map(|o| o.depends_on.clone()).unwrap_or_default(),
    };
    let new = PullRequest {
        slot,
        pr,
        task_id: r.task_id,
        title: r.title.trim().to_owned(),
        state: r.state,
        head_sha: r.head_sha,
        mergeable: r.mergeable,
        checks,
        checks_at,
        reviews,
        reviews_at,
        depends_on,
        verified_at,
        source: r.source.trim().to_owned(),
        reported_at: op.now,
        reported_by: access.actor.clone(),
        restored: false,
    };
    // Before `news`, which slices the SHA.
    let change = intel(Record::PullRequest(new.clone()))?;
    let (kind, detail) = match new.news(old) {
        Some(news) => (ActivityKind::Intelligence, format!("{}: {news}", new.pr)),
        // Looking again must not flood the feed.
        None => (ActivityKind::RuntimeTick, format!("{}: seen again", new.pr)),
    };
    let mut decision =
        crate::extension::decision(op, access, kind, &task.id, &detail, vec![change]);
    decision.event.activity.task_id = Some(task.id);
    decision.event.activity.project_id = task.project_id;
    Ok(decision)
}

/// A free slot, or that of the longest untouched pull request that is finished or whose task is closed.
fn free_pr_slot(store: &impl Store, board: &Board) -> Result<u32> {
    if let Some(slot) = (0..bounds::PULL_REQUESTS).find(|s| !board.pull_requests.contains_key(s)) {
        return Ok(slot);
    }
    let mut rows: Vec<_> = board.pull_requests.values().collect();
    let dependencies: BTreeSet<_> = rows
        .iter()
        .filter(|p| p.state.is_open())
        .flat_map(|p| p.depends_on.iter())
        .collect();
    rows.sort_by_key(|p| {
        (
            dependencies.contains(&p.pr),
            p.state.is_open(),
            p.reported_at,
        )
    });
    for p in rows {
        if !p.state.is_open() || closed(store, &p.task_id)? {
            return Ok(p.slot);
        }
    }
    Err(DomainError::new(
        ErrorCode::LimitExceeded,
        "too many open pull requests are tracked; report finished ones as merged or closed",
    ))
}

fn closed(store: &impl Store, task_id: &str) -> Result<bool> {
    Ok(store.task(task_id)?.is_none_or(|t| t.status.is_closed()))
}

fn publish(store: &impl Store, op: &Op, access: &Access, p: Publish) -> Result<Decision> {
    if p.until.is_some_and(|until| until >= op.seq) {
        return Err(DomainError::invalid(
            "a briefing cannot cover activity that has not happened",
        ));
    }
    at_most(p.refs.len(), bounds::REFS, "references")?;
    let board = store.intel()?;
    let mut refs = vec![];
    for r in p.refs {
        let r = normalize(r)?;
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    exist(store, &board, &refs)?;
    let slot = briefing_slot(store, &board, &p.task_id)?;
    // The ordinary rules decide who may submit, and store the text.
    let mut decision = crate::extension::base(
        store,
        op,
        Command::SubmitWork {
            task_id: p.task_id,
            claim_id: p.claim_id,
            title: p.title,
            body: p.body,
            reviewers: vec![],
        },
    )?;
    let submission = decision
        .event
        .changes
        .iter()
        .find_map(|c| match c {
            Change::Submission(s) => Some(s.clone()),
            _ => None,
        })
        .ok_or_else(|| DomainError::internal("submitting stored no submission"))?;
    decision
        .event
        .changes
        .push(intel(Record::Briefing(Briefing {
            slot,
            id: submission.id,
            task_id: submission.task_id,
            version: submission.version,
            title: submission.title,
            summary: p.summary.trim().to_owned(),
            author: access.actor.clone(),
            published_at: op.now,
            since: p.since,
            until: p.until,
            refs,
            converted: vec![],
            restored: false,
        }))?);
    Ok(decision)
}

/// A series replaces its own oldest version first. When the board is full, superseded versions go
/// before the last word of a closed series; the last word of an open one is never dropped.
fn briefing_slot(store: &impl Store, board: &Board, task_id: &str) -> Result<u32> {
    let mut rows: Vec<_> = board.briefings.values().collect();
    rows.sort_by_key(|b| (b.published_at, b.version));
    let own = || rows.iter().filter(|b| b.task_id == task_id);
    if own().count() >= bounds::VERSIONS
        && let Some(oldest) = own().next()
    {
        return Ok(oldest.slot);
    }
    if let Some(slot) = (0..bounds::BRIEFINGS).find(|s| !board.briefings.contains_key(s)) {
        return Ok(slot);
    }
    let latest: BTreeSet<u32> = board.latest_briefings().iter().map(|b| b.slot).collect();
    if let Some(b) = rows.iter().find(|b| !latest.contains(&b.slot)) {
        return Ok(b.slot);
    }
    for b in &rows {
        if closed(store, &b.task_id)? {
            return Ok(b.slot);
        }
    }
    Err(DomainError::new(
        ErrorCode::LimitExceeded,
        "too many briefing series; complete the tasks of those that ended",
    ))
}

/// A briefing must not cite what is not there.
fn exist(store: &impl Store, board: &Board, refs: &[Reference]) -> Result<()> {
    let missing = |r: &Reference| match r {
        Reference::Objective(id) => format!("objective {id} not found"),
        Reference::Discovery(id) => format!("discovery {id} not found"),
        Reference::Decision(id) => format!("decision {id} not found"),
        Reference::Task(id) => format!("task {id} not found"),
        Reference::PullRequest(pr) => format!("{pr} is not tracked; report it first"),
    };
    let strategic = |r: &Reference| {
        matches!(
            r,
            Reference::Objective(_) | Reference::Discovery(_) | Reference::Decision(_)
        )
    };
    // It can be large, so only when it is needed.
    let strategy = match refs.iter().any(strategic) {
        true => store.strategy()?,
        false => Default::default(),
    };
    for r in refs {
        let found = match r {
            Reference::Objective(id) => strategy.objectives.contains_key(id),
            Reference::Discovery(id) => strategy.discoveries.contains_key(id),
            Reference::Decision(id) => strategy.decisions.contains_key(id),
            Reference::Task(id) => store.task(id)?.is_some(),
            Reference::PullRequest(pr) => board.pull_request(pr).is_some(),
        };
        if !found {
            return Err(DomainError::new(ErrorCode::NotFound, missing(r)));
        }
    }
    Ok(())
}

fn convert(store: &impl Store, op: &Op, access: &Access, c: Convert) -> Result<Decision> {
    let board = store.intel()?;
    let mut briefing = board.briefing(&c.briefing_id).cloned().ok_or_else(|| {
        DomainError::new(
            ErrorCode::NotFound,
            "briefing not found; only recent versions can be converted",
        )
    })?;
    let reference = c.reference.map(normalize).transpose()?;
    if let Some(r) = &reference {
        if !briefing.refs.contains(r) {
            return Err(DomainError::invalid(
                "the briefing does not have this reference",
            ));
        }
        let done = |c: &&Converted| c.reference.as_ref() == Some(r);
        if let Some(done) = briefing.converted.iter().find(done) {
            return Err(DomainError::conflict(format!(
                "this reference already became task {}",
                done.task_id
            )));
        }
    }
    let series = find_task(store, &briefing.task_id)?;
    let origin = format!("From briefing #{} v{}.", series.number, briefing.version);
    let body = match c.body.trim_end() {
        "" => origin,
        body => format!("{body}\n\n{origin}"),
    };
    // The ordinary rules decide who may create and assign tasks.
    let mut decision = crate::extension::base(
        store,
        op,
        Command::CreateTask {
            title: c.title,
            body,
            project_id: c.project_id,
            priority: c.priority,
            assignee: c.assignee,
        },
    )?;
    briefing.converted.push(Converted {
        task_id: decision.event.activity.subject_id.clone(),
        reference,
        by: access.actor.clone(),
        at: op.now,
    });
    decision
        .event
        .changes
        .push(intel(Record::Briefing(briefing))?);
    Ok(decision)
}
