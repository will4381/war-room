//! The wave that carries one view into the next. See docs/wave.md.
//!
//! GPUI cannot move or bend what an element has painted. But it hands every finished frame to its platform window as a
//! public [`Scene`], a list of glyphs, icons and rectangles. During a wave, [`draw`] shows another scene instead: the
//! view that was on screen ahead of the front, the live one behind it, and everything near the front moved by the lens.
//! The light fills the whole window, and the controls of the header stay on top of it. No view is rendered twice, and
//! nothing leaves the scene list.

mod model;
mod platform;
#[cfg(all(test, feature = "demo"))]
mod tests;

use std::{
    cell::RefCell,
    collections::HashMap,
    rc::{Rc, Weak},
    sync::Arc,
    time::Instant,
};

use gpui::{
    App, AtlasKey, AtlasTile, Bounds, Canvas, ContentMask, Corners, DevicePixels, Hsla,
    IntoElement, MonochromeSprite, Pixels, PlatformAtlas, Point, PolychromeSprite, Primitive,
    PrimitiveBatch, Quad, RenderImage, RenderImageParams, Rgba, ScaledPixels, Scene, Size, Styled,
    TransformationMatrix, Window, WindowId, canvas, point, px, size,
};

use model::{Front, Inks, Path};
pub use platform::platform;

/// A frame that comes later than this continues as if it were on time, so that a slow first frame skips nothing.
const LONGEST_STEP: f32 = 0.05;
/// After this pause the window was covered or asleep, and nobody waits for the rest.
const PAUSE: f32 = 0.5;
/// How fast the light of an interrupted wave goes out.
const GOES_OUT: f32 = 0.1;
/// Rectangles are bent in pieces of this many pixels.
const PIECE: f32 = 14.;
/// Pixels per texel of the light. It has no detail that a finer grid would show.
const TEXEL: f32 = 8.;
/// The original blurs until nothing is readable. Copies of glyphs look like noise by then.
const SMEAR: f32 = 0.22;
/// How much of the lens reaches the controls in the header, which are clicked where they are.
const BAR_LENS: f32 = 0.15;
/// Pixels around a control that stays still over which that begins.
const BAR_NEAR: f32 = 80.;
/// A view that was interrupted this often is not carried on.
const MOST_PRIMITIVES: usize = 24_000;

thread_local! {
    /// The workspace whose frames are on screen. It belongs to its `Room`, and is gone with it.
    static STAGE: RefCell<Weak<RefCell<Stage>>> = const { RefCell::new(Weak::new()) };
}

type Rect = Bounds<ScaledPixels>;

/// Owned by the view whose content changes. What it remembers of the screen goes when the view goes, so nothing of a
/// workspace can appear in another one, or after it was locked.
pub struct Wave(Rc<RefCell<Stage>>);

#[derive(Default)]
struct Stage {
    window: Option<WindowId>,
    /// The content and the header above it, up to the top of the window.
    area: Bounds<Pixels>,
    bar: Pixels,
    scale: f32,
    now: Option<Instant>,
    /// Where the controls are that a wave can open from.
    sources: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>,
    /// The last frame of the live view, before it was bent.
    seen: Scene,
    /// Which frame `seen` is. `None` while there is nothing to start from.
    frame: Option<Frame>,
    /// The view has painted since the last frame was shown.
    painted: bool,
    run: Option<Run>,
    /// The light of the wave before, after an interruption.
    ending: Option<(Path, f32, f32)>,
    bent: Scene,
    inks: Inks,
    /// The texture with the light, and the one that owns it.
    light: Option<(RenderImageParams, Arc<dyn PlatformAtlas>)>,
    lights: usize,
}

struct Run {
    path: Path,
    /// The controls of both views. They stay where they are, and sharp.
    still: [Bounds<Pixels>; 2],
    seconds: f32,
    /// The view that was on screen.
    before: Scene,
}

/// Tells one frame of GPUI from the next. It draws into two scenes in turn, so their buffers are never the same.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Frame([(usize, usize); 2]);

impl Frame {
    fn of(scene: &Scene) -> Self {
        let sprites = &scene.monochrome_sprites;
        Self([
            (scene.quads.as_ptr() as usize, scene.quads.len()),
            (sprites.as_ptr() as usize, sprites.len()),
        ])
    }
}

impl Default for Wave {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(Stage::default())))
    }
}

