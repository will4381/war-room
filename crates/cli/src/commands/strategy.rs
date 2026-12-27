//! Objectives, dependencies, discoveries, decisions and investigations.

mod args;
mod refs;
mod show;

pub(crate) use args::Cmd;

use super::{changed, present};
use crate::args::{Description, PriorityArg};
use crate::input;
use crate::output::{Error, Out, Result, line, quote};
use crate::session::{Ctx, Session};
use args::*;
pub(super) use refs::Refs;
use serde_json::{Value, json};
use show::Show;
use std::collections::BTreeMap;
use std::path::Path;
use war_core::strategy::*;
use war_core::{ActivityKind, Command, Id, Target, Task, snippet};

/// Enough for the largest draft, with room for JSON escapes.
const INPUT_MAX: usize = 128 * 1024;

pub(crate) async fn run(ctx: &Ctx, cmd: Cmd) -> Result<Out> {
    match cmd {
        Cmd::Objectives { action } => {
            objectives(ctx, action.unwrap_or(ObjectiveCmd::List { all: false })).await
        }
        Cmd::Dependencies { action } => {
            dependencies(ctx, action.unwrap_or(DependencyCmd::List { work: None })).await
        }
        Cmd::Discover(args) => {
            let draft = discovery_input(args)?;
            let s = ctx.session().await?;
            let refs = Refs::new(&s).await?;
            act(ctx, &s, Action::RecordDiscovery(refs.read(draft).await?)).await
        }
        Cmd::Discoveries { action } => {
            let list = DiscoveryCmd::List {
                all: false,
                kind: None,
                objective: None,
            };
            discoveries(ctx, action.unwrap_or(list)).await
        }
        Cmd::Decisions { action } => {
            decisions(ctx, action.unwrap_or(DecisionCmd::List { all: false })).await
        }
        Cmd::Investigations { action } => {
            let list = InvestigationCmd::List { all: false };
            investigations(ctx, action.unwrap_or(list)).await
        }
    }
}

// ---------------------------------------------------------------- shared

async fn act(ctx: &Ctx, s: &Session, action: Action) -> Result<Out> {
    let op_id = ctx.op_id();
    let ack = s
        .command(&op_id, Command::Strategy(Box::new(action)))
        .await?;
    let mut out = changed(s, &op_id, &ack);
    let a = &ack.event.activity;
    // The detail already says what happened to which record.
    if a.kind == ActivityKind::Strategy {
        out.human = format!("{}\n  id {}\n", line(&a.detail), line(&a.subject_id));
        if ack.duplicate {
            out.human += "  this operation had already been applied\n";
        }
    }
    Ok(out)
}

/// Shows what would be created. Only `--confirm` creates it.
fn preview(what: &str, draft: Value) -> Out {
    let title = draft["title"].as_str().unwrap_or_default();
    let body = draft["body"].as_str().or(draft["outcome"].as_str());
    // Assigning notifies someone, and can wake an agent.
    let assignee = draft["assignee"]["name"].as_str();
    let assignee = assignee.map_or(String::new(), |who| {
        format!("  assigned to {}\n", line(who))
    });
    let human = format!(
        "Would create {what}: {}\n{assignee}{}Nothing has changed. Repeat with --confirm to create it.\n",
        line(title),
        quote(body.unwrap_or_default())
    );
    Out::new(json!({ "confirmed": false, "would_create": draft }), human)
}

fn json_input(path: &Path) -> Result<Value> {
    let value: Value = serde_json::from_str(&input::read(path, INPUT_MAX)?)
        .map_err(|e| Error::usage(format!("the input is not valid JSON: {e}")))?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(Error::usage("the input must be one JSON object"))
    }
}

/// Reads the description, leaving an empty one behind.
fn take(d: &mut Description) -> Result<Option<String>> {
    let empty = Description {
        body: None,
        file: None,
    };
    std::mem::replace(d, empty).read()
}

