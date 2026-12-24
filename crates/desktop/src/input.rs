//! Text input: single line, multiline and masked. See `docs/controls.md`.
//!
//! `Input` holds the text and the editing rules; `element::TextArea` measures and paints it.

mod element;
#[cfg(test)]
mod tests;

use std::ops::{Range, RangeInclusive};

use element::{Layout, TextArea};
use gpui::{
    AccessibleAction, Action, App, Bounds, ClipboardItem, Context, CursorStyle, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, KeyBinding, KeyBindingContextPredicate, MouseButton,
    MouseDownEvent, Pixels, Point, Role, ScrollEvent, SharedString, Subscription, UTF16Selection,
    Window, accesskit, actions, div, point, prelude::*, px,
};
use unicode_segmentation::{GraphemeCursor, UnicodeSegmentation};

/// Typing and pasting stop here. `set_text` does not, so a host never loses its own data.
const MAX_BYTES: usize = 1 << 20;
const MAX_UNDO: usize = 200;
const BULLET: &str = "•";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputEvent {
    /// The user changed the text. `set_text` does not emit this.
    Changed,
    /// Return in a single line, Cmd+Return anywhere.
    Submit,
    Escape,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    Up,
    Down,
    PageUp,
    PageDown,
    Start,
    End,
}

/// Move the caret, extending the selection if `select`.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = input, no_json)]
pub struct Move {
    pub to: Motion,
    pub select: bool,
}

/// Delete the selection, or from the caret to `to`.
#[derive(Clone, Debug, PartialEq, gpui::Action)]
#[action(namespace = input, no_json)]
pub struct Erase {
    pub to: Motion,
}

actions!(
    input,
    [
        Copy, Cut, Paste, Undo, Redo, SelectAll, Newline, Submit, Escape, Emoji
    ]
);

/// Registers the key bindings. Call once at startup.
pub fn init(cx: &mut App) {
    use Motion::*;
    const ANY: &str = "Input";
    const MULTI: &str = "Input && multiline";

    let mut moves = vec![
        ("left", Left, ANY),
        ("right", Right, ANY),
        ("home", LineStart, ANY),
        ("end", LineEnd, ANY),
        // Unbound in a single line, so a surrounding list can use them.
        ("up", Up, MULTI),
        ("down", Down, MULTI),
        ("pageup", PageUp, MULTI),
        ("pagedown", PageDown, MULTI),
    ];
    let mut erases = vec![
        ("backspace", Left),
        ("shift-backspace", Left),
        ("delete", Right),
    ];
    if cfg!(target_os = "macos") {
        moves.extend([
            ("alt-left", WordLeft, ANY),
            ("alt-right", WordRight, ANY),
            ("cmd-left", LineStart, ANY),
            ("cmd-right", LineEnd, ANY),
            ("cmd-up", Start, ANY),
            ("cmd-down", End, ANY),
            ("ctrl-a", LineStart, ANY),
            ("ctrl-e", LineEnd, ANY),
        ]);
        erases.extend([
            ("alt-backspace", WordLeft),
            ("alt-delete", WordRight),
            ("cmd-backspace", LineStart),
            ("cmd-delete", LineEnd),
            ("ctrl-h", Left),
            ("ctrl-d", Right),
            ("ctrl-k", LineEnd),
        ]);
    } else {
        moves.extend([
            ("ctrl-left", WordLeft, ANY),
            ("ctrl-right", WordRight, ANY),
            ("ctrl-home", Start, ANY),
            ("ctrl-end", End, ANY),
        ]);
        erases.extend([("ctrl-backspace", WordLeft), ("ctrl-delete", WordRight)]);
    }

    let mut keys: Vec<(String, Box<dyn Action>, &str)> = Vec::new();
    for (key, to, context) in moves {
        keys.push((key.into(), Box::new(Move { to, select: false }), context));
        keys.push((
            format!("shift-{key}"),
            Box::new(Move { to, select: true }),
            context,
        ));
    }
    for (key, to) in erases {
        keys.push((key.into(), Box::new(Erase { to }), ANY));
    }
    // `secondary` is Cmd on macOS and Ctrl elsewhere.
    let others: [(&str, Box<dyn Action>, &str); 12] = [
        ("secondary-a", Box::new(SelectAll), ANY),
        ("secondary-c", Box::new(Copy), ANY),
        ("secondary-x", Box::new(Cut), ANY),
        ("secondary-v", Box::new(Paste), ANY),
        ("secondary-z", Box::new(Undo), ANY),
        ("secondary-shift-z", Box::new(Redo), ANY),
        ("enter", Box::new(Submit), ANY),
        ("secondary-enter", Box::new(Submit), ANY),
        ("escape", Box::new(Escape), ANY),
        ("ctrl-cmd-space", Box::new(Emoji), ANY),
        // Later bindings win, so these override Submit.
        ("enter", Box::new(Newline), MULTI),
        ("shift-enter", Box::new(Newline), MULTI),
    ];
    keys.extend(others.map(|(key, action, context)| (key.into(), action, context)));

    let bindings: Vec<_> = keys
        .into_iter()
        .map(|(key, action, context)| {
            let context = KeyBindingContextPredicate::parse(context).expect("a valid context");
            KeyBinding::load(&key, action, Some(context.into()), false, None, cx)
                .expect("a valid key")
        })
        .collect();
    cx.bind_keys(bindings);
}

