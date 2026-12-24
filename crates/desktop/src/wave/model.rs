//! The shape, movement and color of the wave: a port of the vertical wave of `distortion-waves` 0.1.0 by Jakub
//! Antalik, MIT, see `assets/effects/LICENSE-libraries-dev.txt`.
//!
//! Lengths are in the points and times in the seconds of the original, whose numbers are unchanged unless a comment
//! says so. [`scale`] and [`TEMPO`] turn them into the pixels and seconds of this app.

use std::f32::consts::{PI, TAU};

/// Real seconds per second of the original, which is made for a rare confirmation and not for changing views all day.
pub const TEMPO: f32 = 0.15;
/// The same for what ripples and glitters, which would flicker at that pace.
const FLOW: f32 = 0.4;
/// Real seconds for the way back into the source.
const COLLAPSE: f32 = 0.36;

/// The pull towards the source before the front leaves. 0.5 in the original: here it would only delay the answer.
const ANTICIPATION: f32 = 0.2;
const TRAVEL: f32 = 2.28;
const LINGER: f32 = -0.35;
const PULL: f32 = 24.;
/// Closer to the source than about this, the pull gets weaker, so that nothing is pulled past it.
const PULL_NEAR: f32 = 90.;
const INHALE: f32 = 56.;
const GATHER: f32 = 0.165;
const AMPLITUDE: f32 = 34.;
const LENS: f32 = 150.;
const ABERRATION: f32 = 0.78;
const SWELL: f32 = 22.;
const BLUR: f32 = 18.;
const BLUR_AHEAD: f32 = 90.;
const BLUR_BEHIND: f32 = 240.;
/// How far the views blend into each other, on both sides of the front.
const COVER: f32 = 60.;
const LEAD: f32 = 130.;
const TAIL: f32 = 300.;
const STRENGTH: f32 = 0.92;
const RIM_FADE: f32 = 3.03;
const RIM_WIDTH: f32 = 14.;
const RIM_STRENGTH: f32 = 0.82;
const RIM_SOFTNESS: f32 = 343.;
const RIM_PULSE: f32 = 0.6;
/// 62 in the original, for the corners of a phone.
const CORNER: f32 = 8.;
const HAIR_OPACITY: f32 = 0.9;
const HAIR_WHITE: f32 = 0.95;
const HAIR_LINGER: f32 = 0.47;
const HAIR_FADE: f32 = 3.;
const LEAN: f32 = 0.5;
/// The front is this much rounder than a circle, once it is on its way.
const SQUASH: f32 = 1.4;
/// How much of the brightest light is left behind the controls in the header, so that they can be read. Faint light
/// stays as it is. This ends over the first lines of the content, where nobody sees a border.
const BAR_LIGHT: f32 = 0.35;
const LUMPS: usize = 7;

const COLORS: [[f32; 3]; 7] = [
    [255., 201., 21.],
    [126., 196., 255.],
    [180., 40., 230.],
    [235., 100., 160.],
    [255., 176., 122.],
    [154., 160., 255.],
    [127., 217., 238.],
];
const AHEAD: [f32; 3] = [255., 122., 182.];
const BEHIND: [f32; 3] = [90., 190., 255.];

/// Pixels per point for an area of this size, as the original sizes itself.
pub fn scale(width: f32, height: f32) -> f32 {
    (width * height / (393. * 852.)).sqrt().clamp(0.6, 2.2)
}

pub fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn gauss(x: f32) -> f32 {
    (-x * x).exp()
}

/// CSS `cubic-bezier()`.
fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, x: f32) -> f32 {
    let at = |t: f32, a: f32, b: f32| {
        let r = 1. - t;
        3. * r * r * t * a + 3. * r * t * t * b + t * t * t
    };
    if x <= 0. || x >= 1. {
        return x.clamp(0., 1.);
    }
    let (mut low, mut high) = (0., 1.);
    for _ in 0..20 {
        let t = (low + high) / 2.;
        if at(t, x1, x2) < x { low = t } else { high = t }
    }
    at((low + high) / 2., y1, y2)
}

