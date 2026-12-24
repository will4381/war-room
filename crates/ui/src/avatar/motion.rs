//! What a face does at a moment. A pose is a pure function of the id's seed and the frame, after upstream's
//! `motion.ts`, with wider moves: a face here is 18 to 40 pixels, not a few hundred.

use std::f32::consts::TAU;

use crate::Presence;

/// One frame's worth of motion, in whole steps too small to see, so that equal frames are drawn once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) struct Pose {
    /// Turns to its left and tips its face down, in 1/64 radians.
    pub yaw: i8,
    pub pitch: i8,
    /// Leans clockwise, in 1/128 radians.
    pub roll: i8,
    /// Down, in quarter units.
    pub drop: i8,
    /// Stretches, in 1/64 of its height.
    pub stretch: i8,
    /// Where the eyes look, in quarter units.
    pub gaze: [i8; 2],
    /// How far the eyes are open, in eighths.
    pub open: i8,
    pub lids: Lids,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(super) enum Lids {
    #[default]
    Open,
    /// Shut for the night: ◡ ◡
    Asleep,
    /// Squeezed by a smile: ◠ ◠
    Smile,
}

/// Seen a little from above and from the side, so that a still face has depth, too.
pub(super) fn still(seed: u32, presence: Presence) -> Pose {
    let side = if seed & 1 == 0 { 1. } else { -1. };
    match presence {
        Presence::Offline => Motion {
            yaw: 0.2 * side,
            pitch: -0.06,
            roll: 0.13 * side,
            drop: 1.5,
            lids: Lids::Asleep,
            ..Motion::default()
        },
        Presence::Away => Motion {
            yaw: 0.25 * side,
            pitch: 0.1,
            open: 0.6,
            gaze: [0., 1.5],
            ..Motion::default()
        },
        Presence::Online | Presence::Active => Motion {
            yaw: 0.25 * side,
            pitch: 0.14,
            ..Motion::default()
        },
    }
    .pose()
}

/// Frames per second. Redrawing the window costs more than the faces in it, so this is enough for smooth small moves
/// and no more.
pub(super) const RATE: u32 = 20;

/// Everybody repeats after eight seconds, so that all frames of a face fit in the cache. Every period below fits into
/// this a whole number of times.
const SECONDS: u32 = 8;

/// The pose in a frame, counted from any moment. Whoever is offline holds still.
pub(super) fn moving(seed: u32, presence: Presence, frame: u64) -> Pose {
    const FRAMES: u32 = SECONDS * RATE;
    // Two faces are rarely at the same point.
    let start = (noise(seed, 7) * FRAMES as f32) as u32;
    let time = ((frame % u64::from(FRAMES)) as u32 + start) % FRAMES;
    let time = time as f32 / RATE as f32;
    let wave = |times: f32, phase: f32| (time / SECONDS as f32 * times * TAU + phase).sin();
    let blink = |times: u32, length: f32| 1. - blink(seed, time, times, length);
    let lean = noise(seed, 3) * TAU;
    match presence {
        Presence::Offline => return still(seed, presence),
        // Dozing off: slow breaths under heavy lids.
        Presence::Away => Motion {
            yaw: 0.24 * wave(1., lean),
            pitch: 0.08 + 0.04 * wave(2., 1.),
            roll: 0.05 * wave(1., 2.),
            drop: 0.9 + 0.9 * wave(2., 0.),
            stretch: 0.02 * wave(2., 0.),
            gaze: [1.2 * wave(1., lean + 0.5), 1.5],
            open: 0.6 * blink(1, 0.5),
            lids: Lids::Open,
        },
        // Looks around, and the body follows the eyes.
        Presence::Online => {
            let [x, y] = glance(seed, time, 4, 0.55);
            let [ahead_x, ahead_y] = glance(seed, time + 0.14, 4, 0.2);
            Motion {
                yaw: 0.48 * x + 0.07 * wave(1., lean),
                pitch: 0.13 + 0.16 * y,
                roll: 0.06 * wave(2., lean) + 0.05 * x,
                drop: 1.7 * wave(3., 0.),
                stretch: -0.025 * wave(3., 0.6),
                gaze: [2.4 * ahead_x, 1.8 * ahead_y],
                open: blink(2, 0.24),
                lids: Lids::Open,
            }
        }
        // Hops at its work with darting eyes, and is pleased with itself once in a while.
        Presence::Active => {
            let [x, y] = glance(seed, time, 6, 0.35);
            let [ahead_x, ahead_y] = glance(seed, time + 0.1, 6, 0.12);
            let hop = wave(4., 0.).abs();
            let land = (1. - hop * 3.).max(0.);
            let since = (time - noise(seed, 9) * 6.4).max(0.);
            Motion {
                yaw: 0.42 * x + 0.1 * wave(4., 0.),
                pitch: 0.1 + 0.14 * y,
                roll: 0.11 * wave(4., 0.),
                drop: 2.2 - 5. * hop,
                stretch: 0.03 * hop - 0.09 * land,
                gaze: [2.8 * ahead_x, 0.6 + 1.6 * ahead_y],
                open: blink(3, 0.2),
                lids: if since > 0. && since < 1.4 {
                    Lids::Smile
                } else {
                    Lids::Open
                },
            }
        }
    }
    .pose()
}

