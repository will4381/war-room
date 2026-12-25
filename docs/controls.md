# Desktop controls

Two native GPUI controls in `crates/desktop`: a text `Input` and a Markdown `Reader`. Both inherit
font and color, so put them under `war_ui::root()`. Colors and type sizes come from `war-ui`.

Dependencies: `gpui.workspace = true`, `pulldown-cmark = "0.13"`,
`syntect = { version = "5", default-features = false, features = ["default-fancy"] }`,
`unicode-segmentation = "1"`.

## Input

```rust
input::init(cx); // once at startup: key bindings

let title = cx.new(|cx| Input::new("Title", window, cx));
let body = cx.new(|cx| Input::new("Description", window, cx).multiline(3..=12).label("Description"));
let doc = cx.new(|cx| Input::new("Document", window, cx).fill_height());

cx.subscribe_in(&title, window, |this, input, event: &InputEvent, window, cx| match event {
    InputEvent::Changed => {}
    InputEvent::Submit => { let text = input.read(cx).text().to_owned(); }
    InputEvent::Escape => {}
}).detach();

title.update(cx, |input, cx| input.set_text("New", cx));
window.focus(&title.focus_handle(cx), cx);
div().child(title.clone());
```

| API | Meaning |
| --- | --- |
| `Input::new(placeholder, window, cx)` | Single line. Scrolls horizontally. |
| `.multiline(min..=max)` | Soft-wrapped. Grows from `min` to `max` rows, then scrolls. |
| `.fill_height()` | Soft-wrapped document. Fills the available height on every resize and scrolls within it. |
| `.masked()` | Shows bullets. Copy, cut, undo and word motions are off, and the text is kept from the input method and the accessibility tree. |
| `.label(text)` | Accessible name. Defaults to the placeholder. |
| `text()` / `set_text(value, cx)` | `set_text` clears undo history and does **not** emit `Changed`. |

An input draws only its text, selection and caret, and inherits font, size, line height and color. Wrap it in
`war_ui::field().child(input)` for a borderless field. The surface stays the same color as secondary
buttons. The caret indicates focus.

### Keys

The key context is `Input`, or `Input multiline`. Bind app shortcuts with `!Input`.

| Keys (macOS) | Action |
| --- | --- |
| Arrows, Option+arrows, Cmd+arrows | Move by character, word, line or document. Shift extends the selection. |
| Up, Down, Page Up, Page Down | Multiline only. A single line leaves them to the surrounding view. |
| Delete, Option+Delete, Cmd+Delete, Ctrl+K/D/H | Delete by character, word or line |
| Cmd+A/C/X/V, Cmd+Z, Cmd+Shift+Z | Select all, copy, cut, paste, undo, redo |
| Return | `Submit` in a single line, new line in a multiline document |
| Cmd+Return | `Submit` |
| Escape | `Escape` |

Tab is not handled. The app binds it to `window.focus_next(cx)` and `window.focus_prev(cx)`; inputs are tab stops.
Menu items can dispatch the actions `input::{Copy, Cut, Paste, Undo, Redo, SelectAll}`.

### Text handling

- Pasted, typed and set text loses control characters and bidirectional overrides. Line endings become `\n`;
  a single line turns them into spaces. A pasted line break never submits.
- Typing or pasting past 1 MiB is refused with the system alert sound. `set_text` has no limit.
- The caret does not blink, and nothing runs on a timer, so an idle input never redraws.

## Reader

```rust
let reader = Reader::parse(&markdown);           // keep it in the view; parse again only when the text changes

div().id("doc").size_full().overflow_y_scroll()  // the caller scrolls
    .child(div().max_w(px(760.)).child(reader.render()));

// Long documents: lay out only what is visible. In a debug build, a 200 KiB document takes 5 ms a frame
// this way and 600 ms with `render()`. Keep `state` in the view.
let state = ListState::new(reader.len(), ListAlignment::Top, px(400.));
let blocks = reader.clone();
list(state, move |ix, _, _| blocks.block(ix).into_any_element()).size_full();
```

| API | Meaning |
| --- | --- |
| `Reader::parse(&str)` | Never fails. Cloning the result is cheap. Not `Send`: parse on the UI thread. |
| `render()` | The whole document: fills the width, takes the height it needs. |
| `len()`, `is_empty()`, `block(ix)` | Top-level blocks, each with the space above it. |
| `source()` | The Markdown, for a "Copy as Markdown" action. |

It renders headings, bold, italic, strikethrough, inline code, links and reference links, nested and task lists,
tables, quotes, GitHub alerts, footnotes, rules, and code blocks with highlighting and a Copy button.

- HTML is shown as text. Nothing is fetched: an image becomes a link to its address.
- Blue, underlined links show the full address on hover. Web and email links open externally.
  War Room links stay in the app. In prose, `#12` points to the local task and `owner/repo#12`
  points to GitHub. A pull request URL keeps its destination even when the label is shortened.
  Code spans and code blocks stay literal. Other URL schemes stay inert.
- Text follows `docs/design.md` with Relative Grotesque at 15px for prose, 14px for tables and 15 to 26px for headings.
  Code blocks use Relative Mono at 13px.
- Links and Copy buttons are tab stops. Headings, lists, tables, quotes, code and links have accessibility roles.
- Code over 64 KiB, or with a line over 2,000 bytes, is not highlighted. TypeScript borrows the JavaScript grammar.
- Text cannot be selected with the mouse. Use a code block's Copy button, or `source()`.
