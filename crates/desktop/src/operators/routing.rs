//! One person's own rules: which agent gets work that names only them, and how much their agents may use together.

use war_core::ops::{Budget, Group, OPERATORS_PER_ROUTE, Policy, Route, Rule};

use super::*;

const DAILY_RUNS: [i64; 9] = [5, 10, 20, 50, 100, 200, 300, 500, 1000];
const DAILY_HOURS: [i64; 9] = [1, 2, 4, 8, 12, 24, 48, 96, 192];

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Kind {
    Manual,
    HumanOnly,
    Fixed,
    Fallback,
    Pool,
}

const KINDS: [(Kind, &str); 5] = [
    (Kind::Manual, "By hand"),
    (Kind::Fixed, "One agent"),
    (Kind::Fallback, "In order"),
    (Kind::Pool, "Least busy"),
    (Kind::HumanOnly, "Never"),
];

/// Project, work type and category, as in `Rule::scope`.
type Scope = (Option<Id>, Option<String>, Option<Category>);

fn scope(rule: &Rule) -> Scope {
    let (project, work_type, category) = rule.scope();
    (project.cloned(), work_type.map(Into::into), category)
}

pub(super) struct RuleEdit {
    /// The rule that this replaces, or its place if there is none yet.
    was: Scope,
    fresh: bool,
    pub project: Option<Id>,
    /// Only a new rule can name one.
    work_type: Option<Entity<Input>>,
    pub category: Option<Category>,
    pub kind: Kind,
    /// In the order in which they were chosen.
    pub operators: Vec<Id>,
    repo: Option<String>,
    _kept: Arc<()>,
}

impl RuleEdit {
    fn scope(&self, cx: &App) -> Scope {
        let work_type = match &self.work_type {
            Some(input) => Some(input.read(cx).text().trim().to_lowercase()),
            None => self.was.1.clone(),
        };
        let work_type = work_type.filter(|t| !t.is_empty());
        (self.project.clone(), work_type, self.category)
    }

    #[cfg(all(test, feature = "demo"))]
    pub(super) fn type_input(&self) -> Entity<Input> {
        self.work_type.clone().unwrap()
    }
}

pub(super) struct GroupEdit {
    id: Option<Id>,
    pub name: Entity<Input>,
    operators: Vec<Id>,
    _kept: Arc<()>,
}

fn kind(route: &Route) -> Kind {
    match route {
        Route::Manual => Kind::Manual,
        Route::HumanOnly => Kind::HumanOnly,
        Route::Fixed { .. } => Kind::Fixed,
        Route::Fallback { .. } => Kind::Fallback,
        Route::Pool { .. } => Kind::Pool,
    }
}

fn route(kind: Kind, mut operators: Vec<Id>) -> Route {
    match kind {
        Kind::HumanOnly => Route::HumanOnly,
        // Without an agent, work stays with the person. The rules refuse an empty list.
        _ if operators.is_empty() => Route::Manual,
        Kind::Manual => Route::Manual,
        Kind::Fixed => Route::Fixed {
            operator: operators.swap_remove(0),
        },
        Kind::Fallback => Route::Fallback { operators },
        Kind::Pool => Route::Pool { operators },
    }
}

fn route_words(state: &State, route: &Route) -> String {
    let names = |list: &[Id], between: &str| {
        let names: Vec<_> = list.iter().map(|id| agent_label(state, id)).collect();
        names.join(between)
    };
    match route {
        Route::Manual => "Only when an agent is named".into(),
        Route::HumanOnly => "Never, even if an agent is named".into(),
        Route::Fixed { operator } => format!("Always {}", agent_label(state, operator)),
        Route::Fallback { operators } => names(operators, ", then "),
        Route::Pool { operators } => format!("Least busy of {}", names(operators, ", ")),
    }
}