impl Wave {
    /// Reports where the control is that leads to view `index`. Goes inside of that control.
    pub fn source(&self, index: usize) -> impl IntoElement + use<> {
        let sources = self.0.borrow().sources.clone();
        cover(canvas(
            |_, _, _| (),
            move |bounds, _, _, _| {
                sources.borrow_mut().insert(index, bounds);
            },
        ))
    }

    /// The content that the wave carries away. Goes over it as an absolute element, and paints nothing. What is above
    /// is the header: the wave passes through it, but its controls stay. While `private`, a wave ends at once, and
    /// nothing on screen is remembered.
    pub fn area(&self, private: bool) -> Canvas<()> {
        let stage = self.0.clone();
        let paint = move |bounds, _, window: &mut Window, cx: &mut App| {
            STAGE.set(Rc::downgrade(&stage));
            // Without motion there is nothing to remember, either.
            if stage
                .borrow_mut()
                .paint(bounds, private || cx.reduce_motion(), window, cx)
            {
                window.request_animation_frame();
            }
        };
        cover(canvas(|_, _, _| (), paint))
    }

    /// Call it when the view changes, before the next frame. A later view opens from its control. An earlier one comes
    /// back while the wave collapses into the control of the view that is left.
    pub fn start(&self, from: usize, to: usize, window: &Window, cx: &App) {
        let mut stage = self.0.borrow_mut();
        if cx.reduce_motion()
            || stage.run.is_none() && stage.frame.is_none()
            || stage.area.size.height <= px(0.)
        {
            return stage.settle();
        }
        let reverse = to < from;
        let (area, mouse) = (stage.area, window.mouse_position());
        let still = [from, to].map(|view| {
            let source = stage.sources.borrow().get(&view).copied();
            source.unwrap_or_else(|| {
                Bounds::new(point(area.center().x, area.top()), size(px(60.), px(28.)))
            })
        });
        let source = still[if reverse { 0 } else { 1 }];
        let pressed = !reverse && !window.last_input_was_keyboard() && source.contains(&mouse);
        let lean = if pressed {
            (mouse.x - source.center().x) / (source.size.width / 2.)
        } else {
            0.
        };
        let points = model::scale(area.size.width.into(), area.size.height.into());
        let path = Path {
            width: f32::from(area.size.width) / points,
            height: f32::from(area.size.height) / points,
            bar: f32::from(stage.bar) / points,
            source: [
                f32::from(source.center().x - area.left()) / points,
                f32::from(source.center().y - area.top()) / points,
                f32::from(source.size.width) / points,
                f32::from(source.size.height) / points,
            ],
            lean,
            reverse,
        };
        stage.start(path, still);
    }
}

fn cover<T: 'static>(canvas: Canvas<T>) -> Canvas<T> {
    canvas.absolute().top_0().left_0().size_full()
}

/// Drops everything that is remembered of the screen. For when the workspace leaves it, but its view may come back.
pub fn forget() {
    if let Some(stage) = STAGE.with_borrow(Weak::upgrade) {
        stage.borrow_mut().forget();
    }
}

/// Shows a frame of GPUI, or what the wave makes of it.
pub fn draw(
    window: Option<WindowId>,
    scene: &Scene,
    atlas: impl FnOnce() -> Arc<dyn PlatformAtlas>,
    show: impl FnOnce(&Scene),
) {
    let Some(stage) = STAGE.with_borrow(Weak::upgrade) else {
        return show(scene);
    };
    let mut stage = stage.borrow_mut();
    if window.is_some() && window != stage.window {
        return show(scene);
    }
    if stage.receive(scene) {
        show(stage.bend(scene, atlas()))
    } else {
        show(scene)
    }
}

impl Stage {
    /// Takes the time and the place of this frame. Returns whether the wave needs another one.
    fn paint(&mut self, content: Bounds<Pixels>, private: bool, window: &Window, cx: &App) -> bool {
        let now = cx.background_executor().now();
        let step = self
            .now
            .replace(now)
            .map_or(0., |last| now.duration_since(last).as_secs_f32());
        let place = (
            Some(window.window_handle().window_id()),
            Bounds::from_corners(point(content.left(), px(0.)), content.bottom_right()),
            content.top(),
            window.scale_factor(),
        );
        if place != (self.window, self.area, self.bar, self.scale) {
            self.settle();
            (self.window, self.area, self.bar, self.scale) = place;
        }
        self.painted = !private;
        if private {
            self.forget();
        }
        self.advance(step);
        self.run.is_some()
    }

