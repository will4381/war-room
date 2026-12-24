//! Dotted "thinking" orbs. The geometry and tuning are a port of `thinking-orbs` 0.3.2 by Jakub Antalik (MIT, see
//! `assets/effects/LICENSE-libraries-dev.txt`). See `docs/orb-beam.md`.

use std::{
    f64::consts::{FRAC_PI_2, PI, TAU},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, App, Bounds, Div, ElementId, InteractiveElement, IntoElement,
    ParentElement, PathBuilder, Pixels, Point, RenderOnce, Rgba, Role, StatefulInteractiveElement,
    Styled, Window, canvas, div, point, px,
};

/// What an agent is doing. Each state has its own motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Orb {
    /// Particles on tilted orbits.
    Working,
    /// A scan meridian sweeps a dotted globe.
    Searching,
    /// Bands scramble, then click back.
    Solving,
    /// A waveform rolls through the rings.
    Listening,
    /// A constellation wires itself.
    Connecting,
    /// Three strands plait around the sphere.
    Weaving,
    /// An undulating sash.
    Composing,
    /// A ring slowly morphs.
    Breathing,
    /// A dotted outline: circle, triangle, square.
    Shaping,
}

impl Orb {
    pub const ALL: [Orb; 9] = [
        Orb::Working,
        Orb::Searching,
        Orb::Solving,
        Orb::Listening,
        Orb::Connecting,
        Orb::Weaving,
        Orb::Composing,
        Orb::Breathing,
        Orb::Shaping,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Orb::Working => "Working…",
            Orb::Searching => "Searching…",
            Orb::Solving => "Solving…",
            Orb::Listening => "Listening…",
            Orb::Connecting => "Connecting…",
            Orb::Weaving => "Weaving…",
            Orb::Composing => "Composing…",
            Orb::Breathing => "Thinking…",
            Orb::Shaping => "Shaping…",
        }
    }

    /// Animation seconds per second.
    fn speed(self, size: OrbSize) -> f64 {
        let (inline, large) = match self {
            Orb::Working => (3.9, 1.885),
            Orb::Searching => (2.665, 2.015),
            Orb::Solving => (1.95, 1.82),
            Orb::Listening => (3.998, 4.388),
            Orb::Connecting => (6.63, 3.315),
            Orb::Weaving => (2.75, 1.625),
            Orb::Composing => (3.12, 2.34),
            Orb::Breathing => (3.78, 3.24),
            Orb::Shaping => (2.08, 2.405),
        };
        size.pick(inline, large)
    }
}

/// Two separate designs, not one scaled: each has its own dot count, dot size and speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OrbSize {
    /// 20 px, beside text.
    Inline,
    /// 64 px.
    Large,
}

impl OrbSize {
    pub fn px(self) -> Pixels {
        px(self.pick(20., 64.))
    }

    fn pick<T>(self, inline: T, large: T) -> T {
        match self {
            OrbSize::Inline => inline,
            OrbSize::Large => large,
        }
    }
}

/// The animation second that stands for a state when nothing moves.
const STILL: f64 = 0.6;

/// All loops share one clock that restarts every hour: short enough for an `f32` phase to stay exact to 0.2 ms.
const LOOP: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy)]
enum Play {
    Loop,
    Once(Duration),
    Still,
}

/// An orb that moves for as long as it is mounted. Its view re-renders on each step, so mount it only while something
/// is really happening. With reduced motion it holds still.
pub fn orb(id: impl Into<ElementId>, state: Orb, size: OrbSize) -> OrbElement {
    OrbElement {
        id: id.into(),
        state,
        size,
        color: gpui::rgb(0xffffff),
        play: Play::Loop,
    }
}

#[derive(IntoElement)]
pub struct OrbElement {
    id: ElementId,
    state: Orb,
    size: OrbSize,
    color: Rgba,
    play: Play,
}

impl OrbElement {
    /// Tints the near dots. Far dots fade towards black. The default is white, as upstream.
    pub fn color(mut self, color: impl Into<Rgba>) -> Self {
        self.color = color.into();
        self
    }

    /// Moves for `duration` from when this id is first mounted, coasts to a stop, and holds its last frame.
    pub fn once(mut self, duration: Duration) -> Self {
        self.play = Play::Once(duration);
        self
    }

