//! A list to search in: every command, or the choices for one question. Typing filters, Return chooses.

use std::{ops::Range, rc::Rc, time::Duration};

use gpui::{
    App, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, HighlightStyle, MouseButton,
    ScrollStrategy, SharedString, StyledText, Task, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};
use war_core::{ActorKind, Id, Millis, Priority, SearchKind, State, Target};
use war_protocol::{Query, QueryResult};
use war_ui::{Icon, RADIUS, Type, color, icon, keycap, row, separator};

use crate::{
    fuzzy,
    input::{Input, InputEvent},
    keys::{Down, PageDown, PageUp, Up},
    lists::priority_word,
    look::GLYPH,
    session::{Session, SessionEvent},
};

const ROW: f32 = 36.;
const VISIBLE_ROWS: usize = 10;
/// Between the last key and the question to the server.
const SEARCH_DELAY: Duration = Duration::from_millis(180);
const SEARCH_MIN_CHARS: usize = 3;
const SEARCH_LIMIT: usize = 30;

pub type Run = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone)]
pub struct Item {
    pub label: SharedString,
    /// Quieter, on the right: what it is, or how it stands.
    pub detail: SharedString,
    pub key: &'static str,
    /// The current value, among choices.
    pub checked: bool,
    pub run: Run,
}

impl Item {
    pub fn new(label: impl Into<SharedString>, run: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), detail: "".into(), key: "", checked: false, run: Rc::new(run) }
    }
    pub fn detail(self, detail: impl Into<SharedString>) -> Self {
        Self { detail: detail.into(), ..self }
    }
    pub fn key(self, key: &'static str) -> Self {
        Self { key, ..self }
    }
    pub fn checked(self, checked: bool) -> Self {
        Self { checked, ..self }
    }
}

struct Hit {
    item: Item,
    ranges: Vec<Range<usize>>,
}

pub struct Palette {
    input: Entity<Input>,
    items: Vec<Item>,
    hits: Vec<Hit>,
    selected: usize,
    scroll: UniformListScrollHandle,
    /// Also asks the server, which knows the text of revisions and of old comments.
    searches: bool,
    found: Vec<Item>,
    searching: Option<Task<()>>,
}

impl EventEmitter<DismissEvent> for Palette {}

