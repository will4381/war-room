//! Everybody's own face: a small solid figure, its shape and color picked from their id. See `docs/avatars.md`.
//!
//! The shapes are from Open Bot Avatar, © 2026 Dominik Scholz, MIT: `assets/avatars/LICENSE-open-bot-avatar.txt`.

mod motion;
mod raster;
mod relief;

use std::{
    collections::HashMap,
    sync::{Arc, Once, OnceLock},
    time::{Duration, Instant},
};

use gpui::{
    App, Bounds, Corners, Div, EntityId, Global, Pixels, RenderImage, Task, Window, canvas, div,
    prelude::*, px,
};
use image::{Frame, RgbaImage};

use crate::Presence;
use motion::Pose;
use raster::Look;
use relief::Relief;

macro_rules! shapes {
    ($($name:literal)*) => {
        [$(include_bytes!(concat!("../../../assets/avatars/", $name, ".svg")),)*]
    };
}

/// One silhouette each, with the eyes cut out. The order decides who gets which: a change gives people new faces.
const SHAPES: [&[u8]; 23] = shapes! {
    "controller" "barbell" "mug" "lightbulb" "chat" "sprout" "watering-can" "book" "brain" "bull" "bunny" "camera"
    "cat" "cloud" "egg" "ghost" "magnifier" "paint-brush" "palette" "rocket" "shield" "star" "witch-hat"
};

/// Upstream's palette, with yellow, lime and sky in place of its white, brown and gray: a face without color is asleep.
/// The order matters here, too.
const COLORS: [u32; 11] = [
    0xffdf2b, 0xf2384b, 0xff6a1a, 0xf8a01c, 0xa8d81f, 0x1fbf68, 0x14b3a5, 0x4cc3ff, 0x1f7cf2,
    0x8b5cf6, 0xec4899,
];

/// FNV-1a, because std's hasher may change between Rust releases, and then the end of MurmurHash3, so that ids that
/// differ in one letter look nothing alike.
fn hash(id: &str) -> u64 {
    let mut hash = id.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    });
    for factor in [0xff51_afd7_ed55_8ccd, 0xc4ce_b9fe_1a85_ec53] {
        hash = (hash ^ (hash >> 33)).wrapping_mul(factor);
    }
    hash ^ (hash >> 33)
}

/// The shape and color of an id.
fn pick(id: &str) -> (usize, usize) {
    let face = (hash(id) % (SHAPES.len() * COLORS.len()) as u64) as usize;
    (face % SHAPES.len(), face / SHAPES.len())
}

/// Somebody's face as a small solid figure on a disc, `size` pixels across. `id` is the member id of a person and the
/// key id of an agent, never a name, which can change. People and agents look alike, so `agent` changes nothing.
///
/// Whoever is here has color and moves. Without a presence, or offline, the figure sleeps: gray, still, eyes shut, and
/// no frames. The face says nothing to a screen reader, so put the name and presence beside it or in a label.
pub fn portrait(id: &str, _agent: bool, state: Option<Presence>, size: f32) -> Div {
    let (shape, tint) = pick(id);
    let face = Face {
        shape,
        tint,
        seed: (hash(id) >> 32) as u32,
        presence: state.unwrap_or(Presence::Offline),
    };
    div().size(px(size)).flex_none().child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, cx| face.paint(bounds, window, cx),
        )
        .size_full(),
    )
}

#[derive(Clone, Copy)]
struct Face {
    shape: usize,
    tint: usize,
    seed: u32,
    presence: Presence,
}

impl Face {
    fn paint(self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        // A list also paints what is scrolled out of view.
        if !window.content_mask().bounds.intersects(&bounds) {
            return;
        }
        let pose = if self.presence == Presence::Offline || cx.reduce_motion() {
            motion::still(self.seed, self.presence)
        } else {
            motion::moving(self.seed, self.presence, tick(window.current_view(), cx))
        };
        let side = (bounds.size.width.as_f32() * window.scale_factor()).round() as u32;
        let image = cx.default_global::<Studio>().frame(Shot {
            shape: self.shape,
            tint: self.tint,
            asleep: self.presence == Presence::Offline,
            pose,
            side: side.clamp(1, 512),
        });
        let round = Corners::all(bounds.size.width / 2.);
        // It fails only if the graphics card is out of memory, and then a face is the least of it.
        window
            .paint_image(bounds, bounds, round, image, 0, false)
            .ok();
    }
}

