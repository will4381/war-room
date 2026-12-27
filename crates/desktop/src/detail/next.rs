//! What a task needs now, from whom, and what waits for it. The same rules as the server's decide which
//! actions are offered, so a button is only here if it would work.

use gpui::ClickEvent;
use war_core::{
    Command, Question, Target, Verdict,
    ops::RunStatus,
    strategy::{self, Gate, Node, WaitingKind},
};

use super::{writer::Writing, *};
use crate::{
    keys::{InspectRecord, ShowOperators},
    lists::excerpt,
    verbs::{Case, Verb},
};

const PURPOSE: usize = 280;
/// More tasks than this are only counted.
const UNLOCKS: usize = 3;

#[derive(Clone)]
pub(super) enum Step {
    Write(Writing),
    Read(Id),
    Act(Command),
    Deploy(Id),
    Task(Id),
    Record(Id),
    Agents,
}

#[derive(Clone)]
pub(super) struct Next {
    /// The user has to do something. Otherwise this says who has it, or what holds it up.
    pub(super) mine: bool,
    /// The dashed outline of a blocking question.
    pub(super) blocking: bool,
    label: &'static str,
    face: Face,
    title: String,
    why: Option<String>,
    /// The record that this is about, and its words.
    pub(super) subject: Option<Id>,
    text: Option<String>,
    /// The first one is what to do. The rest are the alternatives.
    steps: Vec<(SharedString, Step)>,
}

/// The first paragraph below the headings, on one line.
pub(super) fn purpose(brief: &str) -> String {
    let heading = |line: &&str| {
        line.is_empty() || line.starts_with('#') && line.trim_start_matches('#').starts_with(' ')
    };
    let lines = brief.lines().map(str::trim).skip_while(heading);
    let first: Vec<_> = lines.take_while(|line| !line.is_empty()).collect();
    if first.is_empty() {
        excerpt(brief, PURPOSE)
    } else {
        excerpt(&first.join("\n"), PURPOSE)
    }
}

/// Meant for this person, not for one of their agents.
fn is_personal(target: &Target, me: &Actor) -> bool {
    target.member_id == me.member_id
        && target
            .identity_id
            .as_ref()
            .is_none_or(|id| *id == me.identity_id)
}

pub(crate) fn next_line(case: &Case<'_>) -> (bool, String) {
    let action = next(case);
    (action.mine, action.title)
}

