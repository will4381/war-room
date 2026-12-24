//! Measures, paints and hit-tests the text of an [`Input`].

use std::ops::Range;

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, Element, ElementId, ElementInputHandler, Entity, Font,
    GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseButton, MouseMoveEvent, MouseUpEvent,
    Pixels, Point, SharedString, Style, TextAlign, TextRun, Window, WrappedLine, fill, point, px,
    relative, size,
};

use war_ui::color;

use super::Input;

/// Everything besides the text that decides how it is shaped.
#[derive(Clone, PartialEq)]
pub(super) struct Metrics {
    font: Font,
    font_size: Pixels,
    line_height: Pixels,
    color: Hsla,
    wrap: Option<Pixels>,
}

/// One line of text, which can wrap into several rows.
struct Line {
    start: usize,
    top: Pixels,
    shaped: WrappedLine,
}

impl Line {
    /// The byte ranges of the rows, relative to the line.
    fn rows(&self) -> impl Iterator<Item = Range<usize>> {
        let layout = &self.shaped.unwrapped_layout;
        let breaks = self
            .shaped
            .wrap_boundaries
            .iter()
            .map(|at| layout.runs[at.run_ix].glyphs[at.glyph_ix].index);
        let ends = breaks.clone().chain([self.shaped.len()]);
        [0].into_iter().chain(breaks).zip(ends).map(|(a, b)| a..b)
    }
}

/// The shaped text. Kept between frames, so an unchanged input costs no shaping.
#[derive(Default)]
pub(super) struct Layout {
    text: SharedString,
    metrics: Option<Metrics>,
    lines: Vec<Line>,
    pub line_height: Pixels,
    pub width: Pixels,
}

impl Layout {
    pub fn height(&self) -> Pixels {
        self.lines.last().map_or(px(0.), |line| {
            line.top + line.shaped.size(self.line_height).height
        })
    }

