//! A list to search in: every command, or the choices for one question. Typing filters, Return chooses.

use std::{ops::Range, rc::Rc, time::Duration};

use gpui::{
    App, Context, DismissEvent, Div, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    HighlightStyle, MouseButton, ScrollStrategy, SharedString, StyledText, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use war_core::{
    ActorKind, Capability, Id, Millis, Priority, SearchKind, State, Target, TaskStatus,
};
use war_motion::{AnimationExt, snap};
use war_protocol::{Query, QueryResult};
use war_ui::{
    Icon, RADIUS, Type,
    beam::{TURN, beam},
    color, icon, keycap,
    orb::{Orb, OrbSize, orb},
    row, separator, status,
};

use crate::{
    fuzzy,
    input::{Input, InputEvent},
    keys::{Down, PageDown, PageUp, Up},
    layout_probe::LayoutProbe,
    lists::{priority_word, task_status},
    look::{GLYPH, one_line},
    portraits::{Face, SMALL},
    room::BAR,
    session::{Session, SessionEvent, status_word},
    time,
};

const ROW: f32 = 36.;
const VISIBLE_ROWS: usize = 10;
const SEARCH_HEIGHT: f32 = 52.;
const LIST_PADDING: f32 = 8.;
/// Keep the field still as results change and leave room under the last complete row.
fn layout(height: f32) -> (f32, usize) {
    let top = (height * 0.12).clamp(48., 96.);
    let chrome = 2. + SEARCH_HEIGHT + 1. + 2. * LIST_PADDING;
    let rows = ((height - top - chrome - 24.) / ROW).floor() as usize;
    (top, rows.clamp(1, VISIBLE_ROWS))
}
/// Between the last key and the question to the server.
const SEARCH_DELAY: Duration = Duration::from_millis(180);
const SEARCH_MIN_CHARS: usize = 3;
const SEARCH_LIMIT: usize = 30;

type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Item {
    pub label: SharedString,
    /// Quieter, on the right: what it is, or how it stands.
    pub detail: SharedString,
    pub key: &'static str,
    /// The current value, among choices.
    pub checked: bool,
    /// Whose name the label is.
    pub face: Option<Face>,
    pub(crate) run: Run,
}

impl Item {
    pub fn new(
        label: impl Into<SharedString>,
        run: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            label: label.into(),
            detail: "".into(),
            key: "",
            checked: false,
            face: None,
            run: Rc::new(run),
        }
    }
    pub fn detail(self, detail: impl Into<SharedString>) -> Self {
        Self {
            detail: detail.into(),
            ..self
        }
    }
    pub fn key(self, key: &'static str) -> Self {
        Self { key, ..self }
    }
    pub fn checked(self, checked: bool) -> Self {
        Self { checked, ..self }
    }
    pub fn face(self, face: Face) -> Self {
        Self {
            face: Some(face),
            ..self
        }
    }
}

struct Hit {
    item: Item,
    ranges: Vec<Range<usize>>,
}

/// Document menus are deliberately small. Only the command palette and pickers have a search field.
enum Mode {
    Search {
        input: Entity<Input>,
        workspace: bool,
    },
    Document {
        focus: FocusHandle,
        task: Option<Id>,
    },
}

pub struct Palette {
    mode: Mode,
    items: Vec<Item>,
    hits: Vec<Hit>,
    selected: usize,
    scroll: UniformListScrollHandle,
    found: Vec<Item>,
    searching: Option<Task<()>>,
    /// The question is with the server. The wait before it does not count.
    asking: bool,
}

impl EventEmitter<DismissEvent> for Palette {}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.mode {
            Mode::Search { input, .. } => input.focus_handle(cx),
            Mode::Document { focus, .. } => focus.clone(),
        }
    }
}