/// Characters that are never kept or shown: controls, and the bidirectional overrides that can make
/// text read differently from what it says.
pub(crate) fn is_unsafe(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

fn clean(text: &str, multiline: bool) -> String {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = if multiline {
        text
    } else {
        text.trim_end_matches('\n').replace(['\n', '\t'], " ")
    };
    text.replace(is_unsafe, "")
}

/// One undoable change: `old` at `at` became `new`.
struct Edit {
    at: usize,
    old: String,
    new: String,
    before: Range<usize>,
}

pub struct Input {
    focus: FocusHandle,
    label: SharedString,
    placeholder: SharedString,
    content: SharedString,
    selection: Range<usize>,
    /// The caret is at the start of `selection`.
    reversed: bool,
    /// Text the input method is still composing.
    marked: Option<Range<usize>>,

    multiline: bool,
    min_rows: usize,
    max_rows: usize,
    fill_height: bool,
    masked: bool,

    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// The next edit starts a new undo step.
    sealed: bool,

    layout: Layout,
    bounds: Bounds<Pixels>,
    scroll: Point<Pixels>,
    /// Scroll the caret into view on the next paint.
    reveal: bool,
    /// The column that Up and Down aim for.
    goal_x: Option<Pixels>,
    dragging: bool,
    _blur: Subscription,
}

impl EventEmitter<InputEvent> for Input {}

impl Focusable for Input {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Input {
    /// A single line that scrolls horizontally, until a builder method says otherwise.
    pub fn new(
        placeholder: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let blur = cx.on_blur(&focus, window, |this, _, cx| {
            this.marked = None;
            this.sealed = true;
            this.dragging = false;
            cx.notify();
        });
        let placeholder = SharedString::from(placeholder.into());
        Self {
            focus,
            label: placeholder.clone(),
            placeholder,
            content: SharedString::default(),
            selection: 0..0,
            reversed: false,
            marked: None,
            multiline: false,
            min_rows: 1,
            max_rows: 1,
            fill_height: false,
            masked: false,
            undo: Vec::new(),
            redo: Vec::new(),
            sealed: true,
            layout: Layout::default(),
            bounds: Bounds::default(),
            scroll: Point::default(),
            reveal: false,
            goal_x: None,
            dragging: false,
            _blur: blur,
        }
    }

    /// Soft-wrapped text that grows from the first to the last number of rows, then scrolls.
    pub fn multiline(mut self, rows: RangeInclusive<usize>) -> Self {
        self.multiline = true;
        self.min_rows = (*rows.start()).max(1);
        self.max_rows = (*rows.end()).max(self.min_rows);
        self
    }

    /// A soft-wrapped document that follows the height of its parent as the window resizes.
    pub fn fill_height(mut self) -> Self {
        self = self.multiline(1..=usize::MAX);
        self.fill_height = true;
        self
    }

    /// For secrets: shown as bullets, never copied, and kept out of undo history, the input method
    /// and the accessibility tree. Single line only.
    pub fn masked(mut self) -> Self {
        self.masked = true;
        self
    }

    /// The accessible name. Defaults to the placeholder.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = label.into();
        self
    }

    pub fn text(&self) -> &str {
        &self.content
    }

    /// Replaces the text, puts the caret at the end and clears undo history.
    pub fn set_text(&mut self, value: impl Into<String>, cx: &mut Context<Self>) {
        self.content = clean(&value.into(), self.multiline).into();
        self.selection = self.content.len()..self.content.len();
        self.reversed = false;
        self.marked = None;
        self.undo.clear();
        self.redo.clear();
        self.sealed = true;
        self.goal_x = None;
        self.scroll = Point::default();
        // A document opens at its top; a field shows its caret.
        self.reveal = !self.multiline;
        cx.notify();
    }

    fn caret(&self) -> usize {
        if self.reversed {
            self.selection.start
        } else {
            self.selection.end
        }
    }

    /// Moves the caret to `to`. With `select`, the other end of the selection stays.
    fn place(&mut self, to: usize, select: bool, window: &mut Window, cx: &mut Context<Self>) {
        let anchor = match (select, self.reversed) {
            (false, _) => to,
            (true, true) => self.selection.end,
            (true, false) => self.selection.start,
        };
        self.reversed = to < anchor;
        self.selection = to.min(anchor)..to.max(anchor);
        self.sealed = true;
        self.goal_x = None;
        self.reveal = true;
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn previous_grapheme(&self, from: usize) -> usize {
        GraphemeCursor::new(from, self.content.len(), true)
            .prev_boundary(&self.content, 0)
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    fn next_grapheme(&self, from: usize) -> usize {
        GraphemeCursor::new(from, self.content.len(), true)
            .next_boundary(&self.content, 0)
            .ok()
            .flatten()
            .unwrap_or(self.content.len())
    }

    /// The nearest grapheme boundary at or before `ix`.
    fn snap(&self, mut ix: usize) -> usize {
        ix = ix.min(self.content.len());
        while !self.content.is_char_boundary(ix) {
            ix -= 1;
        }
        match GraphemeCursor::new(ix, self.content.len(), true).is_boundary(&self.content, 0) {
            Ok(false) => self.previous_grapheme(ix),
            _ => ix,
        }
    }

    /// Where `motion` leads from the caret, and the column to keep for vertical motions.
    fn target(&self, motion: Motion) -> (usize, Option<Pixels>) {
        let from = self.caret();
        let len = self.content.len();
        let has_word = |word: &str| word.contains(|c: char| c.is_alphanumeric() || c == '_');
        let row = self.layout.line_height;
        let page = (self.bounds.size.height - row).max(row);
        let to = match motion {
            Motion::Left => self.previous_grapheme(from),
            Motion::Right => self.next_grapheme(from),
            // Word boundaries would reveal the shape of a secret.
            Motion::WordLeft | Motion::Start if self.masked => 0,
            Motion::WordRight | Motion::End if self.masked => len,
            Motion::WordLeft => self.content[..from]
                .split_word_bound_indices()
                .rev()
                .find(|(_, word)| has_word(word))
                .map_or(0, |(ix, _)| ix),
            Motion::WordRight => self.content[from..]
                .split_word_bound_indices()
                .find(|(_, word)| has_word(word))
                .map_or(len, |(ix, word)| from + ix + word.len()),
            Motion::Start => 0,
            Motion::End => len,
            Motion::LineStart => self.index_at(point(px(0.), self.position(from).y)),
            Motion::LineEnd => self.index_at(point(Pixels::MAX, self.position(from).y)),
            Motion::Up => return self.vertical(from, -row),
            Motion::Down => return self.vertical(from, row),
            Motion::PageUp => return self.vertical(from, -page),
            Motion::PageDown => return self.vertical(from, page),
        };
        (to, None)
    }

    fn vertical(&self, from: usize, distance: Pixels) -> (usize, Option<Pixels>) {
        let at = self.position(from);
        let x = self.goal_x.unwrap_or(at.x);
        let y = at.y + distance;
        if y < px(0.) {
            (0, None)
        } else if y >= self.layout.height() {
            (self.content.len(), None)
        } else {
            (self.index_at(point(x, y)), Some(x))
        }
    }

    /// The top left of the caret at `ix`, relative to the text.
    fn position(&self, ix: usize) -> Point<Pixels> {
        self.layout.position(self.to_shown(ix))
    }

    /// The caret index nearest to a point relative to the text.
    fn index_at(&self, at: Point<Pixels>) -> usize {
        let shown = self.layout.index_at(at);
        self.snap(self.unshown(shown))
    }

    fn index_at_mouse(&self, at: Point<Pixels>) -> usize {
        self.index_at(at - self.bounds.origin + self.scroll)
    }

    /// What is painted: the text, bullets, or the placeholder.
    fn shown(&self) -> SharedString {
        if self.content.is_empty() {
            self.placeholder.clone()
        } else if self.masked {
            BULLET.repeat(self.content.graphemes(true).count()).into()
        } else {
            self.content.clone()
        }
    }

    fn to_shown(&self, ix: usize) -> usize {
        if self.masked {
            self.content[..ix].graphemes(true).count() * BULLET.len()
        } else {
            ix
        }
    }

    fn unshown(&self, ix: usize) -> usize {
        if self.masked {
            let mut graphemes = self.content.grapheme_indices(true);
            graphemes
                .nth(ix / BULLET.len())
                .map_or(self.content.len(), |(ix, _)| ix)
        } else {
            ix
        }
    }

    /// Every user edit goes through here. Refuses text that would exceed the size limit.
    fn edit(
        &mut self,
        range: Range<usize>,
        new: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if range.is_empty() && new.is_empty() {
            return true;
        }
        if new.len() > range.len() && self.content.len() - range.len() + new.len() > MAX_BYTES {
            window.play_system_bell();
            return false;
        }
        let old = &self.content[range.clone()];
        if !self.masked {
            self.record(Edit {
                at: range.start,
                old: old.to_owned(),
                new: new.to_owned(),
                before: self.selection.clone(),
            });
        }
        self.splice(range.clone(), new);
        self.place(range.start + new.len(), false, window, cx);
        self.sealed = false;
        window.notify_text_input_changed(&self.focus);
        cx.emit(InputEvent::Changed);
        true
    }

    fn splice(&mut self, range: Range<usize>, new: &str) {
        let text = &self.content;
        self.content = [&text[..range.start], new, &text[range.end..]]
            .concat()
            .into();
        self.marked = None;
    }

    /// Adds an undo step, or extends the last one for continuous typing, deleting or composing.
    fn record(&mut self, edit: Edit) {
        self.redo.clear();
        if !self.sealed
            && let Some(last) = self.undo.last_mut()
        {
            let end = last.at + last.new.len();
            let starts_word = last.new.ends_with(char::is_whitespace)
                && !edit.new.starts_with(char::is_whitespace);
            if self.marked.is_some() && edit.at == last.at && edit.old == last.new {
                last.new = edit.new;
                if last.old == last.new {
                    self.undo.pop();
                }
                return;
            }
            if edit.old.is_empty() && edit.at == end && !last.new.is_empty() && !starts_word {
                last.new += &edit.new;
                return;
            }
            if edit.new.is_empty() && last.new.is_empty() && edit.at + edit.old.len() == last.at {
                last.at = edit.at;
                last.old.insert_str(0, &edit.old);
                return;
            }
        }
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(edit);
    }

    fn step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let popped = if back {
            self.undo.pop()
        } else {
            self.redo.pop()
        };
        let Some(edit) = popped else {
            return window.play_system_bell();
        };
        if back {
            self.splice(edit.at..edit.at + edit.new.len(), &edit.old);
            self.place(edit.before.end, false, window, cx);
            self.selection = edit.before.clone();
            self.redo.push(edit);
        } else {
            self.splice(edit.at..edit.at + edit.old.len(), &edit.new);
            self.place(edit.at + edit.new.len(), false, window, cx);
            self.undo.push(edit);
        }
        window.notify_text_input_changed(&self.focus);
        cx.emit(InputEvent::Changed);
    }

    fn on_move(&mut self, action: &Move, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.selection.clone();
        let (to, goal_x) = match action.to {
            Motion::Left if !action.select && !selection.is_empty() => (selection.start, None),
            Motion::Right if !action.select && !selection.is_empty() => (selection.end, None),
            motion => self.target(motion),
        };
        self.place(to, action.select, window, cx);
        self.goal_x = goal_x;
    }

    fn on_erase(&mut self, action: &Erase, window: &mut Window, cx: &mut Context<Self>) {
        let mut range = self.selection.clone();
        if range.is_empty() {
            let (caret, to) = (self.caret(), self.target(action.to).0);
            range = caret.min(to)..caret.max(to);
        }
        if range.is_empty() {
            return window.play_system_bell();
        }
        self.edit(range, "", window, cx);
    }

    fn on_copy(&mut self, _: &Copy, window: &mut Window, cx: &mut Context<Self>) {
        if self.selection.is_empty() || self.masked {
            return window.play_system_bell();
        }
        let text = self.content[self.selection.clone()].to_owned();
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn on_cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        self.on_copy(&Copy, window, cx);
        if !self.selection.is_empty() && !self.masked {
            self.edit(self.selection.clone(), "", window, cx);
        }
    }

    fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.sealed = true;
            self.edit(
                self.selection.clone(),
                &clean(&text, self.multiline),
                window,
                cx,
            );
            self.sealed = true;
        }
    }

    fn on_select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.place(0, false, window, cx);
        self.place(self.content.len(), true, window, cx);
        self.reveal = false;
    }

    fn on_newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        self.edit(self.selection.clone(), "\n", window, cx);
    }

    fn on_mouse_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        window.request_virtual_keyboard();
        let at = self.index_at_mouse(e.position);
        let unit = match e.click_count {
            2 if !self.masked => self
                .content
                .split_word_bound_indices()
                .map(|(ix, word)| ix..ix + word.len())
                .find(|word| word.end > at),
            0..=2 => None,
            _ => {
                let start = self.content[..at].rfind('\n').map_or(0, |ix| ix + 1);
                let end = self.content[at..]
                    .find('\n')
                    .map_or(self.content.len(), |ix| at + ix);
                Some(start..end)
            }
        };
        if let Some(unit) = unit {
            self.place(unit.start, false, window, cx);
            self.place(unit.end, true, window, cx);
        } else {
            self.place(at, e.modifiers.shift, window, cx);
            self.dragging = true;
        }
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut delta = event.delta.pixel_delta(self.layout.line_height);
        if !self.multiline && delta.x == px(0.) && event.modifiers.shift {
            delta.x = delta.y;
        }
        let scroll = self.clamp_scroll(self.scroll - delta);
        // At either end the event goes on to whatever contains the input.
        if scroll != self.scroll {
            self.scroll = scroll;
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn clamp_scroll(&self, scroll: Point<Pixels>) -> Point<Pixels> {
        let view = self.bounds.size;
        // One pixel for the caret after the last character.
        let max_x = (self.layout.width + px(1.) - view.width).max(px(0.));
        let max_y = (self.layout.height() - view.height).max(px(0.));
        point(
            scroll
                .x
                .clamp(px(0.), if self.multiline { px(0.) } else { max_x }),
            scroll.y.clamp(px(0.), max_y),
        )
    }

    /// Settles the scroll position after layout.
    fn update_scroll(&mut self) {
        if std::mem::take(&mut self.reveal) {
            let view = self.bounds.size;
            let caret = self.position(self.caret());
            let right = caret.x + px(1.) - view.width;
            let bottom = caret.y + self.layout.line_height - view.height;
            self.scroll.x = self.scroll.x.max(right).min(caret.x);
            self.scroll.y = self.scroll.y.max(bottom).min(caret.y);
        }
        self.scroll = self.clamp_scroll(self.scroll);
    }

    // ponytail: linear scans per input method query, bounded by MAX_BYTES. Index by line if that shows up.
    fn utf8_range(&self, range: &Range<usize>) -> Range<usize> {
        let find = |target: usize| {
            let mut units = 0;
            self.content
                .char_indices()
                .find(|(_, c)| {
                    let found = units >= target;
                    units += c.len_utf16();
                    found
                })
                .map_or(self.content.len(), |(ix, _)| ix)
        };
        let start = find(range.start);
        start..find(range.end).max(start)
    }

    fn utf16_range(&self, range: &Range<usize>) -> Range<usize> {
        let units = |text: &str| text.chars().map(char::len_utf16).sum::<usize>();
        let start = units(&self.content[..range.start]);
        start..start + units(&self.content[range.clone()])
    }

    /// What the input method replaces: its own range, the composed text, or the selection.
    fn replaced(&self, range: Option<Range<usize>>) -> Range<usize> {
        range
            .map(|range| self.utf8_range(&range))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| self.selection.clone())
    }
}

