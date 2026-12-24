//! A glow that travels around a rounded border. The colors, tuning and timing are a port of the `md` preset of
//! `border-beam` 1.4.1 by Jakub Antalik (MIT, see `assets/effects/LICENSE-libraries-dev.txt`). See `docs/orb-beam.md`.

use std::{
    f32::consts::{PI, TAU},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, App, BorderStyle, Bounds, ContentMask, ElementId, IntoElement,
    ParentElement, Pixels, RenderOnce, Rgba, SpringAnimation, SpringConfig, Styled, Window, canvas,
    div, fill, linear_color_stop, linear_gradient, point, px, quad, size,
};

/// One trip around the border.
pub const TURN: Duration = Duration::from_millis(1960);

/// 300 turns and 49 hue cycles, so a loop has no seam.
const LOOP: Duration = Duration::from_secs(588);

/// About 0.6 s, no overshoot.
const FADE: SpringConfig = SpringConfig::new(120., 22., 1.);

/// Upstream's color sets. [`Palette::Colorful`] is its default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Palette {
    #[default]
    Colorful,
    /// Half as strong, and the hue does not drift.
    Mono,
    Ocean,
    Sunset,
}

impl Palette {
    /// The colors of [`SPOTS`], in order.
    #[rustfmt::skip]
    fn colors(self) -> [[u8; 3]; 9] {
        match self {
            Palette::Colorful => [[255, 50, 100], [40, 140, 255], [50, 200, 80], [30, 185, 170], [100, 70, 255],
                [40, 140, 255], [255, 120, 40], [240, 50, 180], [180, 40, 240]],
            Palette::Mono => [180, 140, 160, 130, 170, 150, 190, 145, 165].map(|v| [v; 3]),
            Palette::Ocean => [[100, 80, 220], [60, 120, 255], [80, 100, 200], [50, 140, 220], [120, 80, 255],
                [70, 130, 255], [140, 100, 240], [90, 110, 230], [130, 70, 255]],
            Palette::Sunset => [[255, 80, 50], [255, 160, 40], [255, 120, 60], [255, 200, 50], [255, 100, 80],
                [255, 180, 60], [255, 60, 60], [255, 140, 50], [255, 90, 70]],
        }
    }
}

/// Where the colors sit: center as a fraction of the box, then radii in pixels. The first is on top.
const SPOTS: [([f32; 2], [f32; 2]); 9] = [
    ([0.33, -0.074], [70., 40.]),
    ([0.12, -0.05], [60., 35.]),
    ([0.021, 0.683], [40., 70.]),
    ([0.021, 0.683], [20., 35.]),
    ([0.744, 1.], [180., 32.]),
    ([0.55, 1.], [85., 26.]),
    ([0.939, 0.], [74., 32.]),
    ([1., 0.271], [26., 42.]),
    ([1., 0.271], [52., 48.]),
];

// Opacity around the box as (turn, opacity). Turns count clockwise from the beam's angle.
/// The part of the border that is lit.
const LIT: [(f32, f32); 8] = [
    (0.30, 0.),
    (0.36, 0.1),
    (0.44, 0.35),
    (0.52, 1.),
    (0.80, 1.),
    (0.86, 0.35),
    (0.92, 0.1),
    (0.95, 0.),
];
/// The white head on the stroke.
const HEAD: [(f32, f32); 9] = [
    (0.54, 0.),
    (0.57, 0.1),
    (0.60, 0.3),
    (0.63, 0.6),
    (0.66, 0.75),
    (0.69, 0.6),
    (0.72, 0.3),
    (0.75, 0.1),
    (0.78, 0.),
];
/// The white haze around the head.
const BLOOM: [(f32, f32); 12] = [
    (0.58, 0.),
    (0.62, 0.03),
    (0.65, 0.08),
    (0.67, 0.2),
    (0.69, 0.45),
    (0.70, 0.85),
    (0.705, 0.85),
    (0.715, 0.45),
    (0.73, 0.2),
    (0.75, 0.08),
    (0.78, 0.03),
    (0.82, 0.),
];

const STROKE_OPACITY: f32 = 0.26;
const GLOW_OPACITY: f32 = 0.42;
const BLOOM_OPACITY: f32 = 0.24;
const RIM_OPACITY: f32 = 0.27;
const BRIGHTNESS: f32 = 1.3;
const SATURATION: f32 = 1.2;
const HUE_RANGE: f32 = 30.;
const HUE_SECONDS: f32 = 12.;
/// How far the glow reaches into the box.
const DEPTH: f32 = 28.;
/// Below this, a color changes no pixel.
const INVISIBLE: f32 = 1. / 510.;

