//! Agents that may work without being asked each time: what they do now, who allowed it, and how to stop it.
//!
//! Everything on screen comes from `State::ops` and, for this Mac, from the runtime's own files. A connection, an online
//! host and a run are three separate facts, and a stop is only confirmed when the host says so.

mod local;
mod routing;
#[cfg(all(test, feature = "demo"))]
mod tests;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, App, Context, Div, ElementId, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, Pixels, Rgba, ScrollHandle, SharedString, Stateful, Task, Window, div, prelude::*,
    px,
};
use war_core::{
    ActorKind, Capability, Command, Id, Identity, Millis, Role, State, Target,
    ops::{
        self, Action, Board, Category, Deployment, Host, OperatorState, Outcome, Pause, Run,
        RunStatus, Settings,
    },
};
use war_ui::{Button, Icon, IconButton, Status, Type, checkbox, color, field, icon, status};

use crate::{
    input::{Input, InputEvent},
    layout_probe::LayoutProbe,
    look::one_line,
    portraits::{Face, MEDIUM},
    session::{Notice, Session, SessionEvent, member_name, sentence, target_name},
    settings::{LABEL, focus_row, setting_row},
    time,
};
use local::Local;
use routing::{GroupEdit, RuleEdit};

/// Hosts and leases go stale without an event. Nothing is drawn unless that changed something.
const PULSE: Duration = Duration::from_secs(15);
const MINUTE: Millis = 60_000;
const LIVE_SHOWN: usize = 50;
const FINISHED_SHOWN: usize = 8;
const ACTIVITY_HEIGHT: Pixels = px(64.);
const CONCURRENT: [i64; 8] = [1, 2, 3, 4, 6, 8, 12, 16];
const MINUTES: [i64; 12] = [5, 10, 15, 30, 45, 60, 90, 120, 240, 480, 720, 1380];
const CATEGORIES: [(Category, &str); 3] = [
    (Category::Work, "Work"),
    (Category::Review, "Reviews"),
    (Category::Question, "Questions"),
];

pub enum OperatorEvent {
    OpenTask(Id),
    Close,
}

#[derive(Debug, Clone, PartialEq)]
enum Mode {
    Board,
    Deploy(Id),
    /// Existing custom policies stay accessible to their owner.
    Settings,
}

/// The two texts that belong to an operator. Neither is a secret or a path.
#[derive(Debug, Clone, PartialEq)]
enum Text {
    Repos,
    Webhook,
}

struct Form {
    operator: Id,
    text: Text,
    input: Entity<Input>,
    /// Keeps an update from closing the app over it.
    _kept: Arc<()>,
}

struct Offer {
    to: Deployment,
    name: SharedString,
    face: Face,
    about: SharedString,
    refused: Option<SharedString>,
}

/// What takes a walk over the board, or depends on the clock. Made once per change and not per frame.
#[derive(Default)]
struct Facts {
    seq: i64,
    states: BTreeMap<Id, OperatorState>,
    online: BTreeSet<String>,
    waiting: HashMap<Id, SharedString>,
    offers: Vec<Offer>,
}

pub struct Operators {
    session: Entity<Session>,
    focus: FocusHandle,
    scroll: ScrollHandle,
    mode: Mode,
    /// The one row that shows its details.
    open: Option<SharedString>,
    /// The action that waits for a second, explicit click.
    asked: Option<SharedString>,
    form: Option<Form>,
    rule: Option<RuleEdit>,
    group: Option<GroupEdit>,
    all_runs: bool,
    facts: Facts,
    /// A short cue for a confirmed launch. Rebuilding from a snapshot never
    /// makes an existing run look like it just started.
    launches: HashMap<Id, (Instant, usize)>,
    local: Local,
    _pulse: Task<()>,
    #[cfg(test)]
    staged: Option<Arc<State>>,
}

impl EventEmitter<OperatorEvent> for Operators {}