    /// Reshapes only the lines that changed.
    fn update(&mut self, text: SharedString, metrics: &Metrics, window: &Window) {
        let same_metrics = self.metrics.as_ref() == Some(metrics);
        if same_metrics && self.text == text {
            return;
        }
        if !same_metrics {
            self.lines.clear();
        }
        let new: Vec<&str> = text.split('\n').collect();
        let old = &self.lines;
        let most = old.len().min(new.len());
        let same = |(line, text): &(&Line, &&str)| line.shaped.text == **text;
        let head = old.iter().zip(&new).take_while(same).count();
        let tail = old.iter().rev().zip(new.iter().rev()).take(most - head);
        let tail = tail.take_while(same).count();

        let shape = |text: &&str| {
            let run = TextRun {
                len: text.len(),
                font: metrics.font.clone(),
                color: metrics.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped = window.text_system().shape_text(
                SharedString::new(*text),
                metrics.font_size,
                &[run],
                metrics.wrap,
                None,
            );
            Line {
                start: 0,
                top: px(0.),
                // Shaping fails only when no font loads at all.
                shaped: shaped
                    .ok()
                    .and_then(|lines| lines.into_iter().next())
                    .unwrap_or_default(),
            }
        };
        let changed: Vec<Line> = new[head..new.len() - tail].iter().map(shape).collect();
        let end = self.lines.len() - tail;
        self.lines.splice(head..end, changed);

        let (mut start, mut top) = (0, px(0.));
        self.width = px(0.);
        for (line, text) in self.lines.iter_mut().zip(&new) {
            (line.start, line.top) = (start, top);
            let size = line.shaped.size(metrics.line_height);
            start += text.len() + 1;
            top += size.height;
            self.width = self.width.max(size.width);
        }
        self.line_height = metrics.line_height;
        self.metrics = Some(metrics.clone());
        self.text = text;
    }

    /// The top left of the caret at a byte index.
    pub fn position(&self, ix: usize) -> Point<Pixels> {
        let after = self.lines.partition_point(|line| line.start <= ix);
        let Some(line) = self.lines.get(after.saturating_sub(1)) else {
            return Point::default();
        };
        let ix = (ix - line.start).min(line.shaped.len());
        let at = line.shaped.position_for_index(ix, self.line_height);
        at.unwrap_or_default() + point(px(0.), line.top)
    }

    /// The byte index nearest to a point.
    pub fn index_at(&self, at: Point<Pixels>) -> usize {
        let y = at.y.clamp(px(0.), (self.height() - px(1.)).max(px(0.)));
        let after = self.lines.partition_point(|line| line.top <= y);
        let Some(line) = self.lines.get(after.saturating_sub(1)) else {
            return 0;
        };
        let at = point(at.x.max(px(0.)), y - line.top);
        let ix = line.shaped.closest_index_for_position(at, self.line_height);
        line.start + ix.unwrap_or_else(|end| end)
    }

    #[cfg(test)]
    pub fn starts(&self) -> Vec<usize> {
        self.lines.iter().map(|line| line.start).collect()
    }

    fn visible(&self, from: Pixels, to: Pixels) -> &[Line] {
        let first = self.lines.partition_point(|line| line.top <= from);
        let end = self.lines.partition_point(|line| line.top < to);
        &self.lines[first.saturating_sub(1).min(end)..end]
    }

    /// One rectangle per row that `range` covers, for the given lines.
    fn rects(&self, lines: &[Line], range: &Range<usize>) -> Vec<Bounds<Pixels>> {
        let mut rects = Vec::new();
        for line in lines {
            let layout = &line.shaped.unwrapped_layout;
            for (row, bytes) in line.rows().enumerate() {
                let is_last = bytes.end == line.shaped.len();
                let (row_start, row_end) = (line.start + bytes.start, line.start + bytes.end);
                let (start, end) = (range.start.max(row_start), range.end.min(row_end));
                let takes_newline = is_last && range.start <= row_end && range.end > row_end;
                if start >= end && !takes_newline {
                    continue;
                }
                let x = |ix: usize| {
                    layout.x_for_index(ix - line.start) - layout.x_for_index(bytes.start)
                };
                // A selected line break shows as a sliver, so empty lines are visible.
                let extra = if takes_newline { px(5.) } else { px(0.) };
                rects.push(Bounds::new(
                    point(x(start), line.top + self.line_height * row as f32),
                    size(x(end.max(start)) - x(start) + extra, self.line_height),
                ));
            }
        }
        rects
    }
}

pub(super) struct TextArea {
    input: Entity<Input>,
}

impl TextArea {
    pub fn new(input: Entity<Input>) -> Self {
        Self { input }
    }
}

impl Element for TextArea {
    type RequestLayoutState = Metrics;
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Metrics) {
        let text = window.text_style();
        let input = self.input.read(cx);
        let metrics = Metrics {
            font: text.font(),
            font_size: text.font_size.to_pixels(window.rem_size()),
            line_height: window.line_height(),
            color: if input.content.is_empty() {
                text.color.opacity(0.53)
            } else {
                text.color
            },
            wrap: None,
        };
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        if input.fill_height {
            style.size.height = relative(1.).into();
        } else if !input.multiline {
            style.size.height = metrics.line_height.into();
        } else {
            let (input, state) = (self.input.clone(), metrics.clone());
            let id = window.request_measured_layout(style, move |known, space, window, cx| {
                let available = match space.width {
                    gpui::AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                };
                let wrap = known.width.or(available);
                input.update(cx, |input, _| {
                    // Without a width this is a probe. Shaping for it would discard the wrapped lines.
                    if wrap.is_some() {
                        let shown = input.shown();
                        let metrics = Metrics {
                            wrap,
                            ..metrics.clone()
                        };
                        input.layout.update(shown, &metrics, window);
                    }
                    let row = metrics.line_height;
                    let (min, max) = (row * input.min_rows as f32, row * input.max_rows as f32);
                    size(
                        wrap.unwrap_or_default(),
                        input.layout.height().clamp(min, max),
                    )
                })
            });
            return (id, state);
        }
        (window.request_layout(style, [], cx), metrics)
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        metrics: &mut Metrics,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.input.update(cx, |input, _| {
            metrics.wrap = input.multiline.then_some(bounds.size.width);
            let shown = input.shown();
            input.layout.update(shown, metrics, window);
            input.bounds = bounds;
            input.update_scroll();
        });
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut Metrics,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.input.read(cx).focus.clone();
        let handler = ElementInputHandler::new(bounds, self.input.clone());
        window.handle_input(&focus, handler, cx);

        // On the window rather than the element, so a drag continues outside it.
        let input = self.input.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase == DispatchPhase::Capture && input.read(cx).dragging {
                input.update(cx, |input, cx| {
                    if event.pressed_button == Some(MouseButton::Left) {
                        let to = input.index_at_mouse(event.position);
                        input.place(to, true, window, cx);
                    } else {
                        input.dragging = false;
                    }
                });
            }
        });
        let input = self.input.clone();
        window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
            if phase == DispatchPhase::Capture && input.read(cx).dragging {
                input.update(cx, |input, _| input.dragging = false);
            }
        });

        let active = focus.is_focused(window) && window.is_window_active();
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            let input = self.input.clone();
            input.update(cx, |input, cx| {
                let layout = &input.layout;
                let origin = bounds.origin - input.scroll;
                let lines = layout.visible(input.scroll.y, input.scroll.y + bounds.size.height);

                if active && !input.selection.is_empty() {
                    let selection =
                        input.to_shown(input.selection.start)..input.to_shown(input.selection.end);
                    for rect in layout.rects(lines, &selection) {
                        window.paint_quad(fill(
                            rect + origin,
                            Hsla::from(color::WORKING).opacity(0.35),
                        ));
                    }
                }
                for line in lines {
                    let at = origin + point(px(0.), line.top);
                    let height = layout.line_height;
                    // Fails only when a glyph cannot be rasterized; the rest still paints.
                    let _ = line
                        .shaped
                        .paint(at, height, TextAlign::Left, None, window, cx);
                }
                if let Some(marked) = &input.marked {
                    let marked = input.to_shown(marked.start)..input.to_shown(marked.end);
                    for rect in layout.rects(lines, &marked) {
                        let line = Bounds::new(
                            rect.bottom_left() - point(px(0.), px(2.)),
                            size(rect.size.width, px(1.)),
                        );
                        window.paint_quad(fill(line + origin, color::TEXT));
                    }
                }
                // Steady rather than blinking, so an idle window never redraws.
                if active && input.selection.is_empty() {
                    let caret = Bounds::new(
                        origin + input.position(input.caret()),
                        size(px(1.), layout.line_height),
                    );
                    window.paint_quad(fill(caret, color::TEXT));
                }
            });
        });
    }
}
