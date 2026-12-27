//! Follow a single objective. The left end says what can start now, the
//! middle contains real work, and the right end opens the success criteria.
//! A task never stands in for the outcome, even after the last one is done.

use super::*;
use crate::lists::Request;
use crate::{detail, verbs::Case};
use war_core::Task as Work;

impl Strategy {
    pub(super) fn goal<'a>(&self, board: &'a Board) -> Option<&'a Objective> {
        self.selected[Tab::Objectives as usize]
            .as_ref()
            .and_then(|a| board.objectives.get(a.id()))
    }

    pub fn location(&self) -> (Option<Id>, Option<Id>) {
        let goal = self.selected[0].as_ref().map(|a| a.id().clone());
        let task = self
            .cursor
            .as_deref()
            .and_then(|k| k.strip_prefix("t/"))
            .map(str::to_owned);
        (goal, task)
    }

    /// Never prefill an objective that can't be edited by this person.
    pub fn editable_objective(&self, cx: &App) -> Option<Id> {
        let session = self.session.read(cx);
        let state = session.state();
        let goal = self.goal(&state.strategy)?;
        (!goal.status.is_closed() && is_steward(&state, goal, session.me()))
            .then(|| goal.id.clone())
    }

    pub fn show_step(&mut self, goal: Id, step: Option<Id>, cx: &mut Context<Self>) {
        if !self
            .session
            .read(cx)
            .state()
            .strategy
            .objectives
            .contains_key(&goal)
        {
            return;
        }
        self.return_to_tree(cx);
        self.select(Some(About::Objective(goal)), cx);
        if let Some(id) = step {
            let key = graph::key(&Node::Task(id));
            if self.plan.at(&key).is_some() {
                self.choose_step(key, cx);
            }
        }
    }

    pub fn create(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.is_none() {
            self.return_to_tree(cx);
        }
        self.begin(FormKind::NewObjective, window, cx);
    }

    pub fn return_to_tree(&mut self, cx: &mut Context<Self>) {
        self.listed = false;
        self.turn_to(Tab::Objectives, cx);
        self.dismiss_details(cx);
        self.reveal = true;
    }

    pub(super) fn show_details(&mut self, cx: &mut Context<Self>) {
        self.details = true;
        self.reveal = true;
        self.inside = false;
        self.asked = None;
        self.page.set_offset(Point::default());
        if let Some(goal) = self.selected[0].as_ref() {
            self.cursor = Some(graph::key(&Node::Objective(goal.id().clone())));
            self.follow = false;
        }
        cx.notify();
    }

    pub(super) fn dismiss_details(&mut self, cx: &mut Context<Self>) {
        self.form = None;
        self.asked = None;
        self.inside = false;
        self.details = false;
        cx.notify();
    }

    pub(super) fn choose_step(&mut self, key: Id, cx: &mut Context<Self>) {
        self.dismiss_details(cx);
        self.follow = key == graph::NOW;
        self.cursor = Some(key);
        self.reveal = true;
        if self.follow {
            self.sync(cx);
        } else {
            let session = self.session.read(cx);
            self.refresh_step_summary(session, &session.state());
            cx.notify();
        }
    }

    pub(super) fn refresh_step_summary(&mut self, session: &Session, state: &State) {
        self.step_summary = self
            .cursor
            .as_deref()
            .and_then(|key| key.strip_prefix("t/"))
            .and_then(|id| state.tasks.get(id))
            .map(|task| {
                detail::next_line(&Case {
                    session,
                    state,
                    task,
                    about: None,
                })
            });
    }

    pub(super) fn open_step(&mut self, cx: &mut Context<Self>) {
        let Some(key) = self.cursor.as_deref() else {
            return;
        };
        if let Some(id) = key.strip_prefix("t/") {
            cx.emit(StrategyEvent::OpenTask(id.to_owned()));
        } else if let Some(id) = key.strip_prefix("o/") {
            if self
                .goal(&self.session.read(cx).state().strategy)
                .is_some_and(|goal| goal.id == id)
            {
                self.show_details(cx);
            } else {
                self.select(Some(About::Objective(id.to_owned())), cx);
            }
        } else {
            self.show_details(cx);
        }
    }

    pub(super) fn parent(&self, cx: &App) -> Option<Id> {
        let state = self.session.read(cx).state();
        self.goal(&state.strategy)?.parent.clone()
    }

    pub(super) fn up_branch(&mut self, cx: &mut Context<Self>) {
        if let Some(parent) = self.parent(cx) {
            let child = self.selected[Tab::Objectives as usize]
                .as_ref()
                .map(|a| a.id().clone());
            self.select(Some(About::Objective(parent)), cx);
            if let Some(id) = child {
                let key = graph::key(&Node::Objective(id));
                if self.plan.at(&key).is_some() {
                    self.choose_step(key, cx);
                }
            }
        }
    }

    /// Pick the most useful branch on entry. Do not steal selection from
    /// someone who is inspecting a branch when another task changes.
    pub(super) fn next_step(&self, session: &Session, state: &State) -> Option<Id> {
        let board = &state.strategy;
        let goal = self.goal(board)?;
        let g = graph::key(&Node::Objective(goal.id.clone()));
        if goal.status != ObjectiveStatus::Active {
            return Some(g);
        }
        let now = session.now();
        let progress = &self.standing.get(&goal.id)?.progress;
        let ready: HashSet<_> = progress.ready.iter().collect();
        let best = self
            .plan
            .nodes
            .iter()
            .filter_map(|(key, _)| {
                if let Some(id) = key.strip_prefix("o/") {
                    if id == goal.id {
                        return None;
                    }
                    let o = board.objectives.get(id)?;
                    let rank = match self.standing.get(id)?.stage {
                        Stage::Ready => 1,
                        Stage::Active => 3,
                        Stage::Proposed | Stage::Blocked => 4,
                        Stage::Locked => 5,
                        Stage::Done | Stage::Abandoned => return None,
                    };
                    return Some((
                        (
                            rank,
                            std::cmp::Reverse(war_core::Priority::Normal),
                            i64::from(o.number),
                        ),
                        key,
                    ));
                }
                let id = key.strip_prefix("t/")?;
                let t = state.tasks.get(id)?;
                let status = t.status_at(now);
                if status.is_closed() {
                    return None;
                }
                let personal = self.requests.get(id).copied();
                let rank = match status {
                    _ if matches!(
                        personal,
                        Some(Request::Answer | Request::Review | Request::Check)
                    ) =>
                    {
                        0
                    }
                    _ if t.is_blocked() => 4,
                    _ if personal.is_some() && ready.contains(&t.id) => 1,
                    TaskStatus::Open if ready.contains(&t.id) => 2,
                    TaskStatus::InProgress | TaskStatus::InReview => 3,
                    _ => 5,
                };
                Some(((rank, std::cmp::Reverse(t.priority), t.number), key))
            })
            .min_by_key(|(rank, _)| *rank);
        Some(best.map_or(g, |(_, id)| id.clone()))
    }

    pub(super) fn fulfilled(&self, key: &str, state: &State) -> bool {
        if key == graph::NOW {
            return false;
        }
        if let Some(id) = key.strip_prefix("t/") {
            return state
                .tasks
                .get(id)
                .is_some_and(|t| t.status == TaskStatus::Done);
        }
        key.strip_prefix("o/")
            .and_then(|id| self.standing.get(id))
            .is_some_and(|s| s.stage == Stage::Done)
    }

    pub(super) fn add_task(&self, after: Option<Id>, cx: &mut Context<Self>) {
        if let Some(objective_id) = self.editable_objective(cx) {
            cx.emit(StrategyEvent::NewTask {
                objective_id,
                after,
            });
        }
    }

    fn switch_objective(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let mut goals: Vec<_> = state.strategy.objectives.values().collect();
        goals.sort_by_key(|o| (o.status.is_closed(), std::cmp::Reverse(o.updated_at)));
        let mut items: Vec<_> = goals
            .into_iter()
            .map(|goal| {
                let (weak, id) = (cx.weak_entity(), goal.id.clone());
                let active = self.goal(&state.strategy).is_some_and(|o| o.id == id);
                Item::new(goal.title.clone(), move |_, cx| {
                    weak.update(cx, |s, cx| s.show_step(id.clone(), None, cx))
                        .ok();
                })
                .detail(self.state_line(&state, goal).1)
                .checked(active)
            })
            .collect();
        let weak = cx.weak_entity();
        items.push(
            Item::new("New objective", move |window, cx| {
                weak.update(cx, |s, cx| s.create(window, cx)).ok();
            })
            .key("⇧N"),
        );
        self.pick("Find an objective", items, window, cx);
    }

    /// Link existing, ungrouped work without rewriting ownership, history,
    /// or dependencies. Already planned tasks can be moved from their own menu.
    fn add_existing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(goal) = self.editable_objective(cx) else {
            return;
        };
        let session = self.session.read(cx);
        let state = session.state();
        let mut tasks: Vec<_> = state
            .tasks
            .values()
            .filter(|task| {
                task.status != TaskStatus::Cancelled
                    && state
                        .strategy
                        .plans
                        .get(&task.id)
                        .is_none_or(|p| p.objective_id.is_none())
            })
            .collect();
        tasks.sort_by_key(|t| (t.status.is_closed(), std::cmp::Reverse(t.updated_at)));
        let items = tasks
            .into_iter()
            .map(|task| {
                let plan = state.strategy.plans.get(&task.id);
                let action = Action::LinkTask {
                    task_id: task.id.clone(),
                    objective_id: Some(goal.clone()),
                    optional: false,
                    role: plan.map_or_else(String::new, |p| p.role.clone()),
                };
                let weak = cx.weak_entity();
                Item::new(task.title.clone(), move |_, cx| {
                    weak.update(cx, |s, cx| s.act(action.clone(), Some("Task added."), cx))
                        .ok();
                })
                .detail(format!(
                    "#{} · {}",
                    task.number,
                    crate::session::status_word(task.status_at(session.now()))
                ))
            })
            .collect();
        self.pick("Add an existing task", items, window, cx);
    }

    fn more(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.session.read(cx).state();
        let board = &state.strategy;
        let mut items = Vec::new();
        if let Some(goal) = self.goal(board) {
            if self.editable_objective(cx).is_some() {
                let weak = cx.weak_entity();
                items.push(Item::new("Add an existing task", move |window, cx| {
                    weak.update(cx, |s, cx| s.add_existing(window, cx)).ok();
                }));
                let weak = cx.weak_entity();
                if let Some(task) = self
                    .cursor
                    .as_deref()
                    .and_then(|k| k.strip_prefix("t/"))
                    .and_then(|id| state.tasks.get(id))
                    .filter(|t| !t.status.is_closed())
                {
                    let (weak, id) = (cx.weak_entity(), task.id.clone());
                    items.push(
                        Item::new("Edit prerequisites…", move |_, cx| {
                            weak.update(cx, |_, cx| {
                                cx.emit(StrategyEvent::Prerequisites(id.clone()))
                            })
                            .ok();
                        })
                        .detail(format!("#{} · {}", task.number, task.title)),
                    );
                }
                items.push(
                    Item::new("Add a branch", move |window, cx| {
                        weak.update(cx, |s, cx| s.begin_branch(window, cx)).ok();
                    })
                    .detail("Another goal within this one"),
                );
            }
            let (weak, id) = (cx.weak_entity(), goal.id.clone());
            items.push(
                Item::new("View tasks", move |_, cx| {
                    weak.update(cx, |_, cx| cx.emit(StrategyEvent::Tasks(id.clone())))
                        .ok();
                })
                .detail(goal.title.clone()),
            );
        }
        let weak = cx.weak_entity();
        let list = !self.listed;
        items.push(Item::new(
            if list {
                "List all objectives"
            } else {
                "Show task tree"
            },
            move |_, cx| {
                weak.update(cx, |s, cx| {
                    s.return_to_tree(cx);
                    s.listed = list;
                    s.select(s.about().cloned(), cx);
                })
                .ok();
            },
        ));
        for (tab, label) in [
            (Tab::Intelligence, "All findings"),
            (Tab::Decisions, "All decisions"),
        ] {
            let weak = cx.weak_entity();
            let count = self.waiting[tab as usize];
            let item = Item::new(label, move |_, cx| {
                weak.update(cx, |s, cx| s.turn_to(tab, cx)).ok();
            });
            items.push(if count > 0 {
                item.detail(format!("{count} need you"))
            } else {
                item
            });
        }
        self.pick("Objective actions", items, window, cx);
    }

    pub(super) fn bar(&self, state: &State, cx: &Context<Self>) -> Div {
        let bar = div()
            .layout_probe("strategy-bar")
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(58.))
            .pl(px(22.))
            .pr(px(24.))
            .gap(px(8.));
        if !self.shows_graph() {
            let title = match self.tab {
                Tab::Intelligence => "Findings",
                Tab::Decisions => "Decisions",
                Tab::Objectives => "All objectives",
            };
            return bar
                .child(
                    IconButton::new("back-to-goal", Icon::ArrowLeft, "Back to objective").on_click(
                        cx.listener(|this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.return_to_tree(cx);
                        }),
                    ),
                )
                .child(div().type_title().child(title).flex_1())
                .when(self.tab == Tab::Objectives, |el| {
                    el.child(Button::new("tree", "Show task tree").on_click(cx.listener(
                        |this, _, window, cx| {
                            window.focus(&this.focus, cx);
                            this.return_to_tree(cx);
                        },
                    )))
                });
        }
        let Some(goal) = self.goal(&state.strategy) else {
            return div().flex_none();
        };
        let title = div()
            .id("switch-objective")
            .role(gpui::Role::Button)
            .aria_label(format!("Switch objective. {}", goal.title))
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(10.))
            .rounded(RADIUS)
            .h(px(36.))
            .px(px(8.))
            .border_1()
            .border_color(gpui::transparent_black())
            .cursor_pointer()
            .focusable()
            .tab_stop(true)
            .hover(|s| s.bg(color::HOVER))
            .focus_visible(|s| s.border_color(color::ACTION))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .type_title()
                    .child(goal.title.clone()),
            )
            .child(icon(Icon::ChevronDown, color::MUTED))
            .on_click(cx.listener(|this, _, window, cx| this.switch_objective(window, cx)));
        let goal_id = goal.id.clone();
        let viewers = self
            .watching
            .iter()
            .filter(|(id, _)| *id == goal_id)
            .take(3)
            .enumerate()
            .map(|(i, (_, actor))| {
                let session = self.session.read(cx);
                let name = session.who(state, actor);
                div()
                    .id(("viewing", i))
                    .flex_none()
                    .child(Face::actor(actor).draw(session, 20.))
                    .tooltip(tooltip(format!("{name} is looking at this objective")))
            });
        let editable = self.editable_objective(cx).is_some();
        let show_add = editable && !self.details && self.plan.nodes.len() > 2;
        let decision = state
            .strategy
            .decisions
            .values()
            .filter(|d| d.objective_ids.contains(&goal.id) && d.status == DecisionStatus::Open)
            .find(|d| {
                let me = &self.session.read(cx).me().member_id;
                d.parties.contains(me) && !d.responded.contains(me)
            })
            .map(|d| d.id.clone());
        bar.when_some(
            goal.parent
                .as_ref()
                .and_then(|id| state.strategy.objectives.get(id)),
            |el, parent| {
                el.child(
                    IconButton::new(
                        "up-branch",
                        Icon::ArrowLeft,
                        format!("Back to {}", parent.title),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.up_branch(cx);
                    })),
                )
            },
        )
        .child(title)
        .child(
            IconButton::new("create-objective", Icon::Plus, "New objective")
                .plain()
                .on_click(cx.listener(|this, _, window, cx| this.create(window, cx))),
        )
        .children(viewers)
        .child(div().flex_1())
        .when_some(decision, |el, id| {
            el.child(
                Button::new("choice", "Vote needed")
                    .danger()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.go(About::Decision(id.clone()), cx);
                    })),
            )
        })
        .child(
            Button::new(
                "details",
                if self.details {
                    "Hide details"
                } else {
                    "Details"
                },
            )
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus, cx);
                if this.details {
                    this.dismiss_details(cx)
                } else {
                    this.show_details(cx)
                }
            })),
        )
        .when(show_add, |el| {
            el.child(
                Button::new("new-step", "Add task")
                    .on_click(cx.listener(|this, _, _, cx| this.add_task(None, cx))),
            )
        })
        .child(
            IconButton::new("goal-actions", Icon::MoreHorizontal, "Objective actions")
                .on_click(cx.listener(|this, _, window, cx| this.more(window, cx))),
        )
    }

    fn task_symbol(&self, session: &Session, state: &State, task: &Work) -> Symbol {
        let now = session.now();
        let status = task.status_at(now);
        let need = self.requests.get(&task.id).copied();
        let gate = || {
            strategy::gates(&state.strategy, &Node::Task(task.id.clone()), &|id| {
                state.tasks.get(id).map(|t| t.status_at(now))
            })
            .into_iter()
            .next()
        };
        let (tint, caption) = match status {
            TaskStatus::Done => (color::SUCCESS, "Done".to_owned()),
            TaskStatus::Cancelled => (color::FAINT, "Cancelled".into()),
            _ if let Some(ask @ (Request::Answer | Request::Review | Request::Check)) = need => {
                (color::ACTION, ask.label().into())
            }
            _ if task.is_blocked() => (color::ACTION, "Blocked".into()),
            TaskStatus::InReview => (color::REVIEW, "In review".into()),
            TaskStatus::InProgress => (color::LINK, "In progress".into()),
            TaskStatus::Open if let Some(g) = gate() => match g {
                Gate::Blocked { .. } => (color::ACTION, "Blocked".into()),
                Gate::WaitsFor(Node::Task(id)) if let Some(t) = state.tasks.get(&id) => {
                    (color::FAINT, format!("After #{}", t.number))
                }
                _ => (color::FAINT, "Waiting".into()),
            },
            TaskStatus::Open => (color::TEXT, need.map_or("Ready", Request::label).into()),
        };
        let optional = state
            .strategy
            .plans
            .get(&task.id)
            .is_some_and(|p| p.optional);
        let caption = if optional {
            format!("{caption} · Optional")
        } else {
            caption
        };
        Symbol {
            title: task.title.clone(),
            caption,
            tint,
        }
    }

    pub(super) fn step_node(
        &self,
        session: &Session,
        state: &State,
        goal: &Objective,
        key: &Id,
        cx: &Context<Self>,
    ) -> Option<Stateful<Div>> {
        let chosen = self.cursor.as_ref() == Some(key);
        let start = key == graph::NOW;
        let head = key.strip_prefix("o/");
        let end = head == Some(goal.id.as_str());
        let here = &self.standing[&goal.id];
        let symbol = if start {
            let caption = match here.stage {
                Stage::Proposed => "Not started".to_owned(),
                Stage::Blocked => "Blocked".into(),
                Stage::Locked => "Waiting".into(),
                Stage::Ready => "Ready to finish".into(),
                Stage::Done => "Reached".into(),
                Stage::Abandoned => "Stopped".into(),
                Stage::Active => match here.progress.ready.len() {
                    0 if self.plan.nodes.len() == 2 => "Add a task".into(),
                    0 if here.progress.tasks_done < here.progress.tasks => "In progress".into(),
                    0 if self.plan.nodes.iter().any(|(key, _)| {
                        key.strip_prefix("o/").is_some_and(|id| {
                            id != goal.id
                                && self
                                    .standing
                                    .get(id)
                                    .is_some_and(|s| s.stage == Stage::Active)
                        })
                    }) =>
                    {
                        "In progress".into()
                    }
                    0 => "Check results".into(),
                    n => format!("{n} ready"),
                },
            };
            Symbol {
                title: "Now".into(),
                caption,
                tint: color::TEXT,
            }
        } else if let Some(id) = head {
            let objective = state.strategy.objectives.get(id)?;
            let stage = self.standing[id].stage;
            let tint = match stage {
                Stage::Done => color::SUCCESS,
                Stage::Abandoned => color::FAINT,
                Stage::Ready => color::REVIEW,
                Stage::Proposed => color::ACTION,
                Stage::Locked => color::FAINT,
                Stage::Blocked => color::ACTION,
                Stage::Active if end => color::TEXT,
                Stage::Active => color::LINK,
            };
            let caption = if end {
                match stage {
                    Stage::Active => format!(
                        "Goal · {} of {} met",
                        here.progress.criteria_met, here.progress.criteria
                    ),
                    Stage::Ready => "Confirm outcome".into(),
                    _ => format!("Goal · {}", stage.word()),
                }
            } else {
                stage.word().to_owned()
            };
            Symbol {
                title: objective.title.clone(),
                caption,
                tint,
            }
        } else {
            let id = key.strip_prefix("t/")?;
            match state.tasks.get(id) {
                Some(task) => self.task_symbol(session, state, task),
                None => Symbol {
                    title: "Unavailable task".into(),
                    caption: "Waiting for sync".into(),
                    tint: color::FAINT,
                },
            }
        };
        let Symbol {
            tint,
            title,
            caption,
        } = symbol;
        let label = format!("{title} · {caption}");
        let hover_key = key.clone();
        let target = key.clone();
        let hovered = self.hovered.as_ref() == Some(key);
        let lit = hovered || chosen;
        let ink = if tint == color::FAINT && !lit {
            color::MUTED
        } else {
            color::TEXT
        };
        let accent = if tint == color::FAINT {
            color::MUTED
        } else {
            tint
        };
        let live = head.is_some_and(|id| self.finished.contains(id));
        // Let the edge respond to the pointer without shifting the box or
        // moving the ends of the paths. Selection stays stronger than hover.
        let emphasis = match (chosen, hovered) {
            (true, true) => 1.,
            (true, false) => 0.8,
            (false, true) => 0.36,
            _ => 0.,
        };
        let frame = div()
            .absolute()
            .inset_0()
            .rounded(px(10.))
            .border_1()
            .with_spring("frame", war_motion::snap(emphasis), move |el, strength| {
                let edge = war_motion::mix(color::TEXT, accent, (strength - 0.36) / 0.44);
                el.bg(war_motion::mix(
                    color::PANEL,
                    color::CONTROL,
                    0.32 + strength * 0.68,
                ))
                .border_color(edge.opacity(0.11 + strength * 0.65))
            });
        let node = div()
            .id(SharedString::from(format!("node-{key}")))
            .role(gpui::Role::Button)
            .aria_label(label)
            .aria_selected(chosen)
            .absolute()
            .h(NODE.height)
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(4.))
            .px(px(10.))
            .cursor_pointer()
            .child(frame)
            .child(
                div()
                    .w_full()
                    .text_center()
                    .type_body()
                    .line_height(px(18.))
                    .line_clamp(2)
                    .overflow_hidden()
                    .font_weight(if end || start {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::MEDIUM
                    })
                    .text_color(ink)
                    .child(title),
            )
            .child(
                div()
                    .relative()
                    .max_w_full()
                    .type_label()
                    .truncate()
                    .text_color(if tint == color::TEXT {
                        color::MUTED
                    } else {
                        accent
                    })
                    .child(caption)
                    .when(live, |el| {
                        el.child(sweep(
                            SharedString::from(format!("finish-{key}")),
                            color::SUCCESS,
                        ))
                    }),
            )
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                if *over {
                    this.hovered = Some(hover_key.clone());
                } else if this.hovered.as_ref() == Some(&hover_key) {
                    this.hovered = None;
                } else {
                    return;
                }
                cx.notify();
            }))
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.drag = None;
                if was_dragged(event) {
                    return;
                }
                window.focus(&this.focus, cx);
                let inspect = this.cursor.as_ref() == Some(&target) || target.starts_with("o/");
                this.choose_step(target.clone(), cx);
                if inspect && !start {
                    this.open_step(cx)
                }
            }));
        Some(node)
    }

    /// One explanation and the available actions for the focused step. The same
    /// next-step calculation drives the full task document.
    pub(super) fn step_bar(&self, state: &State, cx: &Context<Self>) -> Option<Div> {
        let session = self.session.read(cx);
        let goal = self.goal(&state.strategy)?;
        let key = self.cursor.as_deref()?;
        let editable = self.editable_objective(cx).is_some();
        let summary = |title: String, subtitle: String, mine: bool| {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(3.))
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(
                    div()
                        .truncate()
                        .type_label()
                        .text_color(if mine { color::ACTION } else { color::MUTED })
                        .child(subtitle),
                )
        };
        let bar = div()
            .layout_probe("focused-step")
            .w_full()
            .min_w_0()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .pl(px(30.))
            .pr(px(24.))
            .pb(px(22.))
            .pt(px(12.));
        if let Some(id) = key.strip_prefix("t/") {
            let task = state.tasks.get(id)?;
            let (mine, description) = self.step_summary.clone()?;
            let subject = format!("#{}  {}", task.number, task.title);
            let id = task.id.clone();
            let available = task.status_at(session.now()) == TaskStatus::Open
                && self.standing[&goal.id].progress.ready.contains(&task.id)
                && session.me().is_human();
            let attach = editable
                && task.status != TaskStatus::Cancelled
                && state
                    .strategy
                    .plans
                    .get(&id)
                    .and_then(|p| p.objective_id.as_ref())
                    == Some(&goal.id);
            let assign_id = id.clone();
            let buttons = bar
                .child(summary(subject, description, mine))
                .when(attach, |el| {
                    el.child(
                        Button::new("successor", "Add next task")
                            .aria_label(format!("Add a task that waits for {}", task.title))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.add_task(Some(id.clone()), cx)
                            })),
                    )
                })
                .when(available, |el| {
                    el.child(
                        Button::new("delegate", "Assign agent").on_click(cx.listener(
                            move |_, _, _, cx| cx.emit(StrategyEvent::Deploy(assign_id.clone())),
                        )),
                    )
                })
                .child(
                    Button::new("open-step", "Open task")
                        .primary()
                        .on_click(cx.listener(|this, _, _, cx| this.open_step(cx))),
                );
            return Some(buttons);
        }
        let id = key.strip_prefix("o/")?;
        let o = state.strategy.objectives.get(id)?;
        let standing = &self.standing[id];
        let empty =
            self.plan.nodes.len() == 2 && o.id == goal.id && standing.stage == Stage::Active;
        let unmet = o.criteria.iter().find(|c| c.met.is_none());
        let (title, sub) = if empty {
            (
                "What’s the first step?".to_owned(),
                unmet.map_or_else(|| o.outcome.clone(), |c| c.text.clone()),
            )
        } else {
            let description = match standing.stage {
                Stage::Ready => "All requirements met. Confirm the outcome.".to_owned(),
                Stage::Active if let Some(c) = unmet => format!("Still needed · {}", c.text),
                _ => self.state_line(state, o).1,
            };
            (o.title.clone(), description)
        };
        let available = empty
            && editable
            && state.tasks.values().any(|t| {
                t.status != TaskStatus::Cancelled
                    && state
                        .strategy
                        .plans
                        .get(&t.id)
                        .is_none_or(|p| p.objective_id.is_none())
            });
        Some(
            bar.child(summary(title, sub, standing.stage == Stage::Blocked))
                .when(available, |el| {
                    el.child(
                        Button::new("link-task", "Add existing").on_click(
                            cx.listener(|this, _, window, cx| this.add_existing(window, cx)),
                        ),
                    )
                })
                .when(empty && editable, |el| {
                    el.child(
                        Button::new("first-step", "Create task")
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.add_task(None, cx))),
                    )
                })
                .when(!empty || !editable, |el| {
                    el.child(
                        Button::new(
                            "open-goal",
                            if id != goal.id {
                                "Open branch"
                            } else {
                                match standing.stage {
                                    Stage::Proposed => "Review proposal",
                                    Stage::Ready => "Confirm outcome",
                                    Stage::Blocked => "See blocker",
                                    Stage::Locked => "See prerequisites",
                                    Stage::Active => "Check results",
                                    _ => "See outcome",
                                }
                            },
                        )
                        .primary()
                        .on_click(cx.listener(|this, _, _, cx| this.open_step(cx))),
                    )
                }),
        )
    }
}

struct Symbol {
    title: String,
    caption: String,
    tint: gpui::Rgba,
}