impl Focusable for Operators {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Operators {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.subscribe(&session, |this, _, event, cx| match event {
            SessionEvent::Live(event) if !cx.reduce_motion() => {
                this.launches
                    .retain(|_, (at, _)| at.elapsed() < Duration::from_millis(560));
                for change in &event.changes {
                    if let war_core::Change::Ops(record) = change
                        && let ops::Record::Run(run) = &**record
                        && run.status == RunStatus::Running
                        && run
                            .reservation
                            .as_ref()
                            .is_some_and(|l| l.started_at == Some(event.activity.at))
                    {
                        this.launches
                            .insert(run.id.clone(), (Instant::now(), event.seq() as usize));
                    }
                }
            }
            SessionEvent::Reset => this.launches.clear(),
            _ => {}
        })
        .detach();
        cx.observe_in(&session, window, |this, _, _, cx| {
            if this.state(cx).seq != this.facts.seq {
                this.learn(cx);
            }
            cx.notify();
        })
        .detach();
        let pulse = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PULSE).await;
                if this.update(cx, |this, cx| this.pulse(cx)).is_err() {
                    break;
                }
            }
        });
        let local = Local::new(session.read(cx), cx);
        let mut this = Self {
            session,
            focus: cx.focus_handle(),
            scroll: ScrollHandle::new(),
            mode: Mode::Board,
            open: None,
            asked: None,
            form: None,
            rule: None,
            group: None,
            all_runs: false,
            facts: Facts::default(),
            launches: HashMap::new(),
            local,
            _pulse: pulse,
            #[cfg(test)]
            staged: None,
        };
        this.learn(cx);
        this.look_local(cx);
        this
    }

    /// Picks who gets this task. Nothing is assigned before the approval in the row.
    pub fn deploy(&mut self, task_id: Id, cx: &mut Context<Self>) {
        self.turn(Mode::Deploy(task_id), cx);
    }

    /// Owner-only route and budget management, kept off the activity page.
    pub fn settings(&mut self, cx: &mut Context<Self>) {
        self.turn(Mode::Settings, cx);
    }

    pub(crate) fn configuring(&self) -> bool {
        self.local.busy.is_some()
    }

    fn turn(&mut self, mode: Mode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        (self.open, self.asked, self.form) = (None, None, None);
        (self.rule, self.group) = (None, None);
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        self.learn(cx);
        cx.notify();
    }

    // ------------------------------------------------------------ facts

    fn state(&self, cx: &App) -> Arc<State> {
        #[cfg(test)]
        if let Some(state) = &self.staged {
            return state.clone();
        }
        self.session.read(cx).state()
    }

    fn learn(&mut self, cx: &App) {
        let state = self.state(cx);
        let session = self.session.read(cx);
        let now = session.now();
        let mut facts = Facts {
            seq: state.seq,
            ..Facts::default()
        };
        (facts.states, facts.online) = weather(&state, now);
        // Each answer reads the whole board, so only what is on screen gets one.
        for run in self.runs(&state) {
            if run.status == RunStatus::Queued
                && let Ok(Some(why)) = ops::waiting(&*state, run, now)
            {
                facts.waiting.insert(run.id.clone(), sentence(&why));
            }
        }
        if let Mode::Deploy(task_id) = &self.mode {
            facts.offers = offers(session, &state, task_id, &facts.states);
        }
        self.facts = facts;
    }

    fn pulse(&mut self, cx: &mut Context<Self>) {
        let (states, online) = weather(&self.state(cx), self.session.read(cx).now());
        if (&states, &online) != (&self.facts.states, &self.facts.online) {
            self.learn(cx);
            cx.notify();
        }
        self.look_local(cx);
    }

    /// What needs somebody first, then what waits, then what is over.
    fn runs<'a>(&self, state: &'a State) -> Vec<&'a Run> {
        if self.mode == Mode::Settings {
            return vec![];
        }
        let mut live = vec![];
        let mut over = vec![];
        for run in state.ops.runs.values() {
            match &self.mode {
                Mode::Deploy(task) if run.task_id != *task => {}
                _ if current_run(run) => live.push(run),
                _ => over.push(run),
            }
        }
        live.sort_by_key(|r| {
            let rank = match r.status {
                RunStatus::Queued => 2,
                RunStatus::Held => 1,
                _ => 0,
            };
            (rank, std::cmp::Reverse(r.priority), r.created_at)
        });
        over.sort_by_key(|r| std::cmp::Reverse((r.updated_at, &r.id)));
        live.truncate(LIVE_SHOWN);
        over.truncate(if self.all_runs {
            LIVE_SHOWN
        } else {
            FINISHED_SHOWN
        });
        live.extend(over);
        live
    }

    // ------------------------------------------------------------ actions

    fn say(&self, notice: Notice, cx: &mut Context<Self>) {
        self.session
            .update(cx, |session, cx| session.set_notice(Some(notice), cx));
    }

    /// Asks the rules first, so that a refusal is immediate and names its reason. Returns whether it was sent.
    fn act(&mut self, action: Action, done: Option<&str>, cx: &mut Context<Self>) -> bool {
        let command = Command::Ops(Box::new(action));
        let checked = self.session.read(cx).check(&self.state(cx), command);
        match checked {
            Ok(command) => {
                let done = done.map(|done| Notice::info(done.to_owned()));
                self.session
                    .update(cx, |session, cx| session.act(command, done, cx));
                true
            }
            Err(why) => {
                self.say(Notice::error(why), cx);
                false
            }
        }
    }

    /// Settings are written whole. A second change before the first is back would undo it.
    fn edit(&mut self, action: Action, cx: &mut Context<Self>) -> bool {
        if self.session.read(cx).is_busy() {
            self.say(Notice::info("Still saving the last change."), cx);
            return false;
        }
        self.act(action, None, cx)
    }

    fn configure(
        &mut self,
        operator: &str,
        change: impl FnOnce(&mut Settings),
        cx: &mut Context<Self>,
    ) -> bool {
        let state = self.state(cx);
        let known = state.ops.operators.get(operator);
        let mut settings = known.map(|o| o.settings.clone()).unwrap_or_default();
        change(&mut settings);
        let action = Action::ConfigureOperator {
            operator: operator.to_owned(),
            settings,
        };
        self.edit(action, cx)
    }

    fn edit_text(&mut self, operator: Id, text: Text, window: &mut Window, cx: &mut Context<Self>) {
        let state = self.state(cx);
        let settings = state.ops.operators.get(&operator).map(|o| &o.settings);
        let (label, hint, now) = match text {
            Text::Repos => (
                "Repositories",
                "acme/app, acme/site",
                settings.map(|s| join(&s.repos)),
            ),
            Text::Webhook => (
                "Webhook name",
                "Name from the server’s settings",
                settings.and_then(|s| s.webhook.clone()),
            ),
        };
        let input = cx.new(|cx| Input::new(hint, window, cx).label(label));
        input.update(cx, |input, cx| input.set_text(now.unwrap_or_default(), cx));
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Submit => this.save_text(window, cx),
            InputEvent::Escape => _ = this.leave(window, cx),
            InputEvent::Changed => {}
        })
        .detach();
        window.focus(&input.focus_handle(cx), cx);
        self.form = Some(Form {
            operator,
            text,
            input,
            _kept: self.session.read(cx).protect_form(),
        });
        self.asked = None;
        cx.notify();
    }

    fn save_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &self.form else { return };
        let (operator, text) = (form.operator.clone(), form.text.clone());
        let typed = form.input.read(cx).text().trim().to_owned();
        let saved = self.configure(
            &operator,
            |settings| match text {
                Text::Webhook => settings.webhook = Some(typed).filter(|t| !t.is_empty()),
                Text::Repos => settings.repos = names(&typed),
            },
            cx,
        );
        // A refused text stays to be corrected.
        if saved {
            self.form = None;
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    /// Undoes the innermost step. `false` if there was none.
    fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let left = self.asked.take().is_some()
            || self.form.take().is_some()
            || self.rule.take().is_some()
            || self.group.take().is_some()
            || self.local.leave()
            || self.open.take().is_some();
        if left {
            window.focus(&self.focus, cx);
            cx.notify();
        }
        left
    }

    fn scroll_by(&self, distance: Pixels, cx: &mut Context<Self>) {
        let y = self.scroll.offset().y + distance;
        let end = -self.scroll.max_offset().y;
        self.scroll
            .set_offset(gpui::point(px(0.), y.max(end).min(px(0.))));
        cx.notify();
    }

    // ------------------------------------------------------------ parts

    fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> Button {
        Button::new(id, label)
            .quiet()
            .text()
            .on_click(cx.listener(move |this, _, window, cx| {
                run(this, window, cx);
                cx.notify();
            }))
    }

    fn asks(&self, id: &str) -> bool {
        self.asked.as_ref().is_some_and(|asked| asked == id)
    }

    /// Says what it does, and does it on the second click.
    fn risky(
        &self,
        id: impl Into<SharedString>,
        label: &'static str,
        sure: &'static str,
        run: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &Context<Self>,
    ) -> Button {
        let id = id.into();
        let asked = self.asks(&id);
        let shown = if asked { sure } else { label };
        let button = self.button(
            ElementId::from(id.clone()),
            shown,
            move |this, window, cx| {
                if asked {
                    this.asked = None;
                    // What was done often takes the button away.
                    window.focus(&this.focus, cx);
                    run(this, window, cx);
                } else {
                    this.asked = Some(id.clone());
                }
            },
            cx,
        );
        if asked { button.danger() } else { button }
    }

    fn cancel(&self, cx: &Context<Self>) -> Button {
        self.button("cancel", "Cancel", |this, w, cx| _ = this.leave(w, cx), cx)
    }

    /// `−  2 at once  +`, along a few sensible values.
    fn stepper(
        &self,
        id: &str,
        name: &'static str,
        (value, steps): (i64, &[i64]),
        shown: String,
        set: impl Fn(&mut Self, i64, &mut Context<Self>) + Clone + 'static,
        cx: &Context<Self>,
    ) -> Div {
        let [less, more] = around(steps, value);
        let turn = |suffix: &str, glyph, verb: &str, to: Option<i64>| {
            let set = set.clone();
            let id = SharedString::from(format!("{id}-{suffix}"));
            IconButton::new(id, glyph, format!("{verb} {name}"))
                .plain()
                .disabled(to.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(to) = to {
                        set(this, to, cx);
                    }
                    cx.notify();
                }))
        };
        let shown_id = SharedString::from(format!("{id}-value"));
        div()
            .flex()
            .flex_none()
            .items_center()
            .child(turn("less", Icon::Minus, "Lower", less))
            .child(one_line(shown_id, shown).min_w(px(66.)).text_center())
            .child(turn("more", Icon::Plus, "Raise", more))
    }

    fn heading(&self, title: &'static str, help: impl Into<SharedString>) -> Div {
        let small = self.mode == Mode::Settings;
        focus_row()
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .mt(if small { px(16.) } else { px(22.) })
            .when(!small, |el| el.px(px(12.)))
            .mb(px(6.))
            .child(
                div()
                    .id(title)
                    .role(gpui::Role::Heading)
                    .aria_label(title)
                    .flex_none()
                    .mr(px(6.))
                    .map(|el| match small {
                        true => el.font_weight(FontWeight::SEMIBOLD),
                        false => el.type_title(),
                    })
                    .child(title),
            )
            .child(
                one_line(SharedString::from(format!("{title}-help")), help)
                    .flex_1()
                    .text_color(color::MUTED),
            )
    }

    // ------------------------------------------------------------ operators

    fn list(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let me = &session.me().member_id;
        let mut agents: Vec<_> = state
            .identities
            .values()
            .filter(|key| self.facts.states.contains_key(&key.public.id))
            .collect();
        agents.sort_by_cached_key(|key| {
            let off = self.facts.states[&key.public.id] == OperatorState::Disabled;
            (
                off,
                key.member_id != *me,
                key.label.to_lowercase(),
                &key.public.id,
            )
        });
        div()
            .when(!state.ops.runs.is_empty(), |el| {
                el.child(self.heading("Agents", ""))
            })
            .when(agents.is_empty(), |el| {
                el.child(quiet_row("Add your first agent in Settings."))
            })
            .children(agents.into_iter().enumerate().map(|(index, key)| {
                self.operator(state, key, cx)
                    .when(index == 0, |el| el.layout_probe("operator-row"))
            }))
    }

    fn operator(&self, state: &State, key: &Identity, cx: &Context<Self>) -> Stateful<Div> {
        let session = self.session.read(cx);
        let id = &key.public.id;
        let row_id = SharedString::from(format!("operator-{id}"));
        let open = self.open.as_ref() == Some(&row_id);
        let mine = key.member_id == session.me().member_id;
        let owner = member_name(state, &key.member_id);
        let (mark, words) = operator_words(&state.ops, id, self.facts.states[id]);
        let queued = queued(&state.ops, id);
        let mut context = if mine {
            "Your agent".to_string()
        } else {
            owner.to_string()
        };
        let mut online = state
            .ops
            .hosts_of(id)
            .filter(|h| h.is_online(session.now()));
        if let Some(host) = online.next() {
            match online.count() {
                0 => context.push_str(&format!(" · {}", host.label)),
                n => context.push_str(&format!(" · {} computers online", n + 1)),
            }
        }
        if queued > 0 {
            context.push_str(&format!(" · {queued} queued"));
        }
        let summary = self
            .opener(row_id.clone(), &format!("{} ({owner})", key.label), cx)
            .child(Face::Agent(id.clone()).draw(session, 34.))
            .child(activity_subject(key.label.clone(), context, color::MUTED))
            .child(activity_state(mark, words.clone(), open));
        div()
            .id(row_id)
            .role(gpui::Role::ListItem)
            .aria_label(format!("{}: {words}", key.label))
            .child(summary)
            .when(open, |el| {
                el.child(expansion(self.details(state, key, mine, cx)))
            })
    }

    /// The whole summary toggles the details. Expanded controls are separate
    /// siblings, so a press on a setting cannot also close the row.
    fn opener(&self, id: SharedString, name: &str, cx: &Context<Self>) -> Stateful<Div> {
        let open = self.open.as_ref() == Some(&id);
        let verb = if open { "Close" } else { "Manage" };
        activity_link("manage")
            .role(gpui::Role::Button)
            .aria_label(format!("{verb} {name}"))
            .aria_expanded(open)
            .when(open, |el| el.bg(color::HOVER))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.open = (!open).then(|| id.clone());
                (this.asked, this.form) = (None, None);
                this.local.checks = None;
                cx.notify();
            }))
    }

    fn details(
        &self,
        state: &State,
        key: &Identity,
        mine: bool,
        cx: &Context<Self>,
    ) -> Vec<AnyElement> {
        let session = self.session.read(cx);
        let now = session.now();
        let id = key.public.id.clone();
        let known = state.ops.operators.get(&id);
        let settings = known.map(|o| o.settings.clone()).unwrap_or_default();
        let mine = mine && session.me().is_human();
        let mut rows = vec![];

        // Consent, in the owner's own hand.
        let allow = format!("allow-{id}");
        let consent = line("Automatic runs");
        let configured = known.map(|o| {
            let who = session.whom(state, &Target::member(&o.member_id));
            let who = if who == "You" { "you".into() } else { who };
            format!("{who}, {}", time::short(o.configured_at))
        });
        let consent = if self.asks(&allow) {
            let to = id.clone();
            consent
                .child(value("sure", "Run assigned work automatically?"))
                .child(self.cancel(cx))
                .child(
                    self.button(
                        "allow",
                        "Allow",
                        move |this, window, cx| {
                            this.asked = None;
                            window.focus(&this.focus, cx);
                            this.configure(&to, |s| s.enabled = true, cx);
                        },
                        cx,
                    )
                    .primary(),
                )
        } else if settings.enabled {
            let to = id.clone();
            consent
                .child(value(
                    "consent",
                    format!("Allowed by {}", configured.unwrap_or_default()),
                ))
                .when(mine, |el| {
                    el.child(self.risky(
                        format!("forbid-{id}"),
                        "Turn off",
                        "Turn off and stop runs",
                        move |this, _, cx| {
                            this.configure(&to, |s| s.enabled = false, cx);
                        },
                        cx,
                    ))
                })
        } else {
            let words = if mine {
                "Off"
            } else {
                "Off · Only the owner can enable this"
            };
            consent.child(value("consent", words)).when(mine, |el| {
                el.child(self.button(
                    "ask-allow",
                    "Allow…",
                    move |this, window, cx| {
                        this.asked = Some(allow.clone().into());
                        window.focus(&this.focus, cx);
                    },
                    cx,
                ))
            })
        };
        rows.push(consent.layout_probe("operator-consent").into_any_element());

        if let Some(operator) = known {
            let paused = operator.paused.is_some();
            let to = id.clone();
            let toggle = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                window.focus(&this.focus, cx);
                let action = Action::PauseOperator {
                    operator: to.clone(),
                    paused: !paused,
                    reason: String::new(),
                };
                this.act(action, None, cx);
            };
            let may = session.me().is_human() && (mine || is_admin(session, state));
            let words = match &operator.paused {
                Some(pause) => pause_words(session, state, pause),
                None => "Accepting work".into(),
            };
            rows.push(
                line("Availability")
                    .child(value("intake", words))
                    .when(may, |el| {
                        el.child(match paused {
                            true => self.button("resume", "Resume", toggle, cx),
                            false => self.risky(
                                format!("pause-{id}"),
                                "Pause",
                                "Pause and stop runs",
                                toggle,
                                cx,
                            ),
                        })
                    })
                    .into_any_element(),
            );
        }

        rows.push(
            line("Connection")
                .child(value("presence", session.presence(&id).label()))
                .into_any_element(),
        );
        let mut hosts: Vec<&Host> = state.ops.hosts_of(&id).collect();
        hosts.sort_by_key(|h| std::cmp::Reverse(h.last_seen_at));
        if hosts.is_empty() {
            let none = "No runtime connected";
            rows.push(line("Host").child(value("host", none)).into_any_element());
        }
        rows.extend(hosts.into_iter().map(|host| {
            line_as(
                SharedString::from(format!("host-{}", host.id)),
                "Host".into(),
            )
            .child(value("host", host_words(host, now)))
            .into_any_element()
        }));
        rows.push(
            line("Permissions")
                .child(value("access", access_words(key)))
                .into_any_element(),
        );

        if !mine {
            let takes = CATEGORIES
                .iter()
                .filter(|(c, _)| settings.categories.contains(c));
            let takes: Vec<_> = takes.map(|(_, name)| *name).collect();
            let limits = format!(
                "{} · {} at once · {} each",
                if takes.is_empty() {
                    "Nothing".into()
                } else {
                    takes.join(", ")
                },
                settings.max_concurrent,
                span(settings.max_run_ms)
            );
            if known.is_some() {
                rows.push(
                    line("Takes")
                        .child(value("takes", limits))
                        .into_any_element(),
                );
                let manages = match settings.manage_objectives {
                    true => "Can start and change them",
                    false => "Can only propose them",
                };
                rows.push(
                    line("Objectives")
                        .child(value("objectives", manages))
                        .into_any_element(),
                );
            }
            return rows;
        }

        rows.push(
            line("Takes")
                .children(CATEGORIES.map(|(category, name)| {
                    let to = id.clone();
                    let on = settings.categories.contains(&category);
                    checkbox(name, on, name).on_click(cx.listener(move |this, _, _, cx| {
                        let flip = |s: &mut Settings| toggle(&mut s.categories, category);
                        this.configure(&to, flip, cx);
                        cx.notify();
                    }))
                }))
                .into_any_element(),
        );
        let to = id.clone();
        let on = settings.manage_objectives;
        let manages = match (on, key.capabilities.contains(&Capability::Create)) {
            (_, false) => "Needs permission to create tasks",
            (true, _) => "Can start objectives and create follow-up tasks",
            (false, _) => "Can only propose them",
        };
        rows.push(
            line("Objectives")
                .child(
                    checkbox("manage-objectives", on, "Manage objectives").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.configure(&to, |s| s.manage_objectives = !on, cx);
                            cx.notify();
                        },
                    )),
                )
                .child(value("objectives", manages).text_color(color::MUTED))
                .into_any_element(),
        );
        let to = [id.clone(), id.clone()];
        let [first, second] = to;
        rows.push(
            line("Limits")
                .child(self.stepper(
                    "concurrent",
                    "runs at once",
                    (settings.max_concurrent.into(), &CONCURRENT),
                    format!("{} at once", settings.max_concurrent),
                    move |this, n, cx| {
                        this.configure(&first, |s| s.max_concurrent = n as u32, cx);
                    },
                    cx,
                ))
                .child(self.stepper(
                    "minutes",
                    "time for each run",
                    (settings.max_run_ms / MINUTE, &MINUTES),
                    format!("{} each", span(settings.max_run_ms)),
                    move |this, n, cx| {
                        this.configure(&second, |s| s.max_run_ms = n * MINUTE, cx);
                    },
                    cx,
                ))
                .into_any_element(),
        );
        // Never silently widen a restriction carried by an older workspace.
        if !settings.projects.is_empty() {
            let names = settings
                .projects
                .iter()
                .map(|p| project_name(state, p))
                .collect::<Vec<_>>()
                .join(", ");
            rows.push(
                line("Limited to")
                    .child(value("scope", names))
                    .into_any_element(),
            );
        }
        let repos = join(&settings.repos);
        let hook = settings.webhook.clone();
        for (text, label, shown, none) in [
            (
                Text::Repos,
                "Repositories",
                Some(repos).filter(|r| !r.is_empty()),
                "Not named",
            ),
            (
                Text::Webhook,
                "Webhook",
                hook,
                "None. Only a host can start it.",
            ),
        ] {
            let editing = self
                .form
                .as_ref()
                .filter(|form| form.operator == id && form.text == text);
            let row = match editing {
                Some(form) => line(label)
                    .child(field().flex_1().child(form.input.clone()))
                    .child(self.cancel(cx))
                    .child(
                        self.button("save", "Save", |this, w, cx| this.save_text(w, cx), cx)
                            .primary(),
                    ),
                None => {
                    let to = id.clone();
                    line(label)
                        .child(value(label, shown.unwrap_or_else(|| none.into())))
                        .child(self.button(
                            SharedString::from(format!("edit-{label}")),
                            "Edit",
                            move |this, w, cx| this.edit_text(to.clone(), text.clone(), w, cx),
                            cx,
                        ))
                }
            };
            rows.push(row.into_any_element());
        }
        rows
    }

    // ------------------------------------------------------------ runs

    /// Put assignments that still need attention above the roster. Completed
    /// runs stay below it, so today's result never displaces a live request.
    fn activity(&self, state: &State, cx: &Context<Self>) -> Div {
        let runs = self.runs(state);
        let (current, previous) = runs.split_at(runs.partition_point(|r| current_run(r)));
        let board = self.mode == Mode::Board;
        let live = state.ops.runs.values().filter(|r| current_run(r)).count();
        let earlier = state.ops.runs.len() - live;
        let all = self.all_runs;
        let mut page = div();
        if !current.is_empty() {
            let help = if board && live > current.len() {
                format!("Showing {} of {live}", current.len())
            } else {
                String::new()
            };
            page = page.child(self.heading("Current runs", help)).children(
                current.iter().enumerate().map(|(i, r)| {
                    self.run(state, r, cx)
                        .when(i == 0, |el| el.layout_probe("run-row"))
                }),
            );
        }
        if board {
            page = page.child(self.list(state, cx));
        } else if runs.is_empty() {
            page = page.child(quiet_row("No agent has run this task."));
        }
        if !previous.is_empty() {
            let more = board && earlier > FINISHED_SHOWN;
            page = page
                .child(self.heading("Recent runs", "").when(more, |el| {
                    el.child(self.button(
                        "more-runs",
                        if all { "Show fewer" } else { "Show earlier" },
                        move |this, _, _| this.all_runs = !all,
                        cx,
                    ))
                }))
                .children(previous.iter().enumerate().map(|(i, r)| {
                    self.run(state, r, cx)
                        .when(current.is_empty() && i == 0, |el| {
                            el.layout_probe("run-row")
                        })
                }));
        }
        page
    }

    fn run(&self, state: &State, run: &Run, cx: &Context<Self>) -> Stateful<Div> {
        let session = self.session.read(cx);
        let waiting = self.facts.waiting.get(&run.id);
        let (mark, words) = run_words(state, run, waiting, session.now());
        let task = state.tasks.get(&run.task_id);
        let title = task.map_or_else(|| format!("Task #{}", run.task_number), |t| t.title.clone());
        let me = session.me();
        let agent = match state.identities.get(&run.operator) {
            Some(key) if key.member_id == me.member_id => key.label.clone(),
            Some(key) => format!("{} · {}", key.label, member_name(state, &key.member_id)),
            None => "Unknown agent".to_owned(),
        };
        let owner = me.is_human() && run.accountable == me.member_id;
        let may_cancel = (owner || is_admin(session, state))
            && match run.status {
                // A pause may come back. A person's cancellation is final.
                RunStatus::Stopping => run
                    .stop
                    .as_ref()
                    .is_some_and(|s| s.reason != ops::StopReason::Requested),
                status => status.is_live() || matches!(status, RunStatus::Held | RunStatus::Lost),
            };
        let retry = owner && !run.status.is_live() && run.status != RunStatus::Succeeded;
        let (cancel_id, retry_id, task_id) = (run.id.clone(), run.id.clone(), run.task_id.clone());
        let kind = run
            .work_type
            .as_deref()
            .map(|t| format!(" · {t}"))
            .unwrap_or_default();
        let reason = match run.trigger {
            ops::Trigger::Assigned => "",
            ops::Trigger::ReviewRequested => "Review · ",
            ops::Trigger::ChangesRequested => "Changes requested · ",
            ops::Trigger::QuestionAsked => "Question · ",
            ops::Trigger::Answered => "Answer received · ",
            ops::Trigger::Unblocked => "Unblocked · ",
        };
        let description = format!("{reason}{words} · #{}{kind}", run.task_number);
        let when = time::short(run.updated_at);
        let who = div()
            .flex_none()
            .w(px(174.))
            .flex()
            .items_center()
            .gap(px(9.))
            .child(Face::Agent(run.operator.clone()).draw(session, 26.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(one_line("agent", agent.clone()).type_body())
                    .child(
                        div()
                            .type_label()
                            .text_color(color::MUTED)
                            .child(when.clone()),
                    ),
            );
        let summary = activity_link("open")
            .role(gpui::Role::Link)
            .aria_label(format!("Open task #{} · {title}", run.task_number))
            .child(run_mark(mark, cx.reduce_motion()))
            .child(activity_subject(title.clone(), description, tint(mark)))
            .child(who)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(OperatorEvent::OpenTask(task_id.clone()));
            }));
        let row = focus_row()
            .id(SharedString::from(format!("run-{}", run.id)))
            .relative()
            .w_full()
            .min_w_0()
            .h(ACTIVITY_HEIGHT)
            .flex()
            .items_center()
            .gap(px(6.))
            .when_some(
                self.launches.get(&run.id).filter(|(at, _)| {
                    !cx.reduce_motion()
                        && run.status == RunStatus::Running
                        && at.elapsed() < Duration::from_millis(560)
                }),
                |row, (_, seq)| row.child(war_motion::sweep(("deploy", *seq), color::WORKING)),
            )
            .role(gpui::Role::ListItem)
            .aria_label(match &run.work_type {
                Some(kind) => format!(
                    "#{} {title}, type {kind}, {agent}: {words}, {when}",
                    run.task_number
                ),
                None => format!("#{} {title}, {agent}: {words}, {when}", run.task_number),
            })
            .child(summary.flex_1());
        if !may_cancel && !retry {
            return row;
        }
        // The task link and the controls have disjoint hit targets. Leave
        // room for the second click without moving the rest of the row.
        let actions = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(4.))
            .pr(px(6.))
            .flex_none()
            .w(px(if may_cancel && retry { 176. } else { 108. }));
        let actions = if may_cancel {
            actions.child(self.risky(
                format!("cancel-{}", run.id),
                "Cancel",
                "Cancel run",
                move |this, _, cx| {
                    let action = Action::CancelRun {
                        run_id: cancel_id.clone(),
                        reason: String::new(),
                    };
                    this.act(action, None, cx);
                },
                cx,
            ))
        } else {
            actions
        };
        let actions = if retry {
            // It may already have done something, so nobody repeats it by accident.
            actions.child(self.risky(
                format!("retry-{}", run.id),
                "Retry",
                "Run again",
                move |this, _, cx| {
                    let run_id = retry_id.clone();
                    this.act(Action::RetryRun { run_id }, None, cx);
                },
                cx,
            ))
        } else {
            actions
        };
        row.child(actions)
    }

    // ------------------------------------------------------------ deployment

    fn offers(&self, state: &State, task_id: &str, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let Some(task) = state.tasks.get(task_id) else {
            return div().child(quiet_row("This task is gone."));
        };
        let holder = match &task.assignee {
            Some(target) => format!("Assigned to {}", session.whom(state, target)),
            None => "Not assigned".into(),
        };
        let open = task_id.to_owned();
        let number = task.number;
        div()
            .child(
                setting_row()
                    .child(one_line("task", task.title.clone()).flex_1())
                    .children(task.work_type.clone().map(|kind| {
                        one_line("work-type", kind)
                            .max_w(px(90.))
                            .text_color(color::MUTED)
                    }))
                    .child(one_line("holder", holder).text_color(color::MUTED))
                    .child(self.button(
                        "open-task",
                        "Open task",
                        move |_, _, cx| cx.emit(OperatorEvent::OpenTask(open.clone())),
                        cx,
                    )),
            )
            .child(
                self.heading(
                    "Choose an agent",
                    if self
                        .facts
                        .offers
                        .iter()
                        .any(|offer| matches!(offer.to, Deployment::Group(_)))
                    {
                        "A pool picks its least busy agent."
                    } else {
                        ""
                    },
                ),
            )
            .when(self.facts.offers.is_empty(), |el| {
                el.child(quiet_row("No agents yet. Add one in Settings, Agents."))
            })
            .children(self.facts.offers.iter().enumerate().map(|(index, offer)| {
                let id = SharedString::from(format!("offer-{index}"));
                let row = setting_row()
                    .id(id)
                    .role(gpui::Role::ListItem)
                    .aria_label(format!("{}: {}", offer.name, offer.about))
                    .child(offer.face.draw(session, MEDIUM).mr(px(4.)));
                // Named by whom it is for, so that a change of the list cannot move the approval to somebody else.
                let ask = format!("deploy-{:?}", offer.to);
                let row = if offer.refused.is_none() && self.asks(&ask) {
                    let (to, task_id) = (offer.to.clone(), task_id.to_owned());
                    let sure = format!("Assign #{number} to {} and let it run?", offer.name);
                    row.child(one_line("sure", sure).flex_1())
                        .child(self.cancel(cx))
                        .child(
                            self.button(
                                "approve",
                                "Approve",
                                move |this, window, cx| {
                                    this.asked = None;
                                    window.focus(&this.focus, cx);
                                    let (task_id, to) = (task_id.clone(), to.clone());
                                    this.act(Action::Deploy { task_id, to }, Some("Assigned."), cx);
                                },
                                cx,
                            )
                            .primary(),
                        )
                } else {
                    let name = offer.name.clone();
                    row.child(
                        one_line("name", offer.name.clone())
                            .flex_1()
                            .min_w(px(68.))
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(one_line("about", offer.about.clone()).text_color(color::MUTED))
                    .when(offer.refused.is_none(), |el| {
                        el.child(self.button(
                            "deploy",
                            format!("Assign to {name}"),
                            move |this, window, cx| {
                                this.asked = Some(ask.clone().into());
                                window.focus(&this.focus, cx);
                            },
                            cx,
                        ))
                    })
                };
                row.when(index == 0, |el| el.layout_probe("offer-row"))
            }))
    }

    // ------------------------------------------------------------ page

    /// The title, and the one switch for all agents of the workspace.
    fn title(&self, state: &State, cx: &Context<Self>) -> Div {
        let session = self.session.read(cx);
        let customized = state
            .ops
            .policies
            .get(&session.me().member_id)
            .is_some_and(|p| !p.rules.is_empty() || p.budget != ops::Budget::default())
            || !state.ops.groups.is_empty();
        let title = match &self.mode {
            Mode::Settings => "Agent rules".into(),
            Mode::Deploy(id) => match state.tasks.get(id) {
                Some(task) => format!("Assign task #{}", task.number),
                None => "Assign to agent".into(),
            },
            _ => "Agent activity".into(),
        };
        let paused = state.ops.control.paused.as_ref();
        let stop = move |paused: bool| {
            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                let reason = String::new();
                this.act(Action::EmergencyPause { paused, reason }, None, cx);
            }
        };
        div()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .pt(px(20.))
                    .pb(px(10.))
                    .child(
                        div()
                            .id("title")
                            .role(gpui::Role::Heading)
                            .aria_label(title.clone())
                            .type_display()
                            .flex_1()
                            .child(title),
                    )
                    .when(
                        self.mode == Mode::Board && customized && session.me().is_human(),
                        |el| {
                            el.child(
                                self.button(
                                    "rules",
                                    "Agent rules",
                                    |this, window, cx| {
                                        window.focus(&this.focus, cx);
                                        this.settings(cx);
                                    },
                                    cx,
                                )
                                .text()
                                .disabled(self.configuring()),
                            )
                        },
                    )
                    .when(self.mode != Mode::Board, |el| {
                        el.child(self.button(
                            "all",
                            "All agents",
                            |this, window, cx| {
                                window.focus(&this.focus, cx);
                                this.turn(Mode::Board, cx)
                            },
                            cx,
                        ))
                    })
                    .when(paused.is_none() && is_admin(session, state), |el| {
                        el.child(self.risky(
                            "pause-all",
                            "Pause all",
                            "Pause all agents and stop runs",
                            stop(true),
                            cx,
                        ))
                    })
                    .child(
                        IconButton::new("close", Icon::Cross, "Close agent activity")
                            .disabled(self.configuring())
                            .plain()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OperatorEvent::Close))),
                    ),
            )
            .children(paused.map(|pause| {
                let words = pause_words(session, state, pause);
                setting_row()
                    .id("emergency")
                    .role(gpui::Role::Alert)
                    .aria_label(format!("All agents paused. {words}"))
                    .layout_probe("emergency-row")
                    .child(status("emergency-mark", Status::Blocked))
                    .child(
                        div()
                            .flex_none()
                            .text_color(color::ACTION)
                            .child("All agents paused"),
                    )
                    .child(value("emergency-words", words).text_color(color::MUTED))
                    .when(is_admin(session, state), |el| {
                        el.child(self.risky(
                            "resume-all",
                            "Resume all",
                            "Let agents run again",
                            stop(false),
                            cx,
                        ))
                    })
            }))
    }
}