pub(super) fn next(case: &Case<'_>) -> Next {
    let (session, state, task) = (case.session, case.state, case.task);
    let (me, now) = (session.me(), session.now());
    let can = |command: Command| session.check(state, command).is_ok();
    let by = |actor: &Actor| within(session.who(state, actor));
    let to = |target: &Target| within(session.whom(state, target));

    let latest = state
        .submissions
        .values()
        .filter(|s| s.task_id == task.id)
        .max_by_key(|s| s.version);
    let read = || {
        latest.map(|s| {
            let label = format!("Read revision {}", s.version);
            (SharedString::from(label), Step::Read(s.id.clone()))
        })
    };
    let complete = || {
        let command = Command::CompleteTask {
            task_id: task.id.clone(),
            note: None,
            force: false,
        };
        can(command.clone()).then(|| (SharedString::from("Mark complete"), Step::Act(command)))
    };
    let status = task.status_at(now);
    let base = Next {
        mine: false,
        blocking: false,
        label: status_word(status),
        face: Face::Nobody,
        title: String::new(),
        why: None,
        subject: None,
        text: None,
        steps: vec![],
    };
    let mine = Next {
        mine: true,
        label: "Needs you",
        ..base.clone()
    };

    if status.is_closed() {
        let who = task.closed_by.as_ref().unwrap_or(&task.creator);
        let verb = match status {
            TaskStatus::Done => "Completed",
            _ => "Cancelled",
        };
        return Next {
            face: Face::actor(who),
            title: format!("{verb} by {}", by(who)),
            text: task.resolution.clone(),
            steps: read().into_iter().collect(),
            ..base
        };
    }

    // ---------------------------------------------------------- questions
    let mut questions: Vec<&Question> = state
        .questions
        .values()
        .filter(|q| q.task_id == task.id && q.status == QuestionStatus::Open)
        .collect();
    questions.sort_by_key(|q| (case.about != Some(q.id.as_str()), !q.blocking, q.created_at));
    let answer = |q: &Question| {
        // Only whether an answer is allowed. The words come later.
        let command = Command::AnswerQuestion {
            question_id: q.id.clone(),
            body: "Yes".into(),
        };
        let step = Step::Write(Writing::Answer(q.id.clone()));
        can(command).then(|| (SharedString::from("Answer"), step))
    };
    let mut asked = questions.iter().filter(|q| {
        q.asker.principal_id() != me.principal_id()
            && q.target.as_ref().is_none_or(|t| is_personal(t, me))
    });
    if let Some(q) = asked.next()
        && let Some(step) = answer(q)
    {
        let more = asked.count();
        return Next {
            blocking: q.blocking,
            face: Face::actor(&q.asker),
            title: if q.blocking {
                format!(
                    "{} needs an answer to continue",
                    session.who(state, &q.asker)
                )
            } else {
                format!("{} asked you", session.who(state, &q.asker))
            },
            why: (more > 0).then(|| {
                if more == 1 {
                    "One more question".to_owned()
                } else {
                    format!("{more} more questions")
                }
            }),
            subject: Some(q.id.clone()),
            text: Some(q.body.clone()),
            steps: vec![step],
            ..mine
        };
    }

    // ---------------------------------------------------------- reviews
    let mut pending: Vec<&Review> = state
        .reviews
        .values()
        .filter(|r| {
            r.task_id == task.id
                && r.status == ReviewStatus::Pending
                && r.submission_version == task.latest_version
        })
        .collect();
    let holds = |r: &Review| {
        r.active_claim(now)
            .is_some_and(|c| c.holder.principal_id() == me.principal_id())
    };
    pending.sort_by_key(|r| {
        (
            case.about != Some(r.id.as_str()),
            !holds(r),
            r.reviewer.is_none(),
            r.created_at,
        )
    });
    let approve = |r: &Review| Command::SubmitReview {
        review_id: r.id.clone(),
        claim_id: None,
        verdict: Verdict::Approved,
        body: String::new(),
    };
    let ours = pending.iter().find(|r| {
        (holds(r) || r.reviewer.as_ref().is_none_or(|t| is_personal(t, me))) && can(approve(r))
    });
    if let Some(r) = ours {
        let mut steps: Vec<_> = read().into_iter().collect();
        steps.push(("Approve".into(), Step::Act(approve(r))));
        let changes = Step::Write(Writing::Changes(r.id.clone()));
        steps.push(("Request changes…".into(), changes));
        return Next {
            face: Face::actor(&r.author),
            title: format!(
                "Review revision {} by {}",
                r.submission_version,
                by(&r.author)
            ),

            subject: Some(r.id.clone()),
            text: Some(r.instructions.clone()),
            steps,
            ..mine
        };
    }

    // ---------------------------------------------------------- held up by a question
    if let Some(q) = questions.iter().find(|q| q.blocking) {
        let whom = q.target.as_ref().map_or("someone".into(), to);
        let whose = if q.asker.principal_id() == me.principal_id() {
            "your question".to_owned()
        } else {
            format!("{}’s question", by(&q.asker))
        };
        return Next {
            blocking: true,
            label: "Blocked",
            face: Face::target(state, q.target.as_ref()),
            title: format!("Waiting for {whom} to answer {whose}"),
            subject: Some(q.id.clone()),
            text: Some(q.body.clone()),
            // For a question to one's own agent, or on one's own task.
            steps: answer(q).into_iter().collect(),
            ..base
        };
    }

    // ---------------------------------------------------------- in somebody's hands
    let outcomes = state
        .reviews
        .values()
        .filter(|r| r.task_id == task.id && r.submission_version == task.latest_version);
    let last = |verdict: Verdict| {
        outcomes
            .clone()
            .filter_map(|r| Some((r, r.outcome.as_ref()?)))
            .filter(|(_, o)| o.verdict == verdict)
            .max_by_key(|(_, o)| o.at)
    };
    let changes = last(Verdict::ChangesRequested);
    let wanted = changes.map(|(_, o)| {
        let who = within(session.who(state, &o.reviewer));
        if who == "you" {
            "your requested changes".to_owned()
        } else {
            format!("{who}’s requested changes")
        }
    });
    let about = (
        changes.map(|(r, _)| r.id.clone()),
        changes.map(|(_, o)| o.body.clone()),
    );
    if let Some(claim) = task.active_claim(now) {
        let (subject, text) = about;
        if claim.holder.principal_id() == me.principal_id() {
            let title = match &wanted {
                Some(wanted) => format!("Address {wanted}"),
                None => "You’re working on this".into(),
            };
            let until = time::short(claim.expires_at);
            return Next {
                face: Face::actor(me),
                title,
                why: Some(format!("Claimed until {until}")),
                subject,
                text,
                steps: complete().into_iter().chain(read()).collect(),
                ..mine
            };
        }
        let who = session.who(state, &claim.holder);
        return Next {
            face: Face::actor(&claim.holder),
            title: match wanted {
                Some(wanted) => format!("{who} is addressing {wanted}"),
                None => format!("{who} is working on this"),
            },
            subject,
            text,
            steps: read().into_iter().collect(),
            ..base
        };
    }

    // ---------------------------------------------------------- submitted
    if status == TaskStatus::InReview {
        let version = task.latest_version;
        if let Some(r) = pending.first() {
            let claim = r.active_claim(now);
            let (face, title) = match (claim, &r.reviewer) {
                (Some(claim), _) => (
                    Face::actor(&claim.holder),
                    format!(
                        "{} is reviewing revision {version}",
                        session.who(state, &claim.holder)
                    ),
                ),
                (None, target) => {
                    let whom = target.as_ref().map_or("someone".into(), to);
                    (
                        Face::target(state, target.as_ref()),
                        format!("Waiting for {whom} to review revision {version}"),
                    )
                }
            };
            return Next {
                face,
                title,
                subject: Some(r.id.clone()),
                text: Some(r.instructions.clone()),
                steps: read().into_iter().collect(),
                ..base
            };
        }
        let approved = last(Verdict::Approved);
        let subject = approved.map(|(r, _)| r.id.clone());
        let text = approved.map(|(_, o)| o.body.clone());
        let why = approved.map(|(_, o)| {
            let who = session.who(state, &o.reviewer);
            format!("{who} approved revision {version}.")
        });
        let complete = complete();
        if task.creator.member_id == me.member_id && complete.is_some() {
            let face = task.worker.as_ref().map_or(Face::Nobody, Face::actor);
            // Approved work only has to be closed. Anything else should be read first.
            let (title, steps) = if approved.is_some() {
                ("Complete this task".to_owned(), [complete, read()])
            } else {
                (
                    format!("Check revision {version} and complete the task"),
                    [read(), complete],
                )
            };
            return Next {
                face,
                title,
                why,
                subject,
                text,
                steps: steps.into_iter().flatten().collect(),
                ..mine
            };
        }
        return Next {
            face: Face::actor(&task.creator),
            title: format!(
                "Waiting for {} to accept revision {version}",
                by(&task.creator)
            ),
            why,
            subject,
            text,
            steps: read().into_iter().chain(complete).collect(),
            ..base
        };
    }

    // ---------------------------------------------------------- cannot start
    let board = &state.strategy;
    let known = |id: &str| state.tasks.get(id).map(|t| t.status_at(now));
    let gates = strategy::gates(board, &Node::Task(task.id.clone()), &known);
    if let Some(gate) = gates.first() {
        let more = gates.len() - 1;
        let base = Next {
            label: "Waiting",
            why: (more > 0).then(|| match more {
                1 => "One other dependency".into(),
                n => format!("{n} other dependencies"),
            }),
            ..base
        };
        let objective = |id: &Id| {
            let title = board.objectives.get(id).map(|o| o.title.as_str());
            title.unwrap_or("its objective").to_owned()
        };
        let open = |id: &Id| {
            vec![(
                SharedString::from("Open objective"),
                Step::Record(id.clone()),
            )]
        };
        return match gate {
            Gate::WaitsFor(Node::Task(id)) => match state.tasks.get(id) {
                Some(other) => Next {
                    face: other.active_claim(now).map_or_else(
                        || Face::target(state, other.assignee.as_ref()),
                        |claim| Face::actor(&claim.holder),
                    ),
                    title: format!("Waiting for “{}”", other.title),
                    steps: vec![(
                        format!("Open #{}", other.number).into(),
                        Step::Task(id.clone()),
                    )],
                    ..base
                },
                None => Next {
                    title: "Waiting for another task".into(),
                    ..base
                },
            },
            Gate::WaitsFor(Node::Objective(id)) => Next {
                title: format!("Waiting for “{}”", objective(id)),
                steps: open(id),
                ..base
            },
            Gate::NotStarted(id) => {
                let ours = strategy::waiting(board, me)
                    .iter()
                    .any(|w| w.kind == WaitingKind::Proposal && w.id == *id);
                let name = objective(id);
                if ours {
                    Next {
                        face: Face::actor(me),
                        title: format!("Start “{name}” first"),

                        steps: open(id),
                        ..mine
                    }
                } else {
                    Next {
                        title: format!("Waiting for “{name}” to be started"),
                        steps: open(id),
                        ..base
                    }
                }
            }
            Gate::Abandoned(id) => Next {
                title: format!("“{}” was abandoned", objective(id)),
                steps: open(id),
                ..base
            },
            Gate::Blocked {
                objective_id,
                blocker_id,
            } => {
                let blocker = board
                    .objectives
                    .get(objective_id)
                    .and_then(|o| o.blockers.iter().find(|b| b.id == *blocker_id));
                Next {
                    label: "Blocked",
                    face: blocker.map_or(Face::Nobody, |b| Face::actor(&b.reported.by)),
                    title: "Objective blocked".into(),
                    text: blocker.map(|b| b.reported.note.clone()),
                    steps: open(objective_id),
                    ..base
                }
            }
        };
    }

    // ---------------------------------------------------------- ready to start
    let claim = case
        .offer(Verb::Claim)
        .ok()
        .filter(|command| matches!(command, Command::ClaimTask { .. }))
        .map(|command| (SharedString::from("Claim"), Step::Act(command)));
    let run = state
        .ops
        .runs
        .values()
        .filter(|r| r.task_id == task.id && r.subject_id == task.id)
        .filter(|r| r.created_at >= task.assigned_at.unwrap_or(0))
        .max_by_key(|r| r.created_at);
    if let Some(run) = run {
        let agent = Target {
            member_id: run.accountable.clone(),
            identity_id: Some(run.operator.clone()),
        };
        let name = to(&agent);
        let why = match run.status {
            RunStatus::Held => Some("Paused for a decision."),
            RunStatus::Failed => Some("Last run failed."),
            RunStatus::Lost => Some("It stopped responding. Check the result before retrying."),
            _ => None,
        };
        let found = Next {
            face: Face::target(state, Some(&agent)),
            ..base.clone()
        };
        if let Some(why) = why {
            let agents = (SharedString::from("Open agent activity"), Step::Agents);
            let ours = run.accountable == me.member_id;
            return Next {
                mine: ours,
                label: if ours { mine.label } else { "Stopped" },
                title: if ours {
                    format!("Check on {name}")
                } else {
                    format!("{name} stopped")
                },
                why: Some(why.into()),
                text: (!run.note.trim().is_empty()).then(|| run.note.clone()),
                steps: std::iter::once(agents).chain(claim).collect(),
                ..found
            };
        }
        if run.status.is_live() {
            return Next {
                title: format!("Waiting for {name} to start"),
                steps: vec![("Open agent activity".into(), Step::Agents)],
                ..found
            };
        }
    }

    // Whoever submitted goes on with it, unless it was given to somebody else.
    let owner = task.assignee.clone().or_else(|| {
        changes
            .and(task.worker.as_ref())
            .map(|worker| worker.as_target())
    });
    let reserved = board
        .plans
        .get(&task.id)
        .is_some_and(|plan| plan.investigation.is_some());
    let deploy =
        (me.is_human() && !reserved && owner.as_ref().is_none_or(|t| t.member_id == me.member_id))
            .then(|| {
                (
                    SharedString::from("Assign agent"),
                    Step::Deploy(task.id.clone()),
                )
            });
    let face = Face::target(state, owner.as_ref());
    let steps = claim.into_iter().chain(deploy).chain(read()).collect();
    let (subject, text) = about;
    match owner {
        Some(owner) if is_personal(&owner, me) => Next {
            face,
            title: match wanted {
                Some(wanted) => format!("Address {wanted}"),
                None => task
                    .assigned_by
                    .as_ref()
                    .filter(|who| who.principal_id() != me.principal_id())
                    .map_or_else(
                        || "Assigned to you".into(),
                        |who| format!("{} assigned this to you", by(who)),
                    ),
            },
            subject,
            text,
            steps,
            ..mine
        },
        Some(owner) => Next {
            face,
            title: match wanted {
                Some(wanted) => format!("Waiting for {} to address {wanted}", to(&owner)),
                None => format!("Assigned to {}", to(&owner)),
            },
            subject,
            text,
            steps,
            ..base
        },
        None => Next {
            title: "Unassigned".into(),
            subject,
            text,
            steps,
            ..base
        },
    }
}

