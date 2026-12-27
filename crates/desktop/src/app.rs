//! The window around every screen, and the menu bar item, which stays when the window is closed.

use std::{cell::RefCell, rc::Rc};

use gpui::{
    AnyElement, App, Bounds, Context, Div, Entity, FocusHandle, Focusable, MouseButton,
    SharedString, Task, TitlebarOptions, Window, WindowBounds, WindowOptions, black, div, point,
    prelude::*, px, size, white,
};
use war_client::Status;
use war_core::Id;
use war_motion::{AnimationExt, settle};
use war_ui::{
    Button, mark, mark_reveal,
    orb::{Orb, OrbSize, orb},
};

use crate::{
    keys::{
        CloseWindow, FullScreen, Minimize, NewTask, NextControl, PreviousControl, Reconnect, Zoom,
    },
    lists::Scene,
    look::hint,
    mac::MenuBar,
    onboarding::Onboarding,
    room::{BAR, Room, dispatch},
    session::{Phase, Session, SessionEvent},
    updates,
};

const SIZE: (f32, f32) = (1180., 760.);
const MIN_SIZE: (f32, f32) = (760., 480.);
/// Rows in the menu of the menu bar item.
const MENU_ROWS: usize = 5;

pub struct Root {
    session: Entity<Session>,
    focus: FocusHandle,
    /// The open workspace, and which one it is.
    room: Option<(usize, Entity<Room>)>,
    onboarding: Option<Entity<Onboarding>>,
    /// A workspace fades in where the splash was. One that is ready at once is just there.
    after_splash: bool,
}

impl Root {
    pub fn new(session: Entity<Session>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        war_motion::watch(window, cx);
        cx.observe_in(&session, window, |this, _, window, cx| {
            this.sync(window, cx)
        })
        .detach();
        cx.observe_window_activation(window, |this, window, cx| {
            let active = window.is_window_active();
            this.session
                .update(cx, |session, cx| session.set_window_active(active, cx));
            if active {
                updates::came_back(cx);
            }
        })
        .detach();
        cx.observe_window_bounds(window, |this, window, cx| {
            let Bounds { origin, size } = window.window_bounds().get_bounds();
            let bounds = [origin.x, origin.y, size.width, size.height].map(f32::from);
            this.session.update(cx, |session, cx| {
                session.edit_prefs(|prefs| prefs.bounds = Some(bounds), cx)
            });
        })
        .detach();
        // Without a focus no key would reach the window.
        cx.on_focus_lost(window, |this, window, cx| {
            match (this.session.read(cx).phase(), &this.room) {
                (Phase::Ready, Some((_, room))) => {
                    room.update(cx, |room, cx| room.refocus(window, cx))
                }
                _ => window.focus(&this.focus, cx),
            }
        })
        .detach();
        let mut this = Self {
            session,
            focus: cx.focus_handle(),
            room: None,
            onboarding: None,
            after_splash: false,
        };
        this.sync(window, cx);
        this
    }