    /// Never moves.
    pub fn still(mut self) -> Self {
        self.play = Play::Still;
        self
    }
}

impl RenderOnce for OrbElement {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            id,
            state,
            size,
            color,
            play,
        } = self;
        let speed = state.speed(size);
        let face = move |element: Div, t: f64| {
            element.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        paint_frame(bounds, &frame(state, size, t), color, window)
                    },
                )
                .size_full(),
            )
        };
        let body = div().size_full();
        let body = match play {
            Play::Loop if !cx.reduce_motion() => {
                let mut clock = Animation::new(LOOP).repeat_synced();
                if size == OrbSize::Inline {
                    clock = clock.with_max_fps(30.);
                }
                body.with_animation("loop", clock, move |body, phase| {
                    face(body, phase as f64 * LOOP.as_secs_f64() * speed)
                })
                .into_any_element()
            }
            Play::Once(duration) if !cx.reduce_motion() && !duration.is_zero() => body
                .with_animation("once", Animation::new(duration), move |body, phase| {
                    face(body, STILL + coast(phase as f64, duration) * speed)
                })
                .into_any_element(),
            _ => face(body, STILL).into_any_element(),
        };
        div()
            .id(id)
            .role(Role::Image)
            .aria_label(state.label())
            .size(size.px())
            .flex_none()
            .child(body)
    }
}

/// Seconds of motion after `phase` (`0..=1`) of `duration`. The last 0.8 s slow down evenly to a stop.
fn coast(phase: f64, duration: Duration) -> f64 {
    let total = duration.as_secs_f64();
    let brake = total.min(0.8);
    let elapsed = phase * total;
    elapsed - (elapsed - (total - brake)).max(0.).powi(2) / (2. * brake)
}

struct Dot {
    x: f64,
    y: f64,
    z: f64,
    r: f64,
    /// Distance from the ink color to black: 0 is brightest.
    white: f64,
    a: f64,
}

struct Line {
    from: [f64; 2],
    to: [f64; 2],
    a: f64,
}

/// One instant, in pixels from the top left, in paint order.
struct Frame {
    lines: Vec<Line>,
    line_width: f64,
    dots: Vec<Dot>,
}

/// Every line has this ink.
const LINE_WHITE: f64 = 0.42;

fn paint_frame(bounds: Bounds<Pixels>, frame: &Frame, color: Rgba, window: &mut Window) {
    let at = |x: f64, y: f64| bounds.origin + point(px(x as f32), px(y as f32));
    let ink = |white: f64, a: f64| {
        let light = 1. - white.clamp(0., 1.) as f32;
        Rgba {
            r: color.r * light,
            g: color.g * light,
            b: color.b * light,
            a: color.a * a as f32,
        }
    };
    for line in &frame.lines {
        let mut path = PathBuilder::stroke(px(frame.line_width as f32));
        path.move_to(at(line.from[0], line.from[1]));
        path.line_to(at(line.to[0], line.to[1]));
        if let Ok(path) = path.build() {
            window.paint_path(path, ink(LINE_WHITE, line.a));
        }
    }
    // Quads snap to whole device pixels, which makes dots this small jitter. Paths do not.
    for dot in &frame.dots {
        paint_dot(
            at(dot.x, dot.y),
            dot.r as f32,
            ink(dot.white, dot.a),
            window,
        );
    }
}