#[derive(Clone, Copy)]
enum Play {
    Active(bool),
    Once(Duration),
}

/// Lights the border of the nearest `relative()` ancestor. Make it the last child, and pass that box's corner radius.
/// It ignores the mouse and draws only inside its bounds, over whatever is there. While lit, its view re-renders every
/// frame.
pub fn beam(id: impl Into<ElementId>, radius: Pixels) -> Beam {
    Beam {
        id: id.into(),
        radius,
        outset: px(0.),
        palette: Palette::default(),
        strength: 1.,
        play: Play::Active(true),
    }
}

#[derive(IntoElement)]
pub struct Beam {
    id: ElementId,
    radius: Pixels,
    outset: Pixels,
    palette: Palette,
    strength: f32,
    play: Play,
}

impl Beam {
    /// Circles while `active`. Fades in and out when it changes, then paints nothing and requests no frames.
    pub fn active(mut self, active: bool) -> Self {
        self.play = Play::Active(active);
        self
    }

    /// Runs for `duration` from when this id is first mounted, fades included, then paints nothing. [`TURN`] is one
    /// trip. Shows nothing with reduced motion.
    pub fn once(mut self, duration: Duration) -> Self {
        self.play = Play::Once(duration.max(Duration::from_millis(1)));
        self
    }

    pub fn palette(mut self, palette: Palette) -> Self {
        self.palette = palette;
        self
    }

    /// Overall opacity, `0..=1`.
    pub fn strength(mut self, strength: f32) -> Self {
        self.strength = strength.clamp(0., 1.);
        self
    }

    /// Grows the beam past the box's padding edge. Pass the box's border width to light the border itself.
    pub fn outset(mut self, outset: Pixels) -> Self {
        self.outset = outset;
        self
    }
}

impl RenderOnce for Beam {
    fn render(self, _: &mut Window, _: &mut App) -> impl IntoElement {
        let Self {
            id,
            radius,
            outset,
            palette,
            strength,
            play,
        } = self;
        let layer = div().absolute().inset(-outset);
        let light = move |seconds: f32, opacity: f32| {
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let opacity = opacity * strength;
                    paint_beam(bounds, radius, palette, seconds, opacity, window)
                },
            )
            .size_full()
        };
        match play {
            Play::Active(active) => layer
                .with_spring(
                    id,
                    SpringAnimation::new(FADE).to(active).from(false),
                    move |layer, fade| {
                        let fade = fade.0.clamp(0., 1.);
                        if fade == 0. {
                            return layer;
                        }
                        let turning = Animation::new(LOOP).repeat();
                        layer.child(div().size_full().with_animation(
                            "turn",
                            turning,
                            move |layer, phase| {
                                layer.child(light(phase * LOOP.as_secs_f32(), fade))
                            },
                        ))
                    },
                )
                .into_any_element(),
            Play::Once(duration) => layer
                .with_animation(id, Animation::new(duration), move |layer, phase| {
                    if phase >= 1. {
                        return layer;
                    }
                    let total = duration.as_secs_f32();
                    let seconds = phase * total;
                    let fade = burst(seconds, total);
                    layer.child(light(seconds, fade))
                })
                .into_any_element(),
        }
    }
}

/// Opacity of a burst: 0.6 s in, 0.5 s out.
fn burst(seconds: f32, total: f32) -> f32 {
    let ease = |t: f32| bezier([0.25, 0.1, 0.25, 1.], t);
    ease(seconds / 0.6) * (1. - ease((seconds - (total - 0.5)) / 0.5))
}

/// CSS `cubic-bezier`.
fn bezier([x1, y1, x2, y2]: [f32; 4], t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let at = |a: f32, b: f32, s: f32| {
        3. * a * s * (1. - s).powi(2) + 3. * b * s * s * (1. - s) + s.powi(3)
    };
    let (mut low, mut high) = (0., 1.);
    for _ in 0..20 {
        let middle = (low + high) / 2.;
        if at(x1, x2, middle) < t {
            low = middle;
        } else {
            high = middle;
        }
    }
    at(y1, y2, high)
}

/// Degrees of hue shift. It swings both ways over [`HUE_SECONDS`].
fn hue(seconds: f32) -> f32 {
    let phase = (seconds / HUE_SECONDS).fract() * 2.;
    let there = if phase < 1. { phase } else { phase - 1. };
    let eased = bezier([0.42, 0., 0.58, 1.], there);
    let swing = if phase < 1. { eased } else { 1. - eased };
    HUE_RANGE * (2. * swing - 1.)
}