/// `(0.22, 1, 0.36, 1)` in the original. In this short time the front would cross half the area between two frames.
fn travel(x: f32) -> f32 {
    bezier(0.3, 0.55, 0.5, 1., x)
}

/// The inverse of [`travel`].
fn travelled(y: f32) -> f32 {
    bezier(0.55, 0.3, 1., 0.5, y)
}

/// One way of the wave across an area: the whole window, with its header and the source in there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Path {
    pub width: f32,
    pub height: f32,
    /// The height of the header, which is the top of the area.
    pub bar: f32,
    /// The center and size of the control.
    pub source: [f32; 4],
    /// Where on the control it was pressed, `-1..=1`. The front leans there.
    pub lean: f32,
    /// Back into the source.
    pub reverse: bool,
}

impl Path {
    /// Real seconds until nothing of the wave is left.
    pub fn duration(&self) -> f32 {
        if self.reverse {
            COLLAPSE + ANTICIPATION * TEMPO
        } else {
            let last = (LINGER + RIM_FADE).max(LINGER + HAIR_LINGER + HAIR_FADE);
            (ANTICIPATION + last) * TEMPO
        }
    }

    /// The wave after this many real seconds.
    pub fn front(&self, seconds: f32) -> Front {
        let at = if !self.reverse {
            seconds / TEMPO
        } else if seconds < COLLAPSE {
            ANTICIPATION + TRAVEL * travelled(1. - bezier(0.3, 0.5, 0.5, 1., seconds / COLLAPSE))
        } else {
            (ANTICIPATION - (seconds - COLLAPSE) / TEMPO).max(0.)
        };
        self.front_at(at, seconds / FLOW)
    }

    fn front_at(&self, at: f32, time: f32) -> Front {
        let [cx, cy, width, height] = self.source;
        let gathered = smooth(0., ANTICIPATION, at);
        let flown = at - ANTICIPATION;
        let share = (flown / TRAVEL).clamp(0., 1.);
        let moved = travel(share);
        let start = width.min(height) / 2.;
        let shift = self.lean * width / 2. * LEAN;
        // The original opens upwards. Here the control is at the top, so the same lean turns the other way.
        let turn = -self.lean * LEAN * 0.45;

        let (sin, cos) = turn.sin_cos();
        let corners = [
            (0., 0.),
            (self.width, 0.),
            (0., self.height),
            (self.width, self.height),
        ];
        let farthest = corners.into_iter().fold(0f32, |most, (x, y)| {
            let (x, y) = (x - cx - shift, y - cy);
            most.max(((cos * x + sin * y) * SQUASH).hypot(cos * y - sin * x))
        });
        let cleared = farthest + (SWELL + COVER) * SQUASH;
        let radius = if flown < 0. {
            start + INHALE * (1. - gathered)
        } else {
            start + (cleared + 100. - start) * moved
        };
        let settling = 1. - smooth(0.25, 0.7, share);
        let turning = smooth(0., 0.1, moved);
        let inner = start - RIM_SOFTNESS;
        let outer = farthest + (RIM_SOFTNESS + SWELL) * SQUASH;
        let clear = |after: f32, fade: f32| {
            let t = (flown - after) / fade;
            inner + (outer - inner) * bezier(0.42, 0., 0.58, 1., t)
        };
        let (sin, cos) = (turn * turning).sin_cos();
        let end = ANTICIPATION + LINGER + HAIR_LINGER + HAIR_FADE;
        Front {
            width: self.width,
            height: self.height,
            x: cx + shift * turning,
            y: cy,
            sin,
            cos,
            spine: (width / 2. - start).max(0.) * (1. - smooth(0., 0.45, moved)),
            radius,
            squash: 1. + (SQUASH - 1.) * smooth(0., 0.5, moved),
            time,
            energy: smooth(0., 0.05, share) * settling,
            swell: SWELL * smooth(0., 0.3, moved),
            gravity: PULL * gathered * (1. - smooth(0., 0.22, flown)),
            glow: if flown < 0. {
                GATHER * gathered
            } else {
                (GATHER + (1. - GATHER) * smooth(0., 0.07, share)) * settling
            },
            clear: clear(LINGER, RIM_FADE),
            hair_clear: clear(LINGER + HAIR_LINGER, HAIR_FADE),
            rim: RIM_STRENGTH * smooth(0., 0.1, share) * (1. - smooth(0.9, 1., at / end)),
            flown,
            bar: self.bar,
            cleared: radius > cleared,
            lumps: lumps(time, self.width, self.height),
        }
    }
}

