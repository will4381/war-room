//! One record in full: what it says, what it rests on, and what a person can do about it. Flat sections in one column.
//! While votes or findings are sealed, only who has answered is known here, and only that is shown.

use gpui::{Role as Aria, StyleRefinement};
use war_core::{
    Target, Task,
    strategy::{Blocker, Criterion, Evidence, Finding, Mark, Source},
};

use super::*;
use crate::{
    lists::task_status,
    look::column,
    portraits::SMALL,
    reader,
    session::{sentence, status_word},
};

impl Strategy {
    /// What is selected, or the form for a new objective.
    pub(super) fn document(&self, margin: Pixels, cx: &Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let state = session.state();
        let page = div()
            .id("document")
            .layout_probe("strategy-document")
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_y_scroll()
            .track_scroll(&self.page);
        if self.is_writing(FormKind::NewObjective) {
            let form = self.form(FormKind::NewObjective, None, cx);
            let head = self.head(
                None,
                "New objective".into(),
                String::new(),
                String::new(),
                cx,
            );
            return page
                .child(column(margin).pt(px(14.)).child(head).children(form))
                .into_any_element();
        }
        let Some(about) = self.about() else {
            return page.into_any_element();
        };
        let board = &state.strategy;
        let id = about.id();
        let content = match about {
            About::Objective(_) => board
                .objectives
                .get(id)
                .map(|o| self.objective(session, &state, o, cx)),
            About::Discovery(_) => board
                .discoveries
                .get(id)
                .map(|d| self.discovery(session, &state, d, cx)),
            About::Investigation(_) => board
                .investigations
                .get(id)
                .map(|i| self.investigation(session, &state, i, cx)),
            About::Decision(_) => board
                .decisions
                .get(id)
                .map(|d| self.decision(session, &state, d, cx)),
        };
        page.child(
            column(margin)
                .pt(px(14.))
                // The notices of the window stay clear of the last line.
                .pb(px(72.))
                .children(content),
        )
        .into_any_element()
    }

    // ------------------------------------------------------------ objectives