fn scope_words(state: &State, (project, work_type, category): &Scope) -> String {
    let what = CATEGORIES.iter().find(|c| Some(c.0) == *category);
    let parts = [
        project.as_ref().map(|p| project_name(state, p)),
        work_type.as_ref().map(|t| format!("type {t}")),
        what.map(|c| c.1.to_string()),
    ];
    let words = parts.into_iter().flatten().collect::<Vec<_>>().join(", ");
    match words.is_empty() {
        true => "Everything else".into(),
        false => words,
    }
}

/// The same rules without agents that are gone. The server would refuse all of them because of one.
fn current(state: &State, policy: Option<&Policy>, now: Millis) -> Vec<Rule> {
    let rules = policy.map(|p| p.rules.clone()).unwrap_or_default();
    let here = |id: &Id| state.identities.get(id).is_some_and(|k| k.is_active(now));
    let renew = |rule: Rule| {
        let operators = rule.route.operators().iter().filter(|id| here(id)).cloned();
        Rule {
            route: route(kind(&rule.route), operators.collect()),
            ..rule
        }
    };
    rules.into_iter().map(renew).collect()
}

fn pick(operators: &mut Vec<Id>, id: &Id, only_one: bool) {
    match operators.iter().position(|o| o == id) {
        Some(at) => drop(operators.remove(at)),
        None if only_one => *operators = vec![id.clone()],
        None if operators.len() < OPERATORS_PER_ROUTE => operators.push(id.clone()),
        None => {}
    }
}

