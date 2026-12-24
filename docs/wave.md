# The wave between views

Changing the view opens a wave of light from the tab that was pressed. It fills the whole window, header included,
carries the view that was on screen away, and bends text, icons and rectangles of both views as it passes. It is a
native port of the vertical wave of [Distortion Waves](https://libraries.dev/waves).

| | |
|---|---|
| To a later tab | The wave opens from that tab, and leans to where it was pressed. |
| To an earlier tab | The wave collapses into the tab that is left. |
| By key or menu | The same, without the lean. |
| During a wave | What is on screen becomes the view to leave, and the new wave starts at once. |
| Reduced motion | The view changes at once. |
| From settings, or with the palette or a form open | The view changes at once. See "What it remembers". |
| Resize, another display, half a second without a frame | The wave ends at once. |

It takes at most 0.5 s. The first frame already bends and lights the surroundings of the tab. After 0.25 s more than
80% of the new view can be read; a test holds that. Clicks and keys go to the new view from the start.

## The header

The light passes behind the controls of the header, up to the top edge of the window. There is no line and no border
between the header and the content.

- The tab that was pressed and the tab that is left stay where they are, and sharp.
- The other controls give way sideways by a few pixels, at most 10. They never fade or blur. Clicks go to where a
  control is without the wave.
- Bright light is dimmed behind the controls, so that their text keeps a contrast of 3:1. The dimming ends softly in the
  first lines of the content.
- macOS draws the traffic lights above all of this.

## How it works

GPUI 0.3 cannot transform what an element has painted. But it gives each finished frame to `PlatformWindow::draw` as a
public `Scene`: a list of glyphs, icons and rectangles.

| File | |
|---|---|
| `crates/desktop/src/wave/platform.rs` | Wraps GPUI's macOS platform and its windows. Only `draw` is different. |
| `crates/desktop/src/wave.rs` | `Wave`, which `Room` owns; the copy of the last frame; the lens that builds the bent scene. |
| `crates/desktop/src/wave/model.rs` | Shape, movement and color, without GPUI. |

- A glyph or icon moves, turns and stretches with the lens, through the transformation that GPUI's sprites have. Up to
  five tinted copies make the blur and the colored fringes.
- A rectangle, shadow or line is cut into pieces of 14 px. GPUI hands over a rounded rectangle as several strips, so the
  grid belongs to the whole rectangle, and only its long edges bend. Otherwise pieces overlap or leave gaps, which shows
  as dots.
- The light is one small texture, 8 px per texel, that Metal interpolates. The order is: content, light, header.
- No view is rendered twice, and rows that are not on screen are not touched. While nothing moves, nothing is copied and
  no frame is requested.

## Using it

```rust
wave: Wave,                                        // a field of the view whose content changes
.child(self.wave.source(index))                    // inside the control that leads to view `index`
.child(div().absolute()….child(self.wave.area(private)))  // over the content. All above it is the header
self.wave.start(from, to, window, cx);             // before the view changes
wave::forget();                                    // when the workspace leaves the screen
```

`main.rs` starts the app with `wave::platform(gpui_platform::current_platform(false))`.

## What it remembers

A wave needs the frame that was on screen before, so `Wave` keeps a list of what that frame drew. It holds glyphs and
positions in memory, never pixels, and never leaves the process. It is dropped

- while the palette, a form or the settings are open, because those can show an invitation or a key. **A new surface
  that can show a secret has to be part of `private` in `Room::render`;**
- when the app shows onboarding, the splash or an error, through `forget` in `Root::sync`;
- with the `Room`, so nothing of a workspace can appear in another one;
- when a frame arrives that the `Room` did not paint.

At most two frames are kept. An interruption merges them into one, and one of more than 24,000 primitives is not carried
on.

## Tuning

All in `model.rs`, unless noted.

| | |
|---|---|
| `TEMPO` | The pace of everything. 0.15 of the original. |
| `COLLAPSE` | Seconds for the way back. |
| `travel` | The easing of the front. `travelled` must stay its inverse. |
| `AMPLITUDE`, `LENS` | How far and how widely the content bends. |
| `SMEAR` in `wave.rs` | Blur and fringes on text. Higher looks more like the original and reads worse. |
| `STRENGTH`, `RIM_STRENGTH`, `COLORS` | The light. |
| `BAR_LIGHT` | How much of the brightest light is left in the header. Higher is brighter and reads worse. |
| `BAR_LENS`, `BAR_NEAR` in `wave.rs` | How far controls in the header give way. |

## Testing

```sh
cargo test -j1 -p war-desktop --features demo wave::
```

This runs the whole app with real text and Metal, without a window. `WAR_UI_SHOTS=<directory>` keeps every frame as
`wave-forward-01.png` and so on, for a look at the movement. Every frame of a wave is checked for a border below the
header, and for the place and the color of the controls in it.

The cost of one frame, which needs an optimized build:

```sh
cargo test --release -j1 -p war-desktop --features demo wave::tests::cost -- --ignored --nocapture
```

With 10,000 tasks at 2x, the slowest frames took 5.06 ms on the way out and 5.72 ms on the way back, on the CPU. That is
on top of what GPUI needs for the frame, and does not include the GPU.

By hand: click each tab, go back, press the number keys quickly one after another, resize during a wave, and turn on
Reduce Motion in System Settings.

## With every new version of GPUI

A method of `Platform` or `PlatformWindow` with a default body that `platform.rs` does not forward does nothing, without
an error. This prints the names that are missing:

```sh
gpui=$(cargo metadata --locked --format-version 1 |
  jq -r '.packages[] | select(.name == "gpui") | .manifest_path | rtrimstr("Cargo.toml")')
names() { grep -oE '\bfn [a-z_0-9]+' | sort -u; }
comm -23 <(sed -n '/^pub trait Platform: /,/^}/p; /^pub trait PlatformWindow/,/^}/p' "$gpui/src/platform.rs" | names) \
  <(names < crates/desktop/src/wave/platform.rs)
```

For 0.3.0 these seven are right: `as_test` and `render_to_image` are for tests, `get_raw_handle` and `update_jump_list`
for Windows, `read_from_primary`, `write_to_primary` and `set_exclusive_edge` for Linux. The names that are in both
traits, `activate` and `debug_state`, must appear twice in `platform.rs`.

## Differences from the original

- It is a shader that bends and blurs an image of the page. Here each glyph is bent as a whole, blur and fringes are a
  few copies, and they are weaker, so that text stays text.
- Avatars and emoji move and stretch, but do not turn or blur. Vector paths and native views do not bend: they change
  sides at once, under the light.
- 0.5 s instead of 3.6 s, with a softer start of the front.
- The source is at the top, so the wave goes down.
- No sparks. Below a tab, they looked like the orb that shows ongoing work.
- The way back is our own. So is the weaker pull close to the source.
- Rectangles in pieces can show steps of a pixel along a slanted edge while they move.

## License

`distortion-waves` 0.1.0 by Jakub Antalik, MIT. **An app bundle must include
`assets/effects/LICENSE-libraries-dev.txt`.**
