//! What the board says, for people and for `--json`. Never claims more than the server knows: online is not
//! executing, and asking to stop is not having stopped.

use crate::output::{line, table};
use crate::people::People;
use crate::render::{when, word};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use war_core::ops::{Board, Category, Group, Host, OperatorState, Route, Run, RunStatus, Settings};
use war_core::{Capability, Id, Identity, Millis, snippet};

pub(super) struct View<'a> {
    pub people: &'a People,
    pub board: Board,
    /// Names by ID.
    pub projects: BTreeMap<Id, String>,
    pub now: Millis,
}

/// `45m`, `8h` or `90s`.
pub(super) fn span(ms: Millis) -> String {
    match ms / 1000 {
        s if s % 3_600 == 0 => format!("{}h", s / 3_600),
        s if s % 60 == 0 => format!("{}m", s / 60),
        s if s > 3_600 => format!("{}h {}m", s / 3_600, s % 3_600 / 60),
        s => format!("{s}s"),
    }
}

fn state_word(state: OperatorState) -> String {
    match state {
        OperatorState::Disabled => "not opted in".into(),
        OperatorState::Revoked => "revoked or expired".into(),
        OperatorState::Stopping => "stop requested".into(),
        OperatorState::Idle => "online, idle".into(),
        OperatorState::OnDemand => "woken on demand".into(),
        state => word(state),
    }
}

fn list<T>(items: impl IntoIterator<Item = T>, name: impl Fn(T) -> String, none: &str) -> String {
    let names: Vec<_> = items.into_iter().map(name).collect();
    if names.is_empty() {
        none.into()
    } else {
        names.join(", ")
    }
}

/// The capability without which a category can never be dispatched.
fn needs(category: Category) -> Capability {
    match category {
        Category::Work => Capability::Work,
        Category::Review => Capability::Review,
        Category::Question => Capability::Discuss,
    }
}