impl Render for Operators {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::keys::{Back, Down, End, Home, PageDown, PageUp, Up};
        let state = self.state(cx);
        let step = if self.mode == Mode::Settings {
            px(44.)
        } else {
            ACTIVITY_HEIGHT
        };
        let root = div()
            .id("operators")
            .track_focus(&self.focus)
            .w_full()
            .on_action(cx.listener(|this, _: &Back, window, cx| {
                if this.configuring() || this.leave(window, cx) {
                    return;
                }
                if this.mode == Mode::Settings {
                    this.turn(Mode::Board, cx);
                    window.focus(&this.focus, cx);
                } else {
                    cx.emit(OperatorEvent::Close);
                }
            }))
            .on_action(cx.listener(move |this, _: &Up, _, cx| this.scroll_by(step, cx)))
            .on_action(cx.listener(move |this, _: &Down, _, cx| this.scroll_by(-step, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| {
                this.scroll_by(this.scroll.bounds().size.height * 0.9, cx)
            }))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| {
                this.scroll_by(this.scroll.bounds().size.height * -0.9, cx)
            }))
            .on_action(
                cx.listener(|this, _: &Home, _, cx| this.scroll_by(this.scroll.max_offset().y, cx)),
            )
            .on_action(
                cx.listener(|this, _: &End, _, cx| this.scroll_by(-this.scroll.max_offset().y, cx)),
            );
        let page = div()
            .w_full()
            .min_w_0()
            .px(crate::look::QUEUE_INSET)
            .child(self.title(&state, cx));
        let page = match &self.mode {
            Mode::Deploy(task) => page
                .child(div().px(px(12.)).child(self.offers(&state, task, cx)))
                .child(self.activity(&state, cx)),
            Mode::Board => page
                .child(self.activity(&state, cx))
                .child(self.this_mac(&state, cx)),
            Mode::Settings => page.child(
                div()
                    .px(px(12.))
                    .child(self.routing(&state, cx))
                    .when(!state.ops.groups.is_empty() || self.group.is_some(), |el| {
                        el.child(self.pools(&state, cx))
                    }),
            ),
        };
        root.size_full()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(page.child(div().h(px(88.))))
    }
}