    fn objective(
        &self,
        session: &Session,
        state: &State,
        o: &Objective,
        cx: &Context<Self>,
    ) -> Div {
        let board = &state.strategy;
        let standing = &self.standing[&o.id];
        let progress = &standing.progress;
        let me = session.me();
        let mine = me.is_human() && is_steward(state, o, me);
        let open = !o.status.is_closed();
        let active = o.status == ObjectiveStatus::Active;
        // A branch is started by whoever answers for its parent.
        let parent = o.parent.as_ref().and_then(|id| board.objectives.get(id));
        let parent_steward = me.is_human() && parent.is_some_and(|p| is_steward(state, p, me));
        let starts = o.status == ObjectiveStatus::Proposed
            && me.is_human()
            && is_steward(state, parent.unwrap_or(o), me)
            && parent.is_none_or(|p| !p.status.is_closed());

        let id = || o.id.clone();
        let start = Action::StartObjective { objective_id: id() };
        let complete = Action::CompleteObjective {
            objective_id: id(),
            note: String::new(),
        };
        let reopen = Action::ReopenObjective { objective_id: id() };
        let actions = actions_row()
            .when(starts, |el| {
                el.child(self.button("start", "Start", start, None, cx).primary())
            })
            .when(mine && standing.stage == Stage::Ready, |el| {
                let button = self.button("complete", "Complete", complete, None, cx);
                el.child(button.primary())
            })
            .when(mine && open, |el| {
                el.child(self.opens("task", "Add task", FormKind::Task, cx))
                    .child(self.opens("blocker", "Report blocker", FormKind::Blocker, cx))
            })
            .when(open && (mine || parent_steward), |el| {
                el.child(self.opens("abandon", "Abandon", FormKind::Abandon, cx))
            })
            .when(mine && !open, |el| {
                el.child(self.button("reopen", "Reopen", reopen, None, cx))
            });

        let responsible = o.responsible.iter().map(|t| {
            person(
                session,
                Face::target(state, Some(t)),
                session.whom(state, t),
            )
        });
        let here = self.here(session, state).remove(&o.id).unwrap_or_default();
        let here = here
            .iter()
            .map(|a| person(session, Face::actor(a), session.who(state, a)));

        // Everything in this objective, what can start first.
        let mut tasks: Vec<_> = board
            .plans
            .values()
            .filter(|p| p.objective_id.as_ref() == Some(&o.id))
            .filter_map(|p| Some((p, state.tasks.get(&p.task_id)?)))
            .collect();
        let now = session.now();
        tasks.sort_by_key(|(plan, task)| {
            let ready = progress.ready.contains(&plan.task_id);
            (task_order(Some(task.status_at(now)), ready), task.number)
        });
        let count = tasks.iter().filter(|(p, _)| !p.optional).count();
        let tasks: Vec<_> = tasks
            .into_iter()
            .map(|(plan, task)| {
                let ready = progress.ready.contains(&task.id);
                self.task(session, state, task, &plan.role, plan.optional, ready, cx)
            })
            .collect();

        let blockers: Vec<&Blocker> = o.blockers.iter().filter(|b| b.cleared.is_none()).collect();
        let gates = progress
            .gates
            .iter()
            .enumerate()
            .filter_map(|(i, gate)| match gate {
                // Listed below, with who reported them.
                Gate::Blocked { objective_id, .. } if *objective_id == o.id => None,
                gate => self.gate(session, state, gate, i, cx),
            });
        let gates: Vec<_> = gates.collect();
        let held = !gates.is_empty() || !blockers.is_empty();
        let blockers = blockers
            .into_iter()
            .map(|b| self.blocker(session, state, o, b, mine, cx));
        let blockers: Vec<_> = blockers.collect();

        let objectives = |keep: &dyn Fn(&Objective) -> bool| -> Vec<_> {
            let mut found: Vec<_> = board.objectives.values().filter(|x| keep(x)).collect();
            found.sort_by_key(|x| x.number);
            let rows = found.into_iter();
            rows.filter_map(|x| self.leads(session, state, About::Objective(x.id.clone()), cx))
                .collect()
        };
        let branches = objectives(&|x| x.parent.as_ref() == Some(&o.id));
        let unlocks = objectives(&|x| {
            let here = |node: &Node| match node {
                Node::Objective(id) => *id == o.id,
                Node::Task(id) => {
                    let plan = board.plans.get(id);
                    plan.is_some_and(|p| p.objective_id.as_ref() == Some(&o.id))
                }
            };
            x.id != o.id && x.depends_on.iter().any(|d| here(&d.on))
        });
        let decisions = board
            .decisions
            .values()
            .filter(|d| d.objective_ids.contains(&o.id));
        let decisions = decisions.map(|d| About::Decision(d.id.clone()));
        let found = board
            .discoveries
            .values()
            .filter(|d| d.objective_id.as_ref() == Some(&o.id));
        let found = found.map(|d| About::Discovery(d.id.clone()));
        let looked = board.investigations.values();
        let looked = looked.filter(|i| i.objective_id.as_ref() == Some(&o.id));
        let found = found.chain(looked.map(|i| About::Investigation(i.id.clone())));
        let leads = |items: Vec<About>| -> Vec<_> {
            let rows = items.into_iter();
            rows.filter_map(|about| self.leads(session, state, about, cx))
                .collect()
        };

        div()
            .child(self.head(
                Some(standing.stage.mark()),
                o.title.clone(),
                format!("Objective {}", o.number),
                standing.stage.word().into(),
                cx,
            ))
            .child(self.prose("outcome", &o.outcome).mt(px(8.)))
            .child(
                div()
                    .mt(px(10.))
                    .flex()
                    .flex_wrap()
                    .gap_x(px(14.))
                    .gap_y(px(4.))
                    .children(responsible),
            )
            .children(
                o.closed
                    .as_ref()
                    .filter(|m| !m.note.is_empty())
                    .map(|m| self.remark(session, state, "closed", m)),
            )
            .child(actions)
            .children(self.form(FormKind::Task, None, cx))
            .children(self.form(FormKind::Blocker, None, cx))
            .children(self.form(
                FormKind::Abandon,
                Some("Its tasks can no longer be claimed. You can reopen it.".into()),
                cx,
            ))
            .when(held, |el| {
                el.child(section("Held up by", ""))
                    .children(gates)
                    .children(blockers)
            })
            .child(section(
                "Criteria",
                format!("{} of {} met", progress.criteria_met, progress.criteria),
            ))
            .children(
                o.criteria
                    .iter()
                    .map(|c| self.criterion(session, state, o, c, mine && active, cx)),
            )
            .when(!tasks.is_empty(), |el| {
                let done = match count {
                    0 => "All optional".into(),
                    n => format!("{} of {n} done", progress.tasks_done),
                };
                el.child(section("Tasks", done)).children(tasks)
            })
            .when(active && !held && !progress.missing.is_empty(), |el| {
                let missing = sentence(&format!("to complete it: {}", progress.missing.join(", ")));
                let note = div().mt(px(12.)).type_label().text_color(color::FAINT);
                el.child(note.child(missing))
            })
            .children(group("Parts", branches))
            .children(group("Unlocks", unlocks))
            .children(group("Decisions", leads(decisions.collect())))
            .children(group("Related findings", leads(found.collect())))
            .children(group("Here now", here.map(|p| line().child(p)).collect()))
    }