fn level(level: LevelArg) -> Level {
    match level {
        LevelArg::Low => Level::Low,
        LevelArg::Medium => Level::Medium,
        LevelArg::High => Level::High,
    }
}

fn priority(priority: PriorityArg) -> Value {
    json!(war_core::Priority::from(priority))
}

fn kind(kind: KindArg) -> DiscoveryKind {
    match kind {
        KindArg::Opportunity => DiscoveryKind::Opportunity,
        KindArg::Threat => DiscoveryKind::Threat,
        KindArg::Unknown => DiscoveryKind::Unknown,
        KindArg::Blocker => DiscoveryKind::Blocker,
        KindArg::Insight => DiscoveryKind::Insight,
        KindArg::Capability => DiscoveryKind::Capability,
    }
}

fn waits(refs: &Refs, kinds: &[WaitingKind]) -> Vec<Waiting> {
    let mut all = waiting(&refs.board, &refs.s.people.me);
    all.retain(|w| kinds.contains(&w.kind));
    all
}

// ---------------------------------------------------------------- objectives

async fn objectives(ctx: &Ctx, mut cmd: ObjectiveCmd) -> Result<Out> {
    // Input is read before connecting, as for every command.
    let created = match &cmd {
        ObjectiveCmd::Create(NewObjective {
            input: Some(path), ..
        }) => Some(json_input(path)?),
        _ => None,
    };
    let mut body = String::new();
    if let ObjectiveCmd::Task { description, .. } = &mut cmd {
        body = take(description)?.unwrap_or_default();
    }

    let s = ctx.session().await?;
    let refs = Refs::new(&s).await?;
    let id = |reference: &str| refs.objective(reference).map(|o| o.id.clone());
    let action = match cmd {
        ObjectiveCmd::List { all } => return list_objectives(&refs, all).await,
        ObjectiveCmd::Show { objective } => return show_objective(&refs, &objective).await,
        ObjectiveCmd::Create(args) => {
            let draft = created.unwrap_or_else(|| {
                json!({
                    "title": args.title,
                    "outcome": args.outcome,
                    "criteria": args.criteria,
                    "project_id": args.project,
                    "parent": args.parent,
                    "optional": args.optional,
                    "responsible": args.responsible,
                    "depends_on": args.after,
                    "propose": args.propose,
                })
            });
            Action::CreateObjective(refs.read(draft).await?)
        }
        ObjectiveCmd::Edit {
            objective,
            title,
            outcome,
            criteria,
            responsible,
        } => {
            let responsible: Result<Vec<_>> =
                responsible.iter().map(|w| s.people.resolve(w)).collect();
            Action::EditObjective {
                objective_id: id(&objective)?,
                title,
                outcome,
                criteria: (!criteria.is_empty()).then_some(criteria),
                responsible: Some(responsible?).filter(|r| !r.is_empty()),
            }
        }
        ObjectiveCmd::Move {
            objective,
            parent,
            top: _,
            optional,
        } => Action::MoveObjective {
            objective_id: id(&objective)?,
            parent: parent.as_deref().map(id).transpose()?,
            optional,
        },
        ObjectiveCmd::Start { objective } => Action::StartObjective {
            objective_id: id(&objective)?,
        },
        ObjectiveCmd::Prove {
            objective,
            criterion,
            evidence,
            note,
            retract: _,
        } => {
            #[derive(serde::Serialize, serde::Deserialize)]
            struct Given {
                evidence: Vec<Evidence>,
            }
            let given: Given = refs.read(json!({ "evidence": evidence })).await?;
            Action::ProveCriterion {
                objective_id: id(&objective)?,
                criterion,
                evidence: given.evidence,
                note,
            }
        }
        ObjectiveCmd::Complete { objective, note } => Action::CompleteObjective {
            objective_id: id(&objective)?,
            note,
        },
        ObjectiveCmd::Abandon { objective, reason } => Action::AbandonObjective {
            objective_id: id(&objective)?,
            reason,
        },
        ObjectiveCmd::Reopen { objective } => Action::ReopenObjective {
            objective_id: id(&objective)?,
        },
        ObjectiveCmd::Task {
            objective,
            title,
            assignee,
            priority: level,
            work_type,
            after,
            place,
            description: _,
        } => {
            let draft = json!({
                "title": title,
                "body": body,
                "assignee": assignee,
                "priority": priority(level),
                "objective_id": objective,
                "optional": place.optional,
                "role": place.role,
                "depends_on": after,
            });
            Action::add_task(refs.read(draft).await?, work_type)
        }
        ObjectiveCmd::Link {
            objective,
            task,
            place,
        } => Action::LinkTask {
            objective_id: Some(id(&objective)?),
            task_id: s.task_id(&task).await?,
            optional: place.optional,
            role: place.role,
        },
        ObjectiveCmd::Unlink { task } => Action::LinkTask {
            objective_id: None,
            task_id: s.task_id(&task).await?,
            optional: false,
            role: String::new(),
        },
        ObjectiveCmd::Block {
            objective,
            reason,
            task,
        } => Action::ReportBlocker {
            objective_id: id(&objective)?,
            task_id: match task {
                Some(task) => Some(s.task_id(&task).await?),
                None => None,
            },
            note: reason,
        },
        ObjectiveCmd::Unblock {
            objective,
            blocker,
            note,
        } => {
            let o = refs.objective(&objective)?;
            let at: Option<usize> = blocker.parse().ok();
            let by_number = at.and_then(|n| o.blockers.get(n.checked_sub(1)?));
            Action::ClearBlocker {
                objective_id: o.id.clone(),
                blocker_id: by_number.map_or(blocker, |b| b.id.clone()),
                note,
            }
        }
    };
    act(ctx, &s, action).await
}