// ---------------------------------------------------------------- facts

/// The states of all agents with access, or with a run that has not ended, and the hosts that are online.
fn weather(state: &State, now: Millis) -> (BTreeMap<Id, OperatorState>, BTreeSet<String>) {
    let busy: BTreeSet<&Id> = state
        .ops
        .runs
        .values()
        .filter(|r| r.status.is_active())
        .map(|r| &r.operator)
        .collect();
    let states = state
        .identities
        .values()
        .filter(|key| key.kind == ActorKind::Agent)
        .filter(|key| {
            let member = state.members.get(&key.member_id);
            busy.contains(&key.public.id)
                || key.revoked_at.is_none() && member.is_some_and(|m| m.revoked_at.is_none())
        })
        .map(|key| (key.public.id.clone(), state.ops.operator_state(key, now)))
        .collect();
    let hosts = state.ops.hosts.iter().filter(|(_, h)| h.is_online(now));
    (states, hosts.map(|(key, _)| key.clone()).collect())
}

/// Everybody who could get this task, with the server's own answer for each.
fn offers(
    session: &Session,
    state: &State,
    task_id: &str,
    states: &BTreeMap<Id, OperatorState>,
) -> Vec<Offer> {
    let refusal = |to: &Deployment| {
        let action = Action::Deploy {
            task_id: task_id.to_owned(),
            to: to.clone(),
        };
        session.check(state, Command::Ops(Box::new(action))).err()
    };
    let project = state.tasks.get(task_id).and_then(|t| t.project_id.clone());
    let mut offers = vec![];
    for group in state
        .ops
        .groups
        .values()
        .filter(|g| !g.operators.is_empty())
    {
        let to = Deployment::Group(group.id.clone());
        let names = group.operators.iter().map(|id| agent_label(state, id));
        let refused = refusal(&to);
        offers.push(Offer {
            to,
            name: group.name.clone().into(),
            face: Face::Nobody,
            about: refused
                .clone()
                .unwrap_or_else(|| names.collect::<Vec<_>>().join(", ").into()),
            refused,
        });
    }
    for (id, current) in states {
        let key = &state.identities[id];
        let to = Deployment::Operator(id.clone());
        let refused = refusal(&to).map(|why| {
            // The rules answer for a whole pool. Say which of the owner's choices it was.
            let settings = state.ops.operators.get(id).map(|o| &o.settings);
            match settings.filter(|s| s.enabled) {
                None => "Its owner has not allowed automatic runs.".into(),
                Some(s) if !s.categories.contains(&Category::Work) => "Does not take work.".into(),
                Some(s)
                    if !s.projects.is_empty()
                        && project.as_ref().is_none_or(|p| !s.projects.contains(p)) =>
                {
                    "Outside this agent’s scope.".into()
                }
                Some(_) if !key.capabilities.contains(&Capability::Work) => {
                    "Its key may not work on tasks.".into()
                }
                Some(_) => why,
            }
        });
        // Assigning it again would change nothing.
        let busy = state
            .ops
            .runs
            .values()
            .any(|r| r.task_id == task_id && r.operator == *id && r.status.is_live());
        let refused = refused.or_else(|| busy.then(|| "Already has this task.".into()));
        let (_, words) = operator_words(&state.ops, id, *current);
        let waits = matches!(
            current,
            OperatorState::Offline | OperatorState::Paused | OperatorState::WorkspacePaused
        );
        let about = match (&refused, queued(&state.ops, id)) {
            (Some(why), _) => why.clone(),
            (None, 0) if waits => format!("{words}, the run will wait").into(),
            (None, 0) => words,
            (None, n) => format!("{words}, {n} queued").into(),
        };
        offers.push(Offer {
            to,
            name: target_name(state, &operator_target(state, id)),
            face: Face::Agent(id.clone()),
            about,
            refused,
        });
    }
    offers.sort_by_cached_key(|o| {
        let group = matches!(o.to, Deployment::Group(_));
        (o.refused.is_some(), !group, o.name.to_lowercase())
    });
    offers
}