    fn advance(&mut self, step: f32) {
        // The pause before the first frame of a wave is not part of it.
        let first = self.run.as_ref().is_some_and(|run| run.seconds == 0.);
        if step > PAUSE && !first {
            return self.settle();
        }
        let step = step.clamp(0.001, LONGEST_STEP);
        if let Some((_, seconds, left)) = &mut self.ending {
            *seconds += step;
            *left -= step / GOES_OUT;
        }
        self.ending.take_if(|(.., left)| *left <= 0.);
        if let Some(run) = &mut self.run {
            run.seconds += if first { step.min(1. / 60.) } else { step };
            if run.seconds >= run.path.duration() {
                self.settle();
            }
        }
    }

    fn start(&mut self, path: Path, still: [Bounds<Pixels>; 2]) {
        let before = match self.run.take() {
            // Nothing of that wave was on screen yet.
            Some(run) if run.seconds == 0. => run.before,
            // The mixture on screen becomes the view to leave. The light of the last wave goes out by itself.
            Some(run) => {
                let mut shown = Scene::default();
                let front = run.path.front(run.seconds);
                let mut lens = Lens::new(
                    &front, &run.path, self.area, self.bar, self.scale, &mut shown,
                );
                lens.smears = false;
                lens.views(&self.seen, &run.before);
                shown.finish();
                self.ending = Some((run.path, run.seconds, 1.));
                if shown.len() < MOST_PRIMITIVES {
                    shown
                } else {
                    std::mem::take(&mut self.seen)
                }
            }
            None => std::mem::take(&mut self.seen),
        };
        self.frame = None;
        self.run = Some(Run {
            path,
            still,
            seconds: 0.,
            before,
        });
    }

    /// Ends the wave, and forgets the view before.
    fn settle(&mut self) {
        (self.run, self.ending) = (None, None);
        self.bent = Scene::default();
        if let Some((key, atlas)) = self.light.take() {
            atlas.remove(&AtlasKey::Image(key));
        }
    }

    /// Ends the wave, and forgets the view on screen, too.
    fn forget(&mut self) {
        self.settle();
        (self.frame, self.painted) = (None, false);
        self.seen = Scene::default();
    }

    /// Remembers a new frame of the view. Returns whether it has to be bent.
    fn receive(&mut self, scene: &Scene) -> bool {
        let frame = Frame::of(scene);
        if std::mem::take(&mut self.painted) {
            self.frame = Some(frame);
            copy(scene, &mut self.seen);
        } else if self.frame.is_some_and(|seen| seen != frame) {
            // Something else is on screen: another workspace on its way, or an error.
            self.forget();
        }
        // GPUI shows the same frame again to move its loaders.
        self.run.is_some()
    }

    fn bend(&mut self, scene: &Scene, atlas: Arc<dyn PlatformAtlas>) -> &Scene {
        let Self {
            run,
            bent,
            ending,
            inks,
            light,
            lights,
            area,
            bar,
            scale,
            ..
        } = self;
        bent.clear();
        let Some(run) = run else { return bent };
        let front = run.path.front(run.seconds);
        let mut lens = Lens::new(&front, &run.path, *area, *bar, *scale, bent);
        lens.views(scene, &run.before);

        let ending = ending
            .as_ref()
            .map(|(path, seconds, left)| (path.front(*seconds), *left));
        let glows: Vec<_> = ending
            .iter()
            .map(|(front, left)| (front, *left))
            .chain([(&front, 1.)])
            .collect();
        let (texels, pixels) = texture(&glows, inks, lens.points / *scale, area.size);
        // Each texture gets a new key, because the last one may still be on its way to the screen. The atlas frees the
        // place of the old one when that frame is done.
        *lights += 1;
        let image_id = light
            .as_ref()
            .map_or_else(|| RenderImage::new(vec![]).id, |(key, _)| key.image_id);
        let key = RenderImageParams {
            image_id,
            frame_index: *lights,
        };
        let tile = atlas.get_or_insert_with(AtlasKey::Image(key), &mut || {
            Ok(Some((texels, pixels.as_slice().into())))
        });
        if let Some((old, atlas)) = light.replace((key, atlas)) {
            atlas.remove(&AtlasKey::Image(old));
        }
        if let Ok(Some(tile)) = tile {
            lens.light(tile);
        }
        lens.hairs(inks);
        lens.header(scene, &glows, run.still);
        bent.finish();
        bent
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        // Gives the place of the light in the atlas back.
        self.settle();
    }
}