/// The frame that all faces are at. The view that paints this face paints again at the next one, once for all faces in
/// it. All views share the frames, so they also share the window's redraw. Nothing is scheduled for a view that is not
/// painted: one that is gone, scrolled away, or in a window that nobody can see.
fn tick(view: EntityId, cx: &mut App) -> u64 {
    const STEP: Duration = Duration::from_millis(1000 / motion::RATE as u64);
    let now = cx.background_executor().now();
    let studio = cx.default_global::<Studio>();
    let start = *studio.start.get_or_insert(now);
    let frame = ((now - start).as_millis() / STEP.as_millis()) as u64;
    if studio.ticks.get(&view).is_none_or(|(due, _)| *due <= now) {
        let due = start + Duration::from_millis((frame + 1) * STEP.as_millis() as u64);
        let wake = cx.spawn(async move |cx| {
            cx.background_executor().timer(due - now).await;
            cx.update(|cx| {
                cx.default_global::<Studio>().ticks.remove(&view);
                cx.notify(view);
            });
        });
        let studio = cx.default_global::<Studio>();
        studio.ticks.insert(view, (due, wake));
    }
    frame
}

/// Works out all bodies on another thread, about 0.1 s in all, before the first face needs one. Whoever is faster
/// than this thread waits for the one body that it needs. Does nothing after the first time.
pub(crate) fn prepare() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let all = || {
            for shape in 0..SHAPES.len() {
                relief(shape);
            }
        };
        // Without the thread, each face prepares its own body when it is first painted.
        std::thread::Builder::new()
            .name("avatars".into())
            .spawn(all)
            .ok();
    });
}

fn relief(shape: usize) -> &'static Relief {
    static RELIEFS: [OnceLock<Relief>; SHAPES.len()] = [const { OnceLock::new() }; _];
    RELIEFS[shape]
        .get_or_init(|| Relief::new(std::str::from_utf8(SHAPES[shape]).expect("an SVG is text")))
}

/// Everything that makes one picture of a face differ from another.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Shot {
    shape: usize,
    tint: usize,
    asleep: bool,
    pose: Pose,
    side: u32,
}

impl Shot {
    fn draw(self) -> Vec<u8> {
        let tint = gpui::rgb(COLORS[self.tint]);
        let [r, g, b] = [tint.r, tint.g, tint.b].map(|v| v * v);
        let look = if self.asleep {
            let gray = 0.17 + 0.2 * (0.21 * r + 0.72 * g + 0.07 * b);
            Look {
                body: [gray; 3],
                disc: [0.017; 3],
                gloss: 0.06,
            }
        } else {
            Look {
                body: [r, g, b],
                disc: [r, g, b].map(|v| 0.012 + 0.075 * v),
                gloss: 0.55,
            }
        };
        raster::draw(relief(self.shape), self.pose, &look, self.side)
    }
}

/// What all faces share: the clock, and the pictures of the last moments.
#[derive(Default)]
struct Studio {
    start: Option<Instant>,
    ticks: HashMap<EntityId, (Instant, Task<()>)>,
    frames: HashMap<Shot, (Arc<RenderImage>, u64)>,
    uses: u64,
    bytes: usize,
}

impl Global for Studio {}

impl Studio {
    /// Room for the whole loop of about 16 awake faces of 20 pixels on a Retina display, or 11 of 24. With more, some
    /// frames are drawn again. GPUI also frees a picture's place on the graphics card once it is dropped here.
    const MOST_BYTES: usize = 16 << 20;