/// What can start once the task is done, and what it is part of.
fn unlocks(state: &State, task: &Work) -> Vec<(&'static str, String, Step)> {
    let board = &state.strategy;
    let node = Node::Task(task.id.clone());
    let waits = |on: &[strategy::Dependency]| on.iter().any(|d| !d.optional && d.on == node);
    let mut links = vec![];
    if !task.status.is_closed() {
        let tasks = board.plans.values().filter(|p| waits(&p.depends_on));
        links.extend(
            tasks
                .filter_map(|p| state.tasks.get(&p.task_id))
                .filter(|t| !t.status.is_closed())
                .map(|t| {
                    let title = format!("#{} {}", t.number, t.title);
                    ("Unlocks", title, Step::Task(t.id.clone()))
                }),
        );
        let objectives = board.objectives.values();
        links.extend(
            objectives
                .filter(|o| waits(&o.depends_on) && !o.status.is_closed())
                .map(|o| ("Unlocks", o.title.clone(), Step::Record(o.id.clone()))),
        );
    }
    links
}

impl Detail {
    pub(super) fn plan_next(&self, state: &State, cx: &App) -> Option<Next> {
        let task = state.tasks.get(self.task_id()?)?;
        Some(next(&Case {
            session: self.session.read(cx),
            state,
            task,
            about: self.about(),
        }))
    }

