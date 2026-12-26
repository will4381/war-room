use gpui::{
    AnimationExt, AnyView, App, BorderStyle, ClickEvent, Context, Div, ElementId, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Pixels, Render, RenderOnce, Rgba, Role,
    SharedString, Stateful, StatefulInteractiveElement, Styled, Toggled, Window, canvas, div,
    outline, prelude::FluentBuilder, px, transparent_black, white,
};
use war_motion::snap;

use crate::{Icon, Type, color, icon, sans, status::paint_done};

/// The corner radius of controls, rows and panels.
pub const RADIUS: Pixels = px(6.);

/// The height of a `row`, for lists that compute their own.
pub const ROW: Pixels = px(32.);

type OnClick = Box<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(Clone, Copy, Default, PartialEq)]
enum Look {
    #[default]
    Default,
    Primary,
    Quiet,
    Danger,
}

/// A text label with an optional shortcut hint. Standalone glyphs use `IconButton`.
/// Space and Return press the button when it has focus.
#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    label: SharedString,
    aria_label: Option<SharedString>,
    look: Look,
    plain: bool,
    key: Option<SharedString>,
    disabled: bool,
    on_click: Option<OnClick>,
}

impl Button {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            aria_label: None,
            look: Look::Default,
            plain: false,
            key: None,
            disabled: false,
            on_click: None,
        }
    }

    /// Name the subject for screen readers when it already appears beside the button.
    pub fn aria_label(mut self, name: impl Into<SharedString>) -> Self {
        self.aria_label = Some(name.into());
        self
    }

    /// The one main action of a view.
    pub fn primary(self) -> Self {
        Self {
            look: Look::Primary,
            ..self
        }
    }

    /// A softer label on the same fill, for secondary actions.
    pub fn quiet(self) -> Self {
        Self {
            look: Look::Quiet,
            ..self
        }
    }

    /// Destructive.
    pub fn danger(self) -> Self {
        Self {
            look: Look::Danger,
            ..self
        }
    }

    /// An inline text action on a settings row. Preserve the hit target and keyboard ring.
    pub fn text(self) -> Self {
        Self {
            plain: true,
            ..self
        }
    }

    /// Shows a shortcut after the label. It does not bind the key.
    pub fn key(self, key: impl Into<SharedString>) -> Self {
        Self {
            key: Some(key.into()),
            ..self
        }
    }

    pub fn disabled(self, disabled: bool) -> Self {
        Self { disabled, ..self }
    }

    pub fn on_click(self, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        Self {
            on_click: Some(Box::new(on_click)),
            ..self
        }
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        // Resting background and text, then hovered. A key press drops GPUI's hover background but keeps its text
        // color, so each must read well with the other's resting value.
        let (bg, text, hover_bg, hover_text): (Hsla, Hsla, Hsla, Hsla) = match self.look {
            Look::Default => (
                color::CONTROL.into(),
                color::TEXT.into(),
                color::CONTROL_HOVER.into(),
                color::TEXT.into(),
            ),
            Look::Primary => (
                color::TEXT.into(),
                color::BG.into(),
                white(),
                color::BG.into(),
            ),
            Look::Quiet => (
                color::CONTROL.into(),
                color::MUTED.into(),
                color::CONTROL_HOVER.into(),
                color::TEXT.into(),
            ),
            Look::Danger => (
                color::CONTROL.into(),
                color::ACTION.into(),
                Hsla::from(color::ACTION).opacity(0.18),
                color::ACTION.into(),
            ),
        };
        let (bg, text, hover_bg) = if self.plain {
            let label = if self.look == Look::Primary {
                color::TEXT.into()
            } else {
                text
            };
            (transparent_black(), label, color::HOVER.into())
        } else {
            (bg, text, hover_bg)
        };
        let live = !self.disabled;
        focusable(self.id, live)
            .role(Role::Button)
            .aria_label(self.aria_label.unwrap_or_else(|| self.label.clone()))
            .h(px(28.))
            .px(px(10.))
            .gap(px(6.))
            .font_weight(FontWeight::MEDIUM)
            .bg(bg)
            .text_color(text)
            .when(live, |el| {
                el.hover(move |s| s.bg(hover_bg).text_color(hover_text))
                    .active(|s| s.opacity(0.8))
            })
            .when(!live, |el| el.opacity(0.4))
            .child(self.label)
            .children(
                self.key
                    .map(|key| div().type_micro().opacity(0.8).child(key)),
            )
            .when_some(self.on_click.filter(|_| live), |el, on_click| {
                el.on_click(on_click)
            })
    }
}