/// The value at `at` of straight lines between `stops`, and of the nearest stop outside them.
fn ramp(stops: &[(f32, f32)], at: f32) -> f32 {
    let next = stops.partition_point(|stop| stop.0 <= at);
    if next == 0 || next == stops.len() {
        return stops[next.min(stops.len() - 1)].1;
    }
    let ((x0, y0), (x1, y1)) = (stops[next - 1], stops[next]);
    y0 + (y1 - y0) * (at - x0) / (x1 - x0)
}

/// `linear-gradient(white, transparent 28px, transparent calc(100% - 28px), white)`.
fn near_edges(at: f32, length: f32) -> f32 {
    if at < DEPTH {
        return 1. - at / DEPTH;
    }
    let end = (length - DEPTH).max(DEPTH);
    ((at - end) / (length - end).max(f32::EPSILON)).clamp(0., 1.)
}

/// The share of a normal distribution above `x`.
fn tail(x: f32) -> f32 {
    1. / (1. + (0.07056 * x.powi(3) + 1.5976 * x).exp())
}

/// The light in one box at one instant. Points are pixels from its top left.
struct Light {
    width: f32,
    height: f32,
    radius: f32,
    /// In turns.
    angle: f32,
    colors: [[f32; 3]; 9],
    /// How opaque the spots are in the glow.
    spots: f32,
    /// `None` for [`Palette::Mono`]: upstream filters only the colors that drift.
    hue: Option<[[f32; 3]; 3]>,
    opacity: f32,
}

impl Light {
    fn new(width: f32, height: f32, radius: f32, palette: Palette, t: f32, opacity: f32) -> Self {
        let mono = palette == Palette::Mono;
        Self {
            width,
            height,
            radius: radius.min(width / 2.).min(height / 2.).max(0.),
            angle: t / TURN.as_secs_f32(),
            colors: palette.colors().map(|color| color.map(|v| v as f32 / 255.)),
            spots: if mono { 0.225 } else { 0.45 },
            hue: (!mono).then(|| hue_rotation(hue(t))),
            opacity: if mono { opacity * 0.5 } else { opacity },
        }
    }

    /// Clockwise turns from the beam's angle to a point, seen from the center.
    fn turn(&self, x: f32, y: f32) -> f32 {
        let (x, y) = (x - self.width / 2., y - self.height / 2.);
        (x.atan2(-y) / TAU - self.angle).rem_euclid(1.)
    }

    /// Distance to the rounded border, from inside.
    fn depth(&self, x: f32, y: f32) -> f32 {
        let dx = x.min(self.width - x);
        let dy = y.min(self.height - y);
        let (cx, cy) = (self.radius - dx, self.radius - dy);
        if cx > 0. && cy > 0. {
            self.radius - cx.hypot(cy)
        } else {
            dx.min(dy)
        }
    }

    /// The colored spots, premultiplied, with their radii and opacity scaled.
    fn spots(&self, x: f32, y: f32, scale: f32, opacity: f32) -> [f32; 4] {
        let mut out = [0.; 4];
        for (([cx, cy], [rx, ry]), color) in SPOTS.iter().zip(self.colors).rev() {
            let dx = (x - cx * self.width) / (rx * scale).round();
            let dy = (y - cy * self.height) / (ry * scale).round();
            let a = opacity * (1. - dx.hypot(dy)).max(0.);
            if a > 0. {
                out = over(out, color, a);
            }
        }
        out
    }

    /// CSS `hue-rotate`, `brightness` and `saturate` on a premultiplied color, then `opacity`.
    fn finish(&self, color: [f32; 4], opacity: f32) -> Rgba {
        let [r, g, b, a] = color;
        if a <= 0. {
            return Rgba::default();
        }
        let mut rgb = [r / a, g / a, b / a];
        if let Some(hue) = &self.hue {
            let brighter = multiply(hue, rgb).map(|v| (v * BRIGHTNESS).min(1.));
            rgb = multiply(&saturation(SATURATION), brighter);
        }
        let [r, g, b] = rgb;
        Rgba {
            r,
            g,
            b,
            a: a * opacity * self.opacity,
        }
    }

    /// The color of the 1 px line on the border.
    fn stroke(&self, x: f32, y: f32) -> Rgba {
        let turn = self.turn(x, y);
        let lit = ramp(&LIT, turn);
        if lit == 0. {
            return Rgba::default();
        }
        let color = over(self.spots(x, y, 1., 1.), [1.; 3], ramp(&HEAD, turn));
        self.finish(color, lit * STROKE_OPACITY)
    }