    /// Makes the view that belongs to the phase, and lets go of the others.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.session.read(cx);
        if *session.phase() != Phase::Ready {
            crate::wave::forget();
        }
        match session.phase() {
            Phase::Ready => {
                let epoch = session.epoch();
                if self.room.as_ref().is_none_or(|(shown, _)| *shown != epoch) {
                    let session = self.session.clone();
                    self.room = Some((epoch, cx.new(|cx| Room::new(session, window, cx))));
                } else if let (Some((_, room)), Some(_)) = (&self.room, &self.onboarding) {
                    window.focus(&room.focus_handle(cx), cx);
                }
                self.onboarding = None;
                if let Some((_, room)) = &self.room
                    && let Some(destination) = self
                        .session
                        .update(cx, |session, _| session.take_destination())
                {
                    room.update(cx, |room, cx| room.navigate(destination, window, cx));
                }
            }
            Phase::Onboarding => {
                if self.onboarding.is_none() {
                    let session = self.session.clone();
                    self.onboarding = Some(cx.new(|cx| Onboarding::new(session, window, cx)));
                }
                let link = self
                    .session
                    .update(cx, |session, _| session.take_invitation());
                if let (Some(link), Some(onboarding)) = (link, &self.onboarding) {
                    onboarding.update(cx, |form, cx| form.accept(link, window, cx));
                }
            }
            Phase::Starting | Phase::Stuck(_) => {
                // Later, a button of the error keeps the focus while the app tries again.
                if self.room.take().is_some()
                    | self.onboarding.take().is_some()
                    | window.focused(cx).is_none()
                {
                    window.focus(&self.focus, cx);
                }
                self.after_splash = true;
            }
        }
        cx.notify();
    }

    /// The mark draws itself, white on black, for exactly as long as the workspace takes. Text and controls appear only
    /// when something is wrong.
    fn splash(&self, cx: &Context<Self>) -> AnyElement {
        let session = self.session.read(cx);
        let wrong = match (session.phase(), session.status()) {
            (Phase::Stuck(why), _) => Some(why.clone()),
            (_, Status::Offline { error, .. }) => Some(session.explain(error)),
            _ => None,
        };
        let below = match &wrong {
            None => div().child(orb("connecting", Orb::Connecting, OrbSize::Inline)),
            Some(why) => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(18.))
                .child(div().max_w(px(420.)).text_center().child(why.clone()))
                .child(self.ways_out(session, cx)),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(black())
            .child(drag_area().w_full().h(BAR))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .child(match wrong {
                        Some(_) => mark(px(160.), white()).into_any_element(),
                        None => mark_reveal("splash", px(160.), white()).into_any_element(),
                    })
                    // Always equally high, so that the mark stays where it is.
                    .child(
                        div()
                            .id("splash")
                            .role(if wrong.is_some() {
                                gpui::Role::Alert
                            } else {
                                gpui::Role::Status
                            })
                            .aria_label(wrong.unwrap_or("Opening the workspace".into()))
                            .h(px(120.))
                            .child(below),
                    ),
            )
            .into_any_element()
    }

    /// Try again, or open something else.
    fn ways_out(&self, session: &Session, cx: &Context<Self>) -> Div {
        let current = session.profile().map(|p| p.id.clone());
        let others = session
            .profiles()
            .iter()
            .filter(|p| Some(&p.id) != current.as_ref())
            .take(3)
            .cloned();
        div()
            .flex()
            .gap(px(4.))
            .child(hint(
                "Try again  ⌘R",
                Button::new("retry", "Retry")
                    .primary()
                    .on_click(dispatch(Reconnect)),
            ))
            .children(others.map(|profile| {
                let label = format!("Open {}", profile.name);
                Button::new(SharedString::from(format!("open-{}", profile.id)), label)
                    .quiet()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.session
                            .update(cx, |session, cx| session.open(profile.clone(), cx))
                    }))
            }))
            .child(
                Button::new("onboard", "Create or join a workspace")
                    .quiet()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.session.update(cx, |session, cx| session.onboard(cx))
                    })),
            )
    }
}

impl Render for Root {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let screen = match (self.session.read(cx).phase(), &self.room, &self.onboarding) {
            (Phase::Ready, Some((epoch, room)), _) => {
                #[cfg(feature = "measure")]
                crate::measure::loaded();
                let shown = settle(true).from(!self.after_splash);
                div()
                    .size_full()
                    .child(room.clone())
                    .with_spring(("room", *epoch), shown, |el, shown| {
                        el.opacity(shown.0.clamp(0., 1.))
                    })
                    .into_any_element()
            }
            (Phase::Onboarding, _, Some(onboarding)) => onboarding.clone().into_any_element(),
            _ => self.splash(cx),
        };
        war_ui::root()
            .track_focus(&self.focus)
            .on_action(|_: &NextControl, window, cx| window.focus_next(cx))
            .on_action(|_: &PreviousControl, window, cx| window.focus_prev(cx))
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .on_action(|_: &Minimize, window, _| window.minimize_window())
            .on_action(|_: &Zoom, window, _| window.zoom_window())
            .on_action(|_: &FullScreen, window, _| window.toggle_fullscreen())
            .on_action(cx.listener(|this, _: &Reconnect, _, cx| {
                this.session.update(cx, |session, cx| session.retry(cx));
            }))
            .flex()
            .flex_col()
            .child(div().w_full().flex_1().min_h_0().child(screen))
            .children(updates::bar(cx))
    }
}

/// A part of the window without controls that moves it, as a title bar does.
pub fn drag_area() -> Div {
    div()
        .h_full()
        .flex_none()
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if event.click_count == 2 {
                window.titlebar_double_click()
            } else {
                window.start_window_move()
            }
        })
}

// ---------------------------------------------------------------- window

