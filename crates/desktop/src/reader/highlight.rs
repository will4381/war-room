//! Syntax colors for code blocks: mostly weight and shade, with one accent for literals.

use std::{ops::Range, str::FromStr, sync::LazyLock};

use gpui::{FontWeight, HighlightStyle, rgb};
use syntect::{
    easy::HighlightLines,
    highlighting::{
        Color, FontStyle, ScopeSelectors, StyleModifier, Theme, ThemeItem, ThemeSettings,
    },
    parsing::SyntaxSet,
    util::LinesWithEndings,
};

/// Beyond these, code is shown plain: highlighting runs on the UI thread, and long lines are the slow case.
const MAX_BYTES: usize = 64 * 1024;
const MAX_LINE: usize = 2000;

static SYNTAXES: LazyLock<SyntaxSet> = LazyLock::new(SyntaxSet::load_defaults_newlines);
static THEME: LazyLock<Theme> = LazyLock::new(|| {
    let plain = FontStyle::empty();
    let item = |scope: &str, rgb: u32, font: FontStyle| ThemeItem {
        scope: ScopeSelectors::from_str(scope).unwrap_or_default(),
        style: StyleModifier {
            foreground: Some(color(rgb)),
            background: None,
            font_style: Some(font),
        },
    };
    Theme {
        settings: ThemeSettings {
            foreground: Some(color(0xdcdcdc)),
            ..Default::default()
        },
        scopes: vec![
            item("string", 0xb5aa98, plain),
            item("constant, support.constant", 0xd9966b, plain),
            item("keyword, storage", 0xdcdcdc, FontStyle::BOLD),
            item("keyword.operator, punctuation", 0x9a958d, plain),
            item("entity.name, support.function", 0xdcdcdc, plain),
            item(
                "comment, punctuation.definition.comment",
                0x8a8680,
                FontStyle::ITALIC,
            ),
            item("markup.inserted", 0x22f566, plain),
            item("markup.deleted", 0xf0682a, plain),
            item("meta.diff.range, meta.diff.header", 0x3f8ae6, plain),
        ],
        ..Default::default()
    }
});

fn color(rgb: u32) -> Color {
    let [_, r, g, b] = rgb.to_be_bytes();
    Color { r, g, b, a: 255 }
}

/// Styled ranges for `code`, or none if the language is unknown or the code is too big.
pub fn highlight(code: &str, language: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    // The bundled grammars lack these, so they borrow the closest one.
    let token = match language.to_ascii_lowercase().as_str() {
        "ts" | "tsx" | "jsx" | "mts" | "typescript" => "js",
        "jsonc" | "json5" => "json",
        "toml" | "ini" => "properties",
        "zsh" | "shell" | "console" => "sh",
        _ => language,
    };
    let mut ranges: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    if token.is_empty() || code.len() > MAX_BYTES || code.lines().any(|l| l.len() > MAX_LINE) {
        return ranges;
    }
    let Some(syntax) = SYNTAXES.find_syntax_by_token(token) else {
        return ranges;
    };
    let mut lines = HighlightLines::new(syntax, &THEME);
    let mut at = 0;
    for line in LinesWithEndings::from(code) {
        // A grammar can fail on odd input. The rest stays plain.
        let Ok(parts) = lines.highlight_line(line, &SYNTAXES) else {
            break;
        };
        for (style, text) in parts {
            let Color { r, g, b, .. } = style.foreground;
            let style = HighlightStyle {
                color: Some(rgb(u32::from_be_bytes([0, r, g, b])).into()),
                font_weight: (style.font_style.contains(FontStyle::BOLD))
                    .then_some(FontWeight::SEMIBOLD),
                font_style: (style.font_style.contains(FontStyle::ITALIC))
                    .then_some(gpui::FontStyle::Italic),
                ..Default::default()
            };
            let end = at + text.len();
            match ranges.last_mut() {
                Some((range, last)) if *last == style => range.end = end,
                _ => ranges.push((at..end, style)),
            }
            at = end;
        }
    }
    ranges
}