fn progress_of(show: &Show, o: &Objective) -> Progress {
    progress(&show.refs.board, o, &|id| show.status(id))
}

async fn list_objectives(refs: &Refs<'_>, all: bool) -> Result<Out> {
    let tasks = refs.planned().await?;
    let show = Show {
        refs,
        tasks: &tasks,
        now: refs.s.now(),
    };
    let mut list: Vec<_> = refs.board.objectives.values().collect();
    list.retain(|o| all || !o.status.is_closed());
    list.sort_by_key(|o| o.number);
    let list: Vec<_> = list
        .into_iter()
        .map(|o| (o, progress_of(&show, o)))
        .collect();
    let waiting = waits(refs, &[WaitingKind::Proposal]);
    let human = show.objectives(&list) + &show.needs(&waiting);
    let rows: Vec<Value> = list
        .iter()
        .map(|(o, p)| {
            let mut row = present(refs.s, o);
            row["progress"] = json!(p);
            row
        })
        .collect();
    Ok(Out::new(
        json!({ "objectives": rows, "waiting": waiting }),
        human,
    ))
}

async fn show_objective(refs: &Refs<'_>, reference: &str) -> Result<Out> {
    let o = refs.objective(reference)?;
    let tasks = refs.planned().await?;
    let show = Show {
        refs,
        tasks: &tasks,
        now: refs.s.now(),
    };
    let p = progress_of(&show, o);
    let plans = refs.board.plans.values();
    let rows: Vec<Value> = plans
        .filter(|t| t.objective_id.as_ref() == Some(&o.id))
        .map(|t| {
            let node = Node::Task(t.task_id.clone());
            let mut row = json!(t);
            row["task"] = json!(tasks.get(&t.task_id).map(|t| present(refs.s, t)));
            row["gates"] = json!(gates(&refs.board, &node, &|id| show.status(id)));
            row
        })
        .collect();
    let branches = refs.board.objectives.values();
    let branches: Vec<_> = branches
        .filter(|b| b.parent.as_ref() == Some(&o.id))
        .collect();
    Ok(Out::new(
        json!({
            "objective": present(refs.s, o),
            "progress": p,
            "tasks": rows,
            "branches": present(refs.s, branches),
        }),
        show.objective(o, &p),
    ))
}

