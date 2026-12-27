//! What happened while someone was away. Pure, over what the caller holds.

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::{Concern, PrRef, involves};
use crate::ops::{Run, RunStatus};
use crate::state::State;
use crate::strategy::{Waiting, waiting};
use crate::types::*;
use crate::views::{InboxItem, inbox};

/// Entries per section and per kind of attention. The totals tell how many there were.
const SECTION: usize = 20;

/// Everything that happened to one task or other subject, as its newest event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Update {
    #[serde(flatten)]
    pub latest: Activity,
    /// Events this stands for.
    pub events: usize,
}

/// Newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Section {
    pub items: Vec<Update>,
    pub total: usize,
}

/// Something that waits for this person or agent now, whenever it began.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attention {
    Inbox(InboxItem),
    /// A vote, finding or proposal.
    Strategy(Waiting),
    /// Of a task the reader takes part in. As last reported at `verified_at`, not live.
    PullRequest {
        pr: PrRef,
        task_id: Id,
        title: String,
        concerns: Vec<Concern>,
        verified_at: Millis,
    },
    /// An agent's run that ended without a result, for the person who answers for it. A run lost
    /// to silence leaves no visible activity, so this is the only place that tells.
    Run {
        run_id: Id,
        operator: Id,
        task_id: Id,
        task_number: i64,
        /// `held`, `failed` or `lost`. A lost run may still have done something.
        status: RunStatus,
        /// Untrusted text.
        note: String,
        at: Millis,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recap {
    /// Asked for: everything after this sequence.
    pub since: i64,
    /// The newest sequence covered. Pass it as `since` next time.
    pub until: i64,
    /// Without gaps, the history here only starts at this sequence.
    pub covered_from: i64,
    /// `false`: partial history. Things happened that this does not know of.
    pub complete: bool,
    /// Tasks, reviews, discussion, pull requests, people and projects.
    pub updates: Section,
    /// Agent runtimes and their runs.
    pub operators: Section,
    /// Objectives, discoveries, decisions and investigations.
    pub strategy: Section,
    pub attention: Vec<Attention>,
    pub attention_total: usize,
}

/// The newest thing that `actor` visibly did: a fair guess at when they left.
pub fn last_action(state: &State, actor: &Actor) -> Option<i64> {
    let mine = |a: &&Activity| own(a, actor) && !a.kind.is_noise();
    state.activity.iter().rev().find(mine).map(|a| a.seq)
}

fn own(activity: &Activity, actor: &Actor) -> bool {
    activity.actor.principal_id() == actor.principal_id()
}

/// For a client with a synchronized `State`, such as the desktop.
pub fn recap(state: &State, actor: &Actor, since: i64, now: Millis) -> Recap {
    let inbox = inbox(state, actor, now, false);
    collect(state, inbox, actor, since, now, usize::MAX)
}

/// The latest run for its subject, stuck or failed, and accountable to `actor` in person.
fn unresolved<'a>(state: &'a State, actor: &'a Actor) -> impl Iterator<Item = &'a Run> {
    let runs = || state.ops.runs.values();
    runs().filter(move |run| {
        actor.is_human()
            && run.accountable == actor.member_id
            && matches!(
                run.status,
                RunStatus::Held | RunStatus::Failed | RunStatus::Lost
            )
            && !runs().any(|other| {
                other.subject_id == run.subject_id && other.created_at > run.created_at
            })
    })
}

/// Tasks that `summarize` looks up: load those that `state` does not have.
pub fn recap_tasks(state: &State, actor: &Actor, now: Millis) -> BTreeSet<Id> {
    let pull_requests = state
        .intel
        .pull_requests
        .values()
        .filter(|p| {
            p.concerns(&state.intel, now)
                .iter()
                .any(|c| c.is_actionable())
        })
        .map(|p| &p.task_id);
    pull_requests
        .chain(unresolved(state, actor).map(|run| &run.task_id))
        .filter(|id| !state.tasks.contains_key(*id))
        .cloned()
        .collect()
}

/// For a client that asked the server for the inbox and holds little else. `state` needs `seq`,
/// `activity`, the boards, and the tasks named by [`recap_tasks`].
pub fn summarize(
    state: &State,
    inbox: Vec<InboxItem>,
    actor: &Actor,
    since: i64,
    now: Millis,
) -> Recap {
    collect(state, inbox, actor, since, now, SECTION)
}

/// A personal queue must include every outstanding request. Limit summaries
/// sent to the terminal separately, so high activity never hides work in the UI.
pub fn requests(
    state: &State,
    inbox: Vec<InboxItem>,
    actor: &Actor,
    now: Millis,
) -> Vec<Attention> {
    queue(state, inbox, actor, now)
        .into_iter()
        .flatten()
        .collect()
}

fn queue(state: &State, inbox: Vec<InboxItem>, actor: &Actor, now: Millis) -> [Vec<Attention>; 4] {
    let inbox = inbox
        .into_iter()
        .filter(|i| i.blocking || !i.acked)
        .map(Attention::Inbox)
        .collect();
    let strategic = waiting(&state.strategy, actor)
        .into_iter()
        .map(Attention::Strategy)
        .collect();
    let mine = |id: &Id| state.tasks.get(id).is_some_and(|t| involves(t, actor));
    let pull_requests = state
        .intel
        .pull_requests
        .values()
        .filter(|p| mine(&p.task_id))
        .map(|p| Attention::PullRequest {
            pr: p.pr.clone(),
            task_id: p.task_id.clone(),
            title: p.title.clone(),
            concerns: p.concerns(&state.intel, now),
            verified_at: p.verified_at,
        })
        .filter(|a| match a {
            Attention::PullRequest { concerns, .. } => concerns.iter().any(|c| c.is_actionable()),
            _ => true,
        })
        .collect();
    let closed = |id: &Id| state.tasks.get(id).is_some_and(|t| t.status.is_closed());
    let runs = unresolved(state, actor)
        .filter(|run| !closed(&run.task_id))
        .map(|run| Attention::Run {
            run_id: run.id.clone(),
            operator: run.operator.clone(),
            task_id: run.task_id.clone(),
            task_number: run.task_number,
            status: run.status,
            note: snippet(&run.note, 200),
            at: run.updated_at,
        })
        .collect();
    [inbox, strategic, runs, pull_requests]
}

fn collect(
    state: &State,
    inbox: Vec<InboxItem>,
    actor: &Actor,
    since: i64,
    now: Millis,
    per_kind: usize,
) -> Recap {
    let since = since.max(0);
    let until = state.seq;
    // Walk back from the newest event. The first gap ends what is certain.
    let mut covered_from = until + 1;
    for a in state.activity.iter().rev() {
        if let Some(first) = state.runtime_spans.get(&(covered_from - 1)) {
            covered_from = *first;
        }
        if a.seq + 1 != covered_from {
            break;
        }
        covered_from = a.seq;
    }

    let [mut updates, mut operators, mut strategy] = [const { BTreeMap::new() }; 3];
    let news = state
        .activity
        .iter()
        .filter(|a| a.seq > since && !a.kind.is_noise() && !own(a, actor));
    for a in news {
        let section = match a.kind {
            ActivityKind::Operator => &mut operators,
            ActivityKind::Strategy => &mut strategy,
            _ => &mut updates,
        };
        let subject = match a.kind {
            ActivityKind::Operator | ActivityKind::Strategy => &a.subject_id,
            _ => a.task_id.as_ref().unwrap_or(&a.subject_id),
        };
        let entry = section.entry(subject.as_str()).or_insert((a, 0));
        *entry = (a, entry.1 + 1);
    }

    let kinds = queue(state, inbox, actor, now);
    let attention_total = kinds.iter().map(Vec::len).sum();
    // Per kind, so that a long inbox cannot push the others out.
    let attention = kinds
        .into_iter()
        .flat_map(|rows| rows.into_iter().take(per_kind))
        .collect();

    Recap {
        since,
        until,
        covered_from,
        // A sequence from the future belongs to another history, such as before a restore.
        complete: since <= until && covered_from <= since + 1,
        updates: section(updates),
        operators: section(operators),
        strategy: section(strategy),
        attention,
        attention_total,
    }
}

fn section(entries: BTreeMap<&str, (&Activity, usize)>) -> Section {
    let mut rows: Vec<_> = entries.into_values().collect();
    rows.sort_by_key(|(a, _)| Reverse(a.seq));
    Section {
        total: rows.len(),
        items: rows
            .into_iter()
            .take(SECTION)
            .map(|(latest, events)| Update {
                latest: latest.clone(),
                events,
            })
            .collect(),
    }
}