    /// The color inside the border.
    fn glow(&self, x: f32, y: f32) -> Rgba {
        let turn = self.turn(x, y);
        let lit = ramp(&LIT, turn);
        if lit == 0. {
            return Rgba::default();
        }
        let depth = self.depth(x, y);
        // `box-shadow: inset 0 0 9px 1px`: a blur of 9 px has a deviation of 4.5.
        let rim = RIM_OPACITY * tail((depth - 1.) / 4.5);
        let color = over(self.spots(x, y, 0.9, self.spots), [1.; 3], rim);
        let (v, h) = (near_edges(y, self.height), near_edges(x, self.width));
        let glow = self.finish(color, lit * (v + h - v * h) * GLOW_OPACITY);

        // A 1 px line under `blur(8px)`. Upstream also blurs along the line, where this changes too slowly to see it.
        let line = (-((depth - 0.5) / 8.).powi(2) / 2.).exp() / (8. * TAU.sqrt());
        let bloom = ramp(&BLOOM, turn) * line * BLOOM_OPACITY * self.opacity;
        let [r, g, b, a] = over(
            [glow.r * glow.a, glow.g * glow.a, glow.b * glow.a, glow.a],
            [1.; 3],
            bloom,
        );
        if a <= 0. {
            return Rgba::default();
        }
        Rgba {
            r: r / a,
            g: g / a,
            b: b / a,
            a,
        }
    }
}

/// Puts a color on top of a premultiplied one.
fn over(below: [f32; 4], [r, g, b]: [f32; 3], a: f32) -> [f32; 4] {
    let above = [r * a, g * a, b * a, a];
    std::array::from_fn(|i| above[i] + below[i] * (1. - a))
}

fn multiply(matrix: &[[f32; 3]; 3], v: [f32; 3]) -> [f32; 3] {
    matrix.map(|row| (row[0] * v[0] + row[1] * v[1] + row[2] * v[2]).clamp(0., 1.))
}

/// The luminance weights in the CSS filter specification.
const LUMINANCE: [f32; 3] = [0.213, 0.715, 0.072];

fn saturation(amount: f32) -> [[f32; 3]; 3] {
    std::array::from_fn(|row| {
        std::array::from_fn(|column| {
            let own = if row == column { amount } else { 0. };
            LUMINANCE[column] * (1. - amount) + own
        })
    })
}

fn hue_rotation(degrees: f32) -> [[f32; 3]; 3] {
    const SINE: [[f32; 3]; 3] = [
        [-0.213, -0.715, 0.928],
        [0.143, 0.140, -0.283],
        [-0.787, 0.715, 0.072],
    ];
    let (sin, cos) = (degrees * PI / 180.).sin_cos();
    let mut matrix = saturation(cos);
    for (row, sines) in matrix.iter_mut().zip(SINE) {
        for (value, sine) in row.iter_mut().zip(sines) {
            *value += sine * sin;
        }
    }
    matrix
}

