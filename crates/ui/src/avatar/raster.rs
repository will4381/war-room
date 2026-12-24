//! Draws a relief as a lit solid. A ray per sample finds the first surface it meets, for any angle, so a turned face
//! shows its side and the light stays where it is.

use super::{
    motion::{Lids, Pose},
    relief::Relief,
};

/// Up, left and towards the viewer. Down is positive.
const KEY: [f32; 3] = normal([-0.5, -0.72, 0.68]);
/// Halfway between the key light and the viewer.
const GLOSS: [f32; 3] = normal([-0.5, -0.72, 1.68 + 0.42]);
/// A soft light from behind the other shoulder.
const RIM: [f32; 2] = [0.66, 0.75];

const fn normal([x, y, z]: [f32; 3]) -> [f32; 3] {
    // Newton's method, because `sqrt` is not const.
    let square = x * x + y * y + z * z;
    let mut length = square;
    let mut i = 0;
    while i < 20 {
        length = (length + square / length) / 2.;
        i += 1;
    }
    [x / length, y / length, z / length]
}

/// The paint, in linear light.
pub(super) struct Look {
    pub body: [f32; 3],
    pub disc: [f32; 3],
    /// How glossy it is. Sleepers are matte.
    pub gloss: f32,
}

/// `side` × `side` opaque pixels, as BGRA. The disc fills the square; the caller rounds it.
pub(super) fn draw(relief: &Relief, pose: Pose, look: &Look, side: u32) -> Vec<u8> {
    let scene = Scene::new(relief, pose, look, side as f32);
    let side = side as usize;
    let half = side as f32 / 2.;
    // One sample in the middle of each pixel, and what it hit.
    let first: Vec<Sample> = (0..side * side)
        .map(|i| {
            let (x, y) = ((i % side) as f32 + 0.5, (i / side) as f32 + 0.5);
            // The caller cuts the corners off.
            if length(x - half, y - half) < half + 1. {
                scene.sample(x, y)
            } else {
                Sample::default()
            }
        })
        .collect();
    let mut pixels = Vec::with_capacity(side * side * 4);
    for (i, sample) in first.iter().enumerate() {
        // An edge passes nearby if a neighbor lies much deeper or if the sample says so.
        let differs = |other: usize| (first[other].depth - sample.depth).abs() > 6.;
        let edge = sample.fine
            || (i % side > 0 && differs(i - 1))
            || (i % side < side - 1 && differs(i + 1))
            || (i >= side && differs(i - side))
            || (i + side < side * side && differs(i + side));
        let mut color = sample.color.map(|v| v.min(1.));
        if edge {
            // With the middle, a rotated grid: five different heights and widths for the price of four samples.
            let (x, y) = ((i % side) as f32, (i / side) as f32);
            let grid = [
                [0.375, 0.125],
                [0.875, 0.375],
                [0.125, 0.625],
                [0.625, 0.875],
            ];
            for [dx, dy] in grid {
                let sample = scene.sample(x + dx, y + dy).color;
                color = std::array::from_fn(|i| color[i] + sample[i].min(1.));
            }
            color = color.map(|v| v / 5.);
        }
        let [r, g, b] = color.map(|v| (v.max(0.).sqrt() * 255. + 0.5) as u8);
        pixels.extend([b, g, r, 255]);
    }
    pixels
}

#[derive(Clone, Copy, Default)]
struct Sample {
    color: [f32; 3],
    /// Towards the viewer, in view box units. The disc is far behind.
    depth: f32,
    /// Something here is smaller than a pixel.
    fine: bool,
}

struct Scene<'a> {
    relief: &'a Relief,
    look: &'a Look,
    /// From pixels to view box units, around the middle of the disc.
    unit: f32,
    half: f32,
    /// The body's lean, undone.
    lean: [f32; 2],
    stretch: [f32; 2],
    drop: f32,
    /// The rows of the rotation from the model to the viewer.
    turn: [[f32; 3]; 3],
    eyes: [[f32; 2]; 2],
    /// Half the size of an eye as it is now.
    eye: [f32; 2],
    lids: Lids,
}