/// Describes each line's text and the selection, so a screen reader can follow the caret.
fn publish_text(
    content: &str,
    anchor: usize,
    focus: usize,
    builder: &mut gpui::A11ySubtreeBuilder,
) {
    // Graphemes over 255 bytes are split: the lengths are single bytes.
    fn lengths(text: &str) -> Vec<u8> {
        text.graphemes(true)
            .flat_map(|g| g.as_bytes().chunks(255).map(|chunk| chunk.len() as u8))
            .collect()
    }
    for (ix, line) in content.split_inclusive('\n').enumerate() {
        push_run(builder, ix, line, lengths(line));
    }
    if content.is_empty() || content.ends_with('\n') {
        push_run(builder, content.matches('\n').count(), "", Vec::new());
    }
    let [anchor, focus] = [anchor, focus].map(|ix| {
        let before = &content[..ix];
        let start = before.rfind('\n').map_or(0, |ix| ix + 1);
        accesskit::TextPosition {
            node: builder.synthetic_node_id(before.matches('\n').count()),
            character_index: lengths(&before[start..]).len(),
        }
    });
    let selection = accesskit::TextSelection { anchor, focus };
    builder.parent_node().set_text_selection(selection);
}

fn push_run(builder: &mut gpui::A11ySubtreeBuilder, line: usize, text: &str, lengths: Vec<u8>) {
    let words: Vec<u8> = text
        .split_word_bound_indices()
        .filter(|(_, word)| !word.trim().is_empty())
        .map_while(|(ix, _)| u8::try_from(text[..ix].graphemes(true).count()).ok())
        .collect();
    let mut node = accesskit::Node::new(Role::TextRun);
    node.set_value(text);
    node.set_character_lengths(lengths);
    node.set_word_starts(words);
    builder.push_child(builder.synthetic_node_id(line), node);
}

