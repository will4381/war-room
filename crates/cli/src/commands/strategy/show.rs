//! Text for people. All workspace content passes through `line`, `quote` or `table`.

use super::refs::Refs;
use crate::output::{line, quote, table};
use crate::render::{when, word};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use war_core::strategy::*;
use war_core::{Id, Millis, Target, Task, TaskStatus};

pub(super) struct Show<'a> {
    pub refs: &'a Refs<'a>,
    pub tasks: &'a BTreeMap<Id, Task>,
    pub now: Millis,
}

impl Show<'_> {
    pub fn status(&self, id: &str) -> Option<TaskStatus> {
        self.tasks.get(id).map(|t| t.status_at(self.now))
    }
    fn names(&self, targets: &[Target]) -> String {
        let people = &self.refs.s.people;
        let names: Vec<String> = targets.iter().map(|t| people.target(t)).collect();
        line(&names.join(", "))
    }
    pub fn member(&self, id: &str) -> String {
        line(&self.refs.s.people.name(id, None))
    }

    /// `O3 Title` or `#12 Title`.
    pub fn node(&self, node: &Node) -> String {
        match node {
            Node::Objective(id) => match self.refs.board.objectives.get(id) {
                Some(o) => format!("O{} {}", o.number, line(&o.title)),
                None => line(id),
            },
            Node::Task(id) => match self.tasks.get(id) {
                Some(t) => format!("#{} {}", t.number, line(&t.title)),
                None => format!("task {}", line(id)),
            },
        }
    }

    pub fn gate(&self, gate: &Gate) -> String {
        let objective = |id: &Id| self.node(&Node::Objective(id.clone()));
        match gate {
            Gate::WaitsFor(node) => format!("waits for {}", self.node(node)),
            Gate::NotStarted(id) => format!("{} has not been started", objective(id)),
            Gate::Abandoned(id) => format!("{} was abandoned", objective(id)),
            Gate::Blocked {
                objective_id,
                blocker_id,
            } => {
                let o = self.refs.board.objectives.get(objective_id);
                let b = o.and_then(|o| o.blockers.iter().find(|b| b.id == *blocker_id));
                let why = b.map_or("", |b| &b.reported.note);
                format!("blocked: {}", line(why))
            }
        }
    }

    fn mark(&self, out: &mut String, did: &str, mark: &Mark) {
        let who = line(&self.refs.s.people.actor(&mark.by));
        let _ = writeln!(out, "{did} by {who} {}", when(mark.at, self.now));
        out.push_str(&quote(&mark.note));
    }

    fn evidence(&self, out: &mut String, evidence: &[Evidence]) {
        for e in evidence {
            let source = match &e.source {
                None => " (no source)".into(),
                Some(Source::Task(id)) => format!(" ({})", self.node(&Node::Task(id.clone()))),
                Some(Source::Submission(id)) => format!(" (war submission {})", line(id)),
                Some(Source::Comment(id)) => format!(" (comment {})", line(id)),
                Some(Source::Discovery(id)) => {
                    let d = self.refs.board.discoveries.get(id);
                    format!(" (F{})", d.map_or(0, |d| d.number))
                }
                Some(Source::Investigation(id)) => {
                    let i = self.refs.board.investigations.get(id);
                    format!(" (I{})", i.map_or(0, |i| i.number))
                }
                Some(Source::Url(url)) => format!(" <{}>", line(url)),
            };
            let _ = writeln!(out, "  - {}{source}", line(&e.summary));
        }
    }

    fn remarks(&self, out: &mut String, title: &str, remarks: &[Mark]) {
        if !remarks.is_empty() {
            let _ = writeln!(out, "\n{title}");
        }
        for r in remarks {
            self.mark(out, " ", r);
        }
    }

    // ------------------------------------------------------------ lists

    /// What needs the caller now, of the given kinds.
    pub fn needs(&self, waiting: &[Waiting]) -> String {
        let mut out = String::new();
        for w in waiting {
            let (prefix, what) = match w.kind {
                WaitingKind::Vote => ('D', "needs your vote"),
                WaitingKind::Disagreement => ('D', "has no agreement yet"),
                WaitingKind::FollowUp => ('D', "has follow-up work to approve"),
                WaitingKind::Finding => ('I', "needs your finding"),
                WaitingKind::Comparison => ('I', "is ready to compare"),
                WaitingKind::Proposal => ('O', "waits for you to start or abandon it"),
            };
            let _ = writeln!(out, "{prefix}{} {what}: {}", w.number, line(&w.title));
        }
        if !out.is_empty() {
            out.insert(0, '\n');
        }
        out
    }

    pub fn objectives(&self, list: &[(&Objective, Progress)]) -> String {
        if list.is_empty() {
            return "No objectives. Create one with war objectives create\n".into();
        }
        let rows = list.iter().map(|(o, p)| {
            let ready = p.ready.len();
            let state = match (o.status, p.gates.len()) {
                (ObjectiveStatus::Active, n) if n > 0 => "gated".into(),
                (status, _) => word(status),
            };
            let parent = o.parent.as_ref();
            let parent = parent.and_then(|id| self.refs.board.objectives.get(id));
            let branch = parent.map_or("-".into(), |p| {
                let kind = if o.optional { " optional" } else { "" };
                format!("O{}{kind}", p.number)
            });
            vec![
                format!("O{}", o.number),
                state,
                format!("{}/{}", p.criteria_met, p.criteria),
                format!("{}/{}", p.tasks_done, p.tasks),
                ready.to_string(),
                branch,
                o.title.clone(),
            ]
        });
        table(
            &[
                "REF",
                "STATUS",
                "CRITERIA",
                "TASKS",
                "READY",
                "BRANCH OF",
                "TITLE",
            ],
            &rows.collect::<Vec<_>>(),
        )
    }

    pub fn discoveries(&self, list: &[&Discovery]) -> String {
        if list.is_empty() {
            return "No discoveries. Record one with war discover\n".into();
        }
        let rows = list.iter().map(|d| {
            vec![
                format!("F{}", d.number),
                word(d.kind),
                word(d.disposition),
                word(d.impact),
                word(d.confidence),
                self.refs.s.people.actor(&d.by),
                when(d.created_at, self.now),
                d.title.clone(),
            ]
        });
        table(
            &[
                "REF",
                "KIND",
                "STATUS",
                "IMPACT",
                "CONFIDENCE",
                "BY",
                "WHEN",
                "TITLE",
            ],
            &rows.collect::<Vec<_>>(),
        )
    }

    pub fn decisions(&self, list: &[&Decision]) -> String {
        if list.is_empty() {
            return "No decisions. Ask for one with war decisions propose\n".into();
        }
        let rows = list.iter().map(|d| {
            let outcome = d.outcome.and_then(|n| d.options.get(n as usize - 1));
            vec![
                format!("D{}", d.number),
                if d.is_hidden() {
                    "sealed".into()
                } else {
                    word(d.status)
                },
                format!("{}/{}", d.responded.len(), d.parties.len()),
                outcome.map_or("-".into(), |o| o.title.clone()),
                d.title.clone(),
            ]
        });
        table(
            &["REF", "STATUS", "ANSWERED", "AGREED ON", "TITLE"],
            &rows.collect::<Vec<_>>(),
        )
    }

    pub fn investigations(&self, list: &[&Investigation]) -> String {
        if list.is_empty() {
            return "No investigations. Open one with war investigations open\n".into();
        }
        let rows = list.iter().map(|i| {
            vec![
                format!("I{}", i.number),
                if i.is_hidden() {
                    "concealed".into()
                } else {
                    word(i.status)
                },
                format!("{}/{}", i.submitted.len(), i.participants.len()),
                i.title.clone(),
            ]
        });
        table(
            &["REF", "STATUS", "SUBMITTED", "TITLE"],
            &rows.collect::<Vec<_>>(),
        )
    }

    // ------------------------------------------------------------ single records

    pub fn objective(&self, o: &Objective, p: &Progress) -> String {
        let board = &self.refs.board;
        let mut out = format!(
            "O{} {}\n{} · responsible: {}\n",
            o.number,
            line(&o.title),
            word(o.status),
            self.names(&o.responsible)
        );
        if let Some(parent) = &o.parent {
            let kind = if o.optional { "Optional" } else { "Required" };
            let parent = self.node(&Node::Objective(parent.clone()));
            let _ = writeln!(out, "{kind} branch of {parent}");
        }
        out.push_str(&quote(&o.outcome));
        out.push_str("\nSuccess criteria\n");
        for c in &o.criteria {
            let met = if c.met.is_some() { 'x' } else { ' ' };
            let _ = writeln!(out, "[{met}] {}. {}", c.id, line(&c.text));
            self.evidence(&mut out, &c.evidence);
        }
        let branches = board.objectives.values();
        let branches: Vec<_> = branches
            .filter(|b| b.parent.as_ref() == Some(&o.id))
            .collect();
        if !branches.is_empty() {
            out.push_str("\nBranches\n");
        }
        for b in branches {
            let kind = if b.optional { ", optional" } else { "" };
            let node = self.node(&Node::Objective(b.id.clone()));
            let _ = writeln!(out, "  {node} ({}{kind})", word(b.status));
        }
        let plans = board.plans.values();
        let plans: Vec<_> = plans
            .filter(|t| t.objective_id.as_ref() == Some(&o.id))
            .collect();
        if !plans.is_empty() {
            out.push_str("\nTasks\n");
        }
        for t in plans {
            let node = Node::Task(t.task_id.clone());
            let status = self.status(&t.task_id);
            let ready = if p.ready.contains(&t.task_id) {
                ", ready"
            } else {
                ""
            };
            let kind = if t.optional { ", optional" } else { "" };
            let _ = writeln!(
                out,
                "  {} ({}{ready}{kind})",
                self.node(&node),
                status.map_or("unknown".into(), word)
            );
            if !t.role.is_empty() {
                let _ = writeln!(out, "      role: {}", line(&t.role));
            }
            if status.is_some_and(|s| !s.is_closed()) {
                for g in gates(board, &node, &|id| self.status(id)) {
                    let _ = writeln!(out, "      {}", self.gate(&g));
                }
            }
        }
        if !o.blockers.is_empty() {
            out.push_str("\nBlockers\n");
        }
        for (n, b) in o.blockers.iter().enumerate() {
            let state = if b.cleared.is_some() {
                "cleared"
            } else {
                "open"
            };
            let only = b.task_id.as_ref();
            let only = only.map_or(String::new(), |id| {
                format!(" for {}", self.node(&Node::Task(id.clone())))
            });
            let _ = writeln!(
                out,
                "  {}. {state}{only}: {}",
                n + 1,
                line(&b.reported.note)
            );
        }
        if !p.gates.is_empty() && !o.status.is_closed() {
            out.push_str("\nHeld back\n");
            for g in &p.gates {
                let _ = writeln!(out, "  {}", self.gate(g));
            }
        }
        if o.status == ObjectiveStatus::Active {
            let state = if p.missing.is_empty() {
                "ready; use war objectives complete".into()
            } else {
                p.missing.join("; ")
            };
            let _ = writeln!(out, "\nCompletion: {state}");
        }
        if let Some(closed) = &o.closed {
            out.push('\n');
            self.mark(&mut out, &word(o.status), closed);
        }
        let _ = writeln!(out, "\nid {}", o.id);
        out
    }

    pub fn discovery(&self, d: &Discovery) -> String {
        let mut out = format!(
            "F{} {}\n{} · {} · impact {} · confidence {}\n",
            d.number,
            line(&d.title),
            word(d.kind),
            word(d.disposition),
            word(d.impact),
            word(d.confidence)
        );
        let who = line(&self.refs.s.people.actor(&d.by));
        let _ = writeln!(out, "by {who} {}", when(d.created_at, self.now));
        if let Some(id) = &d.objective_id {
            let _ = writeln!(out, "about {}", self.node(&Node::Objective(id.clone())));
        }
        out.push_str(&quote(&d.detail));
        for (title, value) in [
            ("Impact", &d.impact_detail),
            ("Not known", &d.uncertainty),
            ("Suggested next action", &d.next_action),
        ] {
            if !value.is_empty() {
                let _ = write!(out, "\n{title}\n{}", quote(value));
            }
        }
        if !d.evidence.is_empty() {
            out.push_str("\nEvidence\n");
            self.evidence(&mut out, &d.evidence);
        }
        if let Some(mark) = &d.disposed {
            out.push('\n');
            self.mark(&mut out, &word(d.disposition), mark);
        }
        if let Some(node) = &d.became {
            let _ = writeln!(out, "became {}", self.node(node));
        }
        self.remarks(&mut out, "Discussion", &d.remarks);
        let _ = writeln!(out, "\nid {}", d.id);
        out
    }

    pub fn decision(&self, d: &Decision) -> String {
        let mut out = format!("D{} {}\n{}", d.number, line(&d.title), word(d.status));
        let waiting: Vec<String> = d
            .parties
            .iter()
            .filter(|p| !d.responded.contains(p))
            .map(|p| self.member(p))
            .collect();
        if d.status == DecisionStatus::Open && !waiting.is_empty() {
            let _ = write!(out, " · waiting for {}", waiting.join(", "));
        }
        if d.is_hidden() {
            out.push_str(" · votes are sealed until everyone has answered");
        }
        out.push('\n');
        out.push_str(&quote(&d.context));
        for id in &d.objective_ids {
            let _ = writeln!(out, "affects {}", self.node(&Node::Objective(id.clone())));
        }
        for (n, o) in (1..).zip(&d.options) {
            let agreed = if d.outcome == Some(n) {
                " (agreed)"
            } else {
                ""
            };
            let _ = writeln!(out, "\nOption {n}{agreed}: {}", line(&o.title));
            out.push_str(&quote(&o.detail));
            for p in &o.pros {
                let _ = writeln!(out, "  + {}", line(p));
            }
            for c in &o.cons {
                let _ = writeln!(out, "  - {}", line(c));
            }
            if !o.evidence.is_empty() {
                out.push_str("  Evidence\n");
                self.evidence(&mut out, &o.evidence);
            }
        }
        if !d.recommendations.is_empty() {
            out.push_str("\nRecommendations\n");
        }
        for r in &d.recommendations {
            self.mark(&mut out, &format!("  option {}", r.option), &r.reason);
        }
        if !d.votes.is_empty() {
            out.push_str("\nVotes\n");
        }
        for v in &d.votes {
            let choice = v.option.map_or("none".into(), |n| format!("option {n}"));
            let counts = d.vote_of(&v.reason.by.member_id) == Some(v);
            let changed = if counts { "" } else { " (changed later)" };
            self.mark(&mut out, &format!("  {choice}{changed}"), &v.reason);
        }
        if !d.follow_ups.is_empty() {
            out.push_str("\nFollow-ups\n");
        }
        for (n, f) in (1..).zip(&d.follow_ups) {
            let only = f
                .option
                .map_or(String::new(), |n| format!(", for option {n}"));
            let state = match &f.task_id {
                Some(id) => format!("approved as {}", self.node(&Node::Task(id.clone()))),
                None => "proposed".into(),
            };
            let _ = writeln!(out, "  {n}. {} ({state}{only})", line(&f.task.title));
        }
        let number = |id: &Option<Id>| {
            let d = id.as_ref().and_then(|id| self.refs.board.decisions.get(id));
            d.map(|d| d.number)
        };
        if let Some(n) = number(&d.supersedes) {
            let _ = writeln!(out, "\nsupersedes D{n}");
        }
        if let Some(n) = number(&d.superseded_by) {
            let _ = writeln!(out, "\nsuperseded by D{n}");
        }
        if let Some(mark) = &d.withdrawn {
            out.push('\n');
            self.mark(&mut out, "withdrawn", mark);
        }
        self.remarks(&mut out, "Discussion", &d.remarks);
        let _ = writeln!(out, "\nid {}", d.id);
        out
    }

    pub fn investigation(&self, i: &Investigation) -> String {
        let mut out = format!("I{} {}\n{}", i.number, line(&i.title), word(i.status));
        let waiting: Vec<Target> = i
            .participants
            .iter()
            .filter(|t| {
                !i.submitted
                    .contains(t.identity_id.as_ref().unwrap_or(&t.member_id))
            })
            .cloned()
            .collect();
        if i.status == InvestigationStatus::Open {
            let _ = write!(out, " · waiting for {}", self.names(&waiting));
        }
        if i.is_hidden() {
            out.push_str(" · findings are concealed until everyone has submitted");
        }
        out.push('\n');
        out.push_str(&quote(&i.question));
        if !i.excused.is_empty() {
            let _ = writeln!(out, "excused: {}", self.names(&i.excused));
        }
        for f in &i.findings {
            let c = &f.content;
            let who = line(&self.refs.s.people.actor(&f.by));
            let _ = writeln!(out, "\n{who} · confidence {}", word(c.confidence));
            out.push_str(&quote(&c.conclusion));
            if !c.detail.is_empty() {
                let _ = write!(out, "  Detail\n{}", quote(&c.detail));
            }
            if !c.uncertainty.is_empty() {
                let _ = write!(out, "  Not known\n{}", quote(&c.uncertainty));
            }
            if !c.evidence.is_empty() {
                out.push_str("  Evidence\n");
                self.evidence(&mut out, &c.evidence);
            }
        }
        self.remarks(&mut out, "Critique", &i.remarks);
        if let Some(closed) = &i.closed {
            out.push('\n');
            self.mark(&mut out, &word(i.status), closed);
        }
        let _ = writeln!(out, "\nid {}", i.id);
        out
    }
}