/// Copies what [`Scene::batches`] needs. The buffers stay, so that this is a few hundred kilobytes of `memcpy`.
fn copy(from: &Scene, to: &mut Scene) {
    to.shadows.clone_from(&from.shadows);
    to.quads.clone_from(&from.quads);
    to.paths.clone_from(&from.paths);
    to.underlines.clone_from(&from.underlines);
    to.monochrome_sprites.clone_from(&from.monochrome_sprites);
    to.subpixel_sprites.clone_from(&from.subpixel_sprites);
    to.polychrome_sprites.clone_from(&from.polychrome_sprites);
    to.surfaces.clone_from(&from.surfaces);
    to.native_views.clone_from(&from.native_views);
}

/// Everything of one batch, which GPUI draws at once.
fn batch(scene: &Scene, batch: PrimitiveBatch, mut put: impl FnMut(Primitive)) {
    match batch {
        PrimitiveBatch::Shadows(range) => {
            scene.shadows[range].iter().for_each(|p| put((*p).into()))
        }
        PrimitiveBatch::Quads(range) => scene.quads[range].iter().for_each(|p| put((*p).into())),
        PrimitiveBatch::Paths(range) => scene.paths[range]
            .iter()
            .for_each(|p| put(p.clone().into())),
        PrimitiveBatch::Underlines(range) => scene.underlines[range]
            .iter()
            .for_each(|p| put((*p).into())),
        PrimitiveBatch::MonochromeSprites { range, .. } => {
            scene.monochrome_sprites[range]
                .iter()
                .for_each(|p| put((*p).into()));
        }
        PrimitiveBatch::SubpixelSprites { range, .. } => {
            scene.subpixel_sprites[range]
                .iter()
                .for_each(|p| put((*p).into()));
        }
        PrimitiveBatch::PolychromeSprites { range, .. } => {
            scene.polychrome_sprites[range]
                .iter()
                .for_each(|p| put((*p).into()));
        }
        PrimitiveBatch::Surfaces(range) => scene.surfaces[range]
            .iter()
            .for_each(|p| put(p.clone().into())),
        PrimitiveBatch::NativeViews(range) => scene.native_views[range]
            .iter()
            .for_each(|p| put((*p).into())),
    }
}

/// Bends the views into a scene. Works in device pixels.
struct Lens<'a> {
    front: &'a Front,
    reverse: bool,
    area: Rect,
    /// Where the header ends and the content begins.
    bar: ScaledPixels,
    /// Device pixels per logical pixel, and per point of the wave.
    scale: f32,
    points: f32,
    /// Whether to blur, and to part the colors.
    smears: bool,
    out: &'a mut Scene,
}

impl<'a> Lens<'a> {
    fn new(
        front: &'a Front,
        path: &Path,
        area: Bounds<Pixels>,
        bar: Pixels,
        scale: f32,
        out: &'a mut Scene,
    ) -> Self {
        let area = area.scale(scale);
        let corner = area.bottom_right();
        let area = Rect::from_corners(area.origin.map(|v| v.round()), corner.map(|v| v.round()));
        let points = area.size.width.0 / path.width;
        Self {
            front,
            reverse: path.reverse,
            area,
            bar: bar.scale(scale),
            scale,
            points,
            smears: true,
            out,
        }
    }

    /// The content of the live view with everything around it, and over that the content of the view before.
    fn views(&mut self, live: &Scene, before: &Scene) {
        for (scene, is_before) in [(live, false), (before, true)] {
            for each in scene.batches() {
                // One layer for what was one batch keeps the number of draw calls.
                self.out.push_layer();
                batch(scene, each, |primitive| self.put(primitive, is_before));
                self.out.pop_layer();
            }
        }
    }

    /// The header of the live view, over the light. Its controls answer to clicks all the time, so they never fade or
    /// blur, and give way to the front only a little.
    fn header(&mut self, live: &Scene, fronts: &[(&Front, f32)], still: [Bounds<Pixels>; 2]) {
        let still = still.map(|control| control.scale(self.scale));
        for each in live.batches() {
            self.out.push_layer();
            batch(live, each, |primitive| {
                let (bounds, mask) = extent(&primitive);
                if self.is_header(bounds.intersect(&mask)) {
                    let by = self.nudge(bounds.center(), fronts, &still);
                    self.out.insert_primitive(shifted(primitive, by));
                }
            });
            self.out.pop_layer();
        }
    }

    fn is_header(&self, visible: Rect) -> bool {
        visible.center().y < self.bar && visible.size.height <= self.bar
    }