fn queued(board: &Board, operator: &str) -> usize {
    let runs = board.runs.values();
    runs.filter(|r| r.status == RunStatus::Queued && r.operator == operator)
        .count()
}

fn is_admin(session: &Session, state: &State) -> bool {
    let me = session.me();
    let member = state.members.get(&me.member_id);
    me.is_human() && member.is_some_and(|m| m.role == Role::Admin && m.revoked_at.is_none())
}

fn operator_target(state: &State, id: &str) -> Target {
    match state.identities.get(id) {
        Some(key) => key.actor().as_target(),
        None => Target::member(id),
    }
}

fn agent_label(state: &State, id: &str) -> String {
    match state.identities.get(id) {
        Some(key) => key.label.clone(),
        None => "Unknown agent".into(),
    }
}

fn project_name(state: &State, id: &str) -> String {
    match state.projects.get(id) {
        Some(project) => project.name.clone(),
        None => "Unavailable scope".into(),
    }
}

// ---------------------------------------------------------------- words

fn operator_words(board: &Board, id: &str, state: OperatorState) -> (Status, SharedString) {
    let on = |status: RunStatus, verb: &str| {
        let runs = board.runs.values();
        let runs = runs.filter(|r| r.operator == id && r.status == status);
        match runs.collect::<Vec<_>>()[..] {
            [only] => format!("{verb} #{}", only.task_number).into(),
            ref all => format!("{verb} {} tasks", all.len()).into(),
        }
    };
    match state {
        OperatorState::Disabled => (Status::Idle, "Automatic runs off".into()),
        OperatorState::Revoked => (Status::Failed, "Key expired or revoked".into()),
        OperatorState::WorkspacePaused => (Status::Blocked, "All agents paused".into()),
        OperatorState::Paused => (Status::Blocked, "Paused".into()),
        OperatorState::Stopping => (Status::Blocked, "Stopping, not confirmed".into()),
        OperatorState::Unresponsive => (Status::Failed, "Stopped reporting".into()),
        OperatorState::Running => (Status::Working, on(RunStatus::Running, "Running")),
        OperatorState::Reserved => (Status::Queued, on(RunStatus::Reserved, "Starting")),
        OperatorState::Idle => (Status::Idle, "Ready".into()),
        OperatorState::OnDemand => (Status::Idle, "Wakes on demand".into()),
        OperatorState::Offline => (Status::Idle, "No computer online".into()),
    }
}

