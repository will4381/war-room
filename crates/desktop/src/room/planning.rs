//! Changes to a task's place in the tree. The task list and the graph open the
//! same picker. A dependency is independent of who owns the two tasks.
use super::*;
use war_core::{
    State,
    strategy::{Action, Node, TaskPlan},
};

fn change(
    title: String,
    detail: String,
    action: Action,
    done: &'static str,
    task: &Id,
    plan: Option<&TaskPlan>,
) -> Item {
    let task = task.clone();
    let expected = plan.map(|p| p.updated_at);
    Item::new(title, move |_, cx| {
        Session::global(cx).update(cx, |session, cx| {
            let state = session.state();
            // Don't restore an old responsibility or detach a different branch
            // if another participant changed the task while the menu was open.
            if state.strategy.plans.get(&task).map(|p| p.updated_at) != expected {
                session.set_notice(
                    Some(Notice::error("This task changed. Open the menu again.")),
                    cx,
                );
                return;
            }
            let command = Command::Strategy(Box::new(action.clone()));
            match session.check(&state, command) {
                Ok(command) => session.act(command, Some(Notice::info(done)), cx),
                Err(why) => session.set_notice(Some(Notice::error(why)), cx),
            }
        });
    })
    .detail(detail)
}

fn destinations(state: &State, id: &Id) -> Vec<Item> {
    let board = &state.strategy;
    let plan = board.plans.get(id);
    let current = plan.and_then(|p| p.objective_id.as_ref());
    let link = |objective_id, optional| Action::LinkTask {
        task_id: id.clone(),
        objective_id,
        optional,
        role: plan.map_or_else(String::new, |p| p.role.clone()),
    };
    let mut goals: Vec<_> = board
        .objectives
        .values()
        .filter(|o| !o.status.is_closed() && Some(&o.id) != current)
        .collect();
    goals.sort_by_key(|o| std::cmp::Reverse(o.updated_at));
    let mut items: Vec<_> = goals
        .into_iter()
        .map(|o| {
            change(
                o.title.clone(),
                format!("O{}", o.number),
                link(Some(o.id.clone()), plan.is_some_and(|p| p.optional)),
                "Objective updated.",
                id,
                plan,
            )
        })
        .collect();
    if let Some(goal) = current.and_then(|key| board.objectives.get(key)) {
        if !goal.status.is_closed() {
            let optional = !plan.is_some_and(|p| p.optional);
            items.push(change(
                if optional {
                    "Make optional"
                } else {
                    "Make required"
                }
                .into(),
                goal.title.clone(),
                link(Some(goal.id.clone()), optional),
                if optional {
                    "Task is optional."
                } else {
                    "Task is required."
                },
                id,
                plan,
            ));
        }
        items.push(change(
            "Remove from objective".into(),
            goal.title.clone(),
            link(None, false),
            "Task kept without an objective.",
            id,
            plan,
        ));
    }
    items
}

fn prerequisites(state: &State, id: &Id) -> Vec<Item> {
    let board = &state.strategy;
    let plan = board.plans.get(id);
    let here = plan.and_then(|p| p.objective_id.as_ref());
    let of = Node::Task(id.clone());
    let mut items = Vec::new();
    let mut linked = HashSet::new();
    for d in plan.into_iter().flat_map(|p| &p.depends_on) {
        let label = match &d.on {
            Node::Task(key) => {
                linked.insert(key);
                state
                    .tasks
                    .get(key)
                    .map(|t| format!("#{} · {}", t.number, t.title))
            }
            Node::Objective(key) => board.objectives.get(key).map(|o| o.title.clone()),
        };
        if let Some(label) = label {
            items.push(change(
                format!("Remove · {label}"),
                "Already linked".into(),
                Action::RemoveDependency {
                    of: of.clone(),
                    on: d.on.clone(),
                },
                "Prerequisite removed.",
                id,
                plan,
            ));
        }
    }
    let owner = |key: &Id| board.plans.get(key).and_then(|p| p.objective_id.as_ref());
    let mut choices: Vec<_> = state
        .tasks
        .values()
        .filter(|t| &t.id != id && t.status != TaskStatus::Cancelled && !linked.contains(&t.id))
        .collect();
    choices.sort_by_key(|t| {
        (
            owner(&t.id) != here,
            t.status.is_closed(),
            std::cmp::Reverse(t.updated_at),
        )
    });
    for task in choices {
        let detail = owner(&task.id)
            .and_then(|o| board.objectives.get(o))
            .map_or_else(
                || format!("#{}", task.number),
                |o| format!("#{} · {}", task.number, o.title),
            );
        items.push(change(
            task.title.clone(),
            detail,
            Action::AddDependency {
                of: of.clone(),
                on: Node::Task(task.id.clone()),
                optional: false,
            },
            "Prerequisite added.",
            id,
            plan,
        ));
    }
    items
}

impl Room {
    pub(super) fn edit_dependencies(
        &mut self,
        id: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = self.session.read(cx).state();
        let items = prerequisites(&state, id);
        if items.is_empty() {
            self.session.update(cx, |s, cx| {
                s.set_notice(
                    Some(Notice::info("Create another task to link it here.")),
                    cx,
                )
            });
            return;
        }
        self.open_palette("What does this task wait for?", items, false, window, cx);
    }

    pub(super) fn planning_items(case: &Case<'_>, cx: &Context<Self>) -> Vec<Item> {
        let mut items = Vec::new();
        let task = &case.task.id;
        let board = &case.state.strategy;
        let objective = board
            .plans
            .get(task)
            .and_then(|p| p.objective_id.as_ref())
            .and_then(|id| board.objectives.get(id));
        if let Some(goal) = objective {
            let (weak, id, step) = (cx.weak_entity(), goal.id.clone(), task.clone());
            items.push(
                Item::new("Show in tree", move |window, cx| {
                    weak.update(cx, |room, cx| {
                        room.last_objective = Some(id.clone());
                        room.last_step = Some(step.clone());
                        room.go_map(None, window, cx);
                    })
                    .ok();
                })
                .detail(goal.title.clone()),
            );
        }
        if objective.is_some() || board.objectives.values().any(|o| !o.status.is_closed()) {
            let (weak, id) = (cx.weak_entity(), task.clone());
            let menu = if objective.is_some() {
                "Change objective…"
            } else {
                "Add to objective…"
            };
            items.push(Item::new(menu, move |window, cx| {
                weak.update(cx, |room, cx| {
                    let state = room.session.read(cx).state();
                    room.open_palette(
                        "Choose an objective",
                        destinations(&state, &id),
                        false,
                        window,
                        cx,
                    );
                })
                .ok();
            }));
        }
        if !case.task.status.is_closed() {
            let (weak, id) = (cx.weak_entity(), task.clone());
            items.push(Item::new("Edit prerequisites…", move |window, cx| {
                weak.update(cx, |room, cx| room.edit_dependencies(&id, window, cx))
                    .ok();
            }));
        }
        items
    }
}
