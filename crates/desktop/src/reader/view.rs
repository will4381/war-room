//! Draws parsed blocks.

use std::{rc::Rc, time::Duration};

use gpui::{
    App, ClipboardItem, Context, Div, FocusHandle, Font, FontWeight, HighlightStyle,
    InteractiveText, Pixels, Render, Role, SharedString, StyledText, TextRun, Toggled, Window, div,
    prelude::*, px, rems,
};

use war_ui::{Icon, RADIUS, Type as _, color, icon, sans};

use super::{
    highlight::highlight,
    parse::{Alignment, Block, BlockQuoteKind, Code, Inline, Item},
};

/// The narrowest and widest text in a table column, and the least it keeps before the table scrolls. In rems.
const COLUMN: (f32, f32, f32) = (2., 24., 9.);
/// The space on both sides of a table cell, in rems.
const CELL: f32 = 0.625;

/// A block with the space that separates it from the one before.
pub fn spaced(blocks: &[Rc<Block>], ix: usize, tight: bool) -> impl IntoElement + use<> {
    let gap = match (ix.checked_sub(1).map(|ix| &*blocks[ix]), &*blocks[ix]) {
        (None, _) => 0.,
        (Some(Block::Heading(..)), Block::Heading(..)) => 12.,
        (_, Block::Heading(1 | 2, _)) => 32.,
        (_, Block::Heading(..)) => 24.,
        (Some(Block::Heading(..)), _) => 8.,
        (_, Block::Rule) | (Some(Block::Rule), _) => 24.,
        _ if tight => 4.,
        _ => 14.,
    };
    div()
        .id(("block", ix))
        .w_full()
        .min_w_0()
        .pt(px(gap))
        .type_prose()
        .child(BlockView(blocks[ix].clone()))
}

fn stack(blocks: &[Rc<Block>], tight: bool) -> Div {
    div()
        .w_full()
        .min_w_0()
        .children((0..blocks.len()).map(|ix| spaced(blocks, ix, tight)))
}

#[derive(IntoElement)]
struct BlockView(Rc<Block>);

impl RenderOnce for BlockView {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        match &*self.0 {
            Block::Heading(level, text) => heading(*level, text).into_any_element(),
            Block::Paragraph(text) => InlineView(text.clone()).into_any_element(),
            Block::Code(code) => CodeView(code.clone()).into_any_element(),
            Block::List(start, items) => list(*start, items).into_any_element(),
            Block::Quote(kind, blocks) => quote(*kind, blocks).into_any_element(),
            Block::Footnote(label, blocks) => div()
                .flex()
                .gap(px(10.))
                .text_color(color::MUTED)
                .child(
                    div()
                        .flex_none()
                        .child(SharedString::from(format!("[{label}]"))),
                )
                .child(stack(blocks, true).flex_1())
                .into_any_element(),
            Block::Table(aligns, rows) => table(aligns, rows, window).into_any_element(),
            Block::Rule => div().h(px(1.)).w_full().bg(color::FRAME).into_any_element(),
        }
    }
}

fn heading(level: usize, text: &Rc<Inline>) -> impl IntoElement {
    div()
        .id("heading")
        .role(Role::Heading)
        .aria_level(level)
        .aria_label(text.text.clone())
        .map(|el| match level {
            1 => el.type_display(),
            2 => el.type_heading(),
            3 => el.type_title(),
            _ => el.font_weight(FontWeight::SEMIBOLD),
        })
        .when(level > 4, |el| el.text_color(color::MUTED))
        .child(InlineView(text.clone()))
}

fn list(start: Option<u64>, items: &[Item]) -> impl IntoElement {
    let count = items.len();
    let last = start.unwrap_or(0).saturating_add(count as u64).to_string();
    // The widest digit is 9.3px at this size, and the period 3.7px.
    let marker = if start.is_some() {
        9.3 * last.len() as f32 + 4.
    } else {
        12.
    };
    // An item with several paragraphs needs air around it, or the items run together.
    let tight = items.iter().all(|item| {
        let mut rest = item.blocks.iter().skip(1);
        rest.all(|block| matches!(**block, Block::List(..)))
    });
    div()
        .id("list")
        .role(Role::List)
        .w_full()
        .flex()
        .flex_col()
        .gap(px(if tight { 4. } else { 12. }))
        .children(items.iter().enumerate().map(|(ix, item)| {
            div()
                .id(("item", ix))
                .role(Role::ListItem)
                .aria_position_in_set(ix + 1)
                .aria_size_of_set(count)
                .w_full()
                .flex()
                .gap(px(10.))
                .child(match (item.checked, start) {
                    (Some(checked), _) => checkbox(checked).into_any_element(),
                    (None, Some(start)) => div()
                        .flex_none()
                        .w(rems(marker / 16.))
                        .text_right()
                        .text_color(color::MUTED)
                        .child(format!("{}.", start.saturating_add(ix as u64)))
                        .into_any_element(),
                    (None, None) => div()
                        .flex_none()
                        .w(rems(marker / 16.))
                        .text_center()
                        .text_color(color::MUTED)
                        .child("•")
                        .into_any_element(),
                })
                .child(stack(&item.blocks, tight).flex_1())
        }))
}