impl<'a> Scene<'a> {
    fn new(relief: &'a Relief, pose: Pose, look: &'a Look, side: f32) -> Self {
        let share = |steps: i8, per_unit: f32| f32::from(steps) / per_unit;
        let (sy, cy) = share(pose.yaw, 64.).sin_cos();
        let (sp, cp) = share(pose.pitch, 64.).sin_cos();
        let (sin, cos) = share(pose.roll, 128.).sin_cos();
        let tall = 1. + share(pose.stretch, 64.);
        let unit = relief.reach / (side * 0.465);

        // Below about three pixels an eye is a smudge, so small faces have larger eyes.
        let [w, h] = relief.eye;
        let larger = (1.8 * unit / w).clamp(1.15, 1.35);
        let (w, h) = (w * larger, h * larger.min(1.12));
        let open = share(pose.open, 8.);
        let tallness = (h * open).max(w * 0.45);
        let gaze = pose.gaze.map(|gaze| share(gaze, 4.));
        let middle = (relief.eyes[0][0] + relief.eyes[1][0]) / 2.;
        let eyes = relief.eyes.map(|[x, y]| {
            // Larger eyes also need more room between them.
            let x = middle + (x - middle) * (1. + (larger - 1.) * 0.5);
            [x + gaze[0], y + gaze[1] + (h - tallness) * 0.25]
        });
        Self {
            relief,
            look,
            unit,
            half: side / 2.,
            lean: [sin, cos],
            stretch: [1. / tall.sqrt(), 1. / tall],
            drop: share(pose.drop, 4.),
            turn: [
                [cy, 0., sy],
                [sy * sp, cp, -cy * sp],
                [-sy * cp, sp, cy * cp],
            ],
            eyes,
            eye: [w, tallness],
            lids: pose.lids,
        }
    }

    fn sample(&self, x: f32, y: f32) -> Sample {
        let relief = self.relief;
        let (disc_x, disc_y) = ((x - self.half) * self.unit, (y - self.half) * self.unit);
        // Undo the hop, then the lean and the stretch, which start at the feet.
        let feet = relief.base - relief.center[1];
        let (x, y) = (disc_x, disc_y - self.drop - feet);
        let [sin, cos] = self.lean;
        let (x, y) = (cos * x + sin * y, cos * y - sin * x);
        let (x, y) = (x * self.stretch[0], y * self.stretch[1] + feet);
        let Some([px, py, pz]) = self.hit(x, y) else {
            return Sample {
                color: self.disc(disc_x, disc_y),
                depth: -1000.,
                fine: false,
            };
        };

        let [across, down, open] = relief.slopes(px, py);
        // The surface is z² = u.
        let n = [-across, -down, 2. * pz];
        // Bend the normals of wide flat fronts outwards, as upstream's shader does.
        let bend = 0.35 * 2. * relief.top / relief.reach;
        let n = [
            n[0] + bend * (px - relief.center[0]),
            n[1] + bend * (py - relief.center[1]),
            n[2],
        ];
        let n = self.turn.map(|row| dot(row, n));
        let size = dot(n, n).sqrt().max(1e-4);
        let n = n.map(|v| v / size);

        let light = ((dot(n, KEY) + 0.35) / 1.35).max(0.);
        let shade = open * (0.62 + 0.38 * open);
        let glow = {
            let edge = 1. - n[2].clamp(0., 1.);
            edge * edge * (n[0] * RIM[0] + n[1] * RIM[1]).max(0.) * 0.35
        };
        let gloss = dot(n, GLOSS).max(0.);
        let gloss = gloss * gloss;
        let gloss = gloss * gloss;
        let gloss = gloss * gloss;
        let gloss = gloss * gloss * self.look.gloss;
        let body = self.look.body;
        let mut color: [f32; 3] = std::array::from_fn(|i| {
            // Shadows keep the hue: less light, and more of it filtered by the paint.
            let dark = body[i] * (0.16 + 0.2 * body[i]);
            let bright = body[i] * 1.12 + 0.015;
            (dark + (bright - dark) * light) * shade
                + body[i] * glow
                + gloss * (0.25 + 0.75 * body[i])
        });
        let eye = pz > 0. && self.eyes(px, py, &mut color);
        Sample {
            color,
            depth: self.turn[2][2] * pz,
            fine: eye || open < 0.8,
        }
    }

