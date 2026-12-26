# Design

`war-ui` holds tokens, type, icons, the mark, status marks and controls. `war-motion` holds springs, stagger, reduced
motion and one-shot effects. Both sit directly on GPUI 0.3.0. If something is not listed here, use GPUI.

`cargo run -p war-ui --example gallery` shows everything on one page. Its source is the best usage reference.

## Setup

```toml
war-ui = { path = "../ui" }
war-motion = { path = "../motion" }
```

```rust
gpui_platform::application().with_assets(war_ui::Assets).run(|cx| {
    war_ui::init(cx); // registers the fonts, follows the OS reduced motion setting
    cx.open_window(options, |window, cx| cx.new(|cx| Root::new(window, cx))).detach_and_log_err(cx);
});

// In Root::new. Re-reads the OS setting when the window is activated.
war_motion::watch(window, cx);

// Root view: background, color, font and base type size. Everything below inherits.
war_ui::root().child(..)
```

Then `use war_ui::*;` for components and `use war_motion::*;` for motion.

## Color

`war_ui::color::*` are `const Rgba`, usable anywhere GPUI takes a color.

| Token | Value | Use |
|---|---|---|
| `BG` | `#080808` | window |
| `PANEL` | `#0b0b0b` | sidebars, code blocks, popovers |
| `FRAME` | `#161616` | separators, selected row |
| `TEXT` | `#dcdcdc` | primary text |
| `MUTED` / `FAINT` | `TEXT` at 68% / 53% | secondary text / metadata |
| `HOVER` | `TEXT` at 4% | row and navigation hover |
| `CONTROL` / `CONTROL_HOVER` | `#1b1b1b` / white at 11% | fields and secondary actions at rest / action hover |
| `CONTROL_SELECTED` | white at 17% | selected page tab or toggled icon button |
| `SUCCESS` | `#22f566` | done |
| `ACTION` | `#f0682a` | needs a person: blocked, failed, destructive, focus ring |
| `LINK` | `#79baff` | underlined links and references |
| `WORKING` | `#3f8ae6` | work in progress |
| `REVIEW` | `#e9d73c` | waiting for review |

Text stays neutral. Use `ACTION` for failures. Each connected person or agent has a consistent portrait color.
Disconnected portraits keep their shape and sleep in grayscale.
Keep decorative color confined to the moment a transition or an operation takes place.
Rows are flat on `BG`. Separate them with a `separator()` or space, never with a card.
Selection and hover are a soft fill with rounded corners (`RADIUS`, 6px), not a line or a frame.

## Type

Everything is Relative Grotesque: weights 400, 500 and 600, plus italics at 400 and 600. Relative Mono is for code
blocks only. Any other weight resolves to the nearest of these.
Set size and leading together with a `Type` method on any styled element. Sizes are rems, so `window.set_rem_size` zooms.

| Method | Size / leading | Use |
|---|---|---|
| `.type_micro()` | 11 / 16 | key hints, counts, timestamps |
| `.type_label()` | 12 / 16 | section labels, metadata |
| `.type_body()` | 14 / 20 | default, set by `root()` |
| `.type_prose()` | 15 / 24 | Markdown body, messages |
| `.type_title()` | 18 / 24, 600 | pane titles, h3 |
| `.type_heading()` | 22 / 28, 600 | h2 |
| `.type_display()` | 26 / 32, 600 | h1 |
| `.type_code()` | 13 / 20, Relative Mono | code blocks |

Use weight and shade for hierarchy before size: 600 for headings, 500 for controls and labels, 400 for everything else.
Metadata is `FAINT`. Hints are the quietest thing on the page.

`war_ui::sans()` is the `Font` value, for `TextRun`, `StyledText` and anything outside `root()`, such as a tooltip.
`war_ui::mono()` is the same for code. `FONT` and `MONO` are the family names.

Letters differ in width, so do not size anything by counting characters, and do not change the weight of text on hover
or selection: it would move its neighbors. Digits differ, too. Right-align numbers that form a column. Do not turn on
`tnum`: the font has no tabular 4, 6 and 9 to match its open digits.