fn checkbox(checked: bool) -> impl IntoElement {
    div()
        .id("checkbox")
        .role(Role::CheckBox)
        .aria_label(if checked { "Done" } else { "Not done" })
        .aria_toggled(if checked {
            Toggled::True
        } else {
            Toggled::False
        })
        .flex_none()
        .mt(px(5.))
        .size(px(14.))
        .rounded(px(3.))
        .border_1()
        .border_color(if checked {
            color::SUCCESS
        } else {
            color::MUTED
        })
        .when(checked, |el| {
            el.bg(color::SUCCESS)
                .child(icon(Icon::Check, color::BG).size(px(12.)))
        })
}

fn quote(kind: Option<BlockQuoteKind>, blocks: &[Rc<Block>]) -> impl IntoElement {
    let alert = kind.map(|kind| match kind {
        BlockQuoteKind::Note => ("Note", color::WORKING),
        BlockQuoteKind::Tip => ("Tip", color::SUCCESS),
        BlockQuoteKind::Important => ("Important", color::REVIEW),
        BlockQuoteKind::Warning => ("Warning", color::REVIEW),
        BlockQuoteKind::Caution => ("Caution", color::ACTION),
    });
    div()
        .id("quote")
        .role(Role::Blockquote)
        .w_full()
        .pl(px(14.))
        .border_l_1()
        .border_color(alert.map_or(color::FRAME, |(_, color)| color))
        .when(alert.is_none(), |el| el.text_color(color::MUTED))
        .children(alert.map(|(name, color)| {
            div()
                .pb(px(4.))
                .type_body()
                .font_weight(FontWeight::MEDIUM)
                .text_color(color)
                .child(name)
        }))
        .child(stack(blocks, false))
}

/// The widest line of a cell. Measured in SemiBold, so that a header or bold text fits too.
fn measure(cell: &Inline, window: &Window) -> f32 {
    *cell.width.get_or_init(|| {
        let widths = cell.text.lines().map(|line| {
            let run = TextRun {
                len: line.len(),
                font: Font {
                    weight: FontWeight::SEMIBOLD,
                    ..sans()
                },
                color: color::TEXT.into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let text = SharedString::new(line);
            // The size of `type_body` when a rem is 16px. Rounded up, or the last word could wrap.
            let line = window.text_system().shape_line(text, px(14.), &[run], None);
            (f32::from(line.width) + 1.).ceil() / 16.
        });
        widths.fold(0., f32::max)
    })
}

fn table(aligns: &[Alignment], rows: &[Vec<Rc<Inline>>], window: &Window) -> impl IntoElement {
    let columns = aligns.len();
    // Each row lays itself out. They line up because a column has the same numbers in all of them.
    let widths: Vec<(f32, f32)> = (0..columns)
        .map(|column| {
            let cells = rows.iter().filter_map(|row| row.get(column));
            let text = cells.map(|cell| measure(cell, window)).fold(0., f32::max);
            let (least, most, floor) = COLUMN;
            let text = text.clamp(least, most);
            (text + 2. * CELL, text.min(floor) + 2. * CELL)
        })
        .collect();
    // Below this width the table scrolls sideways instead of squeezing its columns.
    let floor: f32 = widths.iter().map(|(_, floor)| floor).sum();
    let row = |ix: usize, cells: &[Rc<Inline>]| {
        div()
            .id(("row", ix))
            .role(Role::Row)
            .aria_row_index(ix)
            .flex()
            .w_full()
            .border_b_1()
            .border_color(color::FRAME)
            .when(ix == 0, |el| {
                el.font_weight(FontWeight::MEDIUM).text_color(color::MUTED)
            })
            .children(cells.iter().zip(&widths).enumerate().map(
                |(column, (cell, &(width, floor)))| {
                    div()
                        .id(("cell", column))
                        .role(if ix == 0 {
                            Role::ColumnHeader
                        } else {
                            Role::Cell
                        })
                        .aria_column_index(column)
                        .flex_basis(rems(width))
                        .flex_grow(width)
                        .flex_shrink(1.)
                        .min_w(rems(floor))
                        .px(rems(CELL))
                        .py(px(7.))
                        .map(|el| match aligns.get(column) {
                            Some(Alignment::Right) => el.text_right(),
                            Some(Alignment::Center) => el.text_center(),
                            _ => el,
                        })
                        .child(InlineView(cell.clone()))
                },
            ))
    };
    div()
        .id("table")
        .role(Role::Table)
        .aria_row_count(rows.len())
        .aria_column_count(columns)
        .w_full()
        .overflow_x_scroll()
        // Otherwise a vertical wheel over the table would move it sideways.
        .restrict_scroll_to_axis()
        .type_body()
        .child(
            div()
                .w_full()
                .min_w(rems(floor))
                .children(rows.iter().enumerate().map(|(ix, cells)| row(ix, cells))),
        )
}

#[derive(IntoElement)]
struct CodeView(Rc<Code>);

impl RenderOnce for CodeView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let code = self.0;
        let highlights = code
            .highlights
            .get_or_init(|| highlight(&code.text, &code.language))
            .clone();
        let copied = window.use_keyed_state("copied", cx, |_, _| false);
        let label = if *copied.read(cx) { "Copied" } else { "Copy" };
        let source = code.text.clone();
        let copy = div()
            .id("copy")
            .role(Role::Button)
            .aria_label("Copy code")
            .tab_index(0)
            .px(px(6.))
            .py(px(2.))
            .rounded(px(4.))
            .border_1()
            .border_color(gpui::transparent_black())
            .focus_visible(|el| el.border_color(color::MUTED))
            .bg(color::CONTROL)
            .text_color(color::MUTED)
            .hover(|el| el.bg(color::CONTROL_HOVER).text_color(color::TEXT))
            .cursor_pointer()
            .child(label)
            .on_click(move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(source.to_string()));
                copied.update(cx, |copied, cx| {
                    *copied = true;
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(Duration::from_millis(1500))
                            .await;
                        // The block may have scrolled away by now.
                        let _ = this.update(cx, |copied, cx| {
                            *copied = false;
                            cx.notify();
                        });
                    })
                    .detach();
                });
            });
        div()
            .w_full()
            .min_w_0()
            .rounded(RADIUS)
            .bg(color::PANEL)
            .border_1()
            .border_color(color::FRAME)
            .text_color(color::TEXT)
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .pl(px(12.))
                    .pr(px(6.))
                    .py(px(5.))
                    .type_label()
                    .text_color(color::FAINT)
                    .child(code.language.clone())
                    .child(copy),
            )
            .child(
                div()
                    .id("code")
                    .role(Role::Code)
                    .aria_value(code.text.clone())
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .whitespace_nowrap()
                    .px(px(12.))
                    .pb(px(12.))
                    .type_code()
                    .child(StyledText::new(code.text.clone()).with_highlights(highlights)),
            )
    }
}