/// A 28 px square icon button. The label is its tooltip and accessible name.
#[derive(IntoElement)]
pub struct IconButton {
    id: ElementId,
    icon: Icon,
    label: SharedString,
    selected: bool,
    plain: bool,
    disabled: bool,
    on_click: Option<OnClick>,
}

impl IconButton {
    pub fn new(id: impl Into<ElementId>, icon: Icon, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            selected: false,
            plain: false,
            disabled: false,
            on_click: None,
        }
    }

    /// Held down, such as while its menu is open.
    pub fn selected(self, selected: bool) -> Self {
        Self { selected, ..self }
    }

    /// Match the text actions on a Settings row. Keep the hit area, focus and hover.
    pub fn plain(self) -> Self {
        Self {
            plain: true,
            ..self
        }
    }

    pub fn disabled(self, disabled: bool) -> Self {
        Self { disabled, ..self }
    }

    pub fn on_click(self, on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        Self {
            on_click: Some(Box::new(on_click)),
            ..self
        }
    }
}

impl RenderOnce for IconButton {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let live = !self.disabled;
        let glyph = icon(
            self.icon,
            if self.selected {
                color::TEXT
            } else {
                color::MUTED
            },
        )
        .size(px(16.));
        focusable(self.id, live)
            .role(Role::Button)
            .aria_label(self.label.clone())
            .group("control")
            .size(px(28.))
            .justify_center()
            .when(self.selected || !self.plain, |el| {
                el.bg(if self.selected {
                    color::CONTROL_SELECTED
                } else {
                    color::CONTROL
                })
            })
            .when(live && !self.selected, |el| {
                el.hover(|s| {
                    s.bg(if self.plain {
                        color::HOVER
                    } else {
                        color::CONTROL_HOVER
                    })
                })
            })
            .when(live, |el| el.active(|s| s.opacity(0.8)))
            .when(!live, |el| el.opacity(0.4))
            .child(if live {
                glyph.group_hover("control", |s| s.text_color(color::TEXT))
            } else {
                glyph
            })
            .tooltip(tooltip(self.label))
            .when_some(self.on_click.filter(|_| live), |el, on_click| {
                el.on_click(on_click)
            })
    }
}

/// A checkbox with its label. Clicking either toggles it: update `checked` in `on_click`.
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let label = label.into();
    let square =
        div()
            .size(px(14.))
            .flex_none()
            .with_spring("check", snap(checked), move |el, phase| {
                el.child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            if phase.0 > 0. {
                                paint_done(bounds, phase.0, color::TEXT, window);
                            } else {
                                window.paint_quad(
                                    outline(bounds, color::FAINT, BorderStyle::Solid)
                                        .corner_radii(bounds.size.width / 5.),
                                );
                            }
                        },
                    )
                    .size_full(),
                )
            });
    focusable(id.into(), true)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .h(px(28.))
        .px(px(4.))
        .gap(px(8.))
        .child(square)
        .child(div().min_w_0().truncate().child(label))
}

/// One tab, on the fill of a quiet button, and a brighter one when selected. The weight stays the same, so that
/// selection never moves the tabs beside it.
pub fn tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    bare_tab(id, label, selected, color::CONTROL_HOVER).bg(if selected {
        color::CONTROL_SELECTED
    } else {
        color::CONTROL
    })
}