    /// Keep links in short descriptions directly usable. Longer briefs open in the reader.
    pub(super) fn purpose(&mut self, state: &State, cx: &Context<Self>) -> Option<Div> {
        let task = state.tasks.get(self.task_id()?)?;
        let role = || Some(state.strategy.plans.get(&task.id)?.role.clone());
        let brief = task.body.trim();
        if !brief.is_empty()
            && !brief.starts_with('#')
            && brief.chars().take(PURPOSE + 1).count() <= PURPOSE
            && brief.lines().count() <= 4
        {
            let reader = self.reader(&task.id, &task.body);
            return Some(div().pb(px(18.)).type_prose().child(reader.render()));
        }
        let text = if brief.is_empty() {
            role()?
        } else {
            purpose(brief)
        };
        if text.trim().is_empty() {
            return None;
        }
        let more = !brief.is_empty() && brief != text;
        let id = task.id.clone();
        Some(
            div()
                .pb(px(18.))
                .child(div().type_prose().child(text))
                .when(more, |el| {
                    el.child(
                        div().pt(px(6.)).flex().child(
                            Button::new("brief", "Read brief").quiet().on_click(
                                cx.listener(move |this, _, _, cx| this.read(id.clone(), cx)),
                            ),
                        ),
                    )
                }),
        )
    }