/// The wave at one moment.
#[derive(Debug, Clone)]
pub struct Front {
    width: f32,
    height: f32,
    x: f32,
    y: f32,
    sin: f32,
    cos: f32,
    spine: f32,
    radius: f32,
    squash: f32,
    time: f32,
    energy: f32,
    swell: f32,
    gravity: f32,
    glow: f32,
    clear: f32,
    hair_clear: f32,
    rim: f32,
    flown: f32,
    bar: f32,
    /// Nothing of the area is ahead of it any more.
    pub cleared: bool,
    lumps: [[f32; 3]; LUMPS],
}

/// A place relative to the front.
#[derive(Debug, Clone, Copy)]
pub struct Spot {
    /// Ahead of the front if positive.
    pub distance: f32,
    /// Away from the front.
    pub normal: [f32; 2],
    from_source: [f32; 2],
    turned: [f32; 2],
    stretch: f32,
}

impl Front {
    pub fn spot(&self, x: f32, y: f32) -> Spot {
        let raw = [x - self.x, y - self.y];
        let turned = [
            self.cos * raw[0] + self.sin * raw[1],
            self.cos * raw[1] - self.sin * raw[0],
        ];
        let across = turned[0] * self.squash;
        let beyond = [(across.abs() - self.spine).max(0.), turned[1]];
        let length = beyond[0].hypot(beyond[1]);
        // In the middle of the control every way leads away from it.
        let gradient = if length > 1e-3 {
            [
                beyond[0] * turned[0].signum() * self.squash / length,
                beyond[1] / length,
            ]
        } else {
            [0., 1.]
        };
        let stretch = gradient[0].hypot(gradient[1]);
        let phase = across * 0.0058;
        let bend = 0.62 * (phase + self.time * 1.1).sin()
            + 0.38 * (phase * 2.1 - self.time * 1.5 + 1.7).sin();
        let [nx, ny] = gradient.map(|v| v / stretch);
        Spot {
            distance: (length - self.radius) / stretch + self.swell * bend,
            normal: [self.cos * nx - self.sin * ny, self.sin * nx + self.cos * ny],
            from_source: raw,
            turned,
            stretch,
        }
    }

    /// How much of the view that the wave opens over is still there: 1 ahead of the front, 0 behind it.
    pub fn cover(&self, spot: &Spot) -> f32 {
        match (self.cleared, self.flown > 0.) {
            (true, _) => 0.,
            (_, false) => 1.,
            _ => smooth(-COVER, COVER, spot.distance),
        }
    }

    /// Farther from the front than this, nothing is bent or blended.
    pub fn reach(&self) -> f32 {
        if self.gravity > 0.05 {
            f32::INFINITY
        } else {
            LENS * 1.5 * 2.6
        }
    }

    /// The offset by which the lens moves what is seen at a spot.
    fn offset(&self, spot: &Spot) -> [f32; 2] {
        let lens = LENS * if spot.distance > 0. { 0.85 } else { 1.5 };
        let lift = self.energy * AMPLITUDE * gauss(spot.distance / lens);
        let [x, y] = spot.from_source;
        let away = x.hypot(y).max(1.);
        let pull = self.gravity * (-away / 900.).exp() * away / (away + PULL_NEAR);
        [
            spot.normal[0] * lift - x / away * pull,
            spot.normal[1] * lift - y / away * pull,
        ]
    }