impl EntityInputHandler for Input {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if self.masked {
            return None;
        }
        let range = self.utf8_range(&range);
        *adjusted = Some(self.utf16_range(&range));
        Some(self.content[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.utf16_range(&self.selection),
            reversed: self.reversed,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.utf8_range(&range);
        self.place(self.snap(range.start), false, window, cx);
        self.place(self.snap(range.end), true, window, cx);
    }

    fn text_length_utf16(&mut self, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        Some(self.utf16_range(&(0..self.content.len())).end)
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|range| self.utf16_range(range))
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replaced(range);
        self.edit(range, &clean(text, self.multiline), window, cx);
        self.marked = None;
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = self.replaced(range);
        let start = range.start;
        let text = clean(text, self.multiline);
        // A composition is one undo step of its own.
        self.sealed |= self.marked.is_none();
        if !self.edit(range, &text, window, cx) {
            return;
        }
        self.marked = (!text.is_empty()).then(|| start..start + text.len());
        if let Some(selected) = selected {
            let offset = self.utf16_range(&(0..start)).end;
            let end = start + text.len();
            let range = self.utf8_range(&(offset + selected.start..offset + selected.end));
            self.selection = range.start.min(end)..range.end.min(end);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let range = self.utf8_range(&range);
        let origin = bounds.origin - self.scroll;
        let (start, end) = (self.position(range.start), self.position(range.end));
        let right = if end.y == start.y { end.x } else { start.x };
        Some(Bounds::from_corners(
            origin + start,
            origin + point(right, start.y + self.layout.line_height),
        ))
    }

    fn character_index_for_point(
        &mut self,
        at: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.utf16_range(&(0..self.index_at_mouse(at))).end)
    }
}