/// A pose before rounding: radians, view box units and shares.
struct Motion {
    yaw: f32,
    pitch: f32,
    roll: f32,
    drop: f32,
    stretch: f32,
    gaze: [f32; 2],
    open: f32,
    lids: Lids,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            yaw: 0.,
            pitch: 0.,
            roll: 0.,
            drop: 0.,
            stretch: 0.,
            gaze: [0.; 2],
            open: 1.,
            lids: Lids::Open,
        }
    }
}

impl Motion {
    fn pose(self) -> Pose {
        let steps = |value: f32, per_unit: f32| (value * per_unit).round() as i8;
        Pose {
            yaw: steps(self.yaw, 64.),
            pitch: steps(self.pitch, 64.),
            roll: steps(self.roll, 128.),
            drop: steps(self.drop, 4.),
            stretch: steps(self.stretch, 64.),
            gaze: self.gaze.map(|gaze| steps(gaze, 4.)),
            open: steps(self.open, 8.),
            lids: self.lids,
        }
    }
}

/// Where it looks, each way from -1 to 1: at something else so many times per loop, straight ahead a little more
/// often, with a quick turn between.
fn glance(seed: u32, time: f32, times: u32, turn: f32) -> [f32; 2] {
    let slot = SECONDS as f32 / times as f32;
    let now = (time / slot) as u32;
    let target = |slot: u32| {
        let at = 100 + slot % times * 3;
        if noise(seed, at) < 0.25 {
            return [0., 0.];
        }
        [1, 2].map(|axis| noise(seed, at + axis) * 2. - 1.)
    };
    let done = ((time - now as f32 * slot) / turn).min(1.);
    let done = done * done * (3. - 2. * done);
    let (from, to) = (target(now), target(now + 1));
    [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * done)
}

/// How far the lids are shut. So many times per loop, never evenly, and sometimes twice in a row.
fn blink(seed: u32, time: f32, times: u32, length: f32) -> f32 {
    let slot = SECONDS as f32 / times as f32;
    let now = (time / slot) as u32;
    let start = 0.2 + noise(seed, 5000 + now * 2) * (slot - 1.4);
    let twice = noise(seed, 5001 + now * 2) > 0.8;
    let shut = |start: f32| {
        let at = (time - now as f32 * slot - start) / length;
        if (0. ..1.).contains(&at) {
            (at * TAU / 2.).sin().sqrt()
        } else {
            0.
        }
    };
    shut(start).max(if twice {
        shut(start + length * 1.6)
    } else {
        0.
    })
}

/// Upstream's stateless noise, from 0 to 1.
fn noise(seed: u32, n: u32) -> f32 {
    let mut hash = seed ^ n.wrapping_mul(0x9e37_79b1);
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x85eb_ca6b);
    hash = (hash ^ (hash >> 13)).wrapping_mul(0xc2b2_ae35);
    (hash ^ (hash >> 16)) as f32 / u32::MAX as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One loop, and the first frame of the next.
    fn poses(seed: u32, presence: Presence) -> Vec<Pose> {
        (0..=u64::from(SECONDS * RATE))
            .map(|frame| moving(seed, presence, frame))
            .collect()
    }

    #[test]
    fn the_awake_move_blink_and_keep_their_face_in_view() {
        for seed in 0..200 {
            for presence in [Presence::Away, Presence::Online, Presence::Active] {
                let poses = poses(seed, presence);
                assert_eq!(poses.first(), poses.last(), "it closes");
                assert!(poses.iter().any(|pose| pose.open <= 1), "blinks");
                assert!(poses.iter().all(|pose| pose.yaw.abs() < 40), "faces us");
                let steps = || poses.windows(2);
                // No frame turns the body by more than 12°, also where the loop starts again.
                let turn = |two: &[Pose]| two[0].yaw.abs_diff(two[1].yaw);
                assert!(steps().all(|two| turn(two) < 14), "turns smoothly");
                let moves = steps().filter(|two| two[0] != two[1]).count();
                assert!(moves > 80, "{presence:?} moves in {moves} of 160 frames");
            }
        }
        assert_ne!(poses(1, Presence::Online), poses(2, Presence::Online));
    }

    #[test]
    fn the_absent_sleep() {
        let poses = poses(1, Presence::Offline);
        assert!(
            poses
                .iter()
                .all(|pose| *pose == still(1, Presence::Offline))
        );
        assert_eq!(poses[0].lids, Lids::Asleep);
    }
}