    /// Where the lens shows what is at this place. The original asks the other way round, for each pixel; three
    /// steps invert that to about a pixel, because the lens never stretches by much more than a quarter.
    pub fn bent(&self, x: f32, y: f32) -> [f32; 2] {
        let mut to = [x, y];
        for _ in 0..3 {
            let [dx, dy] = self.offset(&self.spot(to[0], to[1]));
            to = [x + dx, y + dy];
        }
        to
    }

    /// How far the colors part, and the radius of the blur.
    pub fn smear(&self, spot: &Spot) -> (f32, f32) {
        let lens = LENS * if spot.distance > 0. { 0.85 } else { 1.5 };
        let split = self.energy * AMPLITUDE * ABERRATION * gauss(spot.distance / lens);
        let far = if spot.distance > 0. {
            BLUR_AHEAD
        } else {
            BLUR_BEHIND
        };
        (split, self.energy * BLUR * gauss(spot.distance / far))
    }

    /// The light on top of both views: the band along the front, and what stays on the edges. Straight alpha, sRGB.
    pub fn light(&self, x: f32, y: f32, inks: &Inks) -> [f32; 4] {
        let spot = self.spot(x, y);
        let (d, time) = (spot.distance, self.time);
        let along = spot.turned[0] * 0.0068;
        let edge = self.edge(x, y, &spot);
        let mut band = 0.;
        if self.glow > 0. && d < LEAD {
            band = if d >= 0. {
                let k = 1. - d / LEAD;
                k * k * k * (k * (k * 6. - 15.) + 10.)
            } else {
                let lobes = 0.5
                    + 0.5
                        * (along * 1.3 + time * 1.4).sin()
                        * (along * 0.6 - time * 0.7 + 1.2).cos();
                (1. - (-d / (TAIL * mix(0.6, 1.3, lobes))).min(1.)).powf(2.3)
            };
            band *= self.glow * STRENGTH * mix(0.6, 1., (-edge.inset / 140.).exp());
        }
        let alpha = 1. - (1. - band) * (1. - edge.rim);
        let bar = 1. - smooth(self.bar * 0.5, self.bar * 2.5, y);
        let alpha = alpha * (1. - bar * (1. - BAR_LIGHT) * alpha);
        if alpha <= 0.002 {
            return [0.; 4];
        }
        let flow = 0.62
            + along * 0.2
            + time * 0.13
            + d * 0.0015
            + 0.05 * (spot.turned[1] * 0.009 + time).sin();
        let mut lab = inks.at(flow);
        let toward = |lab: [f32; 3], to: [f32; 3], t: f32| [0, 1, 2].map(|i| mix(lab[i], to[i], t));
        lab = toward(lab, inks.ahead, 0.5 * gauss((d - 30.) / 50.));
        lab = toward(lab, inks.behind, 0.5 * gauss((d + 84.) / 72.));
        lab = [lab[0], lab[1] * 1.22, lab[2] * 1.22];
        lab = toward(lab, [0.99, 0., 0.], 0.7 * gauss((d + 8.) / 26.));
        lab = toward(
            lab,
            edge.ink(inks, time),
            edge.rim / (edge.rim + band + 1e-4),
        );
        let [r, g, b] = srgb(lab);
        [r, g, b, alpha]
    }

    /// The hairline on the edge of the area, at a place on it.
    pub fn hair(&self, x: f32, y: f32, inks: &Inks) -> [f32; 4] {
        let edge = self.edge(x, y, &self.spot(x, y));
        let white = HAIR_WHITE * (0.5 + 0.5 * edge.shimmer);
        let [r, g, b] = srgb(edge.ink(inks, self.time)).map(|v| mix(v, 1., white));
        [r, g, b, edge.hair]
    }