    fn frame(&mut self, shot: Shot) -> Arc<RenderImage> {
        self.uses += 1;
        if let Some((image, used)) = self.frames.get_mut(&shot) {
            *used = self.uses;
            return image.clone();
        }
        let size = |shot: &Shot| (shot.side * shot.side * 4) as usize;
        self.bytes += size(&shot);
        if self.bytes > Self::MOST_BYTES {
            let mut used: Vec<u64> = self.frames.values().map(|(_, used)| *used).collect();
            used.sort_unstable();
            let middle = used.get(used.len() / 2).copied().unwrap_or(0);
            self.frames.retain(|_, (_, used)| *used > middle);
            self.bytes = self.frames.keys().map(size).sum::<usize>() + size(&shot);
        }
        let pixels = RgbaImage::from_raw(shot.side, shot.side, shot.draw()).expect("a full square");
        let image = Arc::new(RenderImage::new(vec![Frame::new(pixels)]));
        self.frames.insert(shot, (image.clone(), self.uses));
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_face_belongs_to_an_id_for_good() {
        // If this fails, everybody gets a new face.
        assert_eq!(["", "alex", "claude"].map(pick), [(7, 8), (21, 9), (10, 5)]);
    }

    #[test]
    fn similar_ids_use_every_face_evenly() {
        let mut uses = [[0; COLORS.len()]; SHAPES.len()];
        for n in 0..25_300 {
            let (shape, tint) = pick(&format!("member-{n}"));
            uses[shape][tint] += 1;
        }
        assert!(
            uses.iter().flatten().all(|n| (50..150).contains(n)),
            "{uses:?}"
        );
    }

    #[test]
    fn pictures_are_reused_and_bounded() {
        let mut studio = Studio::default();
        let shot = |n: u64| Shot {
            shape: 0,
            tint: 0,
            asleep: false,
            pose: motion::moving(1, Presence::Online, n % 160),
            side: 1 + n as u32 / 160,
        };
        let first = studio.frame(shot(0));
        assert!(Arc::ptr_eq(&first, &studio.frame(shot(0))));
        assert_eq!((studio.frames.len(), studio.bytes), (1, 4));
        // The books balance after some are thrown out, and the latest stay.
        studio.bytes += Studio::MOST_BYTES;
        for n in 160..480 {
            studio.frame(shot(n));
        }
        let held: u32 = studio.frames.keys().map(|shot| shot.side.pow(2) * 4).sum();
        assert_eq!(studio.bytes, held as usize);
        assert!(!studio.frames.contains_key(&shot(0)) && studio.frames.contains_key(&shot(479)));
    }

    /// `cargo test --release -p war-ui avatar_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "a measurement"]
    fn avatar_cost() {
        // The best of ten rounds: other processes only ever add time.
        let best = |round: &dyn Fn()| {
            let time = |_| {
                let start = Instant::now();
                round();
                start.elapsed() / 23
            };
            (0..10).map(time).min().unwrap()
        };
        let reliefs = || {
            for svg in SHAPES {
                std::hint::black_box(Relief::new(std::str::from_utf8(svg).unwrap()));
            }
        };
        println!("one relief: {:?}", best(&reliefs));
        for side in [36, 40, 48, 64, 80] {
            let frames = || {
                for n in 0..23 {
                    let shot = Shot {
                        shape: n,
                        tint: 1,
                        asleep: false,
                        pose: motion::moving(n as u32, Presence::Online, n as u64),
                        side,
                    };
                    std::hint::black_box(shot.draw());
                }
            };
            println!("one frame of {side} pixels: {:?}", best(&frames));
        }
    }

    #[test]
    fn every_shape_is_listed_once_and_static() {
        let directory = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/avatars");
        let mut files: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|kind| kind == "svg"))
            .map(|path| std::fs::read(path).unwrap())
            .collect();
        let mut listed = SHAPES.map(<[u8]>::to_vec);
        files.sort();
        listed.sort();
        assert_eq!(files, listed);
        for svg in SHAPES.map(|svg| std::str::from_utf8(svg).unwrap()) {
            assert!(
                svg.starts_with("<svg ") && svg.contains("viewBox=\"0 0 100 100\""),
                "{svg}"
            );
            for banned in [
                "<script",
                "<style",
                "<animate",
                "<image",
                "<foreignObject",
                "href",
            ] {
                assert!(!svg.contains(banned), "{svg}");
            }
        }
    }
}