fn run_words(
    state: &State,
    run: &Run,
    waiting: Option<&SharedString>,
    now: Millis,
) -> (Status, SharedString) {
    let noted = |words: String| match run.note.trim() {
        "" => words.into(),
        note => format!("{words}: {note}").into(),
    };
    let host = run.reservation.as_ref().map(|r| {
        let host = state.ops.host(&run.operator, &r.host_id);
        host.map_or("its host", |h| h.label.as_str())
    });
    let host = host.unwrap_or("its host");
    match run.status {
        RunStatus::Queued => {
            let words = waiting.cloned();
            (Status::Queued, words.unwrap_or("Waiting to start".into()))
        }
        RunStatus::Held => (Status::Blocked, noted("Held for a person".into())),
        RunStatus::Reserved => (
            Status::Queued,
            format!("Taken by {host}, not started").into(),
        ),
        RunStatus::Running => {
            let lease = run.reservation.as_ref();
            if lease.is_some_and(|r| r.expires_at <= now) {
                return (Status::Failed, format!("No report from {host}").into());
            }
            let words = match lease.and_then(|r| Some((r.started_at?, r.deadline()?))) {
                Some((from, to)) => format!(
                    "Running since {}, max {} · {host}",
                    time::short(from),
                    time::short(to)
                ),
                None => format!("Running on {host}"),
            };
            (Status::Working, words.into())
        }
        RunStatus::Stopping => {
            let at = run.stop.as_ref().map(|s| time::short(s.requested_at));
            let at = at.unwrap_or_default();
            let words = format!("Stop requested {at}, not confirmed");
            (Status::Blocked, words.into())
        }
        RunStatus::Succeeded => (Status::Done, noted("Run succeeded".into())),
        RunStatus::Failed => {
            let words = match (run.outcome, run.exit_code) {
                (Some(Outcome::TimedOut), _) => "Ran out of time".into(),
                (Some(Outcome::Rejected), _) => "The runner refused it".into(),
                (_, Some(code)) => format!("Failed with exit code {code}"),
                _ => "Failed".into(),
            };
            (Status::Failed, noted(words))
        }
        RunStatus::Cancelled => {
            let stop = run.stop.as_ref();
            let words = match stop.and_then(|s| s.confirmed_at) {
                Some(at) => format!("Stopped {}", time::short(at)),
                None => "Cancelled · stop unconfirmed".into(),
            };
            let why = stop.map(|s| s.detail.trim()).filter(|d| !d.is_empty());
            let words = why.map_or(words.clone(), |why| format!("{words}: {why}"));
            (Status::Idle, words.into())
        }
        RunStatus::Lost => (
            Status::Failed,
            format!("{host} went silent. It may have run.").into(),
        ),
    }
}

