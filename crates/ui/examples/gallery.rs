//! Every component on one page: `cargo run -p war-ui --example gallery`. Also rendered by `tests/render.rs`.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, px, rems, size};
use war_motion::{Enter, sweep};
use war_ui::*;

pub struct Gallery {
    pub done: bool,
    pub checked: bool,
}

impl Gallery {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        war_motion::watch(window, cx);
        Self {
            done: false,
            checked: true,
        }
    }

    fn type_scale(&self) -> impl IntoElement {
        let sample = "Agents wait for review 0123";
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().type_display().child(sample))
            .child(div().type_heading().child(sample))
            .child(div().type_title().child(sample))
            .child(div().type_prose().child(sample))
            .child(div().type_body().child(sample))
            .child(div().type_label().text_color(color::MUTED).child(sample))
            .child(div().type_micro().text_color(color::FAINT).child(sample))
            .child(
                div()
                    .flex()
                    .gap(px(12.))
                    .child("Regular")
                    .child(div().font_weight(gpui::FontWeight::MEDIUM).child("Medium"))
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("SemiBold"),
                    )
                    .child(div().italic().child("Italic"))
                    .child("a != b -> c"),
            )
            .child(div().type_code().child("let ready = a != b;"))
    }

    fn work(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let states = [
            Status::Idle,
            Status::Queued,
            Status::Working,
            Status::Review,
            Status::Blocked,
            Status::Failed,
            if self.done {
                Status::Done
            } else {
                Status::Working
            },
        ];
        div()
            .flex()
            .flex_col()
            .children(states.into_iter().enumerate().map(|(ix, state)| {
                row(("task", ix), ix == 2)
                    .aria_label(state.label())
                    .when(ix == 6 && self.done, |el| {
                        el.child(sweep("done", color::SUCCESS))
                    })
                    .child(status(("status", ix), state))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .child("Port the session store to the new protocol"),
                    )
                    .child(tag(state.label(), state.color()))
                    .child(
                        div()
                            .w(rems(2.))
                            .text_right()
                            .type_micro()
                            .text_color(color::FAINT)
                            .child(format!("{}m", ix * 7 + 2)),
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.done = !this.done;
                        cx.notify();
                    }))
                    .enter(("enter", ix), ix)
            }))
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let line = || div().flex().items_center().gap(px(8.));
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                line()
                    .child(Button::new("run", "Run").primary().key("⌘↵"))
                    .child(Button::new("open", "Open"))
                    .child(Button::new("cancel", "Cancel").quiet())
                    .child(Button::new("delete", "Delete").danger())
                    .child(Button::new("off", "Waiting").disabled(true)),
            )
            .child(
                line()
                    .child(IconButton::new("more", Icon::MoreHorizontal, "More"))
                    .child(IconButton::new("side", Icon::Sidebar, "Sidebar").selected(true))
                    .child(IconButton::new("undo", Icon::Undo, "Undo").disabled(true))
                    .child(separator_vertical().h(px(14.)))
                    .child(tab("rooms", "Rooms", true))
                    .child(tab("agents", "Agents", false))
                    .child(tab("files", "Files", false)),
            )
            .child(
                line()
                    .child(
                        checkbox("check", self.checked, "Notify me").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.checked = !this.checked;
                                cx.notify();
                            },
                        )),
                    )
                    .child(checkbox("unchecked", false, "Archive"))
                    .child(keycap("⌘K")),
            )
            .child(
                field(true)
                    .child(icon(Icon::Search, color::FAINT))
                    .child("war")
                    .child(keycap("esc")),
            )
            .child(
                line().children(
                    [
                        Presence::Active,
                        Presence::Online,
                        Presence::Away,
                        Presence::Offline,
                    ]
                    .map(|state| {
                        line()
                            .gap(px(5.))
                            .child(avatar::portrait(state.label(), false, Some(state), 24.))
                            .child(div().type_label().child(state.label()))
                    }),
                ),
            )
            .child(
                line()
                    .gap(px(16.))
                    .child(loader(px(10.), color::MUTED))
                    .child(transmission(px(64.), Flow::Out))
                    .child(transmission(px(64.), Flow::In))
                    .child(transmission(px(64.), Flow::Idle))
                    .child(meter(0.43, px(96.), color::WORKING)),
            )
    }
}

impl Render for Gallery {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let column = || div().flex().flex_col().gap(px(14.)).p(px(16.)).min_w_0();
        root()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .child(
                        column()
                            .w(px(480.))
                            .child(section("Type"))
                            .child(self.type_scale())
                            .child(self.controls(cx)),
                    )
                    .child(separator_vertical())
                    .child(
                        column()
                            .flex_1()
                            .child(section("Work"))
                            .child(self.work(cx))
                            .child(separator())
                            .child(
                                div()
                                    .flex()
                                    .child(mark_reveal("mark", px(168.), color::TEXT))
                                    .child(mark(px(56.), color::TEXT)),
                            ),
                    ),
            )
            .child(separator())
            .child(
                column().child(section("Icons")).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(12.))
                        .children(Icon::ALL.iter().map(|name| icon(*name, color::TEXT))),
                ),
            )
    }
}

#[allow(dead_code)] // The test includes this file for `Gallery` only.
fn main() {
    gpui_platform::application().with_assets(Assets).run(|cx| {
        init(cx);
        let bounds = gpui::Bounds::centered(None, size(px(1180.), px(760.)), cx);
        let options = gpui::WindowOptions {
            window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| cx.new(|cx| Gallery::new(window, cx)))
            .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| cx.quit()).detach();
    });
}
