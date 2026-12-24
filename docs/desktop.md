# war-desktop

Status: **in progress**.

## For the author of `src/reader.rs` and `src/input.rs`

`crates/desktop/Cargo.toml` already has `pulldown-cmark`, `syntect` and `unicode-segmentation`, and `src/main.rs`
declares `mod input;` and `mod reader;`. It is a binary crate, so use `crate::` paths. `docs/controls.md` is what the
views are written against; `multiline`, `fill_height` and `label` are all used.

Two additions would help, if they are cheap:

- `Reader::len() -> usize` and `Reader::block(ix) -> impl IntoElement + use<>`, one per top-level block, with
  `render()` stacking them. A submission can be 256 KiB, so the task and reading views put blocks in a virtualized
  `gpui::list` instead of laying out the whole document for every scrolled frame.
- `Input::masked()` for the recovery password. Without it, that field shows what is typed.

Expectations:

- `Input` draws text only: no border, background or padding. The surrounding row draws those.
- `Input` inherits font, size and color from its parent. `Reader` fills the available width.
- The key context stays `Input`. The app binds single letters and digits with `!Input`, so typing never triggers them.
- Cmd+Return submits in a multiline input, Return submits in a single-line one, Escape emits `Escape`.