    /// How far a control of the header moves. Whole pixels keep it sharp.
    fn nudge(
        &self,
        at: Point<ScaledPixels>,
        fronts: &[(&Front, f32)],
        still: &[Rect; 2],
    ) -> Point<ScaledPixels> {
        let away = still.iter().fold(f32::INFINITY, |least, control| {
            let x = (control.left() - at.x).max(at.x - control.right()).0;
            least.min(x.max(0.) / self.scale)
        });
        let near = BAR_LENS * model::smooth(0., BAR_NEAR, away);
        let from = self.point(at);
        let mut by = 0.;
        for (front, left) in fronts {
            by += (front.bent(from[0], from[1])[0] - from[0]) * near * left;
        }
        point(ScaledPixels(by * self.points).round(), ScaledPixels(0.))
    }

    fn put(&mut self, primitive: Primitive, before: bool) {
        let (bounds, mask) = extent(&primitive);
        let visible = bounds.intersect(&mask);
        if self.is_header(visible) {
            return;
        }
        // The background of the window.
        if !visible.intersects(&self.area) || visible.intersect(&self.area) == self.area {
            if !before {
                self.out.insert_primitive(primitive);
            }
            return;
        }
        match primitive {
            Primitive::MonochromeSprite(sprite) => self.glyph(sprite, bounds, before),
            Primitive::PolychromeSprite(sprite) => self.picture(sprite, before),
            Primitive::Quad(quad) => self.pieces(bounds, mask, before, |bent, mask, share| Quad {
                bounds: bent,
                content_mask: ContentMask { bounds: mask },
                background: quad.background.opacity(share),
                border_color: quad.border_color.opacity(share),
                ..quad
            }),
            Primitive::Underline(line) => {
                self.pieces(bounds, mask, before, |bent, mask, share| gpui::Underline {
                    bounds: bent,
                    content_mask: ContentMask { bounds: mask },
                    color: line.color.opacity(share),
                    ..line
                })
            }
            Primitive::Shadow(shadow) => {
                self.pieces(bounds, mask, before, |bent, mask, share| gpui::Shadow {
                    bounds: bent,
                    shape_bounds: shadow.shape_bounds + (bent.origin - bounds.origin),
                    content_mask: ContentMask { bounds: mask },
                    color: shadow.color.opacity(share),
                    ..shadow
                })
            }
            // GPUI keeps the outline of a path to itself, so it changes sides at once, under the light.
            other => {
                let [x, y] = self.point(bounds.center());
                if self.share(&self.front.spot(x, y), before) > 0.5 {
                    self.out.insert_primitive(other);
                }
            }
        }
    }

    fn point(&self, at: Point<ScaledPixels>) -> [f32; 2] {
        [
            (at.x - self.area.left()).0 / self.points,
            (at.y - self.area.top()).0 / self.points,
        ]
    }

    fn pixel(&self, [x, y]: [f32; 2]) -> Point<ScaledPixels> {
        self.area.origin + point(ScaledPixels(x * self.points), ScaledPixels(y * self.points))
    }

    /// How much one of the two views shows at a spot.
    fn share(&self, spot: &model::Spot, before: bool) -> f32 {
        let ahead = self.front.cover(spot);
        // The wave opens over the view before, and collapses over it.
        if before != self.reverse {
            ahead
        } else {
            1. - ahead
        }
    }

    /// Where a place goes, and how its surroundings are stretched and turned there.
    fn bent(&self, [x, y]: [f32; 2]) -> ([f32; 2], [[f32; 2]; 2]) {
        const STEP: f32 = 3.;
        let to = self.front.bent(x, y);
        let (right, below) = (self.front.bent(x + STEP, y), self.front.bent(x, y + STEP));
        let by = |next: [f32; 2], i: usize| (next[i] - to[i]) / STEP;
        (
            to,
            [[by(right, 0), by(below, 0)], [by(right, 1), by(below, 1)]],
        )
    }

