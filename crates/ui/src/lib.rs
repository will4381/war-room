//! War Room's tokens, type, icons, mark, status marks and controls. See `docs/design.md`.

pub mod avatar;
pub mod beam;
pub mod color;
mod controls;
mod icon;
mod mark;
pub mod orb;
mod status;
mod text;

pub use controls::*;
pub use icon::{Icon, icon};
pub use mark::{mark, mark_reveal, paint_mark};
pub use status::{Flow, Presence, Status, loader, meter, status, transmission};
pub use text::{FONT, MONO, Type, mono, sans};

use std::borrow::Cow;

use gpui::{App, AssetSource, Div, Result, SharedString, Styled, div};

/// Registers the embedded fonts and follows the OS reduced motion setting. Call once, before opening a window.
pub fn init(cx: &mut App) {
    cx.text_system()
        .add_fonts(text::FACES.map(Cow::Borrowed).to_vec())
        .expect("embedded fonts are valid");
    war_motion::init(cx);
    avatar::prepare();
}

/// The window's root element: size, background, text color, font and body type.
pub fn root() -> Div {
    div()
        .size_full()
        .bg(color::BG)
        .text_color(color::TEXT)
        .font(sans())
        .type_body()
}

/// Every embedded asset. Pass it to `Application::with_assets`.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            mark::PATH => Some(Cow::Borrowed(mark::SVG)),
            status::AFTERGLOW => Some(Cow::Borrowed(status::AFTERGLOW_SVG.as_bytes())),
            status::PACKET => Some(Cow::Borrowed(status::PACKET_SVG)),
            _ => Icon::ALL
                .iter()
                .find(|icon| icon.path() == path)
                .map(|icon| Cow::Borrowed(icon.svg())),
        })
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(Icon::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|name| name.starts_with(path))
            .map(Into::into)
            .collect())
    }
}