    fn edge(&self, x: f32, y: f32, spot: &Spot) -> Edge {
        let half = [self.width / 2., self.height / 2.];
        let from = [x - half[0], y - half[1]];
        let q = [
            from[0].abs() - half[0] + CORNER,
            from[1].abs() - half[1] + CORNER,
        ];
        let outside = q[0].max(0.).hypot(q[1].max(0.)) + q[0].max(q[1]).min(0.) - CORNER;
        let mut edge = Edge {
            inset: (-outside).max(0.),
            rim: 0.,
            hair: 0.,
            shimmer: 0.5,
            from,
            half,
        };
        if self.rim <= 0. || edge.inset > RIM_WIDTH * 2.2 * 2.9 {
            return edge;
        }
        let (at, around) = perimeter(from, half);
        let mut thickness = 0.08;
        for [center, length, depth] in self.lumps {
            let away = at - center;
            thickness += depth * gauss((away - around * (away / around + 0.5).floor()) / length);
        }
        let thickness = (thickness / 1.0498).max(0.04);
        edge.shimmer = 0.5 + 0.5 * (self.time * 3.4 - at / around * 4. * PI).sin();
        let reached = 1. - smooth(-LEAD * 0.7, LEAD * 0.5, spot.distance);
        let kept = |clear: f32| {
            smooth(
                -RIM_SOFTNESS,
                RIM_SOFTNESS,
                spot.distance + (self.radius - clear) / spot.stretch,
            )
        };
        edge.rim = gauss(edge.inset / (RIM_WIDTH * thickness))
            * reached
            * kept(self.clear)
            * self.rim
            * mix(1., 0.7 + 0.3 * edge.shimmer, RIM_PULSE);
        edge.hair = reached
            * kept(self.hair_clear)
            * self.rim
            * HAIR_OPACITY
            * mix(0.5, 1., smooth(0.1, 1.5, thickness))
            * mix(1., 0.55 + 0.45 * edge.shimmer, RIM_PULSE);
        edge
    }
}

struct Edge {
    inset: f32,
    rim: f32,
    hair: f32,
    shimmer: f32,
    from: [f32; 2],
    half: [f32; 2],
}

impl Edge {
    fn ink(&self, inks: &Inks, time: f32) -> [f32; 3] {
        let around = (self.from[1] / self.half[1]).atan2(self.from[0] / self.half[0]);
        let [l, a, b] =
            inks.at(around / TAU + time * (0.12 + 0.25 * RIM_PULSE) + self.inset * 0.0012);
        [l, a * 1.1, b * 1.1]
    }
}

/// How far along the edge the closest point of it is, clockwise from the top center, and how long the edge is.
fn perimeter([x, y]: [f32; 2], half: [f32; 2]) -> (f32, f32) {
    let (ex, ey) = ((half[0] - CORNER).max(0.), (half[1] - CORNER).max(0.));
    let arc = PI / 2. * CORNER;
    let around = 4. * (ex + ey + arc);
    let (ax, ay) = (x.abs(), y.abs());
    if ax > ex && ay > ey {
        let v = [x - x.signum() * ex, y - y.signum() * ey];
        let (angle, base) = match (x >= 0., y >= 0.) {
            (true, false) => (v[0].atan2(-v[1]), ex),
            (true, true) => (v[1].atan2(v[0]), ex + arc + 2. * ey),
            (false, true) => ((-v[0]).atan2(v[1]), 3. * ex + 2. * arc + 2. * ey),
            (false, false) => ((-v[1]).atan2(-v[0]), 3. * ex + 3. * arc + 4. * ey),
        };
        return (base + CORNER * angle.clamp(0., PI / 2.), around);
    }
    let side = ax > ex || ay <= ey && half[0] - ax < half[1] - ay;
    let at = match (side, x >= 0., y < 0.) {
        (true, true, _) => ex + arc + y + ey,
        (true, false, _) => 3. * ex + 3. * arc + 2. * ey + ey - y,
        (false, true, true) => x,
        (false, false, true) => around + x,
        (false, _, false) => ex + 2. * arc + 2. * ey + ex - x,
    };
    (at, around)
}