impl Render for Input {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        div()
            .id("input")
            .key_context(if self.multiline {
                "Input multiline"
            } else {
                "Input"
            })
            .track_focus(&self.focus)
            .role(match (self.masked, self.multiline) {
                (true, _) => Role::PasswordInput,
                (_, true) => Role::MultilineTextInput,
                _ => Role::TextInput,
            })
            .aria_label(self.label.clone())
            .aria_placeholder(self.placeholder.clone())
            .when(!self.masked && window.is_a11y_active(), |el| {
                let (content, focus) = (self.content.clone(), self.caret());
                let anchor = self.selection.start + self.selection.end - focus;
                el.a11y_synthetic_children(move |builder| {
                    publish_text(&content, anchor, focus, builder)
                })
            })
            .on_a11y_action(AccessibleAction::SetValue, move |data, window, cx| {
                if let Some(accesskit::ActionData::Value(value)) = data {
                    entity.update(cx, |this, cx| {
                        this.sealed = true;
                        let text = clean(value, this.multiline);
                        this.edit(0..this.content.len(), &text, window, cx);
                    });
                }
            })
            .on_action(cx.listener(Self::on_move))
            .on_action(cx.listener(Self::on_erase))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(|this, _: &Undo, window, cx| this.step(true, window, cx)))
            .on_action(cx.listener(|this, _: &Redo, window, cx| this.step(false, window, cx)))
            .on_action(cx.listener(|_, _: &Submit, _, cx| cx.emit(InputEvent::Submit)))
            .on_action(cx.listener(|_, _: &Escape, _, cx| cx.emit(InputEvent::Escape)))
            .on_action(|_: &Emoji, window, _| window.show_character_palette())
            .when(self.multiline, |el| {
                el.on_action(cx.listener(Self::on_newline))
            })
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_scroll(cx.listener(Self::on_scroll))
            .cursor(CursorStyle::IBeam)
            .w_full()
            .min_w_0()
            .when(self.fill_height, |el| el.h_full())
            .child(TextArea::new(cx.entity()))
    }
}
