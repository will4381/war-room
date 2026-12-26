//! The workspace stays open under an inspection. Closing a map, a briefing or
//! an operator returns to the previous selection, including the scroll position.

use super::*;
use crate::{
    audio::{self, Cue},
    operators::{OperatorEvent, Operators},
    strategy::{Strategy, StrategyEvent},
};

pub(super) const MAP: usize = View::ALL.len();

pub(super) enum Surface {
    Map(Entity<Strategy>),
    Briefing {
        scroll: gpui::ScrollHandle,
        recap: Box<war_core::intel::Recap>,
        expanded: HashSet<briefing::Group>,
    },
    Operators(Entity<Operators>),
}

impl Room {
    pub(super) fn leave_surface(&mut self, cx: &mut Context<Self>) {
        if matches!(self.surface, Some(Surface::Map(_))) {
            self.session.update(cx, |s, cx| s.focus_objective(None, cx));
        }
        self.surface = None;
        self.under_operators = None;
    }

    pub(super) fn surface_focus(&self, cx: &App) -> FocusHandle {
        match &self.surface {
            Some(Surface::Map(map)) => map.focus_handle(cx),
            Some(Surface::Operators(panel)) => panel.focus_handle(cx),
            _ => self.focus.clone(),
        }
    }

    pub(super) fn go_map(&mut self, id: Option<Id>, window: &mut Window, cx: &mut Context<Self>) {
        let map = if let Some(Surface::Map(map)) = &self.surface {
            map.clone()
        } else {
            if self.settings.is_none() && self.surface.is_none() {
                self.wave.start(self.view as usize, MAP, window, cx);
            }
            self.close_composer(cx);
            self.navigation = None;
            self.palette = None;
            self.settings = None;
            self.leave_surface(cx);
            audio::play(Cue::Navigate, cx);
            let map = cx.new(|cx| Strategy::new(self.session.clone(), window, cx));
            cx.subscribe_in(&map, window, |this, _, event, window, cx| match event {
                StrategyEvent::OpenTask(id) => this.show_task(id.clone(), window, cx),
                StrategyEvent::Deploy(id) => this.go_operators(Some(id.clone()), window, cx),
                StrategyEvent::Focus(focus) => {
                    if matches!(this.surface, Some(Surface::Map(_))) {
                        this.session
                            .update(cx, |s, cx| s.focus_objective(focus.clone(), cx));
                    }
                }
            })
            .detach();
            self.surface = Some(Surface::Map(map.clone()));
            self.refresh_viewers(cx);
            map
        };
        if let Some(id) = id {
            map.update(cx, |view, cx| view.select_record(id, cx));
        }
        window.focus(&map.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn refresh_viewers(&self, cx: &mut Context<Self>) {
        if let Some(Surface::Map(map)) = &self.surface {
            let viewers = self.session.read(cx).objective_viewers();
            map.update(cx, |view, cx| view.set_focus(viewers, cx));
        }
    }

    pub(super) fn go_operators(
        &mut self,
        task: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigation = None;
        self.palette = None;
        self.close_composer(cx);
        if !matches!(self.surface, Some(Surface::Operators(_))) {
            self.under_operators = self.surface.take();
            self.session.update(cx, |s, cx| s.focus_objective(None, cx));
        }
        let operators = cx.new(|cx| Operators::new(self.session.clone(), window, cx));
        cx.subscribe_in(
            &operators,
            window,
            |this, _, event, window, cx| match event {
                OperatorEvent::OpenTask(id) => this.show_task(id.clone(), window, cx),
                OperatorEvent::Close => this.back(window, cx),
            },
        )
        .detach();
        if let Some(id) = task {
            operators.update(cx, |o, cx| o.deploy(id, cx));
        }
        audio::play(Cue::Navigate, cx);
        window.focus(&operators.focus_handle(cx), cx);
        self.surface = Some(Surface::Operators(operators));
        cx.notify();
    }

    pub(super) fn go_briefing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.navigation = None;
        self.palette = None;
        self.settings = None;
        self.close_composer(cx);
        self.leave_surface(cx);
        audio::play(Cue::Navigate, cx);
        let session = self.session.read(cx);
        self.surface = Some(Surface::Briefing {
            scroll: gpui::ScrollHandle::new(),
            recap: briefing::recap(session, &session.state()),
            expanded: HashSet::new(),
        });
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn close_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.surface, Some(Surface::Operators(_))) {
            self.surface = self.under_operators.take();
            if let Some(Surface::Map(map)) = &self.surface {
                let selected = map.read(cx).focused_objective();
                self.session
                    .update(cx, |s, cx| s.focus_objective(selected, cx));
                self.refresh_viewers(cx);
            }
        } else {
            if matches!(self.surface, Some(Surface::Map(_))) {
                self.wave.start(MAP, self.view as usize, window, cx);
            }
            self.leave_surface(cx);
        }
        audio::play(Cue::Navigate, cx);
        self.sync(cx);
        self.refocus(window, cx);
    }

    pub(super) fn deploy_item(&self, id: &Id, cx: &Context<Self>) -> Item {
        let this = cx.weak_entity();
        let id = id.clone();
        Item::new("Assign to agent…", move |window, cx| {
            let _ = this.update(cx, |this, cx| {
                this.go_operators(Some(id.clone()), window, cx)
            });
        })
    }

    pub(super) fn surface_scroll(&self, steps: f32, cx: &mut Context<Self>) -> bool {
        if let Some(Surface::Briefing { scroll, .. }) = &self.surface {
            let y = (scroll.offset().y + px(steps)).clamp(-scroll.max_offset().y, px(0.));
            scroll.set_offset(point(px(0.), y));
            cx.notify();
        } else if self.surface.is_some() || self.settings.is_some() {
            cx.propagate();
        } else {
            return false;
        }
        true
    }
}