    fn glyph(&mut self, sprite: MonochromeSprite, bounds: Rect, before: bool) {
        let center = bounds.center();
        let at = self.point(center);
        let spot = self.front.spot(at[0], at[1]);
        let share = self.share(&spot, before);
        if share * sprite.color.a < 0.004 {
            return;
        }
        let color = sprite.color.opacity(share);
        if spot.distance.abs() > self.front.reach() {
            let content_mask = ContentMask {
                bounds: sprite.content_mask.bounds.intersect(&self.area),
            };
            return self.out.insert_primitive(MonochromeSprite {
                color,
                content_mask,
                ..sprite
            });
        }
        let (to, turn) = self.bent(at);
        let to = self.pixel(to);
        // A glyph that nothing cuts off must not be cut when it grows, or when its copies part.
        let whole = bounds.intersect(
            &sprite
                .content_mask
                .bounds
                .dilate(ScaledPixels(2. * self.scale)),
        ) == bounds;
        let mask = Bounds::new(
            sprite.content_mask.bounds.origin + (to - center),
            sprite.content_mask.bounds.size,
        );
        let content_mask = ContentMask {
            bounds: if whole {
                self.area
            } else {
                mask.intersect(&self.area)
            },
        };
        let place = |x: f32, y: f32| {
            let unit = TransformationMatrix::unit();
            let to = to + point(ScaledPixels(x), ScaledPixels(y));
            let turn = TransformationMatrix {
                rotation_scale: turn,
                ..unit
            };
            unit.translate(to)
                .compose(turn)
                .compose(unit.translate(-center))
                .compose(sprite.transformation)
        };

        let (split, blur) = self.front.smear(&self.front.spot(at[0], at[1]));
        let (split, blur) = (split * self.points * SMEAR, blur * self.points * SMEAR);
        let wide = split.max(blur);
        if !self.smears || wide < 0.5 {
            return self.out.insert_primitive(MonochromeSprite {
                color,
                content_mask,
                transformation: place(0., 0.),
                ..sprite
            });
        }
        // Copies on one place have to add up to the glyph, and copies apart to its amount of light.
        let apart = (wide / (2. * self.scale)).min(1.);
        let count = COPIES.len() as f32;
        let alpha = (1. - (1. - color.a.min(0.98)).powf(1. / count)) * (1. - apart)
            + color.a * 0.38 * apart;
        let base = Rgba::from(color);
        for (index, (along, tint)) in COPIES.iter().enumerate() {
            let (sin, cos) = (index as f32 * 2.4).sin_cos();
            let off = blur * ((index as f32 + 0.5) / count).sqrt();
            let [x, y] = spot.normal.map(|n| -n * split * along);
            let tinted = |v: f32, tint: f32| v * (1. - apart * (1. - tint));
            let color = Rgba {
                r: tinted(base.r, tint[0]),
                g: tinted(base.g, tint[1]),
                b: tinted(base.b, tint[2]),
                a: alpha,
            };
            self.out.insert_primitive(MonochromeSprite {
                color: Hsla::from(color),
                content_mask,
                transformation: place(x + cos * off, y + sin * off),
                ..sprite
            });
        }
    }

    /// Avatars and emoji move and grow, but keep their shape.
    fn picture(&mut self, sprite: PolychromeSprite, before: bool) {
        let center = sprite.bounds.center();
        let at = self.point(center);
        let share = self.share(&self.front.spot(at[0], at[1]), before);
        if share < 0.004 {
            return;
        }
        let (to, [[wide, _], [_, high]]) = self.bent(at);
        let to = self.pixel(to);
        let old = sprite.bounds.size;
        let grown = size(old.width * wide.max(0.1), old.height * high.max(0.1));
        let mask = Bounds::new(
            sprite.content_mask.bounds.origin + (to - center),
            sprite.content_mask.bounds.size,
        );
        self.out.insert_primitive(PolychromeSprite {
            bounds: Bounds::new(to - point(grown.width * 0.5, grown.height * 0.5), grown),
            content_mask: ContentMask {
                bounds: mask.intersect(&self.area),
            },
            opacity: sprite.opacity * share,
            ..sprite
        });
    }

