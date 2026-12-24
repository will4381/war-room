use gpui::{Font, FontFeatures, FontWeight, Styled, font, rems};

/// The embedded family for everything but code. Weights 400, 500 and 600, plus italics at 400 and 600.
pub const FONT: &str = "Relative Grotesque";

/// The embedded family for code blocks. Weights 400, 500 and 600, plus 400 italic.
pub const MONO: &str = "Relative Mono";

// Static faces, because GPUI loads only the default weight of a variable font.
pub(crate) const FACES: [&[u8]; 9] = [
    include_bytes!("../../../assets/fonts/RelativeGrotesque-Regular.ttf"),
    include_bytes!("../../../assets/fonts/RelativeGrotesque-Medium.ttf"),
    include_bytes!("../../../assets/fonts/RelativeGrotesque-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/RelativeGrotesque-Italic.ttf"),
    include_bytes!("../../../assets/fonts/RelativeGrotesque-SemiBoldItalic.ttf"),
    include_bytes!("../../../assets/fonts/RelativeMono-Regular.ttf"),
    include_bytes!("../../../assets/fonts/RelativeMono-Medium.ttf"),
    include_bytes!("../../../assets/fonts/RelativeMono-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/RelativeMono-Italic.ttf"),
];

/// Relative Grotesque at regular weight. Text shows as written: `->` stays two characters.
pub fn sans() -> Font {
    plain(FONT)
}

/// Relative Mono at regular weight, without coding ligatures. For code blocks only.
pub fn mono() -> Font {
    plain(MONO)
}

fn plain(family: &'static str) -> Font {
    Font {
        features: FontFeatures::disable_ligatures(),
        ..font(family)
    }
}

/// The type scale. Each step sets size and leading together, in rems.
pub trait Type: Styled + Sized {
    fn type_micro(self) -> Self {
        set(self, 11., 16.)
    }
    fn type_label(self) -> Self {
        set(self, 12., 16.)
    }
    fn type_body(self) -> Self {
        set(self, 14., 20.)
    }
    fn type_prose(self) -> Self {
        set(self, 15., 24.)
    }
    fn type_title(self) -> Self {
        set(self, 18., 24.).font_weight(FontWeight::SEMIBOLD)
    }
    fn type_heading(self) -> Self {
        set(self, 22., 28.).font_weight(FontWeight::SEMIBOLD)
    }
    fn type_display(self) -> Self {
        set(self, 26., 32.).font_weight(FontWeight::SEMIBOLD)
    }
    /// Relative Mono, for code blocks. The other steps keep the inherited family.
    fn type_code(self) -> Self {
        set(self.font(mono()), 13., 20.)
    }
}

impl<E: Styled> Type for E {}

fn set<E: Styled>(element: E, size: f32, leading: f32) -> E {
    element
        .text_size(rems(size / 16.))
        .line_height(rems(leading / 16.))
}