// ---------------------------------------------------------------- dependencies

async fn dependencies(ctx: &Ctx, cmd: DependencyCmd) -> Result<Out> {
    let s = ctx.session().await?;
    let refs = Refs::new(&s).await?;
    let action = match cmd {
        DependencyCmd::List { work } => {
            let only = match work {
                Some(work) => Some(refs.node(&work).await?),
                None => None,
            };
            return list_dependencies(&refs, only).await;
        }
        DependencyCmd::Add { work, on, optional } => Action::AddDependency {
            of: refs.node(&work).await?,
            on: refs.node(&on).await?,
            optional,
        },
        DependencyCmd::Remove { work, on } => Action::RemoveDependency {
            of: refs.node(&work).await?,
            on: refs.node(&on).await?,
        },
    };
    act(ctx, &s, action).await
}

async fn list_dependencies(refs: &Refs<'_>, only: Option<Node>) -> Result<Out> {
    let tasks = refs.planned().await?;
    let show = Show {
        refs,
        tasks: &tasks,
        now: refs.s.now(),
    };
    let status = |id: &str| show.status(id);
    let objectives = refs.board.objectives.values();
    let objectives = objectives
        .filter(|o| !o.status.is_closed())
        .map(|o| (Node::Objective(o.id.clone()), &o.depends_on));
    let plans = refs.board.plans.values();
    let plans = plans
        .filter(|p| status(&p.task_id).is_none_or(|s| !s.is_closed()))
        .map(|p| (Node::Task(p.task_id.clone()), &p.depends_on));
    let (mut rows, mut human) = (Vec::new(), String::new());
    for (node, depends_on) in objectives.chain(plans) {
        let gates = gates(&refs.board, &node, &status);
        let wanted = match &only {
            Some(only) => *only == node,
            None => !depends_on.is_empty() || !gates.is_empty(),
        };
        if !wanted {
            continue;
        }
        let state = if gates.is_empty() {
            "unlocked"
        } else {
            "held back"
        };
        human += &format!("{} ({state})\n", show.node(&node));
        for gate in &gates {
            human += &format!("  {}\n", show.gate(gate));
        }
        for d in depends_on {
            if !gates.contains(&Gate::WaitsFor(d.on.clone())) {
                let kind = if d.optional { "optional" } else { "met" };
                human += &format!("  {kind}: {}\n", show.node(&d.on));
            }
        }
        rows.push(json!({
            "work": node,
            "name": show.node(&node),
            "depends_on": depends_on,
            "gates": gates,
            "unlocked": gates.is_empty(),
        }));
    }
    if rows.is_empty() {
        human = "Nothing is waiting.\n".into();
    }
    Ok(Out::new(json!({ "dependencies": rows }), human))
}

// ---------------------------------------------------------------- discoveries

fn discovery_input(mut args: Discover) -> Result<Value> {
    if let Some(path) = &args.input {
        return json_input(path);
    }
    Ok(json!({
        "kind": args.kind.map(kind),
        "title": args.title,
        "detail": take(&mut args.description)?.unwrap_or_default(),
        "evidence": args.evidence,
        "confidence": level(args.confidence),
        "uncertainty": args.uncertainty,
        "impact": level(args.impact),
        "impact_detail": args.impact_detail,
        "next_action": args.next,
        "objective_id": args.objective,
        "project_id": args.project,
    }))
}