/// A tab that is only its text until it is hovered or selected, for the top line of a window.
pub fn text_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    // More than its hover, so that nobody has to look for the selected one.
    let chosen = Rgba {
        a: 0.14,
        ..color::TEXT
    };
    bare_tab(id, label, selected, color::HOVER).when(selected, |el| el.bg(chosen))
}

/// GPUI takes one hover style per element, so the fill for it comes in here.
fn bare_tab(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
    hover: Rgba,
) -> Stateful<Div> {
    let label = label.into();
    focusable(id.into(), true)
        .role(Role::Tab)
        .aria_label(label.clone())
        .aria_selected(selected)
        .h(px(28.))
        .px(px(8.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(if selected { color::TEXT } else { color::MUTED })
        .when(!selected, |el| {
            el.hover(|s| s.bg(hover).text_color(color::TEXT))
        })
        .child(label)
}

/// A flat [`ROW`] px list row. Give it `aria_label`, children and `on_click`. The list owns keyboard selection, and
/// insets its rows by 8 px, so that the rounded highlight stands clear of the edge.
pub fn row(id: impl Into<ElementId>, selected: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::ListItem)
        .aria_selected(selected)
        .relative()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .h(ROW)
        .flex_none()
        .rounded(RADIUS)
        .px(px(8.))
        .gap(px(8.))
        .when(selected, |el| el.bg(color::FRAME))
        .when(!selected, |el| el.hover(|s| s.bg(color::HOVER)))
}

/// A borderless field. Focus is indicated by the caret, never a change in the surface.
pub fn field() -> Div {
    div()
        .flex()
        .items_center()
        .w_full()
        .min_w_0()
        .min_h(px(32.))
        .px(px(11.))
        .py(px(6.))
        .gap(px(8.))
        .rounded(RADIUS)
        .bg(color::CONTROL)
}

/// A quiet label above a group of rows, aligned with their text.
pub fn section(label: impl Into<SharedString>) -> Div {
    div()
        .px(px(8.))
        .py(px(6.))
        .type_label()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color::FAINT)
        .child(label.into())
}

/// A small state word.
pub fn tag(label: impl Into<SharedString>, color: impl Into<Hsla>) -> Div {
    let color = color.into();
    div()
        .flex_none()
        .px(px(6.))
        .rounded(px(4.))
        .type_micro()
        .font_weight(FontWeight::MEDIUM)
        .text_color(color)
        .bg(color.opacity(0.12))
        .child(label.into())
}

/// A keyboard shortcut, such as `⌘K`.
pub fn keycap(keys: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(4.))
        .rounded(px(4.))
        .type_micro()
        .text_color(color::FAINT)
        .bg(color::HOVER)
        .child(keys.into())
}

pub fn separator() -> Div {
    div().w_full().h(px(1.)).flex_none().bg(color::FRAME)
}

pub fn separator_vertical() -> Div {
    div().h_full().w(px(1.)).flex_none().bg(color::FRAME)
}

/// For `.tooltip(..)` on any element with an id.
pub fn tooltip(
    label: impl Into<SharedString>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    struct Tooltip(SharedString);

    impl Render for Tooltip {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Tooltips render outside the root element, so they set their own font.
            div()
                .font(sans())
                .type_label()
                .max_w(px(420.))
                .px(px(8.))
                .py(px(4.))
                .rounded(RADIUS)
                .bg(color::PANEL)
                .border_1()
                .border_color(color::FRAME)
                .text_color(color::TEXT)
                .child(self.0.clone())
        }
    }

    let label = label.into();
    move |_, cx| gpui::AppContext::new(cx, |_| Tooltip(label.clone())).into()
}