impl Operators {
    /// Active agents, by name. Only one's own can be in a route.
    fn agents<'a>(&self, state: &'a State, own: bool, cx: &App) -> Vec<&'a Identity> {
        let session = self.session.read(cx);
        let (me, now) = (&session.me().member_id, session.now());
        let mut agents: Vec<_> = state
            .identities
            .values()
            .filter(|key| key.kind == ActorKind::Agent && key.is_active(now))
            .filter(|key| !own || key.member_id == *me)
            .collect();
        agents.sort_by_cached_key(|key| (key.label.to_lowercase(), &key.public.id));
        agents
    }

    fn policy(
        &mut self,
        rules: Option<Vec<Rule>>,
        budget: Option<Budget>,
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.state(cx);
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let old = state.ops.policies.get(me);
        let action = Action::SetPolicy {
            rules: rules.unwrap_or_else(|| current(&state, old, session.now())),
            budget: budget.unwrap_or_else(|| state.ops.budget(me)),
        };
        self.edit(action, cx)
    }

    pub(super) fn save_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.rule else { return };
        let state = self.state(cx);
        let session = self.session.read(cx);
        let old = state.ops.policies.get(&session.me().member_id);
        let mut rules = current(&state, old, session.now());
        let to = edit.scope(cx);
        rules.retain(|r| {
            let at = scope(r);
            at != to && (edit.fresh || at != edit.was)
        });
        rules.push(Rule {
            project_id: to.0,
            work_type: to.1,
            category: to.2,
            route: route(edit.kind, edit.operators.clone()),
            repo: edit.repo.clone(),
        });
        if self.policy(Some(rules), None, cx) {
            self.rule = None;
            window.focus(&self.focus, cx);
        }
    }

    fn new_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hint = "Optional, exactly as on the task";
        let input = cx.new(|cx| Input::new(hint, window, cx).label("Work type"));
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => {}
            InputEvent::Escape => _ = this.leave(window, cx),
            InputEvent::Changed => cx.notify(),
        })
        .detach();
        self.rule = Some(RuleEdit {
            was: (None, None, None),
            fresh: true,
            project: None,
            work_type: Some(input),
            category: Some(Category::Work),
            kind: Kind::Fixed,
            operators: vec![],
            repo: None,
            _kept: self.session.read(cx).protect_form(),
        });
        self.asked = None;
        window.focus(&self.focus, cx);
    }

    fn drop_rule(&mut self, gone: &Scope, cx: &mut Context<Self>) {
        let state = self.state(cx);
        let session = self.session.read(cx);
        let old = state.ops.policies.get(&session.me().member_id);
        let mut rules = current(&state, old, session.now());
        rules.retain(|r| scope(r) != *gone);
        self.policy(Some(rules), None, cx);
    }

    // ------------------------------------------------------------ routing

    pub(super) fn routing(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        if !session.me().is_human() {
            return div();
        }
        let policy = state.ops.policies.get(me);
        let budget = state.ops.budget(me);
        let used = state.ops.usage_today(me, session.now());
        let help = "Who handles work assigned to you";
        let heading = self
            .heading("Your routing", help)
            .when(self.rule.is_none(), |el| {
                el.child(self.button(
                    "add-rule",
                    "Add rule",
                    |this, window, cx| this.new_rule(window, cx),
                    cx,
                ))
            });
        let rules = policy.map(|p| p.rules.as_slice()).unwrap_or_default();
        let find = |at: &Scope| rules.iter().find(|r| scope(r) == *at);
        // The three defaults always have a row. The rest only exists if somebody made it.
        let mut scopes: Vec<Scope> = CATEGORIES.map(|(c, _)| (None, None, Some(c))).into();
        if find(&(None, None, None)).is_some() {
            scopes.push((None, None, None));
        }
        let made = rules.iter().map(scope);
        let mut made: Vec<Scope> = made.filter(|s| s.0.is_some() || s.1.is_some()).collect();
        made.sort_by_cached_key(|scope| scope_words(state, scope).to_lowercase());
        scopes.extend(made);

        let hours = (budget.daily_ms / (60 * MINUTE), &DAILY_HOURS[..]);
        let (a, b, c) = (budget.clone(), budget.clone(), budget.clone());
        let adding = self.rule.as_ref().filter(|r| r.fresh);
        div()
            .child(heading)
            .children(adding.map(|edit| self.rule_rows(state, edit, cx)))
            .children(scopes.into_iter().map(|scope| {
                let editing = self.rule.as_ref().filter(|r| !r.fresh && r.was == scope);
                match editing {
                    Some(edit) => self.rule_rows(state, edit, cx),
                    None => {
                        let rule = find(&scope);
                        self.rule_row(state, scope, rule, rules, cx)
                    }
                }
            }))
            .child(
                line("Agents at once")
                    .layout_probe("budget-row")
                    .child(self.stepper(
                        "budget-concurrent",
                        "agents at once",
                        (budget.max_concurrent.into(), &CONCURRENT),
                        budget.max_concurrent.to_string(),
                        move |this, n, cx| {
                            let max_concurrent = n as u32;
                            this.policy(
                                None,
                                Some(Budget {
                                    max_concurrent,
                                    ..a.clone()
                                }),
                                cx,
                            );
                        },
                        cx,
                    )),
            )
            .child(line("Runs per day").child(self.stepper(
                "budget-runs",
                "runs a day",
                (budget.daily_runs.into(), &DAILY_RUNS),
                budget.daily_runs.to_string(),
                move |this, n, cx| {
                    let daily_runs = n as u32;
                    this.policy(
                        None,
                        Some(Budget {
                            daily_runs,
                            ..b.clone()
                        }),
                        cx,
                    );
                },
                cx,
            )))
            .child(line("Time per day").child(self.stepper(
                "budget-time",
                "hours a day",
                hours,
                span(budget.daily_ms),
                move |this, n, cx| {
                    let daily_ms = n * 60 * MINUTE;
                    this.policy(
                        None,
                        Some(Budget {
                            daily_ms,
                            ..c.clone()
                        }),
                        cx,
                    );
                },
                cx,
            )))
            .child(line("Used today").child(value(
                "used",
                format!(
                    "{} runs · {} · The day ends at midnight UTC",
                    used.runs,
                    span(used.ms)
                ),
            )))
    }

    fn rule_row(
        &self,
        state: &State,
        scope: Scope,
        rule: Option<&Rule>,
        rules: &[Rule],
        cx: &Context<Self>,
    ) -> Div {
        let name = scope_words(state, &scope);
        // Without a rule of its own, the general one decides.
        let general = || rules.iter().find(|r| r.scope() == (None, None, None));
        let shown = rule.or_else(general);
        let route = shown.map(|r| r.route.clone()).unwrap_or_default();
        let mut words = route_words(state, &route);
        if let Some(repo) = shown.and_then(|r| r.repo.as_ref()) {
            words = format!("{words} · Needs {repo}");
        }
        let edit = {
            let (scope, route) = (scope.clone(), route.clone());
            let repo = rule.and_then(|r| r.repo.clone());
            self.button(
                "change",
                "Change",
                move |this, window, cx| {
                    this.rule = Some(RuleEdit {
                        was: scope.clone(),
                        fresh: false,
                        project: scope.0.clone(),
                        work_type: None,
                        category: scope.2,
                        kind: kind(&route),
                        operators: route.operators().to_vec(),
                        repo: repo.clone(),
                        _kept: this.session.read(cx).protect_form(),
                    });
                    window.focus(&this.focus, cx);
                },
                cx,
            )
        };
        let custom = scope.0.is_some() || scope.1.is_some() || scope.2.is_none();
        let id = format!("drop-{name}-{scope:?}");
        let row = SharedString::from(format!("rule-{scope:?}"));
        // What somebody made has a longer name than the label column holds.
        let head = match custom {
            true => setting_row()
                .id(row)
                .role(gpui::Role::Group)
                .aria_label(name.clone())
                .child(value("scope", name.clone()).text_color(color::MUTED)),
            false => line_as(row, name.clone().into()),
        };
        div().child(
            head.child(value("route", words))
                .when(custom, |el| {
                    el.child(self.risky(
                        id,
                        "Remove",
                        "Remove rule",
                        move |this, _, cx| this.drop_rule(&scope, cx),
                        cx,
                    ))
                })
                .child(edit),
        )
    }

    fn rule_rows(&self, state: &State, edit: &RuleEdit, cx: &Context<Self>) -> Div {
        let change = |set: fn(&mut RuleEdit, &Id)| {
            move |this: &mut Self, id: Id, _: &mut Context<Self>| {
                if let Some(rule) = &mut this.rule {
                    set(rule, &id);
                }
            }
        };
        // Nobody else answers what a person was asked.
        let direct = edit.category == Some(Category::Question);
        let named = matches!(edit.kind, Kind::Fixed | Kind::Fallback | Kind::Pool);
        let kinds = KINDS
            .into_iter()
            .filter(|(k, _)| !direct || matches!(k, Kind::Manual | Kind::HumanOnly));
        let scope = edit.scope(cx);
        let missing = match () {
            _ if edit.fresh && scope.0.is_none() && scope.1.is_none() => {
                Some("Choose a project or name a type.")
            }
            _ if named && edit.operators.is_empty() => Some("Choose an agent."),
            _ => None,
        };
        let help = missing.unwrap_or(match edit.kind {
            Kind::Manual => "Runs only what names an agent.",
            Kind::HumanOnly => "Runs nothing, even if it names an agent.",
            Kind::Fixed => "Waits for this agent.",
            Kind::Fallback => "The first available, in this order.",
            Kind::Pool => "The available one with the least work.",
        });
        let title = match edit.fresh {
            true => "New rule".into(),
            false => scope_words(state, &scope),
        };
        let agents = self.agents(state, true, cx);
        let tabs = |id: &'static str| div().id(id).role(gpui::Role::TabList).flex().gap(px(4.));
        div()
            .child(
                line_as("rule-title", title.into()).child(tabs("kinds").children(kinds.map(
                    |(kind, name)| {
                        war_ui::text_tab(name, name, edit.kind == kind).on_click(cx.listener(
                            move |this, _, _, cx| {
                                if let Some(rule) = &mut this.rule {
                                    rule.kind = kind;
                                    if kind == Kind::Fixed {
                                        rule.operators.truncate(1);
                                    }
                                }
                                cx.notify();
                            },
                        ))
                    },
                ))),
            )
            .when(edit.fresh, |el| {
                let kinds = [
                    (None, "Everything"),
                    (Some(Category::Work), "Work"),
                    (Some(Category::Review), "Reviews"),
                ];
                el.child(line("Applies to").child(tabs("applies").children(kinds.map(
                    |(category, name)| {
                        war_ui::text_tab(name, name, edit.category == category).on_click(
                            cx.listener(move |this, _, _, cx| {
                                if let Some(rule) = &mut this.rule {
                                    rule.category = category;
                                }
                                cx.notify();
                            }),
                        )
                    },
                ))))
                .children(
                    edit.work_type.as_ref().map(|input| {
                        line("Work type").child(field().flex_1().child(input.clone()))
                    }),
                )
                .when(
                    state.projects.values().any(|p| p.archived_at.is_none()),
                    |el| {
                        el.child(options(
                            "Project",
                            self.projects(
                                state,
                                |id| edit.project.as_ref() == Some(id),
                                change(|rule, id| {
                                    let chosen = rule.project.as_ref() == Some(id);
                                    rule.project = (!chosen).then(|| id.clone());
                                }),
                                cx,
                            ),
                        ))
                    },
                )
            })
            .when(named, |el| {
                el.child(match agents.is_empty() {
                    true => div().child(quiet_row(
                        "You have no agents yet. Add one in Settings, Agents.",
                    )),
                    false => self.choose_agents(
                        &agents,
                        &edit.operators,
                        edit.kind == Kind::Fallback,
                        change(|rule, id| {
                            let only_one = rule.kind == Kind::Fixed;
                            pick(&mut rule.operators, id, only_one);
                        }),
                        cx,
                    ),
                })
            })
            .child(
                line("")
                    .layout_probe("rule-actions")
                    .child(value("rule-help", help).text_color(color::MUTED))
                    .child(self.cancel(cx))
                    .child(
                        self.button("save-rule", "Save", |this, w, cx| this.save_rule(w, cx), cx)
                            .primary()
                            .disabled(missing.is_some()),
                    ),
            )
    }

    fn choose_agents(
        &self,
        agents: &[&Identity],
        chosen: &[Id],
        ordered: bool,
        click: impl Fn(&mut Self, Id, &mut Context<Self>) + Clone + 'static,
        cx: &Context<Self>,
    ) -> Div {
        let choices = div()
            .w_full()
            .flex()
            .flex_wrap()
            .gap(px(4.))
            .children(agents.iter().map(|key| {
                let id = key.public.id.clone();
                let at = chosen.iter().position(|o| *o == id);
                let label = match at {
                    Some(n) if ordered => format!("{}. {}", n + 1, key.label),
                    _ => key.label.clone(),
                };
                let click = click.clone();
                checkbox(
                    SharedString::from(format!("agent-{id}")),
                    at.is_some(),
                    label.clone(),
                )
                .max_w_full()
                .tooltip(war_ui::tooltip(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    click(this, id.clone(), cx);
                    cx.notify();
                }))
                .map(|button| focus_row().max_w_full().child(button))
            }));
        options("Agents", choices)
    }

    // ------------------------------------------------------------ pools

    pub(super) fn pools(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let human = session.me().is_human();
        let mut groups: Vec<&Group> = state.ops.groups.values().collect();
        // Without agents it is retired.
        groups.retain(|g| !g.operators.is_empty());
        groups.sort_by_cached_key(|g| (g.name.to_lowercase(), g.id.clone()));
        let editing = self.group.as_ref();
        div()
            .child(
                self.heading("Pools", "Assign a task to the least busy agent.")
                    .when(human && editing.is_none(), |el| {
                        el.child(self.button(
                            "new-pool",
                            "New pool",
                            |this, window, cx| this.edit_group(None, window, cx),
                            cx,
                        ))
                    }),
            )
            .children(
                editing
                    .filter(|e| e.id.is_none())
                    .map(|edit| self.group_rows(state, edit, cx)),
            )
            .when(groups.is_empty() && editing.is_none(), |el| {
                el.child(quiet_row("No pools yet."))
            })
            .children(groups.into_iter().map(|group| {
                if let Some(edit) = editing.filter(|e| e.id.as_ref() == Some(&group.id)) {
                    return self.group_rows(state, edit, cx);
                }
                let mine = group.created_by.member_id == session.me().member_id;
                let may = human && (mine || is_admin(session, state));
                let names = group.operators.iter().map(|id| agent_label(state, id));
                let (edit, gone) = (group.clone(), group.clone());
                div().child(
                    setting_row()
                        .id(SharedString::from(format!("group-{}", group.id)))
                        .child(
                            one_line("name", group.name.clone())
                                .flex_1()
                                .font_weight(FontWeight::MEDIUM),
                        )
                        .child(
                            one_line("members", names.collect::<Vec<_>>().join(", "))
                                .text_color(color::MUTED),
                        )
                        .when(may, |el| {
                            el.child(self.risky(
                                format!("retire-{}", group.id),
                                "Retire",
                                "Retire pool",
                                move |this, _, cx| {
                                    let action = Action::SaveGroup {
                                        group_id: Some(gone.id.clone()),
                                        name: gone.name.clone(),
                                        operators: vec![],
                                    };
                                    this.act(action, None, cx);
                                },
                                cx,
                            ))
                            .child(self.button(
                                "edit",
                                "Change",
                                move |this, window, cx| this.edit_group(Some(&edit), window, cx),
                                cx,
                            ))
                        }),
                )
            }))
    }

    fn edit_group(&mut self, group: Option<&Group>, window: &mut Window, cx: &mut Context<Self>) {
        let name = cx.new(|cx| Input::new("Pool name", window, cx));
        if let Some(group) = group {
            name.update(cx, |input, cx| input.set_text(group.name.clone(), cx));
        }
        cx.subscribe_in(&name, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => this.save_group(window, cx),
            InputEvent::Escape => _ = this.leave(window, cx),
            InputEvent::Changed => {}
        })
        .detach();
        window.focus(&name.focus_handle(cx), cx);
        // An agent that is gone cannot be saved again.
        let state = self.state(cx);
        let here = self.agents(&state, false, cx);
        let mut operators = group.map(|g| g.operators.clone()).unwrap_or_default();
        operators.retain(|id| here.iter().any(|key| key.public.id == *id));
        self.asked = None;
        self.group = Some(GroupEdit {
            id: group.map(|g| g.id.clone()),
            name,
            operators,
            _kept: self.session.read(cx).protect_form(),
        });
    }

    fn save_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.group else { return };
        if edit.operators.is_empty() {
            return self.say(Notice::error("Choose at least one agent."), cx);
        }
        let action = Action::SaveGroup {
            group_id: edit.id.clone(),
            name: edit.name.read(cx).text().trim().to_owned(),
            operators: edit.operators.clone(),
        };
        if self.act(action, None, cx) {
            self.group = None;
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn group_rows(&self, state: &State, edit: &GroupEdit, cx: &Context<Self>) -> Div {
        let agents = self.agents(state, false, cx);
        let click = |this: &mut Self, id: Id, _: &mut Context<Self>| {
            if let Some(group) = &mut this.group {
                pick(&mut group.operators, &id, false);
            }
        };
        div()
            .child(
                line("Pool")
                    .child(field().flex_1().child(edit.name.clone()))
                    .child(self.cancel(cx))
                    .child(
                        self.button(
                            "save-pool",
                            "Save",
                            |this, w, cx| this.save_group(w, cx),
                            cx,
                        )
                        .primary(),
                    ),
            )
            .child(self.choose_agents(&agents, &edit.operators, false, click, cx))
    }
}

/// A variable number of checkboxes may wrap. Keep the label and actions in
/// their usual columns, with each checkbox reachable on the main scroll view.
fn options(label: &'static str, choices: impl IntoElement) -> Div {
    crate::settings::line(label)
        .h_auto()
        .min_h(px(44.))
        .py(px(7.))
        .child(div().min_w_0().flex_1().child(choices))
}
