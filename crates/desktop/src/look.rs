//! What the views share beyond `war-ui`: the column of a document, people, and keys that show on hover.

use gpui::{Div, ElementId, FontWeight, Pixels, SharedString, Stateful, Window, div, prelude::*, px, relative};
use war_ui::{Icon, Presence, Type, color, icon, presence, tab, tooltip};

use crate::session::Session;

/// Icons beside body text.
pub const GLYPH: Pixels = px(16.);
/// Puts the word of a quiet button in line with the text around it.
pub const QUIET_INSET: Pixels = px(-11.);
/// The same for a tab.
pub const TAB_INSET: Pixels = px(-9.);
/// Puts the icon of an icon button in line with an edge.
pub const ICON_INSET: Pixels = px(-6.);
/// A comfortable line of text.
const MEASURE: Pixels = px(680.);

/// The space on both sides of a document. A narrow pane has less to give.
pub fn margin(session: &Session, window: &Window) -> Pixels {
    let pane = window.viewport_size().width - px(session.prefs.list_width);
    if pane < px(600.) { px(24.) } else { px(48.) }
}

/// The column of a document, and of everything that belongs to it.
pub fn column(margin: Pixels) -> Div {
    div().w_full().max_w(MEASURE + margin * 2.).mx_auto().px(margin)
}

/// The named facts below the title of a document. Two share a line where there is room.
pub fn properties() -> Div {
    div().flex().flex_wrap()
}

/// One of them. The left one of a line gets more of it.
pub fn property(glyph: impl IntoElement, name: &'static str, left: bool, value: impl IntoElement) -> Div {
    let (share, least) = if left { (0.56, 320.) } else { (0.44, 240.) };
    div()
        .flex()
        .flex_grow(1.)
        .flex_shrink_0()
        .flex_basis(relative(share))
        .min_w(px(least))
        .items_center()
        .h(px(30.))
        .child(div().flex().flex_none().justify_center().w(GLYPH).mr(px(8.)).child(glyph))
        .child(div().w(px(76.)).flex_none().text_color(color::FAINT).child(name))
        .child(div().flex().flex_1().min_w_0().child(value))
}

/// The value of a property, as a button that changes it. `none` is the word for no value.
pub fn change(
    id: impl Into<ElementId>,
    name: &'static str,
    value: Option<SharedString>,
    none: &'static str,
) -> Stateful<Div> {
    let tint = if value.is_some() { color::TEXT } else { color::FAINT };
    let value = value.unwrap_or(none.into());
    let label = format!("{name}: {value}");
    let button = tab(id, value, false).role(gpui::Role::Button).aria_label(label);
    button.flex_shrink(1.).min_w_0().truncate().ml(TAB_INSET).font_weight(FontWeight::NORMAL).text_color(tint)
}

/// Names a control and its key while the pointer rests on it.
pub fn hint(text: impl Into<SharedString>, control: impl IntoElement) -> Stateful<Div> {
    let text = text.into();
    div().id(text.clone()).flex_none().tooltip(tooltip(text)).child(control)
}

/// Somebody as a circle: a person by their initial, an agent by its icon. The dot tells whether they are here.
pub fn avatar(name: &str, agent: bool, state: Presence) -> Div {
    let initial: String = name.chars().take(1).flat_map(char::to_uppercase).collect();
    let face = div().size(px(24.)).flex().items_center().justify_center().rounded_full().bg(color::FRAME);
    let face = if agent {
        face.child(icon(Icon::Bot, color::MUTED))
    } else {
        face.type_label().font_weight(FontWeight::MEDIUM).text_color(color::TEXT).child(initial)
    };
    // The ring around the dot has the color of the page.
    let dot = div().absolute().right(px(-4.)).bottom(px(-3.)).p(px(1.)).rounded_full().bg(color::BG);
    div().relative().flex_none().child(face).child(dot.child(presence(state)))
}