    /// The first point of the body behind a point of the picture.
    #[inline(always)]
    fn hit(&self, x: f32, y: f32) -> Option<[f32; 3]> {
        let relief = self.relief;
        let [r0, r1, r2] = self.turn;
        let origin: [f32; 3] = std::array::from_fn(|i| x * r0[i] + y * r1[i]);
        // The point of the ray at depth z, in the model's own coordinates.
        let (dx, dy) = (r2[0] / r2[2], r2[1] / r2[2]);
        let (x, y) = (
            relief.center[0] + origin[0] - origin[2] * dx,
            relief.center[1] + origin[1] - origin[2] * dy,
        );
        let peak = relief.peak(x, y);
        if peak <= 0. {
            return None;
        }
        // How far the surface is in front of the point: below zero until the ray enters the body.
        let inside = |z: f32| relief.u(x + dx * z, y + dy * z).max(0.).sqrt() - z.abs();
        // The thinnest limbs are five units wide, so steps of three to the side do not jump over them. An even number
        // stops in the middle, where the body is widest.
        let steps = (peak * length(dx, dy) / 3.).ceil().max(1.) * 2.;
        let step = 2. * peak / steps;
        let (mut outer, mut before) = (peak, -1f32);
        for i in 1..=steps as usize {
            let inner = peak - step * i as f32;
            let after = inside(inner);
            // Exactly zero is also what empty space gives at z = 0.
            if after > 0. {
                // Between two points the surface is almost straight, and after one more look it is.
                let cross = |(a, before): (f32, f32), (b, after): (f32, f32)| {
                    a + (b - a) * before / (before - after)
                };
                let z = cross((outer, before), (inner, after));
                let value = inside(z);
                let z = if value > 0. {
                    cross((outer, before), (z, value))
                } else {
                    cross((z, value.min(-1e-3)), (inner, after))
                };
                return Some([x + dx * z, y + dy * z, z]);
            }
            (outer, before) = (inner, after.min(-1e-3));
        }
        None
    }

    /// Glossy beads, or the lines that closed lids make. Returns whether an eye is near.
    fn eyes(&self, x: f32, y: f32, color: &mut [f32; 3]) -> bool {
        const INK: f32 = 0.005;
        let [w, h] = self.eye;
        let mut found = false;
        for [eye_x, eye_y] in self.eyes {
            let (x, y) = (x - eye_x, y - eye_y);
            if x.abs() > 3. * w || y.abs() > h + 3. * w {
                continue;
            }
            let distance = match self.lids {
                Lids::Open => {
                    let straight = (h - w).max(0.);
                    let round = w.min(h);
                    let side = (x.abs() - (w - round)).max(0.);
                    length(side, (y.abs() - straight).max(0.)) - round
                }
                lids => {
                    let up = if lids == Lids::Smile { -1. } else { 1. };
                    // The two lines never meet, however small the face.
                    let half = (self.eyes[1][0] - self.eyes[0][0]) / 2.;
                    let reach = (1.75 * w).min(half - 0.42 * w - 0.7 * self.unit);
                    let bow = 0.72 * reach;
                    let along = (x / reach).clamp(-1., 1.);
                    let slope = 2. * bow * along / reach;
                    let rise = y * up - bow * (0.5 - along * along);
                    length(
                        (x.abs() - reach).max(0.),
                        rise / (1. + slope * slope).sqrt(),
                    ) - 0.42 * w
                }
            };
            found |= distance < self.unit;
            // The body darkens where it meets the bead.
            let near = 1. - 0.3 * (1. - distance / 1.6).clamp(0., 1.);
            let ink = (0.5 - distance / (0.5 * self.unit)).clamp(0., 1.);
            let glint = if self.lids == Lids::Open && h > 1.5 * w {
                let shine = length(x + 0.28 * w, y + 0.42 * h) - 0.4 * w;
                (0.5 - shine / (0.6 * self.unit)).clamp(0., 1.) * 0.85
            } else {
                0.
            };
            let bead = INK + (1. - INK) * glint;
            for channel in &mut *color {
                *channel = *channel * near * (1. - ink) + bead * ink;
            }
        }
        found
    }

    /// The dish behind the character, with its shadow.
    fn disc(&self, x: f32, y: f32) -> [f32; 3] {
        let relief = self.relief;
        let edge = self.half * self.unit;
        let shadow = relief.shadow(
            relief.center[0] + x - 4.,
            relief.center[1] + y - self.drop * 0.5 - 6.,
        );
        let light = 1.05 - 0.35 * (y / edge) - 0.62 * shadow;
        self.look.disc.map(|v| v * light)
    }
}

/// `f32::hypot` guards against overflow, which costs more than the rest of a sample.
#[inline(always)]
fn length(x: f32, y: f32) -> f32 {
    (x * x + y * y).sqrt()
}

#[inline(always)]
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