fn paint_dot(center: Point<Pixels>, radius: f32, color: Rgba, window: &mut Window) {
    use std::f32::consts::FRAC_1_SQRT_2 as D;
    // Tangent of 22.5°: the control points of an octagon around the circle.
    const T: f32 = 0.414_213_57;
    const ARCS: [[(f32, f32); 2]; 8] = [
        [(1., T), (D, D)],
        [(T, 1.), (0., 1.)],
        [(-T, 1.), (-D, D)],
        [(-1., T), (-1., 0.)],
        [(-1., -T), (-D, -D)],
        [(-T, -1.), (0., -1.)],
        [(T, -1.), (D, -D)],
        [(1., -T), (1., 0.)],
    ];
    let at = |(x, y): (f32, f32)| center + point(px(x * radius), px(y * radius));
    let mut path = PathBuilder::fill();
    path.move_to(at((1., 0.)));
    for [control, end] in ARCS {
        path.curve_to(at(end), at(control));
    }
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn frame(state: Orb, size: OrbSize, t: f64) -> Frame {
    let mut frame = Frame {
        lines: Vec::new(),
        line_width: 0.,
        dots: Vec::new(),
    };
    let dots = &mut frame.dots;
    match state {
        Orb::Working => working(size, t, dots),
        Orb::Searching => searching(size, t, dots),
        Orb::Solving => solving(size, t, dots),
        Orb::Listening => listening(size, t, dots),
        Orb::Connecting => {
            frame.line_width = (0.8 * radius_scale(size)).max(0.6);
            connecting(size, t, dots, &mut frame.lines);
        }
        Orb::Weaving => weaving(size, t, dots),
        Orb::Composing => sash(size, t, dots, false),
        Orb::Breathing => sash(size, t, dots, true),
        Orb::Shaping => shaping(size, t, dots),
    }
    let smallest = if state == Orb::Shaping { 0.25 } else { 0.3 };
    frame.dots.retain(|dot| dot.a >= 0.02);
    for dot in &mut frame.dots {
        dot.r = dot.r.max(smallest);
    }
    frame.dots.sort_by(|a, b| a.z.total_cmp(&b.z));
    frame.lines.retain(|line| line.a >= 0.02);
    frame
}

fn side(size: OrbSize) -> f64 {
    size.pick(20., 64.)
}

/// Dot sizes were tuned at 300 px and shrink less than the orb does.
fn radius_scale(size: OrbSize) -> f64 {
    (side(size) / 300.).powf(0.6)
}

/// Turns by `yaw`, tilts, then projects onto the orb's square. The third value is depth.
fn projector(size: OrbSize, yaw: f64, tilt: f64, scale: f64) -> impl Fn([f64; 3]) -> [f64; 3] {
    let center = side(size) / 2.;
    let (st, ct) = tilt.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    move |[x, y, z]| {
        let z1 = -x * sy + z * cy;
        [
            center + (x * cy + z * sy) * scale,
            center - (y * ct - z1 * st) * scale,
            y * st + z1 * ct,
        ]
    }
}

fn fract(x: f64) -> f64 {
    x - x.floor()
}

/// A fixed "random" number in `0..1`.
fn hash(a: f64, b: f64) -> f64 {
    fract((a * 12.9898 + b * 78.233).sin() * 43758.5453)
}

fn noise(x: f64, y: f64) -> f64 {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = (smooth(x - xi), smooth(y - yi));
    let a = hash(xi, yi);
    let b = hash(xi + 1., yi);
    let c = hash(xi, yi + 1.);
    let d = hash(xi + 1., yi + 1.);
    a + (b - a) * fx + (c - a) * fy + (a - b - c + d) * fx * fy
}

fn smooth(x: f64) -> f64 {
    x * x * (3. - 2. * x)
}

/// Point `i` of `n` spread evenly over a unit sphere.
fn fibonacci(i: usize, n: usize) -> [f64; 3] {
    let golden = PI * (3. - 5f64.sqrt());
    let y = 1. - 2. * (i as f64 + 0.5) / n as f64;
    let ring = (1. - y * y).sqrt();
    let (sin, cos) = (i as f64 * golden).sin_cos();
    [ring * cos, y, ring * sin]
}

fn normalize([x, y, z]: [f64; 3]) -> [f64; 3] {
    let length = (x * x + y * y + z * z).sqrt().max(1e-6);
    [x / length, y / length, z / length]
}

fn scaled(v: [f64; 3], by: f64) -> [f64; 3] {
    v.map(|v| v * by)
}

/// Calls `f(ring, longitude, point)` for a globe of `rings + 1` latitudes, sparser towards the poles.
fn globe(rings: usize, density: usize, mut f: impl FnMut(usize, f64, [f64; 3])) {
    for ring in 0..=rings {
        let latitude = -FRAC_PI_2 + ring as f64 / rings as f64 * PI;
        let (sin, cos) = latitude.sin_cos();
        let count = (cos.abs() * density as f64).round().max(1.) as usize;
        for i in 0..count {
            let longitude = i as f64 / count as f64 * TAU;
            f(
                ring,
                longitude,
                [cos * longitude.cos(), sin, cos * longitude.sin()],
            );
        }
    }
}

/// A faint sphere behind the subject.
fn ghosts(
    count: usize,
    radius: f64,
    rs: f64,
    at: &impl Fn([f64; 3]) -> [f64; 3],
    dots: &mut Vec<Dot>,
) {
    for i in 0..count {
        let [x, y, z] = at(scaled(fibonacci(i, count), radius));
        let depth = (z / radius + 1.) / 2.;
        dots.push(Dot {
            x,
            y,
            z,
            r: 0.8 * rs,
            white: 0.78,
            a: 0.1 + 0.22 * depth,
        });
    }
}

fn working(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    let radius = side(size) / 2. * 0.82;
    let at = projector(size, t * 0.12, 0.3, 1.);
    let rs = radius_scale(size);
    let ghosts = size.pick(10, 40);
    let (ghost_r, near_r, depth_r) = size.pick((2.16, 2.88, 3.84), (0.9, 1.2, 1.6));
    for orbit in 0..size.pick(3, 12) {
        let [h1, h2, h3] = [1.7, 5.2, 8.9].map(|seed| hash(orbit as f64, seed));
        let ro = radius * (0.45 + 0.52 * h1);
        let theta = h1 * TAU;
        let phi = (2. * h2 - 1.).acos();
        let normal = [phi.sin() * theta.cos(), phi.cos(), phi.sin() * theta.sin()];
        let [nx, ny, nz] = normal;
        let length = (nx * nx + ny * ny).sqrt().max(1e-6);
        let (ux, uy) = (-ny / length, nx / length);
        let (vx, vy, vz) = (-nz * uy, nz * ux, nx * uy - ny * ux);
        let on_orbit = |angle: f64| {
            let (sin, cos) = angle.sin_cos();
            at([
                (ux * cos + vx * sin) * ro,
                (uy * cos + vy * sin) * ro,
                vz * sin * ro,
            ])
        };
        for i in 0..ghosts {
            let [x, y, z] = on_orbit(i as f64 / ghosts as f64 * TAU);
            let depth = (z / ro + 1.) / 2.;
            dots.push(Dot {
                x,
                y,
                z,
                r: ghost_r * rs,
                white: 0.72,
                a: 0.5 * (0.4 + 0.6 * depth),
            });
        }
        let speed = (0.25 + 0.55 * h3) * if h3 > 0.5 { 1. } else { -1. };
        for i in 0..3 {
            let [x, y, z] = on_orbit(t * speed + i as f64 / 3. * TAU + h2 * 6.);
            let depth = (z / ro + 1.) / 2.;
            dots.push(Dot {
                x,
                y,
                z,
                r: (near_r + depth_r * depth) * rs,
                white: 0.3 - 0.22 * depth,
                a: 1.,
            });
        }
    }
}

fn searching(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    const SPIN: f64 = 0.5;
    const DIM: f64 = 0.45;
    let tilt = 0.4 + 0.06 * (t * 0.35).sin();
    let at = projector(size, t * SPIN, tilt, side(size) / 2. * 0.82);
    let scan = t * (SPIN + (1.7 - SPIN) * size.pick(4.335, 4.08));
    let rs = radius_scale(size);
    let (base_r, depth_r) = size.pick((1.05, 2.975), (0.69, 1.955));
    globe(size.pick(6, 11), size.pick(14, 29), |_, longitude, p| {
        let [x, y, z] = at(p);
        let depth = (z + 1.) / 2.;
        let away = longitude + t * SPIN - scan;
        let away = away.sin().atan2(away.cos());
        let boost = (-(away * away) / 0.18).exp() * z.max(0.);
        dots.push(Dot {
            x,
            y,
            z,
            r: (base_r + depth_r * depth + boost) * rs,
            white: 0.62 - 0.54 * depth,
            a: DIM + (1. - DIM) * boost.min(1.),
        });
    });
}

const MOVES: usize = 14;

/// Moves applied in turn, then undone in reverse, then a rest. Returns how far each move is and which one is moving.
fn solve_cycle(t: f64) -> ([f64; MOVES], Option<usize>) {
    const SLOT: f64 = 0.42;
    const BUSY: f64 = 2. * MOVES as f64 * SLOT;
    let mut amount = [0.; MOVES];
    let t = t % (BUSY + 1.2);
    if t >= BUSY {
        return (amount, None);
    }
    let slot = (t / SLOT).floor();
    let progress = (t - slot * SLOT) / SLOT;
    let eased = 1. - (1. - (progress / 0.7).min(1.)).powi(3);
    let slot = (slot as usize).min(2 * MOVES - 1);
    let (active, value) = if slot < MOVES {
        (slot, eased)
    } else {
        (2 * MOVES - 1 - slot, 1. - eased)
    };
    amount[..active].fill(1.);
    amount[active] = value;
    (amount, Some(active))
}

fn solving(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    let tilt = 0.35 + 0.1 * (t * 0.9).sin();
    let at = projector(size, t * 0.55, tilt, side(size) / 2. * 0.82);
    let rs = radius_scale(size);
    let (base_r, depth_r, active_r) = size.pick((1.14, 3.23, 0.57), (0.63, 1.785, 0.315));
    let (amount, active) = solve_cycle(t);
    // A quarter turn of one band: axis, lower edge, sine and cosine of the angle so far.
    let moves: [_; MOVES] = std::array::from_fn(|i| {
        let axis = ((hash(i as f64, 2.3) * 3.) as usize).min(2);
        let low = -1. + 0.5 * (hash(i as f64, 5.9) * 4.).floor().min(3.);
        let turn = if hash(i as f64, 7.7) < 0.5 { 1. } else { -1. };
        (axis, low, (turn * FRAC_PI_2 * amount[i]).sin_cos())
    });
    globe(size.pick(4, 9), size.pick(12, 24), |_, _, mut p| {
        let mut moving = false;
        for (i, (axis, low, (sin, cos))) in moves.into_iter().enumerate() {
            if amount[i] <= 0. || p[axis] < low || p[axis] >= low + 0.5 {
                continue;
            }
            moving |= active == Some(i);
            let (a, b) = ((axis + 1) % 3, (axis + 2) % 3);
            (p[a], p[b]) = (p[a] * cos - p[b] * sin, p[a] * sin + p[b] * cos);
        }
        let [x, y, z] = at(p);
        let depth = (z + 1.) / 2.;
        let lift = if moving { 1. } else { 0. };
        dots.push(Dot {
            x,
            y,
            z,
            r: (base_r + depth_r * depth + active_r * lift) * rs,
            white: 0.62 - 0.54 * depth - 0.14 * lift,
            a: 1.,
        });
    });
}

fn listening(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    let radius = side(size) / 2. * 0.874;
    let at = projector(size, t * 0.18, 0.38, 1.);
    let rs = radius_scale(size);
    let (base_r, depth_r) = size.pick((0.96, 2.72), (0.6, 1.7));
    globe(size.pick(5, 9), size.pick(13, 23), |ring, _, p| {
        let ring = ring as f64;
        let wave = 0.62 * (t * 2.1 - ring * 0.52).sin() + 0.38 * (t * 1.27 + ring * 0.83).sin();
        let crest = wave.max(0.);
        let [x, y, z] = at(scaled(p, radius * (0.88 + 0.105 * wave)));
        let depth = (z / radius + 1.) / 2.;
        dots.push(Dot {
            x,
            y,
            z,
            r: (base_r + depth_r * depth) * (1. + 0.4 * crest) * rs,
            white: 0.66 - 0.56 * depth - 0.1 * crest,
            a: 1.,
        });
    });
}

fn connecting(size: OrbSize, t: f64, dots: &mut Vec<Dot>, lines: &mut Vec<Line>) {
    const REACH: f64 = 0.72;
    let at = projector(size, t * 0.12, 0.32, side(size) / 2. * 0.8);
    let rs = radius_scale(size);
    let (base_r, depth_r) = size.pick((2.128, 2.736), (1.33, 1.71));
    let count = size.pick(8, 41);
    let nodes: Vec<_> = (0..count)
        .map(|i| {
            let [x, y, z] = fibonacci(i, count);
            let i = i as f64;
            let drift = |v: f64, seed: f64, speed: f64| 0.6 * (noise(v + seed, t * speed) - 0.5);
            normalize([
                x + drift(i * 0.31, 9., 0.24),
                y + drift(i * 0.53, 27., 0.21),
                z + drift(i * 0.77, 55., 0.27),
            ])
        })
        .collect();
    let placed: Vec<_> = nodes.iter().map(|node| at(*node)).collect();

    for i in 0..count {
        for j in i + 1..count {
            let distance = (0..3)
                .map(|axis| (nodes[i][axis] - nodes[j][axis]).powi(2))
                .sum::<f64>()
                .sqrt();
            if distance >= REACH {
                continue;
            }
            let ([x1, y1, z1], [x2, y2, z2]) = (placed[i], placed[j]);
            let depth = ((z1 + z2) / 2. + 1.) / 2.;
            lines.push(Line {
                from: [x1, y1],
                to: [x2, y2],
                a: (1. - distance / REACH) * (0.3 + 0.55 * depth),
            });
        }
    }
    for (i, [x, y, z]) in placed.iter().copied().enumerate() {
        let depth = (z + 1.) / 2.;
        let pulse = 1. + 0.25 * (t * 1.4 + i as f64 * 2.7).sin();
        dots.push(Dot {
            x,
            y,
            z,
            r: (base_r + depth_r * depth) * pulse * rs,
            white: 0.55 - 0.45 * depth,
            a: 1.,
        });
    }
    // Packets that run from node to node.
    for signal in 0..size.pick(1, 7) {
        let signal = signal as f64;
        let trip = t * 0.55 + signal * 7.31;
        let end = |k: f64, seed: f64| {
            (hash(trip.floor(), signal * k + seed) * count as f64).floor() as usize
        };
        let (a, b) = (end(3.1, 1.7), end(5.7, 4.2));
        if a == b {
            continue;
        }
        let f = fract(trip);
        let on_way =
            std::array::from_fn(|axis| nodes[a][axis] + (nodes[b][axis] - nodes[a][axis]) * f);
        let [x, y, z] = at(normalize(on_way));
        let depth = (z + 1.) / 2.;
        dots.push(Dot {
            x,
            y,
            z,
            r: (base_r * 1.5 + depth_r * depth) * rs,
            white: 0.05,
            a: 0.5 + 0.5 * depth,
        });
    }
}

fn weaving(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    const TURNS: f64 = 3.;
    let radius = side(size) / 2. * 0.76;
    let at = projector(size, t * 0.4, 0.3, 1.);
    let rs = radius_scale(size);
    ghosts(size.pick(17, 75), radius, rs, &at, dots);
    let (base_r, depth_r) = size.pick((1.632, 2.448), (1.2, 1.8));
    let count = size.pick(6, 26);
    for strand in 0..3 {
        let phase = strand as f64 / 3. * TAU;
        for i in 0..count {
            let u = (fract(i as f64 / count as f64 + t * 0.045) * 2. - 1.) * 0.96;
            let angle = u * PI * TURNS + phase;
            let weave = 1. + 0.075 * (u * TAU * TURNS + phase * 2. + t * 0.8).sin();
            let ring = (1. - u * u).max(0.).sqrt() * radius * weave;
            let [x, y, z] = at([angle.cos() * ring, u * radius * weave, angle.sin() * ring]);
            let depth = (z / radius + 1.) / 2.;
            dots.push(Dot {
                x,
                y,
                z,
                r: (base_r + depth_r * depth) * rs,
                white: 0.55 - 0.45 * depth,
                a: ((1. - u.abs()) / 0.1).min(1.) * (0.45 + 0.55 * depth),
            });
        }
    }
}

/// `Composing`, and `Breathing` when `face_on`: the band faces the viewer and undulates along its radius instead.
fn sash(size: OrbSize, t: f64, dots: &mut Vec<Dot>, face_on: bool) {
    const TILT: f64 = 0.3;
    let radius = side(size) / 2. * 0.78;
    let at = projector(size, 0., TILT, 1.);
    let rs = radius_scale(size);
    let (lanes, segments, base_r, depth_r, wobble) = match (face_on, size) {
        (false, OrbSize::Inline) => (10, 20, 1.1803, 1.8241, 1.),
        (false, OrbSize::Large) => (12, 44, 0.935, 1.445, 1.),
        (true, OrbSize::Inline) => (8, 15, 1.7842, 2.7574, 0.565),
        (true, OrbSize::Large) => (11, 44, 1.0516, 1.6252, 0.368),
    };
    if !face_on {
        ghosts(size.pick(8, 38), radius, rs, &at, dots);
    }
    let (sin_tilt, cos_tilt) = if face_on { -TILT } else { 0.55 }.sin_cos();
    let base = if face_on {
        radius / (1. + 0.85 * 0.23 * wobble)
    } else {
        radius
    };
    let middle = (lanes - 1) as f64 / 2.;
    for lane in 0..lanes {
        let from_middle = lane as f64 - middle;
        let edge = from_middle.abs() / middle;
        for i in 0..segments {
            let angle = i as f64 / segments as f64 * TAU;
            let wave = 0.16 * (angle * 3. - t * 1.7 + lane as f64 * 0.22).sin()
                + 0.07 * (angle * 5. + t * 1.1).sin();
            let wave = wave * wobble;
            let (radial, offset) = if face_on { (1. + wave, 0.) } else { (1., wave) };
            let offset = from_middle * 0.075 + offset;
            let (sin, cos) = angle.sin_cos();
            let p = normalize([
                cos,
                cos_tilt * sin - sin_tilt * offset,
                sin_tilt * sin + cos_tilt * offset,
            ]);
            let [x, y, z] = at(scaled(p, base * radial));
            let depth = (z / radius + 1.) / 2.;
            dots.push(Dot {
                x,
                y,
                z,
                r: (base_r + depth_r * depth) * (1. - 0.25 * edge) * rs,
                white: 0.52 - 0.44 * depth + 0.18 * edge,
                a: 0.4 + 0.6 * depth,
            });
        }
    }
}

/// The point at `fraction` of the way around a closed polygon.
fn along(corners: &[[f64; 2]], fraction: f64) -> [f64; 2] {
    let edge = |i: usize| {
        let (a, b) = (corners[i], corners[(i + 1) % corners.len()]);
        (a, b, (b[0] - a[0]).hypot(b[1] - a[1]))
    };
    let total: f64 = (0..corners.len()).map(|i| edge(i).2).sum();
    let mut left = fraction * total;
    let mut i = 0;
    while left > edge(i).2 && i < corners.len() - 1 {
        left -= edge(i).2;
        i += 1;
    }
    let (a, b, length) = edge(i);
    let f = if length > 0. {
        (left / length).min(1.)
    } else {
        0.
    };
    [a[0] + (b[0] - a[0]) * f, a[1] + (b[1] - a[1]) * f]
}

/// The circle, triangle and square of `Shaping`, starting at the top.
fn outline(shape: usize, fraction: f64) -> [f64; 2] {
    match shape % 3 {
        0 => {
            let (sin, cos) = (fraction * TAU - FRAC_PI_2).sin_cos();
            [cos * 0.24, sin * 0.24]
        }
        1 => along(&[[0., -0.26], [0.24, 0.16], [-0.24, 0.16]], fraction),
        _ => along(
            &[
                [0., -0.2],
                [0.2, -0.2],
                [0.2, 0.2],
                [-0.2, 0.2],
                [-0.2, -0.2],
            ],
            fraction,
        ),
    }
}

fn shaping(size: OrbSize, t: f64, dots: &mut Vec<Dot>) {
    const HOLD: f64 = 1.4;
    const MORPH: f64 = 0.9;
    const SPREAD: f64 = 1.45;
    const SAMPLES: usize = 160;
    let t = t % ((HOLD + MORPH) * 3.);
    let shape = (t / (HOLD + MORPH)).floor();
    let local = t - shape * (HOLD + MORPH);
    let morph = smooth(((local - HOLD) / MORPH).max(0.));
    let points: Vec<_> = (0..SAMPLES)
        .map(|i| {
            let fraction = i as f64 / SAMPLES as f64;
            let a = outline(shape as usize, fraction);
            let b = outline(shape as usize + 1, fraction);
            [0, 1].map(|axis| (a[axis] + (b[axis] - a[axis]) * morph) * SPREAD)
        })
        .collect();
    let side = side(size);
    let radius = size.pick(0.021231, 0.008295) * 1.35 * SPREAD * side;
    let pulse = 1. + 0.02 * (local * 3.1).sin();
    let count = size.pick(18, 24);
    for i in 0..count {
        let [x, y] = along(&points, i as f64 / count as f64);
        dots.push(Dot {
            x: side / 2. + x * pulse * side,
            y: side / 2. + y * pulse * side,
            z: 0.,
            r: radius.max(0.35),
            white: 0.1,
            a: 1.,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Printed by thinking-orbs 0.3.2 itself: state, size, second, dots, lines, checksum.
    #[test]
    fn frames_match_upstream() {
        use {Orb::*, OrbSize::*};
        #[rustfmt::skip]
        let golden = [
            (Working, Inline, 0.6, 39, 0, 83620.0329),
            (Working, Inline, 137.25, 39, 0, 89965.9667),
            (Working, Large, 0.6, 516, 0, 32513167.5729),
            (Working, Large, 137.25, 516, 0, 31928730.9279),
            (Searching, Inline, 0.6, 54, 0, 110605.5681),
            (Searching, Inline, 137.25, 54, 0, 109693.5021),
            (Searching, Large, 0.6, 204, 0, 15488304.8931),
            (Searching, Large, 137.25, 204, 0, 15600061.5284),
            (Solving, Inline, 0.6, 30, 0, 81267.0622),
            (Solving, Inline, 137.25, 30, 0, 79648.5905),
            (Solving, Large, 0.6, 138, 0, 13951449.3054),
            (Solving, Large, 137.25, 138, 0, 13771691.5621),
            (Listening, Inline, 0.6, 42, 0, 124263.0643),
            (Listening, Inline, 137.25, 42, 0, 111336.2273),
            (Listening, Large, 0.6, 134, 0, 13089706.0535),
            (Listening, Large, 137.25, 134, 0, 12988578.7255),
            (Connecting, Inline, 0.6, 9, 0, 29258.9591),
            (Connecting, Inline, 137.25, 9, 0, 28687.8967),
            (Connecting, Large, 0.6, 48, 81, 5327633.4457),
            (Connecting, Large, 137.25, 48, 82, 5290021.5097),
            (Weaving, Inline, 0.6, 35, 0, 76958.6713),
            (Weaving, Inline, 137.25, 35, 0, 74574.3348),
            (Weaving, Large, 0.6, 153, 0, 11570504.0314),
            (Weaving, Large, 137.25, 153, 0, 11509037.9639),
            (Composing, Inline, 0.6, 208, 0, 425430.3486),
            (Composing, Inline, 137.25, 208, 0, 425536.2718),
            (Composing, Large, 0.6, 566, 0, 44358888.8538),
            (Composing, Large, 137.25, 566, 0, 44361809.6671),
            (Breathing, Inline, 0.6, 120, 0, 315983.8379),
            (Breathing, Inline, 137.25, 120, 0, 316001.6833),
            (Breathing, Large, 0.6, 484, 0, 45226865.4745),
            (Breathing, Large, 137.25, 484, 0, 45226926.2818),
            (Shaping, Inline, 0.6, 18, 0, 60085.7730),
            (Shaping, Inline, 137.25, 18, 0, 56468.9190),
            (Shaping, Large, 0.6, 24, 0, 2912221.2391),
            (Shaping, Large, 137.25, 24, 0, 2753014.6446),
        ];
        for (state, size, t, dots, lines, checksum) in golden {
            let frame = frame(state, size, t);
            let name = format!("{state:?} {size:?} at {t}");
            assert_eq!(
                (frame.dots.len(), frame.lines.len()),
                (dots, lines),
                "{name}"
            );
            let sum: f64 = frame
                .dots
                .iter()
                .map(|d| d.x.powi(3) * d.r + d.y.powi(3) * d.a + d.white * d.x * d.y * d.y)
                .chain(frame.lines.iter().map(|l| {
                    let ([x1, y1], [x2, y2]) = (l.from, l.to);
                    (x1 + 2. * y1 + 3. * x2 + 4. * y2) * l.a * frame.line_width
                }))
                .sum();
            assert!((sum / checksum - 1.).abs() < 1e-8, "{name}: {sum}");
        }
    }

    #[test]
    fn a_burst_starts_at_full_speed_and_stops_gently() {
        let second = Duration::from_secs(2);
        let at = |phase| coast(phase, second);
        assert_eq!(at(0.), 0.);
        assert!((at(0.5) - 1.).abs() < 1e-9);
        assert!((at(1.) - 1.6).abs() < 1e-9);
        assert!(at(1.) - at(0.99) < 0.001);
    }
}