    /// Bends a rectangle in small pieces of it. `piece` makes one, from the bent rectangle, its mask and its opacity.
    ///
    /// GPUI may hand over one rectangle several times, with a mask for its middle and for each strip around that. So
    /// everything here depends on the rectangle and not on the mask, and the pieces of all of them fit together.
    fn pieces<P: Into<Primitive>>(
        &mut self,
        bounds: Rect,
        mask: Rect,
        before: bool,
        piece: impl Fn(Rect, Rect, f32) -> P,
    ) {
        let whole = bounds.intersect(&mask).intersect(&self.area);
        let middle = self.point(whole.center());
        let spot = self.front.spot(middle[0], middle[1]);
        let half = whole.size.width.0.hypot(whole.size.height.0) / 2. / self.points;
        // The front is rounder than a circle, so its distance grows faster than the way there.
        if spot.distance.abs() - half > self.front.reach() {
            let share = self.share(&spot, before);
            if share > 0.004 {
                self.out.insert_primitive(piece(bounds, whole, share));
            }
            return;
        }
        // Only the long edges bend. Where four pieces meet, they would overlap if the short ones did, too, and that
        // shows as a dot on everything that is not opaque.
        let wide = bounds.size.width >= bounds.size.height;
        let turn = |along: f32, across: f32| {
            if wide {
                point(ScaledPixels(along), ScaledPixels(across))
            } else {
                point(ScaledPixels(across), ScaledPixels(along))
            }
        };
        let ends = |rect: Rect| {
            let x = [rect.left().0, rect.right().0];
            let y = [rect.top().0, rect.bottom().0];
            if wide { (x, y) } else { (y, x) }
        };
        let rect = |[a, b]: [f32; 2], [c, d]: [f32; 2]| Rect::from_corners(turn(a, c), turn(b, d));
        let (length, width) = ends(bounds);
        let (visible_length, visible_width) = ends(whole);
        let step = PIECE * self.scale;
        // The parts of one side that are visible: the middle of the part, and its ends.
        let parts = |[start, end]: [f32; 2], [from, to]: [f32; 2]| {
            let first = ((from - start) / step).floor() as usize;
            (first..((to - start) / step).ceil() as usize).map(move |i| {
                let at = |i: f32| start + step * i;
                let middle = at(i as f32 + 0.5).min(end);
                (middle, [at(i as f32).max(from), at(i as f32 + 1.).min(to)])
            })
        };
        // Lines keep their width, so both of their edges move like the middle.
        let even = |[a, b]: [f32; 2], at: f32| {
            if b - a <= 4. * self.scale {
                (a + b) / 2.
            } else {
                at
            }
        };
        let shift = |lens: &Self, along: f32, across: f32| {
            let from = turn(along, across);
            let [x, y] = lens.point(from);
            let by = lens.pixel(lens.front.bent(x, y)) - from;
            if wide {
                (by.x.0, by.y.0)
            } else {
                (by.y.0, by.x.0)
            }
        };
        let center = (width[0] + width[1]) / 2.;
        let end = |lens: &Self, at: f32| (at + shift(lens, even(length, at), center).0).round();
        let edge =
            |lens: &Self, along: f32, at: f32| (at + shift(lens, along, even(width, at)).1).round();

        let bent_length = length.map(|at| end(self, at));
        for (along, part) in parts(length, visible_length) {
            let bent = rect(bent_length, width.map(|at| edge(self, along, at)));
            let part = part.map(|at| end(self, at));
            let mut last = None;
            for (across, [from, to]) in parts(width, visible_width) {
                let from = last.unwrap_or_else(|| edge(self, along, from));
                let to = edge(self, along, to);
                last = Some(to);
                let [x, y] = self.point(turn(along, across));
                let share = self.share(&self.front.spot(x, y), before);
                if share > 0.004 {
                    let mask = rect(part, [from, to]).intersect(&self.area);
                    self.out.insert_primitive(piece(bent, mask, share));
                }
            }
        }
    }

    fn light(&mut self, tile: AtlasTile) {
        let one = DevicePixels(1);
        // The outermost texels only feed the interpolation.
        let inner = Bounds::new(
            tile.bounds.origin + point(one, one),
            size(
                tile.bounds.size.width - one - one,
                tile.bounds.size.height - one - one,
            ),
        );
        self.out.insert_primitive(PolychromeSprite {
            order: 0,
            pad: 0,
            tile: AtlasTile {
                bounds: inner,
                ..tile
            },
            grayscale: false.into(),
            opacity: 1.,
            bounds: self.area,
            content_mask: ContentMask { bounds: self.area },
            corner_radii: Corners::default(),
        });
    }

    /// The thin line of light that stays last, on the edges.
    fn hairs(&mut self, inks: &Inks) {
        let (step, line) = (12. * self.scale, (1.5 * self.scale).round());
        let Size { width, height } = self.area.size;
        self.out.push_layer();
        for (length, across, upright) in [(width, height, false), (height, width, true)] {
            for index in 0..(length.0 / step).ceil() as usize {
                let from = index as f32 * step;
                for far in [0., across.0 - line] {
                    let turn = |along: f32, across: f32| {
                        if upright {
                            (across, along)
                        } else {
                            (along, across)
                        }
                    };
                    let (x, y) = turn(from + step / 2., far + line / 2.);
                    let [r, g, b, a] = self.front.hair(x / self.points, y / self.points, inks);
                    if a < 0.01 {
                        continue;
                    }
                    let (x, y) = turn(from, far);
                    let (width, height) = turn(step.min(length.0 - from), line);
                    let origin = self.area.origin + point(ScaledPixels(x), ScaledPixels(y));
                    let bounds =
                        Bounds::new(origin, size(ScaledPixels(width), ScaledPixels(height)));
                    self.out.insert_primitive(Quad {
                        bounds,
                        content_mask: ContentMask { bounds: self.area },
                        background: Hsla::from(Rgba { r, g, b, a }).into(),
                        ..Quad::default()
                    });
                }
            }
        }
        self.out.pop_layer();
    }
}