/// The shared base of controls. The border is always there, so the focus ring does not move anything.
fn focusable(id: ElementId, live: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .rounded(RADIUS)
        .border_1()
        .border_color(transparent_black())
        .when(live, |el| {
            el.tab_stop(true)
                .focusable()
                .focus_visible(|s| s.border_color(color::ACTION))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        InputEvent, KeyUpEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point,
    };

    #[derive(Default)]
    struct Form {
        pressed: usize,
        disabled: bool,
        checked: bool,
    }

    impl Render for Form {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .flex()
                .flex_col()
                .child(
                    Button::new("go", "Go")
                        .disabled(self.disabled)
                        .on_click(cx.listener(|form, _, _, cx| {
                            form.pressed += 1;
                            cx.notify();
                        })),
                )
                .child(
                    checkbox("check", self.checked, "Check").on_click(cx.listener(
                        |form, _, _, cx| {
                            form.checked = !form.checked;
                            cx.notify();
                        },
                    )),
                )
        }
    }

    struct AtRest;

    impl Render for AtRest {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            // Clear of the pointer, which starts in the corner.
            div()
                .flex()
                .flex_col()
                .p(px(8.))
                .child(Button::new("primary", "Run").primary())
                .child(Button::new("default", "Open"))
                .child(Button::new("quiet", "Cancel").quiet().key("esc"))
                .child(Button::new("danger", "Delete").danger())
                .child(IconButton::new("icon", Icon::Cross, "Dismiss"))
                .child(IconButton::new("held", Icon::Cross, "Menu").selected(true))
                .child(tab("tab", "Files", false))
                .child(tab("chosen", "Rooms", true))
                .child(field())
        }
    }

    #[gpui::test]
    fn fields_and_secondary_controls_share_one_fill_at_rest(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| AtRest);
        let mut quads = cx.update(|window, _| window.painted_quads());
        // GPUI draws rounded corners as masked edge strips. Sample only the
        // part that paints the center, once per control.
        quads.retain(|quad| quad.content_mask.bounds.contains(&quad.bounds.center()));
        quads.sort_by(|a, b| a.bounds.origin.y.partial_cmp(&b.bounds.origin.y).unwrap());
        let fills: Vec<_> = quads.iter().map(|quad| quad.background).collect();
        let expected = [
            color::TEXT,
            color::CONTROL,
            color::CONTROL,
            color::CONTROL,
            color::CONTROL,
            color::CONTROL_SELECTED,
            color::CONTROL,
            color::CONTROL_SELECTED,
            color::CONTROL,
        ];
        assert_eq!(fills, expected.map(gpui::Background::from));
    }

    /// GPUI clicks on key up, which `simulate_keystrokes` does not send.
    fn press(cx: &mut VisualTestContext, key: &'static str) {
        cx.simulate_keystrokes(key);
        let keystroke = Keystroke::parse(key).unwrap();
        cx.update(|window, cx| {
            window.dispatch_event(KeyUpEvent { keystroke }.to_platform_input(), cx)
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn controls_answer_mouse_and_keyboard_unless_disabled(cx: &mut TestAppContext) {
        let (form, cx) = cx.add_window_view(|_, _| Form::default());
        let (button, check) = (point(px(12.), px(14.)), point(px(12.), px(42.)));

        cx.simulate_click(button, Modifiers::none());
        cx.simulate_click(check, Modifiers::none());
        form.read_with(cx, |form, _| {
            assert_eq!((form.pressed, form.checked), (1, true))
        });

        cx.update(|window, cx| {
            window.blur(cx);
            window.focus_next(cx);
        });
        press(cx, "enter");
        press(cx, "space");
        assert_eq!(form.read_with(cx, |form, _| form.pressed), 3);

        form.update(cx, |form, cx| {
            form.disabled = true;
            cx.notify();
        });
        cx.run_until_parked();
        cx.simulate_click(button, Modifiers::none());
        assert_eq!(form.read_with(cx, |form, _| form.pressed), 3);

        cx.update(|window, cx| {
            window.blur(cx);
            window.focus_next(cx);
        });
        press(cx, "space");
        form.read_with(cx, |form, _| {
            assert_eq!(
                (form.pressed, form.checked),
                (3, false),
                "focus skips the button"
            )
        });
    }
}