    fn criterion(
        &self,
        session: &Session,
        state: &State,
        o: &Objective,
        c: &Criterion,
        may: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let met = c.met.is_some();
        let mark = if met { Status::Done } else { Status::Idle };
        let kind = FormKind::Evidence(c.id);
        let writing = self.is_writing(kind);
        let by = c
            .met
            .as_ref()
            .map(|m| format!("{}, {}", session.who(state, &m.by), time::short(m.at)));
        let take_back = Action::ProveCriterion {
            objective_id: o.id.clone(),
            criterion: c.id,
            evidence: vec![],
            note: String::new(),
        };
        let id = SharedString::from(format!("criterion-{}", c.id));
        let state_word = if met { "Met" } else { "Not met" };
        line()
            .id(id.clone())
            .role(Aria::ListItem)
            .aria_label(format!("{}. {state_word}", c.text))
            .child(div().pt(px(5.)).child(status(id, mark)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_color(if met { color::MUTED } else { color::TEXT })
                            .child(c.text.clone()),
                    )
                    .children(
                        c.evidence
                            .iter()
                            .enumerate()
                            .map(|(i, e)| self.evidence(state, e, i, cx)),
                    )
                    .children(by.map(quiet))
                    .children(self.form(kind, None, cx)),
            )
            .when(may && !writing, |el| {
                el.child(aside(if met {
                    let id = format!("take-back-{}", c.id);
                    self.asks(id, "Take back", "Take back evidence", take_back, cx)
                } else {
                    self.opens("prove", "Add evidence", kind, cx).text()
                }))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn task(
        &self,
        session: &Session,
        state: &State,
        task: &Task,
        role: &str,
        optional: bool,
        ready: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let now = session.now();
        let standing = task.status_at(now);
        let status_of = |id: &str| state.tasks.get(id).map(|t| t.status_at(now));
        let holder = task.active_claim(now).map(|claim| {
            (
                Face::actor(&claim.holder),
                session.who(state, &claim.holder),
            )
        });
        let holder = holder.or_else(|| {
            let target = task.assignee.as_ref()?;
            Some((
                Face::target(state, Some(target)),
                session.whom(state, target),
            ))
        });
        // Why it waits, or how it stands.
        let word = if ready {
            "Ready".to_owned()
        } else if standing == TaskStatus::Open {
            let node = Node::Task(task.id.clone());
            let gates = strategy::gates(&state.strategy, &node, &status_of);
            match gates.first() {
                Some(gate) => gate_words(state, gate),
                None => status_word(standing).into(),
            }
        } else {
            status_word(standing).into()
        };
        let mut second = format!("#{} · {word}", task.number);
        if optional {
            second += " · Optional";
        }
        if !role.is_empty() {
            second += &format!(" · {role}");
        }
        let (open, deploy) = (task.id.clone(), task.id.clone());
        let label = format!("#{} {}. {word}", task.number, task.title);
        pressable(format!("task-{}", task.id), label)
            .child(mark_slot(status(
                ("mark", task.number as u64),
                task_status(task, now),
            )))
            .child(two_lines(task.title.clone(), second, standing.is_closed()))
            .children(holder.map(|(face, name)| {
                div()
                    .id("holder")
                    .flex_none()
                    .tooltip(tooltip(name))
                    .child(face.draw(session, SMALL))
            }))
            .when(
                ready
                    && session.me().is_human()
                    && state
                        .strategy
                        .plans
                        .get(&task.id)
                        .is_none_or(|p| p.investigation.is_none()),
                |el| {
                    el.child(
                        Button::new("deploy", "Assign agent…")
                            .text()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.stop_propagation();
                                cx.emit(StrategyEvent::Deploy(deploy.clone()));
                            })),
                    )
                },
            )
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(StrategyEvent::OpenTask(open.clone()));
            }))
    }

    fn gate(
        &self,
        session: &Session,
        state: &State,
        gate: &Gate,
        index: usize,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        match gate {
            Gate::WaitsFor(Node::Task(id)) => {
                let task = state.tasks.get(id)?;
                Some(self.task(session, state, task, "", false, false, cx))
            }
            Gate::WaitsFor(Node::Objective(id)) | Gate::NotStarted(id) | Gate::Abandoned(id) => {
                self.leads(session, state, About::Objective(id.clone()), cx)
            }
            Gate::Blocked {
                objective_id,
                blocker_id,
            } => {
                let o = state.strategy.objectives.get(objective_id)?;
                let blocker = o.blockers.iter().find(|b| b.id == *blocker_id)?;
                let row = self.leads(session, state, About::Objective(o.id.clone()), cx)?;
                Some(
                    div()
                        .id(("gate", index))
                        .child(row)
                        .child(quiet(blocker.reported.note.clone()).pl(px(26.))),
                )
            }
        }
    }

    fn blocker(
        &self,
        session: &Session,
        state: &State,
        o: &Objective,
        blocker: &Blocker,
        steward: bool,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let by = &blocker.reported.by;
        let may = steward || by.as_target().includes(session.me());
        let clear = Action::ClearBlocker {
            objective_id: o.id.clone(),
            blocker_id: blocker.id.clone(),
            note: String::new(),
        };
        let task = blocker.task_id.as_ref().and_then(|id| state.tasks.get(id));
        let mut who = format!(
            "{}, {}",
            session.who(state, by),
            time::short(blocker.reported.at)
        );
        if let Some(task) = task {
            who = format!("Only #{} · {who}", task.number);
        }
        let id = format!("blocker-{}", blocker.id);
        line()
            .id(SharedString::from(id.clone()))
            .child(div().pt(px(5.)).child(status("mark", Status::Blocked)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        self.prose(&id, &blocker.reported.note)
                            .text_color(color::TEXT),
                    )
                    .child(quiet(who)),
            )
            .when(may, |el| {
                el.child(aside(self.button("clear", "Clear", clear, None, cx).text()))
            })
    }

    // ------------------------------------------------------------ discoveries

    fn discovery(
        &self,
        session: &Session,
        state: &State,
        d: &Discovery,
        cx: &Context<Self>,
    ) -> Div {
        let human = session.me().is_human();
        let open = d.disposition != Disposition::Converted;
        let dispose = |disposition| Action::DisposeDiscovery {
            discovery_id: d.id.clone(),
            disposition,
            note: String::new(),
        };
        let choices = [
            ("Investigate", Disposition::Investigating),
            ("Discuss", Disposition::Discussing),
            ("Save", Disposition::Saved),
            ("Dismiss", Disposition::Dismissed),
        ];
        let choices = choices.into_iter().filter(|(_, to)| *to != d.disposition);
        let choices =
            choices.map(|(label, to)| self.button(label, label, dispose(to), None, cx).quiet());
        let became = d.became.as_ref().and_then(|node| match node {
            Node::Task(id) => {
                let task = state.tasks.get(id)?;
                Some(self.task(session, state, task, "", false, false, cx))
            }
            Node::Objective(id) => self.leads(session, state, About::Objective(id.clone()), cx),
        });
        let looked = state.strategy.investigations.values();
        let looked = looked.filter(|i| i.discovery_id.as_ref() == Some(&d.id));
        let looked = looked
            .filter_map(|i| self.leads(session, state, About::Investigation(i.id.clone()), cx));
        let looked = looked.collect();
        let objective = d.objective_id.clone();
        let objective =
            objective.and_then(|id| self.leads(session, state, About::Objective(id), cx));
        let text = |id: &'static str, label, body: &str| {
            (!body.is_empty()).then(|| div().child(section(label, "")).child(self.prose(id, body)))
        };
        let impact = format!("{} impact", level(d.impact));
        let sure = format!("{} confidence", level(d.confidence));
        let disposed = d.disposed.as_ref().filter(|m| !m.note.is_empty());
        div()
            .child(self.head(
                None,
                d.title.clone(),
                format!("Finding {} · {}", d.number, kind_word(d.kind)),
                disposition_word(d.disposition).into(),
                cx,
            ))
            .child(facts(&[impact, sure]))
            .child(
                div()
                    .mt(px(8.))
                    .child(person_at(session, state, &d.by, d.created_at)),
            )
            .when(!d.detail.is_empty(), |el| {
                el.child(self.prose("detail", &d.detail).mt(px(10.)))
            })
            .children(disposed.map(|m| self.remark(session, state, "disposed", m)))
            .when(human && open, |el| {
                el.child(
                    actions_row()
                        .child(self.opens("to-task", "Create task", FormKind::ToTask, cx))
                        .child(self.opens(
                            "to-objective",
                            "Create objective",
                            FormKind::ToObjective,
                            cx,
                        ))
                        .children(choices),
                )
            })
            .children(self.form(
                FormKind::ToTask,
                Some("An ordinary task. Nobody is assigned until you choose.".into()),
                cx,
            ))
            .children(self.form(FormKind::ToObjective, None, cx))
            .children(group("Became", became.into_iter().collect()))
            .children(text("impact", "Why it matters", &d.impact_detail))
            .children(text("unknown", "Not known", &d.uncertainty))
            .children(text("next", "Suggested next step", &d.next_action))
            .children(self.evidence_list(state, "Evidence", &d.evidence, cx))
            .children(group("Objective", objective.into_iter().collect()))
            .children(group("Investigations", looked))
            .children(self.remarks(session, state, &d.remarks, true, cx))
    }

    // ------------------------------------------------------------ decisions

    fn decision(&self, session: &Session, state: &State, d: &Decision, cx: &Context<Self>) -> Div {
        let me = session.me();
        let hidden = d.is_hidden();
        let open = d.status == DecisionStatus::Open;
        let votes = open && me.is_human() && d.parties.contains(&me.member_id);
        let own = d.vote_of(&me.member_id).map(|v| v.option);
        let name = member(state, &me.member_id);
        let others = d.parties.len() > 1;
        let recorded = if d.is_hidden() && others {
            format!("Voting as {name}. Votes stay private until everyone votes.")
        } else {
            format!("Recorded as {name}.")
        };
        let ballot = |option: Option<u32>, label: &'static str| {
            let kind = FormKind::Vote(option);
            // Changing a sealed vote is allowed, choosing the same one again is not.
            let may = votes && own != Some(option) && !self.is_writing(kind);
            may.then(|| aside(self.opens("vote", label, kind, cx)))
        };
        let options = d.options.iter().enumerate().map(|(index, option)| {
            let number = index as u32 + 1;
            let agreed = d.outcome == Some(number);
            let mark = if agreed { Status::Done } else { Status::Idle };
            let points = |glyph, points: &[String]| -> Vec<Div> {
                let points = points.iter();
                points
                    .map(|p| {
                        div()
                            .flex()
                            .gap(px(8.))
                            .text_color(color::MUTED)
                            .child(icon(glyph, color::FAINT).size(px(12.)).mt(px(4.)))
                            .child(div().flex_1().min_w_0().child(p.clone()))
                    })
                    .collect()
            };
            let advice = d
                .recommendations
                .iter()
                .filter(|r| r.option == number)
                .map(|r| {
                    let who = session.who(state, &r.reason.by);
                    quiet(format!("Recommended by {who}: {}", r.reason.note))
                });
            let id = SharedString::from(format!("option-{number}"));
            line()
                .id(id.clone())
                .role(Aria::ListItem)
                .aria_label(format!("Option {number}, {}", option.title))
                .child(if open {
                    div()
                        .w(px(10.))
                        .text_color(color::FAINT)
                        .child(number.to_string())
                } else {
                    div().pt(px(5.)).child(status(id.clone(), mark))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .when(!open && !agreed, |el| el.text_color(color::MUTED))
                                .child(option.title.clone()),
                        )
                        .when(!option.detail.is_empty(), |el| {
                            el.child(self.prose(&id, &option.detail))
                        })
                        .children(points(Icon::Plus, &option.pros))
                        .children(points(Icon::Minus, &option.cons))
                        .children(advice)
                        .children(
                            option
                                .evidence
                                .iter()
                                .enumerate()
                                .map(|(i, e)| self.evidence(state, e, i, cx)),
                        )
                        .children(self.form(
                            FormKind::Vote(Some(number)),
                            Some(recorded.clone().into()),
                            cx,
                        )),
                )
                .children(ballot(Some(number), "Choose"))
        });
        let options: Vec<_> = options.collect();

        let parties = d.parties.iter().map(|id| {
            let vote = d.vote_of(id).filter(|_| !hidden);
            let responded = d.responded.contains(id);
            let (word, tint) = match vote {
                Some(vote) => {
                    let option = vote.option.and_then(|n| d.options.get(n as usize - 1));
                    let title = option.map_or("None of these".into(), |o| o.title.clone());
                    (title, color::TEXT)
                }
                None if responded => ("Voted privately".into(), color::MUTED),
                None if open => ("Waiting".into(), color::FAINT),
                None => ("No answer".into(), color::FAINT),
            };
            let face = Face::Person(id.clone());
            let name = session.whom(state, &Target::member(id));
            line()
                .id(SharedString::from(format!("party-{id}")))
                .role(Aria::ListItem)
                .aria_label(format!("{name}: {word}"))
                .child(
                    div()
                        .w(px(150.))
                        .flex_none()
                        .child(person(session, face, name)),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_color(tint).child(word))
                        .children(vote.map(|v| quiet(v.reason.note.clone()))),
                )
        });
        let parties: Vec<_> = parties.collect();

        let follow_ups = d.follow_ups.iter().enumerate().map(|(index, f)| {
            let task = f.task_id.as_ref().and_then(|id| state.tasks.get(id));
            if let Some(task) = task {
                return self.task(session, state, task, "", false, false, cx);
            }
            let assignee = f.task.assignee.as_ref().map(|t| session.whom(state, t));
            let for_whom = assignee.map_or("Nobody assigned".into(), |n| format!("For {n}"));
            let when = match f.option {
                Some(n) if open => format!(" · Only if option {n} is agreed"),
                Some(n) if d.outcome != Some(n) => format!(" · Belonged to option {n}"),
                _ => String::new(),
            };
            let approve = Action::ApproveFollowUp {
                decision_id: d.id.clone(),
                index: index as u32,
                assignee: None,
            };
            let may = may_approve(state, d, me) && is_approvable(d, index);
            let id = SharedString::from(format!("follow-up-{index}"));
            line()
                .id(id.clone())
                .child(div().pt(px(5.)).child(status(id, Status::Queued)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(f.task.title.clone())
                        .when(!f.task.body.is_empty(), |el| {
                            el.child(self.prose(&format!("follow-up-{index}"), &f.task.body))
                        })
                        .child(quiet(format!("{for_whom}{when}"))),
                )
                .when(may, |el| {
                    let sure = SharedString::from(format!("Create task as {name}"));
                    let id = format!("approve-{index}");
                    el.child(aside(self.asks(id, "Approve…", sure, approve, cx)))
                })
        });
        let follow_ups: Vec<_> = follow_ups.collect();

        let objectives = d.objective_ids.iter();
        let objectives = objectives
            .filter_map(|id| self.leads(session, state, About::Objective(id.clone()), cx));
        let objectives = objectives.collect();
        let lead = |id: &Option<Id>| {
            let id = id.clone();
            let row = id.and_then(|id| self.leads(session, state, About::Decision(id), cx));
            row.into_iter().collect::<Vec<_>>()
        };
        let withdraws = open && may_approve(state, d, me);
        div()
            .child(self.head(
                None,
                d.title.clone(),
                format!("Decision {}", d.number),
                decision_line(d),
                cx,
            ))
            .child(
                div()
                    .mt(px(8.))
                    .child(person_at(session, state, &d.created_by, d.created_at)),
            )
            .when(!d.context.is_empty(), |el| {
                el.child(self.prose("context", &d.context).mt(px(10.)))
            })
            .children(
                d.withdrawn
                    .as_ref()
                    .map(|m| self.remark(session, state, "withdrawn", m)),
            )
            .child(section(
                "Options",
                if votes && hidden && others {
                    "Private until everyone votes"
                } else {
                    ""
                },
            ))
            .children(options)
            .when(votes, |el| {
                el.child(
                    line()
                        .id("none")
                        .child(div().w(px(10.)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_color(color::MUTED).child("None of these"))
                                .children(self.form(
                                    FormKind::Vote(None),
                                    Some(recorded.clone().into()),
                                    cx,
                                )),
                        )
                        .children(ballot(None, "Choose")),
                )
            })
            .child(section(
                "Decided by",
                if others { "Everyone has to agree" } else { "" },
            ))
            .children(parties)
            .children(group("Follow-up work", follow_ups))
            .children(group("Objectives", objectives))
            .children(group("Replaces", lead(&d.supersedes)))
            .children(group("Replaced by", lead(&d.superseded_by)))
            .children(self.remarks(session, state, &d.remarks, !hidden, cx))
            .when(withdraws, |el| {
                el.child(actions_row().child(self.opens(
                    "withdraw",
                    "Withdraw",
                    FormKind::Withdraw,
                    cx,
                )))
                .children(self.form(FormKind::Withdraw, None, cx))
            })
    }

    // ------------------------------------------------------------ investigations

    pub(super) fn investigation(
        &self,
        session: &Session,
        state: &State,
        i: &Investigation,
        cx: &Context<Self>,
    ) -> Div {
        let me = session.me();
        let own = |t: &Target| principal(t) == me.principal_id();
        let hidden = i.is_hidden();
        let open = i.status == InvestigationStatus::Open;
        let asked = open && i.participants.iter().any(own);
        let sent = i.submitted.iter().any(|id| id == me.principal_id());
        let runs = me.is_human() && (is_admin(state, me) || i.created_by.as_target().includes(me));
        let compares = runs && i.status == InvestigationStatus::Comparing;

        let people = i.participants.iter().map(|t| (t, false));
        let people = people.chain(i.excused.iter().map(|t| (t, true)));
        let people = people.map(|(target, excused)| {
            let who = principal(target);
            let done = i.submitted.iter().any(|id| id == who);
            let assignment = state
                .strategy
                .investigation_tasks(&i.id, who)
                .filter_map(|id| state.tasks.get(id))
                .find(|task| !task.status.is_closed());
            let (word, tint) = match (excused, done) {
                (true, _) => ("Excused", color::FAINT),
                (_, true) if hidden => ("Submitted privately", color::MUTED),
                (_, true) => ("Submitted", color::MUTED),
                (_, false) if assignment.is_some() => ("Assigned", color::MUTED),
                (_, false) if open => ("Invited", color::FAINT),
                (_, false) => ("Nothing submitted", color::FAINT),
            };
            let name = session.whom(state, target);
            let excuse = Action::ExcuseParticipant {
                investigation_id: i.id.clone(),
                participant: target.clone(),
            };
            // The last one cannot be excused: that is what cancelling is for.
            let pending = runs && open && !done && !excused && assignment.is_none();
            let may = pending && i.participants.len() > 1;
            let deploy = pending
                && target.identity_id.is_some()
                && state.ops.operators.get(who).is_some_and(|o| {
                    o.settings.enabled
                        && o.settings
                            .categories
                            .contains(&war_core::ops::Category::Work)
                        && (o.settings.projects.is_empty()
                            || i.project_id
                                .as_ref()
                                .is_some_and(|p| o.settings.projects.contains(p)))
                });
            let id = format!("participant-{who}");
            line()
                .when(deploy, |el| el.layout_probe("investigator-offer"))
                .id(SharedString::from(id.clone()))
                .items_center()
                .role(Aria::ListItem)
                .aria_label(format!("{name}: {word}"))
                .child(div().flex_1().min_w_0().child(person(
                    session,
                    Face::target(state, Some(target)),
                    name,
                )))
                .when(!deploy, |el| {
                    el.child(div().flex_none().text_color(tint).child(word))
                })
                .when_some(assignment, |el, task| {
                    let task_id = task.id.clone();
                    el.child(
                        Button::new("investigation-task", format!("#{}", task.number))
                            .quiet()
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(StrategyEvent::OpenTask(task_id.clone()))
                            })),
                    )
                })
                .when(deploy, |el| {
                    el.child(self.asks(
                        format!("deploy-{who}"),
                        "Assign agent…",
                        "Queue task",
                        Action::DeployInvestigator {
                            investigation_id: i.id.clone(),
                            participant: target.clone(),
                        },
                        cx,
                    ))
                })
                .when(may, |el| {
                    el.child(self.asks(id, "Excuse…", "Stop waiting", excuse, cx))
                })
        });
        let people: Vec<_> = people.collect();
        // Nothing of a sealed finding is ever sent here. If that changed by mistake, it still would not show.
        let findings: Vec<_> = i
            .findings
            .iter()
            .filter(|_| !hidden)
            .enumerate()
            .map(|(index, f)| self.finding(session, state, index, f, cx))
            .collect();
        let lead = |about: Option<About>| {
            let row = about.and_then(|about| self.leads(session, state, about, cx));
            row.into_iter().collect::<Vec<_>>()
        };
        let (_, line_of) = investigation_line(i);
        let word = line_of.trim_start_matches("Investigation · ").to_owned();
        let hint = if hidden && i.participants.len() > 1 {
            "Nobody sees it until everyone has submitted. Until then you can replace it."
        } else {
            "Everyone in the workspace can read it."
        };
        let submit = if sent {
            "Replace finding"
        } else {
            "Submit finding"
        };
        let closed = i.closed.as_ref().map(|mark| {
            let concluded = i.status == InvestigationStatus::Concluded;
            let label = if concluded { "Conclusion" } else { "Cancelled" };
            div()
                .child(section(label, ""))
                .child(self.remark(session, state, "closed", mark))
        });
        div()
            .child(self.head(
                None,
                i.title.clone(),
                format!("Investigation {}", i.number),
                word,
                cx,
            ))
            .child(
                div()
                    .mt(px(8.))
                    .child(person_at(session, state, &i.created_by, i.created_at)),
            )
            .child(self.prose("question", &i.question).mt(px(10.)))
            .when(asked || (runs && i.closed.is_none()), |el| {
                let submit = self.opens("submit", submit, FormKind::Finding, cx);
                let submit = if sent { submit } else { submit.primary() };
                let conclude = self.opens("conclude", "Conclude", FormKind::Conclude, cx);
                el.child(
                    actions_row()
                        .when(asked, |el| el.child(submit))
                        .when(compares, |el| el.child(conclude.primary()))
                        .when(runs, |el| {
                            el.child(self.opens("cancel-it", "Cancel", FormKind::Cancel, cx))
                        }),
                )
            })
            .children(self.form(FormKind::Finding, Some(hint.into()), cx))
            .children(self.form(FormKind::Conclude, None, cx))
            .children(self.form(
                FormKind::Cancel,
                hidden.then(|| "This deletes the private findings.".into()),
                cx,
            ))
            .children(closed)
            .children(group("Findings", findings))
            .child(section(
                "Participants",
                format!("{} of {} in", i.submitted.len(), i.participants.len()),
            ))
            .children(people)
            .children(group(
                "Discovery",
                lead(i.discovery_id.clone().map(About::Discovery)),
            ))
            .children(group(
                "Objective",
                lead(i.objective_id.clone().map(About::Objective)),
            ))
            .children(self.remarks(session, state, &i.remarks, !hidden, cx))
    }

    fn finding(
        &self,
        session: &Session,
        state: &State,
        index: usize,
        f: &Finding,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let text = &f.content;
        let id = format!("finding-{index}");
        line().id(SharedString::from(id.clone())).child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(6.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(person_at(session, state, &f.by, f.at))
                        .child(quiet(format!("{} confidence", level(text.confidence))).flex_none()),
                )
                .child(self.prose(&id, &text.conclusion).text_color(color::TEXT))
                .when(!text.detail.is_empty(), |el| {
                    el.child(self.prose(&format!("{id}-detail"), &text.detail))
                })
                .when(!text.uncertainty.is_empty(), |el| {
                    el.child(quiet(format!("Uncertain: {}", text.uncertainty)))
                })
                .children(
                    text.evidence
                        .iter()
                        .enumerate()
                        .map(|(i, e)| self.evidence(state, e, i, cx)),
                ),
        )
    }

    // ------------------------------------------------------------ parts

    fn head(
        &self,
        mark: Option<Status>,
        title: String,
        name: String,
        word: String,
        cx: &Context<Self>,
    ) -> Div {
        let closes = self.shows_graph();
        let line = [name, word]
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>();
        div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(28.))
                    .children(mark.map(|mark| status("standing", mark)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .type_label()
                            .text_color(color::MUTED)
                            .child(line.join(" · ")),
                    )
                    .when(closes, |el| {
                        el.child(
                            IconButton::new("close", Icon::Cross, "Close")
                                .plain()
                                .on_click(cx.listener(|this, _, window, cx| {
                                    window.focus(&this.focus, cx);
                                    this.form = None;
                                    this.select(None, cx);
                                })),
                        )
                    }),
            )
            .child(
                div()
                    .id("title")
                    .role(Aria::Heading)
                    .aria_label(title.clone())
                    .mt(px(2.))
                    .type_title()
                    .child(title),
            )
    }

    /// Markdown that somebody wrote. It is parsed once for as long as the document is open.
    fn prose(&self, id: &str, text: &str) -> Stateful<Div> {
        let mut texts = self.texts.borrow_mut();
        if !texts.contains_key(text) {
            texts.insert(text.to_owned(), Reader::parse(text));
        }
        div()
            .id(SharedString::from(format!("text-{id}")))
            .w_full()
            .min_w_0()
            .text_color(color::MUTED)
            .child(texts[text].render())
    }

    /// Commits at once.
    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        action: Action,
        done: Option<&'static str>,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(id, label).on_click(cx.listener(move |this, _, window, cx| {
            // The button may be gone with the next frame, and the keys with it.
            window.focus(&this.focus, cx);
            this.act(action.clone(), done, cx);
        }))
    }

    /// Asks once more, in its own place, and says what the second click does.
    fn asks(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        sure: impl Into<SharedString>,
        action: Action,
        cx: &Context<Self>,
    ) -> Button {
        let id = id.into();
        let asked = self.asked.as_ref() == Some(&id);
        let label = if asked { sure.into() } else { label.into() };
        let button = Button::new(gpui::ElementId::from(id.clone()), label);
        let button = if asked {
            button.primary()
        } else {
            button.quiet().text()
        };
        button.on_click(cx.listener(move |this, _, window, cx| {
            if asked {
                window.focus(&this.focus, cx);
                this.act(action.clone(), None, cx);
            } else {
                this.asked = Some(id.clone());
                cx.notify();
            }
        }))
    }

    /// Opens a form in the document.
    fn opens(
        &self,
        id: &'static str,
        label: &'static str,
        kind: FormKind,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(id, label)
            .quiet()
            .on_click(cx.listener(move |this, _, window, cx| this.begin(kind, window, cx)))
    }

    /// Another record, as a row that leads there.
    fn leads(
        &self,
        session: &Session,
        state: &State,
        about: About,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let entry = self.entry(session, state, &about)?;
        let label = format!("{} {}. {}", entry.name, entry.title, entry.second);
        let second = format!("{} · {}", entry.name, entry.second);
        Some(
            pressable(format!("lead-{}", about.id()), label)
                .child(mark_slot(entry.mark))
                .child(two_lines(entry.title, second, entry.closed))
                .on_click(cx.listener(move |this, _, window, cx| {
                    window.focus(&this.focus, cx);
                    this.go(about.clone(), cx);
                })),
        )
    }

    fn evidence_list(
        &self,
        state: &State,
        label: &'static str,
        evidence: &[Evidence],
        cx: &Context<Self>,
    ) -> Option<Div> {
        let rows = evidence.iter().enumerate();
        let rows = rows.map(|(i, e)| self.evidence(state, e, i, cx));
        (!evidence.is_empty()).then(|| div().child(section(label, "")).children(rows))
    }

    /// What was seen, and where others can see it.
    fn evidence(&self, state: &State, e: &Evidence, index: usize, cx: &Context<Self>) -> Div {
        let source = e.source.as_ref().map(|source| {
            let name = SharedString::from(source_name(state, source));
            let source = source.clone();
            div()
                .id(("source", index))
                .role(Aria::Link)
                .aria_label(name.clone())
                .tab_stop(true)
                .focusable()
                .rounded(px(3.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(|s| s.border_color(color::ACTION))
                .cursor_pointer()
                .max_w_full()
                .truncate()
                .type_label()
                .text_color(color::LINK)
                .underline()
                .when(matches!(source, Source::Url(_)), |el| {
                    el.tooltip(tooltip(name.clone()))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.follow(&source, cx)))
                .child(name)
        });
        div()
            .w_full()
            .min_w_0()
            .py(px(3.))
            .flex()
            .flex_col()
            .items_start()
            .child(
                div()
                    .w_full()
                    .text_color(color::MUTED)
                    .child(e.summary.clone()),
            )
            .children(source)
    }

    fn follow(&mut self, source: &Source, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let task = match source {
            Source::Discovery(id) => return self.go(About::Discovery(id.clone()), cx),
            Source::Investigation(id) => return self.go(About::Investigation(id.clone()), cx),
            // The same check as for links in any text: only the web, and never by itself.
            Source::Url(url) => return reader::activate(url, cx),
            Source::Task(id) => Some(id.clone()),
            Source::Submission(id) => state.submissions.get(id).map(|s| s.task_id.clone()),
            Source::Comment(id) => state.comments.get(id).map(|c| c.task_id.clone()),
        };
        if let Some(id) = task {
            cx.emit(StrategyEvent::OpenTask(id));
        }
    }

    fn remarks(
        &self,
        session: &Session,
        state: &State,
        remarks: &[Mark],
        may: bool,
        cx: &Context<Self>,
    ) -> Option<Div> {
        let writing = self.is_writing(FormKind::Remark);
        (may || !remarks.is_empty()).then(|| {
            div()
                .child(section("Discussion", ""))
                .children(remarks.iter().enumerate().map(|(index, mark)| {
                    self.remark(session, state, &format!("remark-{index}"), mark)
                }))
                .children(self.form(FormKind::Remark, None, cx))
                .when(may && !writing, |el| {
                    let comment = self.opens("remark", "Comment", FormKind::Remark, cx);
                    el.child(div().flex().mt(px(6.)).child(comment))
                })
        })
    }

    fn remark(&self, session: &Session, state: &State, id: &str, mark: &Mark) -> Div {
        div()
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(person_at(session, state, &mark.by, mark.at))
            .child(self.prose(id, &mark.note).text_color(color::TEXT))
    }
}

/// A flat line with a hairline above it, like a setting.
fn line() -> Div {
    div()
        .w_full()
        .min_w_0()
        .min_h(px(40.))
        .py(px(9.))
        .flex()
        .items_start()
        .gap(px(10.))
        .border_t_1()
        .border_color(color::FRAME)
}

/// A button at the end of a [`line`], level with its first row of text.
fn aside(button: Button) -> Div {
    div().flex_none().mt(px(-4.)).child(button)
}

/// A line that leads somewhere. The highlight reaches past the text, so that the text stays in the column.
fn pressable(id: String, label: String) -> Stateful<Div> {
    div()
        .id(SharedString::from(id))
        .role(Aria::Button)
        .aria_label(label)
        .tab_stop(true)
        .focusable()
        .mx(px(-8.))
        .px(px(7.))
        .min_h(px(44.))
        .flex()
        .items_center()
        .gap(px(10.))
        .rounded(RADIUS)
        .border_1()
        .border_color(gpui::transparent_black())
        .focus_visible(|s: StyleRefinement| s.border_color(color::ACTION))
        .hover(|s| s.bg(color::HOVER))
}

fn mark_slot(mark: impl IntoElement) -> Div {
    div()
        .w(px(16.))
        .flex_none()
        .flex()
        .justify_center()
        .child(mark)
}

fn two_lines(title: String, second: String, closed: bool) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .truncate()
                .text_color(if closed { color::MUTED } else { color::TEXT })
                .child(title),
        )
        .child(
            div()
                .truncate()
                .type_label()
                .text_color(color::FAINT)
                .child(second),
        )
}