async fn discoveries(ctx: &Ctx, mut cmd: DiscoveryCmd) -> Result<Out> {
    let dispose = |refs: &Refs, discovery: &str, disposition, note| {
        Ok::<_, Error>(Action::DisposeDiscovery {
            discovery_id: refs.discovery(discovery)?.id.clone(),
            disposition,
            note,
        })
    };
    let (mut remark, mut task_body) = (String::new(), None);
    match &mut cmd {
        DiscoveryCmd::Remark { body, .. } => remark = body.read(bounds::NOTE)?,
        DiscoveryCmd::Task { description, .. } => task_body = take(description)?,
        _ => {}
    }
    let s = ctx.session().await?;
    let refs = Refs::new(&s).await?;
    let action = match cmd {
        DiscoveryCmd::List {
            all,
            kind: only,
            objective,
        } => {
            let about = match &objective {
                Some(o) => Some(refs.objective(o)?.id.clone()),
                None => None,
            };
            let mut list: Vec<_> = refs.board.discoveries.values().collect();
            list.retain(|d| {
                let closed = matches!(
                    d.disposition,
                    Disposition::Dismissed | Disposition::Converted
                );
                (all || !closed)
                    && only.is_none_or(|k| kind(k) == d.kind)
                    && (about.is_none() || d.objective_id == about)
            });
            list.sort_by_key(|d| std::cmp::Reverse(d.number));
            let human = plain(&refs).discoveries(&list);
            return Ok(Out::new(json!({ "discoveries": present(&s, list) }), human));
        }
        DiscoveryCmd::Show { discovery } => {
            let d = refs.discovery(&discovery)?;
            let linked = d.evidence.iter().filter_map(|e| match &e.source {
                Some(Source::Task(id)) => Some(id),
                _ => None,
            });
            let became = d.became.iter().filter_map(|n| match n {
                Node::Task(id) => Some(id),
                Node::Objective(_) => None,
            });
            let tasks = refs.tasks(linked.chain(became)).await?;
            let human = with(&refs, &tasks).discovery(d);
            return Ok(Out::new(json!({ "discovery": present(&s, d) }), human));
        }
        DiscoveryCmd::Investigate { discovery, note } => {
            dispose(&refs, &discovery, Disposition::Investigating, note)?
        }
        DiscoveryCmd::Save { discovery, note } => {
            dispose(&refs, &discovery, Disposition::Saved, note)?
        }
        DiscoveryCmd::Discuss { discovery, note } => {
            dispose(&refs, &discovery, Disposition::Discussing, note)?
        }
        DiscoveryCmd::Dismiss { discovery, note } => {
            dispose(&refs, &discovery, Disposition::Dismissed, note)?
        }
        DiscoveryCmd::Remark { discovery, .. } => Action::Remark {
            on: Subject::Discovery(refs.discovery(&discovery)?.id.clone()),
            body: remark,
        },
        DiscoveryCmd::Task {
            discovery,
            title,
            description: _,
            objective,
            assignee,
            priority: level,
            confirm,
        } => {
            let d = refs.discovery(&discovery)?;
            let title = title.unwrap_or_else(|| {
                let next = snippet(&d.next_action, war_core::limits::TITLE_MAX);
                if next.is_empty() {
                    d.title.clone()
                } else {
                    next
                }
            });
            let body = task_body.unwrap_or_else(|| {
                let parts = [&d.title, &d.detail, &d.next_action];
                let parts: Vec<&str> = parts
                    .iter()
                    .map(|p| p.trim())
                    .filter(|p| !p.is_empty())
                    .collect();
                format!("From discovery F{}: {}", d.number, parts.join("\n\n"))
            });
            let draft = json!({
                "title": title,
                "body": body,
                "objective_id": objective,
                "assignee": assignee,
                "priority": priority(level),
            });
            let task: TaskDraft = refs.read(draft).await?;
            if !confirm {
                return Ok(preview("a task", present(&s, task)));
            }
            Action::DiscoveryToTask {
                discovery_id: d.id.clone(),
                task,
            }
        }
        DiscoveryCmd::Objective {
            discovery,
            title,
            outcome,
            criteria,
            parent,
            confirm,
        } => {
            let d = refs.discovery(&discovery)?;
            let draft = json!({
                "title": title.unwrap_or_else(|| d.title.clone()),
                "outcome": outcome,
                "criteria": criteria,
                "parent": parent,
            });
            let objective: ObjectiveDraft = refs.read(draft).await?;
            if !confirm {
                return Ok(preview("an objective", present(&s, objective)));
            }
            Action::DiscoveryToObjective {
                discovery_id: d.id.clone(),
                objective,
            }
        }
    };
    act(ctx, &s, action).await
}

