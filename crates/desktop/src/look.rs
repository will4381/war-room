//! What the views share beyond `war-ui`: the column of a document, people, and keys that show on hover.

use gpui::{
    Div, ElementId, Empty, FontWeight, Pixels, SharedString, Stateful, StyledText, Window, div,
    prelude::*, px,
};
use war_ui::{color, tab, tooltip};

/// A stable portrait for a member or agent.
pub use war_ui::avatar::portrait;

use crate::session::Session;

/// Icons beside body text.
pub const GLYPH: Pixels = px(16.);
/// A comfortable line of text.
const MEASURE: Pixels = px(680.);

/// Where a line across the whole window begins: the first tab, and the way back from the reading view below it. The
/// window's own buttons end at 76 px, with a clear space after them. In full screen there are none.
pub fn leading(window: &Window) -> Pixels {
    if window.is_fullscreen() {
        px(16.)
    } else {
        px(100.)
    }
}

/// The space on both sides of a document. A narrow pane has less to give.
pub fn margin(session: &Session, window: &Window) -> Pixels {
    let pane = window.viewport_size().width - px(session.prefs.list_width);
    if pane < px(600.) { px(24.) } else { px(48.) }
}

/// The column of a document, and of everything that belongs to it.
pub fn column(margin: Pixels) -> Div {
    div()
        .w_full()
        .max_w(MEASURE + margin * 2.)
        .mx_auto()
        .px(margin)
}

/// The value of a property, as a button that changes it. `none` is the word for no value.
pub fn change(
    id: impl Into<ElementId>,
    name: &'static str,
    value: Option<SharedString>,
    none: &'static str,
) -> Stateful<Div> {
    let tint = if value.is_some() {
        color::TEXT
    } else {
        color::MUTED
    };
    let value = value.unwrap_or(none.into());
    let label = format!("{name}: {value}");
    let button = tab(id, "", false)
        .role(gpui::Role::Button)
        .aria_label(label);
    // Text directly in a flex row is cut without an ellipsis.
    let button = button.child(div().min_w_0().truncate().child(value));
    button
        .flex_shrink(1.)
        .min_w_0()
        .font_weight(FontWeight::NORMAL)
        .text_color(tint)
}

/// Quieter text beside or below something. It takes one line, whatever is in it. If that cuts it, all of it shows while
/// the pointer rests on it. Not for errors, nor for what somebody wrote for others to read: those are never cut.
pub fn one_line(id: impl Into<ElementId>, text: impl Into<SharedString>) -> Stateful<Div> {
    let text = text.into();
    let line = match text.contains(char::is_control) {
        true => text.split_whitespace().collect::<Vec<_>>().join(" ").into(),
        false => text,
    };
    let shown = StyledText::new(line.clone());
    let layout = shown.layout().clone();
    let el = div()
        .id(id)
        .role(gpui::Role::Label)
        .aria_value(line.clone())
        .min_w_0()
        .truncate();
    el.child(shown).tooltip(move |window, cx| {
        if layout.text() == *line {
            cx.new(|_| Empty).into()
        } else {
            tooltip(line.clone())(window, cx)
        }
    })
}

/// A word that leads somewhere, such as a view or a page.
pub fn nav(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    selected: bool,
) -> Stateful<Div> {
    tab(id, label, selected).h(px(30.)).px(px(11.))
}

/// Names a control and its key while the pointer rests on it.
pub fn hint(text: impl Into<SharedString>, control: impl IntoElement) -> Stateful<Div> {
    let text = text.into();
    div()
        .id(text.clone())
        .flex_none()
        .tooltip(tooltip(text))
        .child(control)
}

#[cfg(test)]
mod tests {
    use crate::layout_probe::LayoutProbe;
    use gpui::{Context, TestAppContext};

    use super::*;

    struct Page;

    impl Render for Page {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let long = "Two\nparagraphs, pasted.\r\n\r\n".repeat(20);
            // The shape of a notice: as wide as its text, up to a limit.
            let boxed = |id: &'static str, text: String| {
                let line = one_line(id, text).flex_1().layout_probe(id);
                div()
                    .absolute()
                    .max_w(px(300.))
                    .flex()
                    .child(div().size(px(16.)).flex_none())
                    .child(line)
            };
            div()
                .size_full()
                .child(boxed("short", "Saved.".into()))
                .child(boxed("long", long))
        }
    }

    #[gpui::test]
    fn quiet_text_takes_one_line(cx: &mut TestAppContext) {
        let (_, cx) = cx.add_window_view(|_, _| Page);
        cx.run_until_parked();
        let [short, long] =
            ["short", "long"].map(|id| crate::layout_probe::bounds(cx, id).unwrap().size);
        assert_eq!(short.height, long.height);
        assert!(short.width > px(20.) && short.width < px(200.), "{short:?}");
        assert_eq!(long.width, px(284.));
    }
}
