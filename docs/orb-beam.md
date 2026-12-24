# Orb and beam

Native ports of [`thinking-orbs` 0.3.2](https://libraries.dev/orbs.html) and the `md` preset of
[`border-beam` 1.4.1](https://libraries.dev/beam.html), both by Jakub Antalik, MIT. The notice is
`assets/effects/LICENSE-libraries-dev.txt` and must ship with the app. Everything is drawn with GPUI paths and quads:
no JavaScript, web view, shader or image.

## Use

```rust
use war_ui::{beam::{Palette, TURN, beam}, orb::{Orb, OrbSize, orb}};

// Loops while mounted. Replace it with a still mark when the work ends.
orb("sync", Orb::Connecting, OrbSize::Inline).color(color::WORKING)
// Moves for 2 s from mounting, coasts to a stop, then holds its last frame.
orb(("orb", run), Orb::Working, OrbSize::Inline).once(Duration::from_secs(2))
// Never moves.
orb("empty", Orb::Breathing, OrbSize::Large).still()

// The last child of a `relative()` box with the same radius.
beam("sync", px(12.)).active(connecting)       // fades in, circles, fades out
beam(("activity", run), px(6.)).once(TURN)     // one trip of 1.96 s, fades included, then nothing
```

**A burst per event.** `once` starts when its id is first mounted, and re-rendering does not replay it. Keep a counter,
and increase it only for live events, not for history that loads:

```rust
self.run += 1; // on the event
cx.notify();

div().relative().rounded(RADIUS).child(content)
    .when(self.run > 0, |row| row.child(beam(("activity", self.run), RADIUS).once(TURN)))
```

**A modal.** Mount the beam with it, inside the panel. `outset` is the panel's border width, so the light covers the border:

```rust
div().relative().rounded(px(12.)).border_1().border_color(color::FRAME).bg(color::PANEL)
    .child(content)
    .child(beam("modal-beam", px(12.)).outset(px(1.)).once(TURN))
```

- Do not set `overflow_hidden()` on a box whose beam has an `outset`. GPUI clips at the inside of the border.
- `beam` ignores the mouse and paints over the content, only near the border and never outside its bounds.
- `Palette` is `Colorful` (upstream's default), `Mono`, `Ocean` or `Sunset`. `strength(0.7)` dims it.
- `color` tints the near dots of an orb. Far dots fade to black. The default is white, as upstream.

| Orb | Motion |
|---|---|
| `Working` | particles on tilted orbits |
| `Searching` | a scan line sweeps a globe |
| `Solving` | bands scramble, then click back |
| `Listening` | a wave rolls through rings |
| `Connecting` | a constellation wires itself |
| `Weaving` | three strands plait |
| `Composing` | an undulating sash |
| `Breathing` | a ring slowly morphs. Its label is "Thinking…" |
| `Shaping` | circle, triangle, square |

`OrbSize::Inline` is 20 px and `Large` is 64 px. They are separate designs, so do not scale them. An orb exposes its
label to screen readers; upstream's 32 px size and pointer gravity are not ported.

## Frames

| | Asks for frames |
|---|---|
| `orb`, `Large` | every display frame while mounted |
| `orb`, `Inline` | at most 30 per second while mounted |
| `orb.once`, `beam.once` | until the duration is over |
| `beam.active(true)` | every display frame |
| `beam.active(false)` | until it has faded, then none |
| `orb.still`, or reduced motion | never |

With reduced motion, a loop shows one still frame and a beam burst shows nothing. Unmounting stops everything: the
timer of an inline orb belongs to its element.

Each frame re-renders the view that holds the effect, and its parents. Put a looping effect in a small view of its own,
and cache large siblings. A loop that is scrolled out of sight in a plain scroll area still runs, unlike upstream. In a
virtualized list it is unmounted.

An unoptimized build on a busy Mac took 0.2 to 5 ms per frame for an inline orb, 1 to 14 ms for a large one and 4 to
12 ms for a beam. Release builds have not been measured.

## Fidelity

Compared at 2x with upstream rendered by Chrome, on `#080808`, at one instant per case.

- **Orbs:** the positions, sizes, inks and counts of all 18 designs equal upstream's own output at two instants each; a
  unit test holds the values. In pixels, the mean difference over the image is 0.3 of 255. Dot edges differ slightly, because
  GPUI and Chrome smooth them differently, and add up to 1 to 11% more light.
- **Beam, 320 × 200:** mean difference 0.1 to 0.3 of 255 inside the box, 99% of values within 4. Colors, masks, hue
  drift and timing are upstream's.
- **Beam, small boxes:** the mean is 1.1 at 200 × 32 and 2.6 at 61 × 29. The glow is drawn in strips 2 to 4 px wide,
  which show faintly where the light turns fast, near the center of a flat box.
- **Corners:** the line is 1 px wide all the way around. Upstream's gets thinner in the corners.
- **Haze:** the blur of the white head is calculated across the border, not along it.
- **Dither:** GPUI dithers gradients, which adds a pattern of about one level.
- **Fades:** a burst uses upstream's curves. `active` uses a spring of about the same length, so it can turn back midway.

Not ported: the `sm`, `line` and `pulse` presets, light themes and four palettes. `md` works on small boxes, but upstream
has `sm` for them.

## Checks

```sh
cargo test -p war-ui --lib --test orb_beam
WAR_UI_SHOTS=/some/dir cargo test -p war-ui --test orb_beam   # also saves the images
```