/// The colors of the spectrum that the lens parts light into, and where each goes.
const COPIES: [(f32, [f32; 3]); 5] = [
    (-1., [1., 0., 0.]),
    (1., [0., 0., 1.]),
    (-0.5, [1., 0.6, 0.]),
    (0.5, [0., 0.6, 1.]),
    (0., [0.6, 1., 0.6]),
];

/// Where a primitive is, and what cuts it off.
fn extent(primitive: &Primitive) -> (Rect, Rect) {
    let bounds = match primitive {
        Primitive::MonochromeSprite(sprite) => moved(&sprite.transformation, sprite.bounds),
        other => *other.bounds(),
    };
    (bounds, primitive.content_mask().bounds)
}

/// The same a little further. Vector paths stay, because GPUI keeps their outline to itself.
fn shifted(mut primitive: Primitive, by: Point<ScaledPixels>) -> Primitive {
    let turned =
        |matrix: TransformationMatrix| TransformationMatrix::unit().translate(by).compose(matrix);
    match &mut primitive {
        _ if by == Point::default() => {}
        Primitive::MonochromeSprite(sprite) => {
            sprite.transformation = turned(sprite.transformation);
            sprite.content_mask.bounds.origin += by;
        }
        Primitive::SubpixelSprite(sprite) => {
            sprite.transformation = turned(sprite.transformation);
            sprite.content_mask.bounds.origin += by;
        }
        Primitive::PolychromeSprite(sprite) => {
            sprite.bounds.origin += by;
            sprite.content_mask.bounds.origin += by;
        }
        Primitive::Quad(quad) => {
            quad.bounds.origin += by;
            quad.content_mask.bounds.origin += by;
        }
        Primitive::Shadow(shadow) => {
            shadow.bounds.origin += by;
            shadow.shape_bounds.origin += by;
            shadow.content_mask.bounds.origin += by;
        }
        Primitive::Underline(line) => {
            line.bounds.origin += by;
            line.content_mask.bounds.origin += by;
        }
        _ => {}
    }
    primitive
}

fn moved(by: &TransformationMatrix, bounds: Rect) -> Rect {
    if *by == TransformationMatrix::unit() {
        return bounds;
    }
    let to = by
        .apply(bounds.center().map(|v| px(v.0)))
        .map(|v| ScaledPixels(v.into()));
    Bounds::new(
        to - point(bounds.size.width * 0.5, bounds.size.height * 0.5),
        bounds.size,
    )
}

/// The light of the waves as an image: its size, and its pixels in BGRA.
fn texture(
    fronts: &[(&Front, f32)],
    inks: &Inks,
    points: f32,
    area: Size<Pixels>,
) -> (Size<DevicePixels>, Vec<u8>) {
    let (width, height) = (f32::from(area.width), f32::from(area.height));
    let count = |length: f32| (length / TEXEL).ceil().max(1.);
    let (columns, rows) = (count(width), count(height));
    let mut pixels = Vec::with_capacity(((columns + 2.) * (rows + 2.)) as usize * 4);
    // One more texel around, so that the edges are interpolated, too.
    for row in 0..rows as usize + 2 {
        for column in 0..columns as usize + 2 {
            let x = ((column as f32 - 0.5) / columns).clamp(0., 1.) * width / points;
            let y = ((row as f32 - 0.5) / rows).clamp(0., 1.) * height / points;
            let mut sum = [0.; 4];
            for (front, left) in fronts {
                let [r, g, b, a] = front.light(x, y, inks);
                let a = a * left;
                let all = a + sum[3] * (1. - a);
                if all > 0. {
                    let over = |v: f32, below: f32| (v * a + below * sum[3] * (1. - a)) / all;
                    sum = [over(r, sum[0]), over(g, sum[1]), over(b, sum[2]), all];
                }
            }
            let [r, g, b, a] = sum.map(|v| (v * 255.).round() as u8);
            pixels.extend([b, g, r, a]);
        }
    }
    (
        size(
            DevicePixels(columns as i32 + 2),
            DevicePixels(rows as i32 + 2),
        ),
        pixels,
    )
}