impl Palette {
    pub fn new(
        placeholder: impl Into<String>,
        items: Vec<Item>,
        searches: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| Input::new(placeholder, window, cx));
        cx.subscribe_in(&input, window, |this, _, event, window, cx| match event {
            InputEvent::Changed => this.changed(cx),
            InputEvent::Submit => this.choose(this.selected, window, cx),
            InputEvent::Escape => cx.emit(DismissEvent),
        })
        .detach();
        Self::build(
            Mode::Search {
                input,
                workspace: searches,
            },
            items,
            cx,
        )
    }

    pub fn document(task: Option<Id>, items: Vec<Item>, cx: &mut Context<Self>) -> Self {
        Self::build(
            Mode::Document {
                focus: cx.focus_handle(),
                task,
            },
            items,
            cx,
        )
    }

    fn build(mode: Mode, items: Vec<Item>, cx: &mut Context<Self>) -> Self {
        let selected = items.iter().position(|item| item.checked).unwrap_or(0);
        let mut this = Self {
            mode,
            items,
            hits: vec![],
            selected,
            scroll: UniformListScrollHandle::new(),
            found: vec![],
            searching: None,
            asking: false,
        };
        this.filter(cx);
        this.scroll.scroll_to_item(selected, ScrollStrategy::Center);
        this
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.selected = 0;
        self.found.clear();
        self.filter(cx);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.search(cx);
        cx.notify();
    }

    fn filter(&mut self, cx: &App) {
        let query = match &self.mode {
            Mode::Search { input, .. } => input.read(cx).text().trim(),
            Mode::Document { .. } => "",
        };
        let mut hits: Vec<(i32, Hit)> = self
            .items
            .iter()
            .filter_map(|item| {
                let found = fuzzy::find(query, &item.label)?;
                Some((
                    found.score,
                    Hit {
                        item: item.clone(),
                        ranges: found.ranges,
                    },
                ))
            })
            .collect();
        // Letters scattered over a long title are no match beside a real one.
        let best = hits.iter().map(|(score, _)| *score).max().unwrap_or(0);
        if best > 0 {
            hits.retain(|(score, _)| *score * 3 >= best * 2);
            hits.sort_by_key(|(score, _)| -score);
        }
        self.hits = hits.into_iter().map(|(_, hit)| hit).collect();
        self.hits.extend(self.found.iter().map(|item| Hit {
            item: item.clone(),
            ranges: vec![],
        }));
        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let Mode::Search {
            input,
            workspace: true,
        } = &self.mode
        else {
            return;
        };
        let text = input.read(cx).text().trim().to_owned();
        // A task that is replaced ends without a word.
        self.asking = false;
        if crate::reader::task_number(&text).is_some()
            || war_client::Location::parse(&text).is_some()
        {
            self.searching = None;
            self.found = vec![Item::new(format!("Open {text}"), move |_, cx| {
                crate::reader::activate(&text, cx)
            })];
            self.filter(cx);
            cx.notify();
            return;
        }
        self.searching = (text.chars().count() >= SEARCH_MIN_CHARS).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SEARCH_DELAY).await;
                let query = Query::Search {
                    text,
                    limit: Some(SEARCH_LIMIT),
                };
                let asked = this.update(cx, |this, cx| {
                    this.asking = true;
                    cx.notify();
                    Session::global(cx).read(cx).query(query, cx)
                });
                let Ok(answer) = asked else { return };
                let answer = answer.await;
                this.update(cx, |this, cx| {
                    this.asking = false;
                    cx.notify();
                    let Ok(QueryResult::Search { hits }) = answer else {
                        return;
                    };
                    // Titles are already in the list above.
                    this.found = hits
                        .into_iter()
                        .filter_map(|hit| {
                            let kind = match hit.kind {
                                SearchKind::Submission => "Revision of",
                                SearchKind::Review => "Review of",
                                SearchKind::Question => "Question about",
                                SearchKind::Comment => "Comment on",
                                SearchKind::Task | SearchKind::Project => return None,
                            };
                            let task_id = hit.task_id?;
                            let label = if hit.snippet.is_empty() {
                                hit.title.clone()
                            } else {
                                crate::lists::excerpt(&hit.snippet, 200)
                            };
                            let show = move |_: &mut Window, cx: &mut App| {
                                Session::global(cx).update(cx, |_, cx| {
                                    cx.emit(SessionEvent::Show(task_id.clone()))
                                });
                            };
                            Some(Item::new(label, show).detail(format!("{kind} {}", hit.title)))
                        })
                        .collect();
                    this.filter(cx);
                })
                .ok();
            })
        });
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index.min(self.hits.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.hits.len() as isize;
        if count > 0 {
            self.select((self.selected as isize + by).rem_euclid(count) as usize, cx);
        }
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(index) else {
            return;
        };
        let run = hit.item.run.clone();
        // The list closes and returns the focus first, so that the command finds the window as the user left it.
        cx.emit(DismissEvent);
        window.defer(cx, move |window, cx| run(window, cx));
    }

    fn render_hit(&self, index: usize, cx: &Context<Self>) -> impl IntoElement + use<> {
        let Hit { item, ranges } = &self.hits[index];
        let selected = index == self.selected;
        let strong = HighlightStyle {
            color: Some(color::TEXT.into()),
            font_weight: Some(FontWeight::SEMIBOLD),
            ..Default::default()
        };
        let label = StyledText::new(item.label.clone())
            .with_highlights(ranges.iter().map(|r| (r.clone(), strong)));
        let row = row(("item", index), selected)
            .h_full()
            .px(px(10.))
            .gap(px(10.))
            .aria_label(match &*item.detail {
                "" => item.label.clone(),
                detail => format!("{}, {detail}", item.label).into(),
            })
            .children(
                item.face
                    .as_ref()
                    .map(|face| face.draw(Session::global(cx).read(cx), SMALL)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if ranges.is_empty() {
                        color::TEXT
                    } else {
                        color::MUTED
                    })
                    .child(label),
            )
            .when(!item.detail.is_empty(), |el| {
                el.child(
                    one_line("detail", item.detail.clone())
                        .max_w(px(240.))
                        .type_label()
                        .text_color(color::FAINT),
                )
            })
            .when(item.checked, |el| el.child(icon(Icon::Check, color::TEXT)))
            .when(!item.key.is_empty(), |el| el.child(keycap(item.key)))
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.selected != index {
                    this.selected = index;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, window, cx| this.choose(index, window, cx)));
        div().w_full().h(px(ROW)).px(px(8.)).child(row)
    }
}