fn host_words(host: &Host, now: Millis) -> String {
    let mut words = vec![host.label.clone()];
    words.push(match (host.is_online(now), host.draining) {
        (true, false) if host.on_demand => "On demand".into(),
        (true, false) => "Online".into(),
        (true, true) => "Finishing, takes nothing new".into(),
        (false, _) => format!("Last seen {}", time::short(host.last_seen_at)),
    });
    if !host.adapter.is_empty() {
        words.push(host.adapter.clone());
    }
    if let Some(model) = &host.model {
        words.push(format!("Reports {model}"));
    }
    if !host.platform.is_empty() {
        words.push(host.platform.clone());
    }
    words.push(format!("{} at once", host.capacity));
    if !host.repos.is_empty() {
        words.push(join(&host.repos));
    }
    words.join(" · ")
}

fn access_words(key: &Identity) -> String {
    let names = key.capabilities.iter().map(|c| match c {
        Capability::Create => "Create",
        Capability::Work => "Work",
        Capability::Review => "Review",
        Capability::Discuss => "Discuss",
    });
    let names = names.collect::<Vec<_>>().join(", ");
    let names = if names.is_empty() {
        "Read only".into()
    } else {
        names
    };
    match key.expires_at {
        Some(at) => format!("{names} · until {}", time::short(at)),
        None => names,
    }
}