fn paint_beam(
    bounds: Bounds<Pixels>,
    radius: Pixels,
    palette: Palette,
    seconds: f32,
    opacity: f32,
    window: &mut Window,
) {
    if opacity <= 0. || window.content_mask().bounds.intersect(&bounds).is_empty() {
        return;
    }
    // Neighbors share edges on whole device pixels, so they neither overlap nor leave gaps.
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let origin = bounds.origin.map(|v| px(snap(v.into())));
    let [width, height] = [bounds.size.width, bounds.size.height].map(|v| snap(v.into()));
    let light = Light::new(width, height, radius.into(), palette, seconds, opacity);
    let rect = |(x0, x1): (f32, f32), (y0, y1): (f32, f32)| {
        Bounds::new(
            origin + point(px(x0), px(y0)),
            size(px(x1 - x0), px(y1 - y0)),
        )
    };
    let flip = |(from, to): (f32, f32), length: f32| (length - to, length - from);
    let middle = |(from, to): (f32, f32)| (from + to) / 2.;
    let step = snap(4.);
    let line = snap(1.).max(1. / scale);
    let half = |length: f32| (length / 2. * scale).floor() / scale;

    // The corners: the whole rounded box, seen through small windows along its border.
    let cell = snap(2.).max(1. / scale);
    let r = light.radius;
    let corner = ((r / cell).ceil() * cell)
        .min(half(width))
        .min(half(height));
    let border = rect((0., width), (0., height));
    // How far down a circle of `radius` around the corner's center starts at `x`.
    let arc = |radius: f32, x: f32| {
        let side = (r - x).max(0.);
        r - (radius * radius - side * side).max(0.).sqrt()
    };
    // Where the windows of the column that starts at `x0` end, and its plain strips start.
    let below_line = |x0: f32| ((arc(r - line, x0) / cell).ceil() * cell).min(corner);
    for column in steps(0., corner, cell) {
        let above_line = (arc(r, column.1) / cell).floor() * cell;
        for row in steps(above_line, below_line(column.0), cell) {
            for x in [column, flip(column, width)] {
                for y in [row, flip(row, height)] {
                    let (stroke, glow) = (
                        light.stroke(middle(x), middle(y)),
                        light.glow(middle(x), middle(y)),
                    );
                    if stroke.a.max(glow.a) < INVISIBLE {
                        continue;
                    }
                    let mask = ContentMask { bounds: rect(x, y) };
                    window.with_content_mask(Some(mask), |window| {
                        window.paint_quad(quad(
                            border,
                            px(r),
                            glow,
                            px(line),
                            stroke,
                            BorderStyle::Solid,
                        ))
                    });
                }
            }
        }
    }

    // The glow: strips that point inwards. The upper and lower ones include the space beside the corners.
    let above = snap(DEPTH.min(height / 2.));
    let below = snap(DEPTH).min(height - above);
    // The light turns fastest above and below the center of a flat box, so it needs finer strips there.
    let fine = if height < 64. { cell } else { step };
    let left = snap(width / 2. - height).max(corner);
    let right = snap(width / 2. + height).min(width - corner);
    let sides = steps(corner, left, step)
        .chain(steps(left, right, fine))
        .chain(steps(right, width - corner, step));
    let columns = steps(0., corner, cell)
        .flat_map(|x| [(x, below_line(x.0)), (flip(x, width), below_line(x.0))])
        .chain(sides.map(|x| (x, 0.)));
    for (x, start) in columns {
        let glow = |y: f32| light.glow(middle(x), y);
        for y in slices(start, above) {
            paint_gradient(rect(x, y), 180., glow(y.0), glow(y.1), window);
        }
        for y in slices(start, below) {
            let y = flip(y, height);
            paint_gradient(rect(x, y), 180., glow(y.0), glow(y.1), window);
        }
    }
    for y in steps(above, height - below, step) {
        let glow = |x: f32| light.glow(x, middle(y));
        for x in slices(0., snap(DEPTH.min(width / 2.))) {
            for x in [x, flip(x, width)] {
                paint_gradient(rect(x, y), 90., glow(x.0), glow(x.1), window);
            }
        }
    }

    // The line, between the corners.
    for x in steps(corner, width - corner, step * 2.) {
        for y in [(0., line), (height - line, height)] {
            let stroke = |x: f32| light.stroke(x, middle(y));
            paint_gradient(rect(x, y), 90., stroke(x.0), stroke(x.1), window);
        }
    }
    for y in steps(corner, height - corner, step * 2.) {
        for x in [(0., line), (width - line, width)] {
            let stroke = |y: f32| light.stroke(middle(x), y);
            paint_gradient(rect(x, y), 180., stroke(y.0), stroke(y.1), window);
        }
    }
}

/// `from..to` in pieces of `step`. The last one may be shorter.
fn steps(from: f32, to: f32, step: f32) -> impl Iterator<Item = (f32, f32)> {
    let count = ((to - from) / step - 0.01).ceil().max(0.) as usize;
    (0..count).map(move |i| {
        let start = from + i as f32 * step;
        (start, (start + step).min(to))
    })
}

/// `from..to` cut where the glow bends, so a straight gradient fits each piece.
fn slices(from: f32, to: f32) -> impl Iterator<Item = (f32, f32)> {
    const CUTS: [f32; 5] = [0., 4., 10., 18., f32::INFINITY];
    CUTS.windows(2).filter_map(move |cut| {
        let (start, end) = (cut[0].max(from), cut[1].min(to));
        (start < end).then_some((start, end))
    })
}

fn paint_gradient(bounds: Bounds<Pixels>, angle: f32, a: Rgba, b: Rgba, window: &mut Window) {
    if a.a < INVISIBLE && b.a < INVISIBLE {
        return;
    }
    // GPUI blends the channels one by one, so a clear end needs the hue of the other end.
    let a = if a.a == 0. { Rgba { a: 0., ..b } } else { a };
    let b = if b.a == 0. { Rgba { a: 0., ..a } } else { b };
    let gradient = linear_gradient(angle, linear_color_stop(a, 0.), linear_color_stop(b, 1.));
    window.paint_quad(fill(bounds, gradient));
}