/// The thick places of the light on the edges: center, length and depth.
fn lumps(time: f32, width: f32, height: f32) -> [[f32; 3]; LUMPS] {
    let (_, around) = perimeter([0., 0.], [width / 2., height / 2.]);
    std::array::from_fn(|index| {
        let i = index as f32;
        let noise = |a: f32, b: f32| ((i * a + b).sin() * 43758.547).rem_euclid(1.);
        let (u, h, f) = (noise(12.9898, 1.3), noise(78.233, 4.1), noise(39.425, 2.7));
        let slot = around / LUMPS as f32;
        let drift = time * (44. * h - 22.) * (1. + 2. * RIM_PULSE);
        let beat =
            (0.25 + 0.3 * RIM_PULSE) * (time * (1.1 + 1.2 * u) * (1. + RIM_PULSE) + i * 2.4).sin();
        [
            slot * (i + 0.35 * u) + drift,
            slot * (0.2 + 0.25 * f),
            (0.2 + 2.6 * h) * (1. + beat),
        ]
    })
}

/// The palette in OKLab.
pub struct Inks {
    colors: [[f32; 3]; 7],
    ahead: [f32; 3],
    behind: [f32; 3],
}

impl Default for Inks {
    fn default() -> Self {
        Self {
            colors: COLORS.map(oklab),
            ahead: oklab(AHEAD),
            behind: oklab(BEHIND),
        }
    }
}

impl Inks {
    fn at(&self, turn: f32) -> [f32; 3] {
        let x = turn.rem_euclid(1.) * self.colors.len() as f32;
        let i = (x as usize).min(self.colors.len() - 1);
        let (from, to) = (self.colors[i], self.colors[(i + 1) % self.colors.len()]);
        let t = smooth(0., 1., x.fract());
        [0, 1, 2].map(|c| mix(from[c], to[c], t))
    }
}