#[derive(IntoElement)]
struct InlineView(Rc<Inline>);

impl RenderOnce for InlineView {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let inline = self.0;
        let text = StyledText::new(inline.text.clone());
        if inline.links.is_empty() {
            return div()
                .id("text")
                .role(Role::Label)
                .aria_value(inline.text.clone())
                .w_full()
                .min_w_0()
                .child(text.with_highlights(inline.highlights.iter().cloned()));
        }
        let count = inline.links.len();
        let focus = window.use_keyed_state(("links", count), cx, |_, cx| {
            (0..count)
                .map(|_| cx.focus_handle())
                .collect::<Vec<FocusHandle>>()
        });
        let focus = focus.read(cx).clone();
        // A new count gets the right number of tab stops when a document changes.
        let links = || inline.links.iter().zip(&focus).enumerate();
        let focused = links().find(|(_, (_, focus))| focus.is_focused(window));
        let mark = focused.map(|(_, ((range, _), _))| {
            let style = HighlightStyle {
                background_color: Some(gpui::Hsla::from(color::WORKING).opacity(0.35)),
                ..Default::default()
            };
            (range.clone(), style)
        });
        let highlights = gpui::combine_highlights(inline.highlights.iter().cloned(), mark);
        let (on_click, on_hover) = (inline.clone(), inline.clone());
        div()
            .id("text")
            .relative()
            .w_full()
            .min_w_0()
            // Text has one element for all its links. These give each one a tab stop and a name.
            .children(links().map(|(ix, ((range, url), focus))| {
                let url = url.clone();
                div()
                    .id(("link", ix))
                    .role(Role::Link)
                    .aria_label(SharedString::new(&inline.text[range.clone()]))
                    .aria_description(url.clone())
                    .track_focus(&focus.clone().tab_index(0).tab_stop(true))
                    .absolute()
                    .size(px(1.))
                    .on_click(move |_, _, cx| super::links::activate(&url, cx))
            }))
            .child(
                InteractiveText::new("body", text.with_highlights(highlights))
                    .on_click(
                        inline
                            .links
                            .iter()
                            .map(|(range, _)| range.clone())
                            .collect(),
                        move |ix, _, cx| super::links::activate(&on_click.links[ix].1, cx),
                    )
                    // The address, so a link cannot pose as another.
                    .tooltip(move |at, _, cx| {
                        let mut links = on_hover.links.iter();
                        let (_, url) = links.find(|(range, _)| range.contains(&at))?;
                        let tip = Tip(url.clone());
                        Some(cx.new(|_| tip).into())
                    }),
            )
    }
}

struct Tip(SharedString);

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        const WIDTH: Pixels = px(480.);
        // Tooltips render outside the root element, so they set their own font.
        div()
            .max_w(WIDTH)
            .font(sans())
            .px(px(8.))
            .py(px(4.))
            .rounded(RADIUS)
            .bg(color::PANEL)
            .border_1()
            .border_color(color::FRAME)
            .type_label()
            .text_color(color::TEXT)
            .child(self.0.clone())
    }
}