fn section(label: &'static str, count: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .mt(px(22.))
        .mb(px(6.))
        .child(
            div()
                .id(label)
                .role(Aria::Heading)
                .aria_label(label)
                .font_weight(FontWeight::SEMIBOLD)
                .child(label),
        )
        .child(
            div()
                .type_label()
                .text_color(color::FAINT)
                .child(count.into()),
        )
}

fn group<E: IntoElement>(label: &'static str, rows: Vec<E>) -> Option<Div> {
    (!rows.is_empty()).then(|| div().child(section(label, "")).children(rows))
}

fn quiet(text: impl Into<SharedString>) -> Div {
    div()
        .min_w_0()
        .type_label()
        .text_color(color::FAINT)
        .child(text.into())
}

fn facts(facts: &[String]) -> Div {
    div()
        .mt(px(8.))
        .text_color(color::MUTED)
        .child(facts.join(" · "))
}

fn actions_row() -> Div {
    div().mt(px(14.)).flex().flex_wrap().gap(px(6.))
}

fn person(session: &Session, face: Face, name: SharedString) -> Div {
    div()
        .flex()
        .items_center()
        .min_w_0()
        .gap(px(8.))
        .child(face.draw(session, SMALL))
        .child(div().min_w_0().truncate().child(name))
}