static NO_TASKS: BTreeMap<Id, Task> = BTreeMap::new();

fn plain<'a>(refs: &'a Refs<'a>) -> Show<'a> {
    with(refs, &NO_TASKS)
}

fn with<'a>(refs: &'a Refs<'a>, tasks: &'a BTreeMap<Id, Task>) -> Show<'a> {
    Show {
        refs,
        tasks,
        now: refs.s.now(),
    }
}

// ---------------------------------------------------------------- decisions

async fn decisions(ctx: &Ctx, cmd: DecisionCmd) -> Result<Out> {
    let body = match &cmd {
        DecisionCmd::Recommend { body, .. }
        | DecisionCmd::Vote { body, .. }
        | DecisionCmd::Remark { body, .. } => body.read(bounds::NOTE)?,
        _ => String::new(),
    };
    let proposed = match &cmd {
        DecisionCmd::Propose(Propose {
            input: Some(path), ..
        }) => Some(json_input(path)?),
        _ => None,
    };
    let s = ctx.session().await?;
    let refs = Refs::new(&s).await?;
    let id = |reference: &str| refs.decision(reference).map(|d| d.id.clone());
    let action = match cmd {
        DecisionCmd::List { all } => {
            let mut list: Vec<_> = refs.board.decisions.values().collect();
            list.retain(|d| {
                all || matches!(d.status, DecisionStatus::Open | DecisionStatus::Agreed)
            });
            list.sort_by_key(|d| std::cmp::Reverse(d.number));
            let show = plain(&refs);
            let waiting = waits(
                &refs,
                &[
                    WaitingKind::Vote,
                    WaitingKind::Disagreement,
                    WaitingKind::FollowUp,
                ],
            );
            let human = show.decisions(&list) + &show.needs(&waiting);
            let rows: Vec<Value> = list.iter().map(|d| decision_json(&show, d)).collect();
            return Ok(Out::new(
                json!({ "decisions": rows, "waiting": waiting }),
                human,
            ));
        }
        DecisionCmd::Show { decision } => {
            let d = refs.decision(&decision)?;
            let evidence = d.options.iter().flat_map(|o| &o.evidence);
            let linked = evidence.filter_map(|e| match &e.source {
                Some(Source::Task(id)) => Some(id),
                _ => None,
            });
            let created = d.follow_ups.iter().filter_map(|f| f.task_id.as_ref());
            let tasks = refs.tasks(linked.chain(created)).await?;
            let show = with(&refs, &tasks);
            return Ok(Out::new(
                json!({ "decision": decision_json(&show, d) }),
                show.decision(d),
            ));
        }
        DecisionCmd::Propose(args) => {
            let options = args.options.iter().map(|title| json!({ "title": title }));
            let options: Vec<Value> = options.collect();
            let draft = proposed.unwrap_or_else(|| {
                json!({
                    "title": args.title,
                    "context": args.context,
                    "options": options,
                    "parties": args.parties,
                    "sealed": args.sealed,
                    "objective_ids": args.objectives,
                    "supersedes": args.supersedes,
                })
            });
            Action::ProposeDecision(refs.read(draft).await?)
        }
        DecisionCmd::Recommend {
            decision, option, ..
        } => Action::Recommend {
            decision_id: id(&decision)?,
            option,
            reason: body,
        },
        DecisionCmd::Vote {
            decision, option, ..
        } => Action::Vote {
            decision_id: id(&decision)?,
            option,
            reason: body,
        },
        DecisionCmd::Withdraw { decision, reason } => Action::WithdrawDecision {
            decision_id: id(&decision)?,
            reason,
        },
        DecisionCmd::Approve {
            decision,
            follow_up,
            assignee,
            confirm,
        } => {
            let d = refs.decision(&decision)?;
            let index = follow_up.checked_sub(1);
            let known = index.and_then(|i| Some((i, d.follow_ups.get(i as usize)?)));
            let (index, proposed) = known.ok_or_else(|| {
                Error::usage(format!("D{} has no follow-up {follow_up}", d.number))
            })?;
            let assignee = assignee.map(|w| s.people.resolve(&w)).transpose()?;
            if !confirm {
                let mut task = proposed.task.clone();
                task.assignee = assignee.or(task.assignee);
                return Ok(preview("a task", present(&s, task)));
            }
            Action::ApproveFollowUp {
                decision_id: d.id.clone(),
                index,
                assignee,
            }
        }
        DecisionCmd::Remark { decision, .. } => Action::Remark {
            on: Subject::Decision(id(&decision)?),
            body,
        },
    };
    act(ctx, &s, action).await
}