impl View<'_> {
    pub fn agent_name(&self, id: &str) -> String {
        let key = self.people.identities.iter().find(|i| i.public.id == id);
        key.map_or(id.into(), |i| self.people.name(&i.member_id, Some(id)))
    }

    fn project(&self, id: &str) -> String {
        self.projects.get(id).cloned().unwrap_or(id.into())
    }

    // ------------------------------------------------------------ agents

    fn active(&self, id: &str) -> usize {
        let runs = self.board.runs.values();
        runs.filter(|r| r.operator == id && r.status.is_active())
            .count()
    }

    fn queued(&self, id: &str) -> usize {
        let runs = self.board.runs.values();
        runs.filter(|r| r.operator == id && r.status == RunStatus::Queued)
            .count()
    }

    pub fn agent_json(&self, key: &Identity) -> Value {
        let id = &key.public.id;
        let operator = self.board.operators.get(id);
        json!({
            "agent_id": id,
            "name": self.agent_name(id),
            "member_id": key.member_id,
            "can": key.capabilities,
            "state": self.board.operator_state(key, self.now),
            "settings": operator.map(|o| o.settings.clone()).unwrap_or_default(),
            "paused": operator.and_then(|o| o.paused.as_ref()),
            "active": self.active(id),
            "queued": self.queued(id),
            "hosts": self.board.hosts_of(id).map(|h| self.host_json(h)).collect::<Vec<_>>(),
        })
    }

    pub fn host_json(&self, host: &Host) -> Value {
        let mut value = json!(host);
        value["online"] = json!(host.is_online(self.now));
        value
    }

    pub fn agents_json(&self) -> Vec<Value> {
        self.people
            .active_agents()
            .map(|k| self.agent_json(k))
            .collect()
    }

    pub fn agents(&self) -> String {
        let row = |key: &Identity| {
            let id = &key.public.id;
            let operator = self.board.operators.get(id);
            let settings = operator.map(|o| &o.settings).filter(|s| s.enabled);
            vec![
                self.agent_name(id),
                state_word(self.board.operator_state(key, self.now)),
                settings.map_or("-".into(), |s| list(&s.categories, word, "nothing")),
                settings.map_or("-".into(), |s| {
                    format!("{}/{}", self.active(id), s.max_concurrent)
                }),
                self.queued(id).to_string(),
            ]
        };
        let rows: Vec<_> = self.people.active_agents().map(row).collect();
        if rows.is_empty() {
            return "No agents. Add one with `war agent add`.\n".into();
        }
        table(&["AGENT", "STATE", "TAKES", "RUNNING", "QUEUED"], &rows)
    }

    pub fn agent(&self, key: &Identity) -> String {
        let id = &key.public.id;
        let operator = self.board.operators.get(id);
        let settings = operator.map(|o| o.settings.clone()).unwrap_or_default();
        let s = &settings;
        let mut out = format!("{}\n", line(&self.agent_name(id)));
        let mut field = |name: &str, value: String| {
            let _ = writeln!(out, "  {name:<10}{}", line(&value));
        };
        field(
            "state",
            state_word(self.board.operator_state(key, self.now)),
        );
        field("can", list(&key.capabilities, word, "nothing"));
        field("takes", list(&s.categories, word, "nothing"));
        let projects = list(&s.projects, |p| self.project(p), "any project");
        field("projects", projects);
        field("repos", list(&s.repos, String::clone, "none"));
        let most = format!("{} at once, {} each", s.max_concurrent, span(s.max_run_ms));
        field("limits", most);
        if s.manage_objectives {
            let able = key.capabilities.contains(&Capability::Create);
            let note = if able {
                ""
            } else {
                ", but lacks the create capability"
            };
            field("manages", format!("objectives{note}"));
        }
        if let Some(alias) = &s.webhook {
            field("webhook", alias.clone());
        }
        if let Some(p) = operator.and_then(|o| o.paused.as_ref()) {
            let by = self.people.actor(&p.by);
            field(
                "paused",
                format!("by {by}, {} {}", when(p.at, self.now), p.reason),
            );
        }
        for host in self.board.hosts_of(id) {
            field("host", self.host(host));
        }
        for problem in self.agent_problems(key, s) {
            field("problem", problem);
        }
        if !s.enabled {
            out += "  Nothing starts by itself. Its owner opts it in with --enable.\n";
        }
        if self.board.operator_state(key, self.now) == OperatorState::Offline {
            out += "  No host is online. Start one with `war agent runtime` on the agent's computer.\n";
        }
        out
    }

    fn host(&self, h: &Host) -> String {
        let state = match (h.is_online(self.now), h.draining) {
            (false, _) => "offline",
            (true, true) => "draining",
            (true, false) if h.on_demand => "on demand",
            (true, false) => "online",
        };
        let seen = when(h.last_seen_at, self.now);
        let adapter = if h.adapter.is_empty() {
            String::new()
        } else {
            format!(", {}", h.adapter)
        };
        let model = h
            .model
            .as_ref()
            .map(|m| format!(", reports model {m}"))
            .unwrap_or_default();
        format!(
            "{} ({}) {state}{adapter}{model}, seen {seen}, up to {} runs",
            h.label, h.id, h.capacity
        )
    }

    // ------------------------------------------------------------ health

    /// What stops this agent although its owner opted it in.
    fn agent_problems(&self, key: &Identity, s: &Settings) -> Vec<String> {
        if !s.enabled {
            return vec![];
        }
        let id = &key.public.id;
        let mut out = vec![];
        for &category in &s.categories {
            let needed = needs(category);
            if !key.capabilities.contains(&needed) {
                out.push(format!(
                    "takes {} but lacks the {} capability; see `war agent update --can`",
                    word(category),
                    word(needed)
                ));
            }
        }
        let daily = self.board.budget(&key.member_id).daily_ms;
        if s.max_run_ms > daily {
            out.push(format!(
                "never starts: one run may take {}, more than the daily budget of {}",
                span(s.max_run_ms),
                span(daily)
            ));
        }
        let state = self.board.operator_state(key, self.now);
        match (state, self.queued(id)) {
            (OperatorState::Revoked, _) => out.push("its key was revoked or expired".into()),
            (OperatorState::Unresponsive, _) => {
                out.push("missed its lease; whether it still runs is unknown".into());
            }
            (OperatorState::Stopping, _) => out.push("has not confirmed a stop".into()),
            (OperatorState::Offline, n @ 1..) => {
                out.push(format!("offline with {n} queued"));
            }
            (OperatorState::Paused, n @ 1..) => out.push(format!("paused with {n} queued")),
            _ => {}
        }
        out
    }

    pub fn problems(&self) -> Vec<String> {
        let mut out = vec![];
        if let Some(p) = &self.board.control.paused {
            let by = self.people.actor(&p.by);
            out.push(format!("All agents are paused by {by}. {}", p.reason));
        }
        for key in self.people.active_agents() {
            let Some(operator) = self.board.operators.get(&key.public.id) else {
                continue;
            };
            let name = self.agent_name(&key.public.id);
            let found = self.agent_problems(key, &operator.settings);
            out.extend(found.into_iter().map(|p| format!("{name}: {p}")));
        }
        for member in self.board.usage.keys() {
            let (used, budget) = (
                self.board.usage_today(member, self.now),
                self.board.budget(member),
            );
            if used.runs >= budget.daily_runs || used.ms >= budget.daily_ms {
                let name = self.people.name(member, None);
                out.push(format!("{name}: today's budget is used up"));
            }
        }
        for run in self.board.runs.values() {
            let (number, id) = (run.task_number, &run.id);
            match run.status {
                RunStatus::Lost => out.push(format!(
                    "#{number}: lost on {}. It may have done its work. Check, then `war agent runs retry {id}`",
                    self.agent_name(&run.operator)
                )),
                RunStatus::Held => out.push(format!(
                    "#{number}: held, {}. `war agent runs retry {id}` or `cancel {id}`",
                    run.note
                )),
                _ => {}
            }
        }
        out
    }

    pub fn health_json(&self) -> Value {
        json!({
            "paused": self.board.control.paused,
            "agents": self.agents_json(),
            "problems": self.problems(),
        })
    }

    pub fn health(&self) -> String {
        let row = |h: &Host| {
            let state = match (h.is_online(self.now), h.draining) {
                (false, _) => "offline",
                (true, true) => "draining",
                (true, false) if h.on_demand => "on demand",
                (true, false) => "online",
            };
            let here = self.board.runs.values().filter(|r| {
                r.status.is_active()
                    && r.operator == h.operator
                    && r.reservation.as_ref().is_some_and(|x| x.host_id == h.id)
            });
            vec![
                self.agent_name(&h.operator),
                h.label.clone(),
                h.adapter.clone(),
                h.model.clone().unwrap_or_else(|| "-".into()),
                state.into(),
                format!("{}/{}", here.count(), h.capacity),
                when(h.last_seen_at, self.now),
                list(&h.categories, word, "-"),
                list(&h.repos, String::clone, "-"),
            ]
        };
        let rows: Vec<_> = self.board.hosts.values().map(row).collect();
        let mut out = if rows.is_empty() {
            "No hosts have registered.\n".into()
        } else {
            table(
                &[
                    "AGENT",
                    "HOST",
                    "RUNNER",
                    "REPORTED MODEL",
                    "STATE",
                    "RUNNING",
                    "SEEN",
                    "TAKES",
                    "REPOS",
                ],
                &rows,
            )
        };
        match &self.problems()[..] {
            [] => out += "Nothing needs a person.\n",
            problems => {
                out += "\nNeeds a person:\n";
                for problem in problems {
                    let _ = writeln!(out, "  {}", line(problem));
                }
            }
        }
        out
    }

    // ------------------------------------------------------------ routing

    fn route(&self, route: &Route) -> String {
        let names = |ids: &[Id], glue: &str| {
            let names: Vec<_> = ids.iter().map(|id| self.agent_name(id)).collect();
            names.join(glue)
        };
        match route {
            Route::Manual => "manual: only what names an agent".into(),
            Route::HumanOnly => "human only: no agent, even if named".into(),
            Route::Fixed { operator } => format!("always {}", self.agent_name(operator)),
            Route::Fallback { operators } => names(operators, ", then "),
            Route::Pool { operators } => format!("least busy of {}", names(operators, ", ")),
        }
    }

    pub fn routing(&self, member: &str) -> String {
        let policy = self.board.policies.get(member);
        let mut rules = policy.map(|p| p.rules.clone()).unwrap_or_default();
        // In the order in which they win.
        rules.sort_by_key(|r| {
            let (project, work_type, category) = r.scope();
            (project.is_none(), work_type.is_none(), category.is_none())
        });
        let mut rows: Vec<_> = rules
            .iter()
            .map(|r| {
                vec![
                    r.project_id
                        .as_ref()
                        .map_or("any".into(), |p| self.project(p)),
                    r.work_type.clone().unwrap_or("any".into()),
                    r.category.map_or("any".into(), word),
                    self.route(&r.route),
                    r.repo.clone().unwrap_or("-".into()),
                ]
            })
            .collect();
        if rules.iter().all(|r| r.scope() != (None, None, None)) {
            let route = self.route(&Route::Manual) + " (default)";
            let any = || "any".to_owned();
            rows.push(vec![any(), any(), any(), route, "-".into()]);
        }
        let mut out = format!("Routing of {}\n", line(&self.people.name(member, None)));
        out += &table(&["PROJECT", "TYPE", "CATEGORY", "GOES TO", "REPO"], &rows);
        let (budget, used) = (
            self.board.budget(member),
            self.board.usage_today(member, self.now),
        );
        let _ = writeln!(
            out,
            "Budget: {} at once, {} runs and {} per UTC day. Used today: {} runs, {}",
            budget.max_concurrent,
            budget.daily_runs,
            span(budget.daily_ms),
            used.runs,
            span(used.ms)
        );
        let mut off: Vec<&Id> = rules.iter().flat_map(|r| r.route.operators()).collect();
        off.sort();
        off.dedup();
        off.retain(|id| {
            !self
                .board
                .operators
                .get(*id)
                .is_some_and(|o| o.settings.enabled)
        });
        for id in off {
            let _ = writeln!(
                out,
                "{} is not opted in and gets nothing; see `war agent capabilities`",
                line(&self.agent_name(id))
            );
        }
        out
    }

    pub fn routing_json(&self, member: &str) -> Value {
        let policy = self.board.policies.get(member);
        let rules = policy.map(|p| p.rules.clone()).unwrap_or_default();
        let ids = rules.iter().flat_map(|r| r.route.operators());
        let agents: BTreeMap<&Id, String> = ids.map(|id| (id, self.agent_name(id))).collect();
        json!({
            "member_id": member,
            "name": self.people.name(member, None),
            "agents": agents,
            "rules": rules,
            "budget": self.board.budget(member),
            "used_today": self.board.usage_today(member, self.now),
        })
    }

    // ------------------------------------------------------------ runs

    fn run_state(&self, r: &Run) -> String {
        let late = r
            .reservation
            .as_ref()
            .is_some_and(|l| l.expires_at <= self.now);
        match r.status {
            RunStatus::Queued if r.not_before > self.now => {
                format!("queued, retry {}", when(r.not_before, self.now))
            }
            RunStatus::Held => "held, needs a person".into(),
            RunStatus::Reserved => "reserved, not started".into(),
            RunStatus::Running if late => "no report, may still run".into(),
            RunStatus::Stopping => "stop requested, not confirmed".into(),
            RunStatus::Succeeded => "runner reported success".into(),
            RunStatus::Lost => "lost, may have run".into(),
            status => word(status),
        }
    }

    pub fn run_json(&self, run: &Run) -> Value {
        let mut value = json!(run);
        value["operator_name"] = json!(self.agent_name(&run.operator));
        value["accountable_name"] = json!(self.people.name(&run.accountable, None));
        value
    }

    pub fn runs(&self, runs: &[&Run]) -> String {
        if runs.is_empty() {
            return "No matching runs.\n".into();
        }
        let row = |r: &&Run| {
            vec![
                format!("#{}", r.task_number),
                word(r.trigger),
                self.agent_name(&r.operator),
                self.run_state(r),
                when(r.updated_at, self.now),
                snippet(&r.note, 40),
                r.id.clone(),
            ]
        };
        let rows: Vec<_> = runs.iter().map(row).collect();
        table(
            &["TASK", "WHY", "AGENT", "STATE", "WHEN", "NOTE", "RUN"],
            &rows,
        )
    }

    pub fn run(&self, r: &Run, waiting: Option<&str>) -> String {
        let mut out = format!("Run {}\n", line(&r.id));
        let mut field = |name: &str, value: String| {
            let _ = writeln!(out, "  {name:<12}{}", line(&value));
        };
        field("task", format!("#{} ({})", r.task_number, word(r.trigger)));
        if let Some(work_type) = &r.work_type {
            field("type", work_type.clone());
        }
        field("state", self.run_state(r));
        if let Some(why) = waiting {
            field("waiting", why.into());
        }
        field("agent", self.agent_name(&r.operator));
        field("accountable", self.people.name(&r.accountable, None));
        let by = self.people.actor(&r.requested_by);
        field(
            "requested",
            format!("by {by}, {}", when(r.created_at, self.now)),
        );
        if let Some(parent) = &r.parent {
            field("caused by", format!("run {parent}, step {}", r.depth));
        }
        field("attempts", r.attempts.to_string());
        if let Some(lease) = &r.reservation {
            let started = lease.started_at.map_or("not started".into(), |at| {
                format!("started {}", when(at, self.now))
            });
            let host = self.board.host(&r.operator, &lease.host_id);
            let host = host.map_or(&lease.host_id, |h| &h.label);
            let until = when(lease.expires_at, self.now);
            field("host", format!("{host}, {started}, lease ends {until}"));
        }
        if let Some(stop) = &r.stop {
            let confirmed = stop.confirmed_at.map_or("not confirmed".into(), |at| {
                format!("confirmed {}", when(at, self.now))
            });
            let why = word(stop.reason);
            field("stop", format!("{why}, {confirmed}. {}", stop.detail));
        }
        if let Some(outcome) = r.outcome {
            let code = r.exit_code.map_or(String::new(), |c| format!(", exit {c}"));
            field("reported", word(outcome) + &code);
        }
        if !r.note.is_empty() {
            field("note", r.note.clone());
        }
        out
    }

    // ------------------------------------------------------------ groups

    pub fn group(&self, g: &Group) -> String {
        let agents = list(&g.operators, |id| self.agent_name(id), "retired");
        format!("{}: {agents}", g.name)
    }

    pub fn groups_json(&self) -> Value {
        let group = |g: &Group| {
            let names: Vec<_> = g.operators.iter().map(|id| self.agent_name(id)).collect();
            let mut value = json!(g);
            value["operator_names"] = json!(names);
            value
        };
        json!({ "groups": self.board.groups.values().map(group).collect::<Vec<_>>() })
    }

    pub fn groups(&self) -> String {
        let row = |g: &Group| {
            vec![
                g.name.clone(),
                list(&g.operators, |id| self.agent_name(id), "retired"),
                g.id.clone(),
            ]
        };
        let rows: Vec<_> = self.board.groups.values().map(row).collect();
        if rows.is_empty() {
            return "No groups. Create one with `war agent groups create`.\n".into();
        }
        table(&["GROUP", "AGENTS", "ID"], &rows)
    }
}