fn person_at(session: &Session, state: &State, actor: &Actor, at: i64) -> Div {
    person(session, Face::actor(actor), session.who(state, actor))
        .child(quiet(time::short(at)).flex_none())
}

fn member(state: &State, id: &str) -> SharedString {
    crate::session::member_name(state, id)
}

/// Who has to answer for a target in person, as in `Actor::principal_id`.
fn principal(target: &Target) -> &str {
    target.identity_id.as_ref().unwrap_or(&target.member_id)
}

pub(super) fn gate_words(state: &State, gate: &Gate) -> String {
    let board = &state.strategy;
    let objective = |id: &Id| {
        let o = board.objectives.get(id);
        o.map_or("an objective", |o| o.title.as_str())
    };
    match gate {
        Gate::WaitsFor(Node::Task(id)) => match state.tasks.get(id) {
            Some(task) => format!("After “{}”", task.title),
            None => "Waits for a task".into(),
        },
        Gate::WaitsFor(Node::Objective(id)) => format!("After “{}”", objective(id)),
        Gate::NotStarted(id) => format!("Waits until {} starts", objective(id)),
        Gate::Abandoned(id) => format!("{} was abandoned", objective(id)),
        Gate::Blocked { .. } => "Blocked".into(),
    }
}

fn source_name(state: &State, source: &Source) -> String {
    let board = &state.strategy;
    let task = |id: &Id| match state.tasks.get(id) {
        Some(task) => format!("#{} {}", task.number, task.title),
        None => "a missing task".into(),
    };
    match source {
        Source::Task(id) => task(id),
        Source::Submission(id) => match state.submissions.get(id) {
            Some(s) => format!("Revision {} of {}", s.version, task(&s.task_id)),
            None => "A revision".into(),
        },
        Source::Comment(id) => match state.comments.get(id) {
            Some(c) => format!("Comment on {}", task(&c.task_id)),
            None => "A comment".into(),
        },
        Source::Discovery(id) => match board.discoveries.get(id) {
            Some(d) => format!("F{} {}", d.number, d.title),
            None => "A discovery".into(),
        },
        Source::Investigation(id) => match board.investigations.get(id) {
            Some(i) => format!("I{} {}", i.number, i.title),
            None => "An investigation".into(),
        },
        Source::Url(url) => url.clone(),
    }
}