/// Parties are bare member IDs, so their names are added here.
fn decision_json(show: &Show, d: &Decision) -> Value {
    let mut value = present(show.refs.s, d);
    let named = d.parties.iter().map(|id| {
        let vote = d.vote_of(id);
        json!({
            "member_id": id,
            "name": show.refs.s.people.name(id, None),
            "answered": d.responded.contains(id),
            "option": vote.and_then(|v| v.option),
        })
    });
    value["party_status"] = named.collect();
    value["hidden"] = json!(d.is_hidden());
    value
}

// ---------------------------------------------------------------- investigations

async fn investigations(ctx: &Ctx, mut cmd: InvestigationCmd) -> Result<Out> {
    let (mut given, mut body) = (Value::Null, String::new());
    match &mut cmd {
        InvestigationCmd::Open(args) => {
            given = match &args.input {
                Some(path) => json_input(path)?,
                None => json!({
                    "title": args.title,
                    "question": args.question,
                    "participants": args.participants,
                    "concealed": args.concealed,
                    "objective_id": args.objective,
                    "discovery_id": args.discovery,
                    "project_id": args.project,
                }),
            };
        }
        InvestigationCmd::Submit(args) => {
            given = match &args.input {
                Some(path) => json_input(path)?,
                None => json!({
                    "conclusion": args.conclusion,
                    "detail": take(&mut args.description)?.unwrap_or_default(),
                    "evidence": args.evidence,
                    "confidence": level(args.confidence),
                    "uncertainty": args.uncertainty,
                }),
            };
        }
        InvestigationCmd::Critique { body: text, .. } => body = text.read(bounds::NOTE)?,
        InvestigationCmd::Conclude { body: text, .. } => body = text.read(bounds::DETAIL)?,
        _ => {}
    }
    let s = ctx.session().await?;
    let refs = Refs::new(&s).await?;
    let id = |reference: &str| refs.investigation(reference).map(|i| i.id.clone());
    let action = match cmd {
        InvestigationCmd::List { all } => {
            let mut list: Vec<_> = refs.board.investigations.values().collect();
            list.retain(|i| all || i.closed.is_none());
            list.sort_by_key(|i| std::cmp::Reverse(i.number));
            let show = plain(&refs);
            let waiting = waits(&refs, &[WaitingKind::Finding, WaitingKind::Comparison]);
            let human = show.investigations(&list) + &show.needs(&waiting);
            return Ok(Out::new(
                json!({ "investigations": present(&s, list), "waiting": waiting }),
                human,
            ));
        }
        InvestigationCmd::Show { investigation } => {
            let i = refs.investigation(&investigation)?;
            let evidence = i.findings.iter().flat_map(|f| &f.content.evidence);
            let linked = evidence.filter_map(|e| match &e.source {
                Some(Source::Task(id)) => Some(id),
                _ => None,
            });
            let tasks = refs.tasks(linked).await?;
            let mut value = present(&s, i);
            value["hidden"] = json!(i.is_hidden());
            return Ok(Out::new(
                json!({ "investigation": value }),
                with(&refs, &tasks).investigation(i),
            ));
        }
        InvestigationCmd::Open(_) => Action::OpenInvestigation(refs.read(given).await?),
        InvestigationCmd::Deploy {
            investigation,
            participant,
            confirm,
        } => {
            let i = refs.investigation(&investigation)?;
            let agent = s.people.resolve(&participant)?;
            if agent.identity_id.is_none() || !i.participants.contains(&agent) {
                return Err(Error::usage("name one of the agent participants"));
            }
            if !confirm {
                return Ok(preview(
                    "an independent assignment",
                    json!({
                        "title": i.title, "body": format!("Investigation I{}. The operator may start immediately.", i.number),
                        "assignee": present(&s, agent),
                    }),
                ));
            }
            Action::DeployInvestigator {
                investigation_id: i.id.clone(),
                participant: agent,
            }
        }
        InvestigationCmd::Submit(args) => Action::SubmitFinding {
            investigation_id: id(&args.investigation)?,
            finding: refs.read(given).await?,
        },
        InvestigationCmd::Critique { investigation, .. } => Action::Remark {
            on: Subject::Investigation(id(&investigation)?),
            body,
        },
        InvestigationCmd::Excuse {
            investigation,
            participant,
        } => {
            // Someone who left can no longer be found by name among active people.
            let i = refs.investigation(&investigation)?;
            let named = |t: &&Target| {
                let name = s.people.target(t);
                let id = t.identity_id.as_ref().unwrap_or(&t.member_id);
                *id == participant || name.eq_ignore_ascii_case(&participant)
            };
            let listed: Vec<&Target> = i.participants.iter().filter(named).collect();
            let target = match listed[..] {
                [only] => only.clone(),
                _ => s.people.resolve(&participant)?,
            };
            Action::ExcuseParticipant {
                investigation_id: i.id.clone(),
                participant: target,
            }
        }
        InvestigationCmd::Conclude { investigation, .. } => Action::ConcludeInvestigation {
            investigation_id: id(&investigation)?,
            summary: body,
        },
        InvestigationCmd::Cancel {
            investigation,
            reason,
        } => Action::CancelInvestigation {
            investigation_id: id(&investigation)?,
            reason,
        },
    };
    act(ctx, &s, action).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: Cmd,
    }

    fn parses(line: &str) -> bool {
        Cli::try_parse_from(std::iter::once("war").chain(line.split(' '))).is_ok()
    }

    #[test]
    fn commands_parse_and_reject_ambiguous_input() {
        <Cli as clap::CommandFactory>::command().debug_assert();
        for ok in [
            "objectives",
            "objective create T --outcome X --criterion A --criterion B --parent O1 --optional",
            "objectives create --input -",
            "objectives prove O1 2 -e x",
            "objectives edit O1 --title T",
            "objectives move O1 --top",
            "deps add #2 --on O1",
            "discover threat T --impact high",
            "discoveries task F1 --confirm",
            "decisions propose T --option A --option B --party me --sealed",
            "decisions vote D1 --none because",
            "investigations submit I1 --input -",
        ] {
            assert!(parses(ok), "{ok}");
        }
        for bad in [
            "objectives create T",
            "objectives create T --input -",
            "objectives edit O1",
            "objectives move O1",
            "objectives prove O1 2",
            "discover rumour T",
            "decisions propose T --option A",
            "decisions vote D1 because",
            "decisions vote D1 --none --option 1 because",
            "decisions vote D1 --option 1",
        ] {
            assert!(!parses(bad), "{bad}");
        }
    }
}