/// Brings the window to the front, or opens it again. Ends when it is there.
pub fn show(cx: &mut App) -> Task<()> {
    cx.activate(true);
    if let Some(window) = cx.windows().first() {
        window
            .update(cx, |_, window, _| window.activate_window())
            .ok();
        return Task::ready(());
    }
    let session = Session::global(cx);
    let options = window_options(session.read(cx).prefs.bounds, cx);
    let opening = cx.open_window(options, |window, cx| {
        cx.new(|cx| Root::new(session, window, cx))
    });
    cx.spawn(async move |_| {
        if let Err(error) = opening.await {
            eprintln!("war-desktop: the window did not open: {error:#}");
        }
    })
}

fn window_options(saved: Option<[f32; 4]>, cx: &App) -> WindowOptions {
    let saved = saved.map(|[x, y, w, h]| Bounds::new(point(px(x), px(y)), size(px(w), px(h))));
    // The display may be gone, or the file damaged.
    let visible = |bounds: &Bounds<_>| {
        let title = Bounds::new(bounds.origin, size(bounds.size.width, BAR));
        cx.displays()
            .iter()
            .any(|display| display.bounds().intersects(&title))
    };
    let bounds = saved
        .filter(visible)
        .unwrap_or_else(|| Bounds::centered(None, size(px(SIZE.0), px(SIZE.1)), cx));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_SIZE.0), px(MIN_SIZE.1))),
        titlebar: Some(TitlebarOptions {
            title: Some("War Room".into()),
            appears_transparent: true,
            traffic_light_position: Some(point(px(16.), px(17.))),
        }),
        app_owns_titlebar_drag: true,
        ..WindowOptions::default()
    }
}

// ---------------------------------------------------------------- menu bar

#[derive(Clone)]
enum Choice {
    Task(Id),
    Open,
    NewTask,
    Quit,
}

/// Keeps the menu bar item equal to the inbox.
pub fn watch_menu_bar(session: &Entity<Session>, cx: &mut App) {
    let choices = Rc::new(RefCell::new(Vec::<Choice>::new()));
    let mut bar: Option<MenuBar> = None;
    let mut shown = None;
    let mut update = move |session: Entity<Session>, cx: &mut App| {
        let session = session.read(cx);
        if !session.prefs.menu_bar {
            (bar, shown) = (None, None);
            return;
        }
        let state = session.state();
        let mut waiting = war_core::inbox(&state, session.me(), session.now(), false);
        waiting.retain(|item| !item.acked);
        let scene = Scene {
            session,
            state: &state,
            now: session.now(),
            live: &Default::default(),
        };
        let (tasks, titles): (Vec<_>, Vec<_>) = waiting
            .iter()
            .take(MENU_ROWS)
            .map(|item| {
                (
                    Choice::Task(item.task_id.clone()),
                    format!("{}: {}", scene.reason(item).1, item.title),
                )
            })
            .unzip();
        let next = Some((waiting.len(), titles));
        if shown == next {
            return;
        }
        *choices.borrow_mut() = tasks
            .into_iter()
            .chain([Choice::Open, Choice::NewTask, Choice::Quit])
            .collect();
        if bar.is_none() {
            let (choices, cx) = (choices.clone(), cx.to_async());
            bar = MenuBar::new(move |index| {
                let choice = choices.borrow().get(index).cloned();
                if let Some(choice) = choice {
                    cx.update(|cx| choose(choice, cx));
                }
            });
        }
        if let (Some(bar), Some((waiting, titles))) = (&bar, &next) {
            let titles: Vec<_> = titles.iter().map(String::as_str).collect();
            bar.set(
                *waiting,
                &titles,
                &["Open War Room", "New Task…", "Quit War Room"],
            );
        }
        shown = next;
    };
    update(session.clone(), cx);
    cx.observe(session, update).detach();
}

fn choose(choice: Choice, cx: &mut App) {
    if let Choice::Quit = choice {
        return cx.quit();
    }
    let shown = show(cx);
    cx.spawn(async move |cx| {
        shown.await;
        cx.update(|cx| match choice {
            Choice::Task(id) => {
                Session::global(cx).update(cx, |_, cx| cx.emit(SessionEvent::Show(id)));
            }
            Choice::NewTask => {
                if let Some(window) = cx.windows().first() {
                    window
                        .update(cx, |_, window, cx| {
                            window.dispatch_action(Box::new(NewTask), cx)
                        })
                        .ok();
                }
            }
            Choice::Open | Choice::Quit => {}
        });
    })
    .detach();
}