impl Focusable for Palette {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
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
        let selected = items.iter().position(|item| item.checked).unwrap_or(0);
        let mut this = Self {
            input,
            items,
            hits: vec![],
            selected,
            scroll: UniformListScrollHandle::new(),
            searches,
            found: vec![],
            searching: None,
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
        let query = self.input.read(cx).text().trim();
        let mut hits: Vec<(i32, Hit)> = self
            .items
            .iter()
            .filter_map(|item| {
                let found = fuzzy::find(query, &item.label)?;
                Some((found.score, Hit { item: item.clone(), ranges: found.ranges }))
            })
            .collect();
        // Letters scattered over a long title are no match beside a real one.
        let best = hits.iter().map(|(score, _)| *score).max().unwrap_or(0);
        if best > 0 {
            hits.retain(|(score, _)| *score * 2 >= best);
            hits.sort_by_key(|(score, _)| -score);
        }
        self.hits = hits.into_iter().map(|(_, hit)| hit).collect();
        self.hits.extend(self.found.iter().map(|item| Hit { item: item.clone(), ranges: vec![] }));
        self.selected = self.selected.min(self.hits.len().saturating_sub(1));
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text().trim().to_owned();
        self.searching = (self.searches && text.chars().count() >= SEARCH_MIN_CHARS).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SEARCH_DELAY).await;
                let query = Query::Search { text, limit: Some(SEARCH_LIMIT) };
                let Ok(answer) = this.update(cx, |_, cx| Session::global(cx).read(cx).query(query, cx)) else { return };
                let Ok(QueryResult::Search { hits }) = answer.await else { return };
                this.update(cx, |this, cx| {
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
                            let label = if hit.snippet.is_empty() { hit.title.clone() } else { hit.snippet };
                            let show = move |_: &mut Window, cx: &mut App| {
                                Session::global(cx).update(cx, |_, cx| cx.emit(SessionEvent::Show(task_id.clone())));
                            };
                            Some(Item::new(label, show).detail(format!("{kind} {}", hit.title)))
                        })
                        .collect();
                    this.filter(cx);
                    cx.notify();
                })
                .ok();
            })
        });
    }

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = index.min(self.hits.len().saturating_sub(1));
        self.scroll.scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let count = self.hits.len() as isize;
        if count > 0 {
            self.select((self.selected as isize + by).rem_euclid(count) as usize, cx);
        }
    }

    fn choose(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hit) = self.hits.get(index) else { return };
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
        let label = StyledText::new(item.label.clone()).with_highlights(ranges.iter().map(|r| (r.clone(), strong)));
        let row = row(("item", index), selected)
            .h_full()
            .px(px(10.))
            .gap(px(10.))
            .aria_label(match &*item.detail {
                "" => item.label.clone(),
                detail => format!("{}, {detail}", item.label).into(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(if ranges.is_empty() { color::TEXT } else { color::MUTED })
                    .child(label),
            )
            .when(!item.detail.is_empty(), |el| {
                el.child(div().max_w(px(240.)).truncate().type_label().text_color(color::FAINT).child(item.detail.clone()))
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

impl Render for Palette {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.hits.len();
        let panel = div()
            .id("palette")
            .occlude()
            .w(px(620.))
            .max_w_full()
            .rounded(RADIUS * 2.)
            .bg(color::PANEL)
            .border_1()
            .border_color(color::FRAME)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(52.))
                    .px(px(18.))
                    .gap(px(10.))
                    .type_prose()
                    .child(icon(Icon::Search, color::FAINT).size(GLYPH))
                    .child(div().flex_1().min_w_0().child(self.input.clone())),
            )
            .child(separator())
            .when(count == 0, |el| {
                el.child(div().px(px(18.)).py(px(16.)).text_color(color::FAINT).child("Nothing matches."))
            })
            .when(count > 0, |el| {
                let list = uniform_list(
                    "items",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range.map(|index| this.render_hit(index, cx)).collect::<Vec<_>>()
                    }),
                );
                // Half a row at the end says that there is more.
                let shown = (count as f32).min(VISIBLE_ROWS as f32 + 0.5);
                let list = list.track_scroll(&self.scroll).h(px(shown * ROW));
                el.child(div().py(px(8.)).child(list))
            });
        div()
            .key_context("Palette")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(96.))
            .px(px(24.))
            .bg(gpui::Hsla::from(color::BG).opacity(0.6))
            .on_mouse_down(MouseButton::Left, cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .on_action(cx.listener(|this, _: &Down, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &Up, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.select(this.selected + VISIBLE_ROWS, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.select(this.selected.saturating_sub(VISIBLE_ROWS), cx)))
            .child(panel)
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
    let active = |id: &Id| state.members.get(id).is_some_and(|m| m.revoked_at.is_none());
    let item = |label: SharedString, target: Option<Target>| {
        let (run, checked) = (run.clone(), chosen.contains(&target));
        Item::new(label, move |window, cx| run(target.clone(), window, cx)).checked(checked)
    };
    let mut members: Vec<_> = state.members.keys().filter(|id| active(id)).map(Target::member).collect();
    let me = &session.me().member_id;
    members.sort_by_cached_key(|t| (t.member_id != *me, session.whom(state, t).to_lowercase()));
    let agents = agents(state, session.now()).into_iter().map(|target| {
        let name = session.whom(state, &target);
        item(name, Some(target)).detail("Agent")
    });
    let none = none.map(|label| item(label.into(), None));
    let members = members.into_iter().map(|target| item(session.whom(state, &target), Some(target)));
    none.into_iter().chain(members).chain(agents).collect()
}

fn agents(state: &State, now: Millis) -> Vec<Target> {
    let agents = state.identities.values().filter(|i| {
        let owned = state.members.get(&i.member_id).is_some_and(|m| m.revoked_at.is_none());
        i.kind == ActorKind::Agent && i.is_active(now) && owned
    });
    agents.map(|i| i.actor().as_target()).collect()
}

pub fn projects(
    state: &State,
    none: Option<&'static str>,
    chosen: Option<&Id>,
    run: impl Fn(Option<Id>, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Item> {
    let mut projects: Vec<_> = state.projects.values().filter(|p| p.archived_at.is_none()).collect();
    projects.sort_by_cached_key(|p| p.name.to_lowercase());
    let named = projects.into_iter().map(|p| (p.name.clone().into(), Some(p.id.clone())));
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
    [Priority::Urgent, Priority::High, Priority::Normal, Priority::Low]
        .map(|priority| {
            let run = run.clone();
            Item::new(priority_word(priority), move |window, cx| run(priority, window, cx))
                .checked(chosen == Some(priority))
        })
        .into()
}