**Reader:** prose is `TEXT`. Code blocks are `.type_code()` on `PANEL`. Inline code keeps the font of its sentence, on
`FRAME`. Tables are `.type_body()` with a line under each row and measured columns. Quotes are `MUTED` with a 1px
`FRAME` left border. Links use `LINK` and an underline. Rules use `separator()`.

## Icons

```rust
icon(Icon::GitBranch, color::MUTED)                // 14px, does not shrink
icon(Icon::Check, color::SUCCESS).size(px(12.))    // it is a GPUI Svg: style it like any element
```

GPUI SVGs do not inherit text color, so color is an argument. `Icon::ALL` lists every icon. To add one, see
[Assets](#assets).

Search always uses the open lens from `dist/svg/line/search.svg`. The other icons use the fill variant. Glyphs with no
body to fill, such as arrows, chevrons, `Check`, `Cross`, `Plus` and `Link`, stay strokes, as in the source.

## Mark

```rust
mark(px(40.), color::TEXT)                      // static
mark_reveal("splash", px(160.), color::TEXT)    // strokes draw in writing order once, then no frames
paint_mark(bounds, progress, color, window)     // inside your own canvas; progress 0..=1
```

The size is the full original 112-unit frame. The drawing fills about 45% of it, as in the source, so ask for a
bigger box rather than cropping. Do not add a container, border, wordmark or gradient.

## Status marks

People and agents both have circular [portraits](avatars.md). Use a member ID for a person across all their devices
and the agent key ID for an agent. Pair the portrait with a name and give its control an accessible status.
The face itself shows presence. Each task state has its own shape.

```rust
status(("task", id), Status::Working)   // Idle, Queued, Working, Review, Blocked, Failed, Done
avatar::portrait(id, agent, Some(Presence::Online), 24.)
loader(px(10.), color::MUTED)           // four cells, no text
transmission(px(48.), Flow::Out)        // Out, In, Idle
meter(0.4, px(64.), color::WORKING)     // dotted progress, 0..=1
```

`status` needs a stable id. When the same id changes to `Working`, its cells light in turn once; when it changes to
`Done`, the check draws itself. Then the mark holds still, as does one that mounts in either state. Pair marks with text, or put `.label()` from `Status` or `Presence` in the row's `aria_label`.

`loader` and `transmission` loop on the GPU: the view is not re-rendered, and presents are capped at 30 fps or less. That
still costs CPU for as long as they are on screen, so use them only while something is loading or moving, and render
`Flow::Idle` otherwise. The [orb and beam](orb-beam.md) signal ongoing work and the [wave](wave.md) carries a tab change
across the window. Changing tabs alone should never start a loading indicator.

## Controls

```rust
Button::new("run", "Run").primary().key("⌘↵").on_click(cx.listener(..))
Button::new("cancel", "Cancel").quiet().disabled(busy)
Button::new("delete", "Delete").danger()
IconButton::new("more", Icon::MoreHorizontal, "More").selected(open).on_click(..)   // label is the tooltip
checkbox("done", checked, "Done").on_click(..)
tab("rooms", "Rooms", selected).on_click(..)       // wrap tabs in div().role(Role::TabList)

row(("room", id), selected).child(..).on_click(..) // 32px flat row; a Stateful<Div>, so chain anything
field().child(input)                        // chrome for `Input`, which draws text only
section("Agents")                                  // quiet section label
tag("review", color::REVIEW)                       // small state word
keycap("⌘K")
separator()  separator_vertical()
```

Pass `.tooltip(tooltip("Label"))` to any `Stateful` element.

| Part | Numbers |
|---|---|
| `Button`, `IconButton`, `tab`, `checkbox` | 28px high, 16px standalone icons, weight 500 for button and tab labels |
| `row` | 32px (`ROW`), 8px inside padding and gap. Inset the list by 8px, so the rounded highlight stands clear |
| `field` | 32px minimum, 11px horizontal padding. List search and its adjacent button are 28px high. |
| `tag`, `keycap` | 16px high, 4px corners |
| Corners of everything else | 6px (`RADIUS`) |

The window's top navigation uses `text_tab`. The selected view sits on `TEXT` at 14%, while the others stay
transparent until hover or focus. The workspace name follows the same rule. Search has a subtle fill.
New project, New task and New objective share a document page. The title, description, outcome
and criteria sit directly on the canvas, aligned with the left edge of the column. The footer
stays in place while the text scrolls. Other fields and filled secondary buttons use the same opaque
`CONTROL` fill. Fields stay borderless during focus. The caret shows where typing will go.
In Settings, use `Button::text()`
for inline actions and `IconButton::plain()` for the **…** that opens them. Each item, including
an active form, uses one 44 pt row. Keep actions on the right and let help and errors wrap outside
the row. Draw a thin divider between rows. Desktop motion follows macOS.

Read, Copy and the document menu stay filled. The menu opens below **…** at the right edge of the
document header. `primary` is the light action. Other filled buttons use `TEXT` by default, `MUTED`
for `quiet` and `tab`, and `ACTION` for `danger`.
A selected `tab` has a brighter fill. Do not underline it as well. Build custom controls from the same three tokens, with
labels no fainter than `MUTED`.

- Pair a text button with a keyboard hint only. Use an icon on its own for a compact action and
  give it a tooltip and an accessible name.
- Buttons, tabs and checkboxes take focus, and Space and Return press them. GPUI does not bind Tab: bind it to
  `window.focus_next(cx)` and Shift+Tab to `window.focus_prev(cx)`. `row` does not take focus: the list owns its selection.
- In your own hover styles, do not swap text and background colors. After a key press, GPUI 0.3.0 drops the hover
  background but keeps the hover text color, so a swap becomes unreadable.

## Motion

GPUI already has interruptible springs. `war-motion` adds the tuning and re-exports what you need.

```rust
panel.with_spring("sidebar", settle(open), |el, p| el.w(p.interpolate(px(0.), px(240.))))
```

The target can be `bool`, `f32`, `Pixels` or `Rems`. Changing it mid-flight keeps position and velocity. A new element
starts at its target, so nothing animates on first paint; add `.from(false)` to animate in.

| Spring | Feel | Use |
|---|---|---|
| `snap(target)` | about 150 ms, no overshoot | hover, press, toggles |
| `settle(target)` | about 300 ms, no overshoot | panels, selection, layout |
| `drift(target)` | about 500 ms, slight overshoot | rare emphasis |

```rust
row.enter(("row", id), index)           // fade and rise once, 22 ms apart, capped at 8 steps
mix(color::MUTED, color::TEXT, t)       // color interpolation without hue shifts
sweep(("done", id), color::SUCCESS)     // dithered wave across the nearest `relative()` parent, once on mount
```

Mount `sweep` only in response to a live event, not for rows that were already done. Make it the first child, so it
passes behind the text. `enter` sets `top` and `opacity`, and replays when an element is removed and mounted again, so
do not use it for rows of a virtualized list.

For canvases, inside `paint`:

```rust
paint_cells(bounds, cell, gap, window, |column, row| Option<Hsla>)  // runs per cell, like a fragment shader
bayer(column, row)                                                  // 4×4 dither threshold, 0..1
paint_stroke(curve, progress, width, color, window)                 // part of a curve, square ends
line(from, to)                                                      // a straight `Cubic` for paint_stroke
```

Each lit cell is one quad. That suits rows and marks, not whole windows.

### Reduced motion

```rust
war_motion::set_preference(MotionPreference::System, cx);   // default. Also Reduced, Full
```

Everything above respects it: springs jump to their target, one-shots show their end state, loops hold still, and no
frames are requested. For custom motion, check `cx.reduce_motion()`.

### No idle frames

Do not call `window.request_animation_frame()` from `render`. Use `with_spring` or `enter`, which stop when settled.
Avoid `Animation::repeat()`: it re-renders the view every frame.

## Assets

`war_ui::Assets` embeds the mark, icons and fonts in the binary.

| Path | What |
|---|---|
| `assets/mark.svg` | the mark, white on transparent |
| `assets/icon.svg` | the mark on its black tile, as supplied |
| `assets/AppIcon.icns` | app icon, for `CFBundleIconFile`. The tile sits at 824 of 1024, the macOS icon grid |
| `assets/MenuIcon.png`, `MenuIcon@2x.png` | 18 pt menu bar image. Set `isTemplate = false` |
| `assets/fonts/` | Relative Grotesque, Relative Mono and their licenses |
| `assets/icons/` | 96 Relative Design fill icons and the outline search icon |

The menu bar uses the same white mark on black in both system appearances. To regenerate the two sizes on macOS, run

```sh
sips -s format png -z 18 18 assets/icon.svg --out assets/MenuIcon.png
sips -s format png -z 36 36 assets/icon.svg --out assets/MenuIcon@2x.png
```

### The mark

Traced from the supplied 112 × 112 px image, kept as `crates/ui/tests/mark-reference.png`. Units are its pixels.

| Part | Geometry |
|---|---|
| Stroke 1 | line (33.25, 36.75) to (41.12, 53.39) |
| Stroke 2 | line (49.87, 33.27) to (57.75, 49.88) |
| Stroke 3 | cubic (77.8, 34.11), (74.76, 52.04), (65.66, 68.82), (43.73, 79.58) |
| Pen | 4.8 wide, square (butt) ends |
| Tile | 106.74 square at (2.63, 2.73), corner radius 22.1, `#000` |

The numbers come from a least-squares fit to the image's pixels. The same geometry is in `crates/ui/src/mark.rs` for
the animated path, and a test keeps the two equal.

### Sources and licenses

- **Fonts:** Relative Grotesque and Relative Mono from the Relative Design repository, `fonts/relative-grotesque` and
  `fonts/relative-mono`. They derive from Inter Tight and JetBrains Mono. Both are licensed under SIL OFL 1.1:
  `assets/fonts/OFL-RelativeGrotesque.txt` and `OFL-RelativeMono.txt`, which the app bundle includes. The files are
  fixed weights cut from the variable fonts, because GPUI loads only the default weight of a variable font on macOS.
  Relative Grotesque's own Regular, Medium and SemiBold sit at 460, 560 and 660 on its weight axis, and are registered
  as 400, 500 and 600. The static faces retain the original named instances and the bundled licenses.
- [Open Bot Avatar](https://github.com/DominikScholz/open-bot-avatar) provides the portrait shapes. The app includes
  Dominik Scholz's MIT notice from `assets/avatars/LICENSE-open-bot-avatar.txt`.
- The native effects adapt [Distortion Waves](https://libraries.dev/waves) 0.1.0,
  [Thinking Orb](https://libraries.dev/orbs.html) 0.3.2, and [Border Beam](https://libraries.dev/beam.html) 1.4.1.
  The packages share Jakub Antalik's MIT notice in `assets/effects/LICENSE-libraries-dev.txt`, included in the app.
- Relative Design supplies the icons from `dist/svg/fill`, except for `dist/svg/line/search.svg`. That repository is private and marked
  `UNLICENSED`, so clear the icons before publishing this one. The CSS animation is removed and pen widths are written
  out as numbers. The shapes are unchanged.

To add an icon, copy its SVG from `dist/svg/fill` into `assets/icons/` and make it static:

1. Remove `<style>`, `class` and `style`. Write pen widths as numbers, with `stroke-width="2.45"` on the outer group.
2. Remove `pathLength="1"` and the `stroke-dasharray="1"` beside it. GPUI ignores `pathLength` and would draw dashes.
   For other `pathLength` values, convert the dashes to 24-unit coordinates, as in `circle-dashed.svg`.
3. Keep the `<mask>` if it paints anything `#000` over the shape: those are the cutouts. Otherwise drop the mask and use
   `currentColor` in place of `#fff`.

Then add a line to the `icons!` list in `crates/ui/src/icon.rs`. Tests fail if the
list and folder differ, if an icon contains a script, style, class, external reference or `pathLength`, or if it draws
nothing.

## Not here

Text input and Markdown belong to `crates/desktop`. There is no scrollbar, menu, modal or toast: build them where they
are used, from `PANEL`, `separator()` and `settle`.

## Checks

```sh
cargo test -p war-motion -p war-ui
WAR_UI_SHOTS=/some/dir cargo test -p war-ui --test render   # also saves the rendered images
```

`tests/render.rs` draws with Metal and opens no window. It compares the mark with the supplied image, draws every icon,
resolves every font face, and checks that a settled page requests no frames.