fn pause_words(session: &Session, state: &State, pause: &Pause) -> String {
    let who = session.who(state, &pause.by);
    let words = format!("Paused by {who}, {}", time::short(pause.at));
    match pause.reason.trim() {
        "" => words,
        why => format!("{words}: {why}"),
    }
}

/// `45 min` or `1.5 h`
fn span(ms: Millis) -> String {
    let minutes = ms / MINUTE;
    match (minutes / 60, minutes % 60) {
        (0, m) => format!("{m} min"),
        (h, 0) => format!("{h} h"),
        (h, 30) => format!("{h}.5 h"),
        (h, m) => format!("{h} h {m} min"),
    }
}

fn names(typed: &str) -> BTreeSet<String> {
    let names = typed.split([',', ' ']).filter(|n| !n.is_empty());
    names.map(str::to_owned).collect()
}

fn join(names: &BTreeSet<String>) -> String {
    names
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The nearest steps on both sides, also of a value between them.
fn around(steps: &[i64], value: i64) -> [Option<i64>; 2] {
    let less = steps.iter().rev().find(|step| **step < value);
    let more = steps.iter().find(|step| **step > value);
    [less.copied(), more.copied()]
}

fn toggle<T: Ord>(set: &mut BTreeSet<T>, item: T) {
    if !set.remove(&item) {
        set.insert(item);
    }
}

// ---------------------------------------------------------------- rows

fn quiet_row(text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    setting_row()
        .id(text.clone())
        .child(one_line("text", text).text_color(color::MUTED))
}

fn line(label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    line_as(label.clone(), label)
}

/// For lines that can have the same label as another one.
fn line_as(id: impl Into<ElementId>, label: SharedString) -> Stateful<Div> {
    let row = setting_row().id(id);
    // The actions of a form have no label.
    let row = match label.is_empty() {
        true => row,
        false => row.role(gpui::Role::Group).aria_label(label.clone()),
    };
    row.child(
        div()
            .w(px(LABEL - 6.))
            .flex_none()
            .truncate()
            .text_color(color::MUTED)
            .child(label),
    )
}

fn value(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    one_line(id, text).flex_1()
}

fn current_run(run: &Run) -> bool {
    run.status.is_live() || run.status == RunStatus::Held
}

fn activity_link(id: &'static str) -> Stateful<Div> {
    focus_row()
        .id(id)
        .w_full()
        .min_w_0()
        .h(ACTIVITY_HEIGHT)
        .flex()
        .items_center()
        .gap(px(14.))
        .px(px(11.))
        .rounded(px(9.))
        .border_1()
        .border_color(gpui::transparent_black())
        .hover(|s| s.bg(color::FRAME))
        .focusable()
        .tab_stop(true)
        .focus_visible(|s| s.border_color(color::ACTION))
        .cursor_pointer()
}

fn activity_subject(title: String, context: String, tint: Rgba) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(3.))
        .child(
            one_line("title", title)
                .type_prose()
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM),
        )
        .child(one_line("context", context).type_label().text_color(tint))
}

fn activity_state(mark: Status, words: SharedString, open: bool) -> Div {
    let arrow = if open {
        Icon::ChevronUp
    } else {
        Icon::ChevronDown
    };
    div()
        .flex()
        .items_center()
        .gap(px(14.))
        .max_w(gpui::relative(0.5))
        .min_w_0()
        .child(one_line("state", words).type_body().text_color(tint(mark)))
        .child(icon(arrow, color::MUTED).size(px(15.)).flex_none())
}

fn expansion(rows: Vec<AnyElement>) -> Div {
    div().px(px(12.)).pb(px(12.)).children(rows)
}

fn run_mark(mark: Status, still: bool) -> Div {
    let tint = mark.color();
    let tile = div()
        .flex_none()
        .size(px(34.))
        .rounded(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::Hsla::from(tint).opacity(0.09));
    let glyph = match mark {
        Status::Working if !still => return tile.child(crate::lists::task_mark(mark)),
        Status::Working => Icon::Activity,
        Status::Queued => Icon::Clock,
        Status::Blocked => Icon::Pause,
        Status::Failed => Icon::AlertTriangle,
        Status::Done => Icon::Check,
        Status::Review => Icon::Eye,
        Status::Idle => Icon::Stop,
    };
    tile.child(icon(glyph, tint).size(px(17.)))
}

/// Text stays neutral unless somebody has to act.
fn tint(mark: Status) -> Rgba {
    match mark {
        Status::Blocked | Status::Failed => color::ACTION,
        Status::Working => color::TEXT,
        _ => color::MUTED,
    }
}