/// Display only. Editing is an explicit choice from the task commands.
fn task_facts(id: &Id, cx: &App) -> Option<Div> {
    let session = Session::global(cx);
    let session = session.read(cx);
    let state = session.state();
    let task = state.tasks.get(id)?;
    let now = session.now();
    let standing = task.status_at(now);
    let mark = task_status(task, now);
    let word = if mark == war_ui::Status::Blocked {
        "Blocked"
    } else {
        status_word(standing)
    };
    let note = match (standing, task.active_claim(now)) {
        (TaskStatus::InProgress, Some(claim)) => {
            let who = session.who(&state, &claim.holder);
            if task.is_blocked() {
                format!("{word} · {who}")
            } else {
                format!("{word} · {who} until {}", time::short(claim.expires_at))
            }
        }
        (TaskStatus::InReview, _) => format!("{word} · Revision {}", task.latest_version),
        (TaskStatus::Done | TaskStatus::Cancelled, _) if let Some(at) = task.closed_at => {
            format!("{word} · {}", time::short(at))
        }
        _ => word.to_string(),
    };
    let who = task
        .assignee
        .as_ref()
        .map(|target| session.whom(&state, target));
    let project = task
        .project_id
        .as_ref()
        .and_then(|project| state.projects.get(project))
        .map_or("None", |project| &project.name);
    let row = |name: &'static str, value: SharedString, glyph: Option<gpui::AnyElement>| {
        div()
            .id(name)
            .flex()
            .items_center()
            .h(px(28.))
            .gap(px(7.))
            .child(
                one_line("property", name)
                    .flex_none()
                    .w(px(84.))
                    .text_color(color::MUTED),
            )
            .children(glyph)
            .child(one_line("value", value))
    };
    let face = who.as_ref().map(|_| {
        Face::target(&state, task.assignee.as_ref())
            .draw(session, SMALL)
            .into_any_element()
    });
    Some(
        div()
            .px(px(18.))
            .py(px(10.))
            .child(row(
                "Status",
                note.into(),
                Some(status(("status", task.number as u64), mark).into_any_element()),
            ))
            .child(row("Assignee", who.unwrap_or("Nobody".into()), face))
            .child(row("Project", project.to_string().into(), None))
            .child(row("Priority", priority_word(task.priority).into(), None)),
    )
}