    pub(super) fn next_step(&mut self, state: &State, cx: &mut Context<Self>) -> Option<Div> {
        let next = self.next.clone()?;
        let words = next
            .text
            .filter(|text| !text.trim().is_empty())
            .map(|text| {
                let key = next.subject.clone().unwrap_or_default();
                let reader = self.reader(&format!("next-{key}"), &text);
                // Only these open in the reading view. Anything else has to be here in full.
                let opens = state.questions.contains_key(&key)
                    || state
                        .reviews
                        .get(&key)
                        .is_some_and(|review| review.outcome.is_some());
                let el = if opens {
                    self.preview(reader, key, 0., cx)
                } else {
                    div().type_prose().child(reader.render())
                };
                el.pt(px(8.))
            });
        let writer = self.draw_writer(cx);
        let session = self.session.read(cx);
        let title = SharedString::from(next.title);
        let steps = next
            .steps
            .into_iter()
            .enumerate()
            .map(|(ix, (label, step))| {
                let button = Button::new(("step", ix), label);
                let button = if ix == 0 && next.mine {
                    button.primary()
                } else {
                    button
                };
                button.on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                    // The second half of a double click must not send it again.
                    if event.click_count() < 2 {
                        this.take(step.clone(), window, cx)
                    }
                }))
            });
        let steps: Vec<_> = steps.collect();
        let step = div()
            .id("next")
            .role(Role::Group)
            .aria_label(if next.blocking {
                "Blocking question: work waits for the answer"
            } else {
                next.label
            })
            .relative()
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .when(
                        next.face != Face::Nobody && next.face != Face::actor(session.me()),
                        |el| el.child(next.face.draw(session, SMALL).mt(px(2.))),
                    )
                    .child(
                        div()
                            .id("next-title")
                            .role(Role::Heading)
                            .aria_label(title.clone())
                            .flex_1()
                            .min_w_0()
                            .type_prose()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(if next.blocking {
                                color::ACTION
                            } else if next.mine {
                                color::TEXT
                            } else {
                                color::MUTED
                            })
                            .child(title),
                    ),
            )
            .children(words)
            .children(next.why.map(|why| {
                div()
                    .pt(px(4.))
                    .type_label()
                    .text_color(color::MUTED)
                    .child(why)
            }))
            .map(|el| match writer {
                Some(writer) => el.child(writer),
                None if steps.is_empty() => el,
                None => el.child(
                    div()
                        .pt(px(10.))
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(steps),
                ),
            })
            .when(next.blocking, |el| {
                // The stroke stands outside of the column, so the text stays in line with the rest.
                el.mx(px(-12.))
                    .p(px(12.))
                    .child(blocking_outline())
                    .layout_probe("blocking-question")
            });
        Some(div().pt(px(4.)).pb(px(20.)).child(step))
    }

    pub(super) fn unlocked(&self, state: &State, task: &Work, cx: &Context<Self>) -> Div {
        let mut links = unlocks(state, task);
        let hidden = links.len().saturating_sub(UNLOCKS);
        links.truncate(UNLOCKS);
        if links.is_empty() {
            return div();
        }
        let quiet = |text: String| {
            div()
                .type_label()
                .line_height(px(20.))
                .text_color(color::FAINT)
                .child(text)
        };
        let mut last = "";
        let rows: Vec<_> = links
            .into_iter()
            .enumerate()
            .map(|(ix, (label, title, step))| {
                // A label stands once above the rows that share it.
                let shown = if last == label { "" } else { label };
                last = label;
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(quiet(shown.into()).flex_none().w(px(72.)))
                    .child(
                        div()
                            .id(("unlocks", ix))
                            .role(Role::Link)
                            .aria_label(format!("{label} {title}"))
                            .tab_index(0)
                            .cursor_pointer()
                            .min_w_0()
                            .truncate()
                            .type_label()
                            .text_color(color::MUTED)
                            .hover(|s| s.text_color(color::LINK).underline())
                            .focus_visible(|s| s.text_color(color::LINK).underline())
                            .child(title)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.take(step.clone(), window, cx)
                            })),
                    )
            })
            .collect();
        div()
            .pb(px(12.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(rows)
            .when(hidden > 0, |el| {
                el.child(quiet(format!("Also unlocks {hidden} more")))
            })
    }

    fn take(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.arriving = false;
        match step {
            Step::Write(writing) => return self.write(writing, window, cx),
            Step::Read(id) => self.read(id, cx),
            Step::Task(id) => self
                .session
                .update(cx, |_, cx| cx.emit(SessionEvent::Show(id))),
            Step::Record(id) => window.dispatch_action(Box::new(InspectRecord(id)), cx),
            Step::Agents => window.dispatch_action(Box::new(ShowOperators), cx),
            Step::Deploy(id) => cx.emit(DetailEvent::Deploy(id)),
            Step::Act(command) => {
                let done = match &command {
                    Command::CompleteTask { task_id, .. } => {
                        let task_id = task_id.clone();
                        let reopen = move |session: &mut Session, cx: &mut Context<Session>| {
                            let task_id = task_id.clone();
                            session.act(Command::ReopenTask { task_id }, None, cx);
                        };
                        Some(Notice::info("Completed.").action("Reopen", reopen))
                    }
                    Command::SubmitReview { .. } => Some(Notice::info("Approved.")),
                    // The page says the rest.
                    _ => None,
                };
                self.session
                    .update(cx, |session, cx| session.act(command, done, cx));
                cx.emit(DetailEvent::Refocus);
            }
        }
    }
}