fn oklab(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb.map(|v| {
        let v = v / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let l = (0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn srgb([l, a, b]: [f32; 3]) -> [f32; 3] {
    let x = (l + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let y = (l - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let z = (l - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    [
        4.076_741_7 * x - 3.307_711_6 * y + 0.230_969_94 * z,
        -1.268_438 * x + 2.609_757_4 * y - 0.341_319_38 * z,
        -0.004_196_086_3 * x - 0.703_418_6 * y + 1.707_614_7 * z,
    ]
    .map(|v| {
        let v = v.clamp(0., 1.);
        if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(reverse: bool) -> Path {
        Path {
            width: 740.,
            height: 480.,
            bar: 30.,
            source: [90., 15., 40., 18.],
            lean: 0.3,
            reverse,
        }
    }

    #[test]
    fn the_front_opens_from_the_control_and_leaves_nothing_behind() {
        let path = path(false);
        let first = path.front(0.001);
        assert!(first.cover(&first.spot(700., 400.)) == 1.);
        let middle = path.front(0.1);
        let (near, far) = (middle.spot(90., 5.), middle.spot(739., 449.));
        assert!(near.distance < 0. && far.distance > 0., "{near:?} {far:?}");
        assert!(middle.cover(&near) < 0.01 && middle.cover(&far) > 0.99);
        let last = path.front(path.duration());
        assert!(last.cleared && last.energy == 0. && last.glow == 0. && last.rim == 0.);
    }

    #[test]
    fn the_way_back_ends_in_the_control() {
        let path = path(true);
        assert!(path.front(0.).cleared);
        let radii: Vec<_> = (0..=40)
            .map(|i| path.front(COLLAPSE * i as f32 / 40.).radius)
            .collect();
        assert!(radii.is_sorted_by(|a, b| a >= b), "{radii:?}");
        let last = path.front(path.duration());
        assert!(
            last.glow.max(last.energy).max(last.gravity) < 1e-6,
            "{last:?}"
        );
        assert_eq!(last.cover(&last.spot(90., 5.)), 1.);
    }

    /// Navigation has to feel immediate: something happens within 50 ms, and the new view can be read after 250 ms.
    #[test]
    fn the_new_view_is_there_after_a_quarter_of_a_second() {
        let inks = Inks::default();
        for reverse in [false, true] {
            let path = path(reverse);
            assert!(path.duration() <= 0.5, "{}", path.duration());
            let shown = |seconds: f32| {
                let front = path.front(seconds);
                let places = (0..740)
                    .step_by(20)
                    .flat_map(|x| (0..450).step_by(20).map(move |y| (x as f32, y as f32)));
                let clear = places.clone().filter(|&(x, y)| {
                    let spot = front.spot(x, y);
                    let new = if reverse {
                        front.cover(&spot)
                    } else {
                        1. - front.cover(&spot)
                    };
                    new > 0.95 && front.smear(&spot).1 < 4. && front.light(x, y, &inks)[3] < 0.35
                });
                clear.count() as f32 / places.count() as f32
            };
            let steps: Vec<_> = (0..=10).map(|i| (i * 50, shown(i as f32 * 0.05))).collect();
            println!("reverse {reverse}: {steps:.2?}");
            assert!(shown(0.25) > 0.8, "{steps:?}");
            assert!(shown(path.duration()) == 1., "{steps:?}");
        }
        // The content right below the control.
        let (x, y) = (90., 34.);
        let first = path(false).front(1. / 60.);
        let [bx, by] = first.bent(x, y);
        assert!(
            (bx - x).hypot(by - y) > 1. && first.light(x, y, &inks)[3] > 0.05,
            "{bx} {by}"
        );
    }

    #[test]
    fn the_lens_is_inverted_and_never_folds() {
        for reverse in [false, true] {
            let path = path(reverse);
            for step in 1..30 {
                let front = path.front(path.duration() * step as f32 / 30.);
                for x in (0..740).step_by(37) {
                    let mut last = f32::NEG_INFINITY;
                    for y in (0..450).step_by(3) {
                        let (x, y) = (x as f32, y as f32);
                        let [bx, by] = front.bent(x, y);
                        let [dx, dy] = front.offset(&front.spot(bx, by));
                        let off = (bx - dx - x).hypot(by - dy - y);
                        assert!(off < 1.5, "step {step}: {off} at {x}, {y}");
                        assert!(by > last - 0.5, "step {step}: folds at {x}, {y}");
                        last = by;
                    }
                }
            }
        }
    }

    /// The light begins at the control, reaches the top of the window, and has no border below the header. What is
    /// written in the header has to stay readable on it.
    #[test]
    fn the_light_passes_through_the_header() {
        let inks = Inks::default();
        for reverse in [false, true] {
            let path = path(reverse);
            let (mut top, mut least) = (0f32, f32::INFINITY);
            for step in 1..60 {
                let front = path.front(path.duration() * step as f32 / 60.);
                for x in (2..740).step_by(4) {
                    let alpha = |y: f32| front.light(x as f32, y, &inks)[3];
                    let near = (alpha(29.5) - alpha(30.5)).abs();
                    assert!(near < 0.03, "step {step}: a border of {near} at {x}");
                    // Away from the light that stays on the edge.
                    if x > 60 && x < 680 {
                        top = top.max(alpha(0.));
                    }
                    let [r, g, b, a] = front.light(x as f32, 15., &inks);
                    let below = [r, g, b].map(|v| mix(8. / 255., v, a));
                    let text = below.map(|v| mix(v, 220. / 255., 0.68));
                    let bright = |rgb: [f32; 3]| {
                        let [r, g, b] = rgb.map(|v| ((v + 0.055) / 1.055).powf(2.4));
                        0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
                    };
                    least = least.min(bright(text) / bright(below));
                }
            }
            println!("reverse {reverse}: {top} at the top, contrast {least}");
            assert!(top > 0.25, "{top}");
            assert!(least > 3., "{least}");
        }
        let first = path(false).front(1. / 60.);
        let alpha = |x: f32| first.light(x, 15., &inks)[3];
        assert!(alpha(90.) > 0.04 && alpha(400.) == 0. && alpha(700.) == 0.);
    }

    #[test]
    fn colors_survive_the_way_through_oklab() {
        for color in COLORS {
            let back = srgb(oklab(color)).map(|v| v * 255.);
            assert!(
                color.iter().zip(back).all(|(a, b)| (a - b).abs() < 0.6),
                "{color:?} {back:?}"
            );
        }
    }
}