impl Render for Palette {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.hits.len();
        let (top, page) = layout(window.viewport_size().height.into());
        let (input, facts) = match &self.mode {
            Mode::Search { input, .. } => (Some(input.clone()), None),
            Mode::Document { task, .. } => (None, task.as_ref().and_then(|id| task_facts(id, cx))),
        };
        let searchable = input.is_some();
        let panel = div()
            .id("palette")
            .relative()
            .occlude()
            .w(px(if searchable {
                620.
            } else if facts.is_some() {
                376.
            } else {
                216.
            }))
            .when(!searchable, |el| {
                el.layout_probe("document-menu")
                    .role(gpui::Role::Dialog)
                    .aria_label(if facts.is_some() {
                        "Task details"
                    } else {
                        "Project actions"
                    })
                    .shadow_lg()
            })
            .max_w_full()
            .rounded(RADIUS * 2.)
            .bg(color::PANEL)
            .border_1()
            .border_color(color::FRAME)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when_some(input, |el, input| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .h(px(SEARCH_HEIGHT - 16.))
                        .m(px(8.))
                        .bg(color::CONTROL)
                        .rounded(RADIUS)
                        .px(px(18.))
                        .gap(px(10.))
                        .type_prose()
                        .child(icon(Icon::Search, color::FAINT).size(GLYPH))
                        .child(div().flex_1().min_w_0().child(input))
                        .when(self.asking, |el| {
                            el.child(orb("searching", Orb::Searching, OrbSize::Inline))
                        })
                        .when(!self.asking && count > page, |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .type_label()
                                    .text_color(color::FAINT)
                                    .child(format!("{} of {count}", self.selected + 1)),
                            )
                        }),
                )
            })
            .when_some(facts, |el, facts| {
                el.child(facts).when(count > 0, |el| el.child(separator()))
            })
            .when(searchable && count == 0, |el| {
                el.child(
                    div()
                        .px(px(18.))
                        .py(px(16.))
                        .text_color(color::FAINT)
                        .child("Nothing matches."),
                )
            })
            .when(count > 0, |el| {
                let list = uniform_list(
                    "items",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range
                            .map(|index| this.render_hit(index, cx))
                            .collect::<Vec<_>>()
                    }),
                );
                let list = list
                    .track_scroll(&self.scroll)
                    .h(px(count.min(page) as f32 * ROW));
                el.child(div().py(px(LIST_PADDING)).child(list))
            })
            // Over the border, and last, so that nothing covers it.
            .when(searchable, |el| {
                el.child(
                    beam("palette-edge", RADIUS * 2.)
                        .once(TURN)
                        .strength(0.7)
                        .outset(px(1.)),
                )
            });
        div()
            .key_context(if searchable {
                "Palette"
            } else {
                "Palette Inspector"
            })
            .when(!searchable, |el| {
                el.track_focus(&self.focus_handle(cx))
                    .on_action(
                        cx.listener(|this, _: &crate::keys::NextControl, _, cx| this.step(1, cx)),
                    )
                    .on_action(
                        cx.listener(|this, _: &crate::keys::PreviousControl, _, cx| {
                            this.step(-1, cx)
                        }),
                    )
                    .on_action(cx.listener(|_, _: &crate::keys::Back, _, cx| cx.emit(DismissEvent)))
                    .on_action(cx.listener(|this, _: &crate::keys::Open, window, cx| {
                        this.choose(this.selected, window, cx)
                    }))
            })
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .items_start()
            .when(searchable, |el| {
                el.justify_center()
                    .pt(px(top))
                    .px(px(24.))
                    .bg(gpui::Hsla::from(color::BG).opacity(0.6))
            })
            .when(!searchable, |el| {
                // Sit against the same edge as …, just below the two header rows.
                el.justify_end().pt(BAR * 2.).pr(px(12.))
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|_, _, _, cx| cx.emit(DismissEvent)),
            )
            .on_action(cx.listener(|this, _: &Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.step(-1, cx)))
            .on_action(
                cx.listener(move |this, _: &PageDown, _, cx| this.select(this.selected + page, cx)),
            )
            .on_action(cx.listener(move |this, _: &PageUp, _, cx| {
                this.select(this.selected.saturating_sub(page), cx)
            }))
            .child(
                panel.with_spring("palette-in", snap(true).from(false), |panel, shown| {
                    let t = shown.0.clamp(0., 1.);
                    panel.mt(px((t - 1.) * 6.)).opacity(0.7 + 0.3 * t)
                }),
            )
    }
}

// ---------------------------------------------------------------- choices

