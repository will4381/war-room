# Avatars

Every person and agent has a face: one of 23 solid figures in one of 11 colors, picked from their id. Whoever is
connected has color and moves. Everybody else sleeps in gray. The faces are drawn natively from shapes embedded in the
app. Nothing is fetched or sent.

```rust
look::portrait(id, agent, presence, size) // war_ui::avatar::portrait in the ui crate
```

| Argument | |
|---|---|
| `id: &str` | The member id of a person, the key id of an agent. `Actor::principal_id` returns the right one. Not a name: names change. |
| `agent: bool` | Changes nothing today: people and agents are both circles. Pass the truth anyway. |
| `presence: Option<Presence>` | What the face does, see below. |
| `size: f32` | Diameter in pixels. Made for 18 to 40; any size up to 512 device pixels is sharp. |

| Presence | Color | Motion |
|---|---|---|
| `Active` | yes | Hops, darts its eyes, smiles now and then |
| `Online` | yes | Looks around, bobs, blinks |
| `Away` | yes | Breathes slowly under heavy lids |
| `Offline`, `None` | gray | None: eyes shut, and no frames |

- All clients map the same id to the same face. The algorithm uses FNV-1a with MurmurHash3's finalizer modulo 253.
  Keep `SHAPES` and `COLORS` in `crates/ui/src/avatar.rs` in their current order across releases. Regression tests
  cover three sample ids.
- Two ids can share a face: among 10, the chance is about 1 in 6. Always show the name, too.
- The face has no accessible name. Put the name, role and presence in the label of the row or button around it.
- With reduced motion, whoever is connected keeps their color and holds still.

## Drawing

`relief.rs` inflates each silhouette into a height field, once per run. `init` starts a thread that does all 23.
`raster.rs` looks at that body from the angle of the moment and lights it: a key light, a rim, a gloss that moves over
the surface, darker creases, and a shadow on the disc. `motion.rs` computes the pose from the id and the time.

GPUI redraws the whole window for each frame, so frames are few and shared:

- One clock of 20 frames per second for all faces. A view with 30 awake faces is redrawn 20 times per second, not 600.
- A face asks for the next frame only while it is painted, awake, and inside the visible part of its list.
- Everybody's motion repeats after 8 seconds. The pictures are cached, at most 16 MiB of them: the whole loop of about
  16 awake faces at 20 px, or 11 at 24 px, on a Retina display. With more, some pictures are drawn again.

Measured in a release build, best of ten rounds; a debug build takes 4 to 11 times as long:

| | |
|---|---|
| One body, on the thread | 4.3 ms |
| One new picture at 20 px, Retina | 0.27 ms |
| One new picture at 24 px, Retina | 0.36 ms |
| One new picture at 40 px, Retina | 0.84 ms |

```sh
# These costs
cargo test --release -p war-ui --lib avatar_cost -- --include-ignored --nocapture
# Contact sheets of all shapes, sizes and motions, drawn with Metal without a window
WAR_UI_SHOTS=$PWD/target/verification/avatars cargo test --release -p war-ui --test avatars
```

## Source and license

The shapes are from [Open Bot Avatar](https://github.com/DominikScholz/open-bot-avatar) by Dominik Scholz, at commit
`e10afe49d46da8ffcc6545f5d6e8ba1de4ea8c5d`: the 7 starters in `packages/core/src/examples.ts` and the 16 avatars in
`gallery/`. MIT licensed. **An app bundle must include `assets/avatars/LICENSE-open-bot-avatar.txt`.**

Each `assets/avatars/<id>.svg` has the upstream `body.path` unchanged. The eyes are upstream's neutral pills, 4 × 11
units times `eyes.scale` times 1.45, the enlargement its renderer gives all 23. The files keep them as a mask;
`relief.rs` reads their places from it.

The renderer is our own, in Rust, because upstream's is JavaScript. The idle motion follows the idea of upstream's
`motion.ts`, with wider moves for small sizes. The sleeping face is ours, too. The colors are upstream's palette, with a
yellow, a lime and a sky blue in place of its white, brown and gray: a face without color is asleep.