/// Everyone who can get work: people first, then agents. `none` names the choice of nobody in particular.
pub fn people(
    session: &Session,
    state: &State,
    none: Option<&'static str>,
    chosen: &[Option<Target>],
    run: impl Fn(Option<Target>, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Item> {
    let active = |id: &Id| {
        state
            .members
            .get(id)
            .is_some_and(|m| m.revoked_at.is_none())
    };
    let item = |label: SharedString, target: Option<Target>| {
        let (run, checked, face) = (
            run.clone(),
            chosen.contains(&target),
            Face::target(state, target.as_ref()),
        );
        Item::new(label, move |window, cx| run(target.clone(), window, cx))
            .checked(checked)
            .face(face)
    };
    let mut members: Vec<_> = state
        .members
        .keys()
        .filter(|id| active(id))
        .map(Target::member)
        .collect();
    let me = &session.me().member_id;
    members.sort_by_cached_key(|t| (t.member_id != *me, session.whom(state, t).to_lowercase()));
    let agents = agents(state, session.now()).into_iter().map(|target| {
        let name = session.whom(state, &target);
        item(name, Some(target)).detail("Agent")
    });
    let none = none.map(|label| item(label.into(), None));
    let members = members
        .into_iter()
        .map(|target| item(session.whom(state, &target), Some(target)));
    none.into_iter().chain(members).chain(agents).collect()
}

fn agents(state: &State, now: Millis) -> Vec<Target> {
    let agents = state.identities.values().filter(|i| {
        let owned = state
            .members
            .get(&i.member_id)
            .is_some_and(|m| m.revoked_at.is_none());
        i.kind == ActorKind::Agent
            && i.is_active(now)
            && owned
            && i.capabilities.contains(&Capability::Work)
    });
    agents.map(|i| i.actor().as_target()).collect()
}

pub fn projects(
    state: &State,
    none: Option<&'static str>,
    chosen: Option<&Id>,
    run: impl Fn(Option<Id>, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Item> {
    let mut projects: Vec<_> = state
        .projects
        .values()
        .filter(|p| p.archived_at.is_none())
        .collect();
    projects.sort_by_cached_key(|p| p.name.to_lowercase());
    let named = projects
        .into_iter()
        .map(|p| (p.name.clone().into(), Some(p.id.clone())));
    let none = none.map(|label| (SharedString::from(label), None));
    none.into_iter()
        .chain(named)
        .map(|(label, id)| {
            let (run, checked) = (run.clone(), chosen == id.as_ref());
            Item::new(label, move |window, cx| run(id.clone(), window, cx)).checked(checked)
        })
        .collect()
}

pub fn priorities(
    chosen: Option<Priority>,
    run: impl Fn(Priority, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Item> {
    [
        Priority::Urgent,
        Priority::High,
        Priority::Normal,
        Priority::Low,
    ]
    .map(|priority| {
        let run = run.clone();
        Item::new(priority_word(priority), move |window, cx| {
            run(priority, window, cx)
        })
        .checked(chosen == Some(priority))
    })
    .into()
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::TestAppContext;

    use super::*;

    #[test]
    fn palette_fits_complete_rows_at_minimum_window_height() {
        for height in [480., 512., 600., 760., 1024.] {
            let (top, page) = layout(height);
            let bottom = top + SEARCH_HEIGHT + 3. + 2. * LIST_PADDING + page as f32 * ROW;
            assert!(
                bottom <= height - 24.,
                "palette reaches {bottom} in {height}px"
            );
            assert!((8..=VISIBLE_ROWS).contains(&page));
        }
    }

    #[gpui::test]
    fn only_a_question_on_its_way_looks_busy(cx: &mut TestAppContext) {
        cx.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(war_motion::MotionPreference::Full, cx);
            crate::input::init(cx);
            // It has no connection, so every question fails.
            let network = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .build()
                .unwrap();
            let session = cx.new(|_| Session::new(network.handle().clone(), None));
            network.shutdown_background();
            Session::share(session, cx);
        });
        let (palette, cx) = cx.add_window_view(|window, cx| {
            let palette = Palette::new("Search", vec![], true, window, cx);
            window.focus(&palette.focus_handle(cx), cx);
            palette
        });
        cx.run_until_parked();
        let frame = Duration::from_millis(16);
        let mut frames = 0;
        while cx.update(|window, cx| window.simulate_next_frame(cx)) > 0 {
            frames += 1;
            assert!(
                frames < 200,
                "the edge goes dark, and nothing moves after that"
            );
            cx.executor().advance_clock(frame);
            cx.run_until_parked();
        }
        assert!(frames > 60, "the edge lights up once: {frames}");

        let seen = Rc::new(RefCell::new(vec![]));
        let log = seen.clone();
        cx.update(|_, cx| {
            cx.observe(&palette, move |palette, cx| {
                log.borrow_mut().push(palette.read(cx).asking)
            })
            .detach()
        });
        cx.simulate_input("abc");
        assert!(
            !seen.borrow().contains(&true),
            "the wait for the next key is not a question"
        );
        cx.executor().advance_clock(SEARCH_DELAY);
        cx.run_until_parked();
        assert!(
            seen.borrow().ends_with(&[true, false]),
            "{:?}",
            seen.borrow()
        );

        // The next key drops the task that would have cleared it.
        palette.update(cx, |palette, _| palette.asking = true);
        cx.simulate_input("d");
        assert!(!palette.read_with(cx, |palette, _| palette.asking));
    }
}
