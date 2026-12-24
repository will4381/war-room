//! Spring tuning, stagger, reduced motion and one-shot effects on GPUI. See `docs/design.md`.

mod paint;
mod preference;

pub use gpui::{AnimationExt, AnimationPhase, Interpolate, SpringPlayback};
pub use paint::{Cubic, bayer, line, paint_cells, paint_stroke, sweep};
pub use preference::{
    MotionPreference, init, preference, set_preference, system_reduces_motion, watch,
};

use std::{any::TypeId, time::Duration};

use gpui::{
    Animation, AnimationElement, ElementId, Hsla, IntoElement, Pixels, Rgba, SpringAnimation,
    SpringConfig, SpringTarget, Styled, px,
};

const SNAP: SpringConfig = SpringConfig::new(1370., 74., 1.);
const SETTLE: SpringConfig = SpringConfig::new(340., 37., 1.);
const DRIFT: SpringConfig = SpringConfig::new(196., 20., 1.);

/// About 150 ms, no overshoot. Hover, press, toggles.
pub fn snap<T: SpringTarget>(target: T) -> SpringAnimation<T> {
    spring(SNAP, target)
}

/// About 300 ms, no overshoot. Panels, selection, layout.
pub fn settle<T: SpringTarget>(target: T) -> SpringAnimation<T> {
    spring(SETTLE, target)
}

/// About 500 ms, slight overshoot. Rare emphasis.
pub fn drift<T: SpringTarget>(target: T) -> SpringAnimation<T> {
    spring(DRIFT, target)
}

fn spring<T: SpringTarget>(config: SpringConfig, target: T) -> SpringAnimation<T> {
    let spring = SpringAnimation::new(config).to(target);
    // GPUI's default tolerance suits 0..=1 phases. In pixels it would request frames for motion nobody can see.
    if TypeId::of::<T>() == TypeId::of::<Pixels>() {
        spring.with_epsilon(0.1)
    } else {
        spring
    }
}

/// Interpolates colors in RGB, so a gray never passes through another hue. `t` is clamped to `0..=1`.
pub fn mix(from: impl Into<Hsla>, to: impl Into<Hsla>, t: f32) -> Hsla {
    Rgba::interpolate(from.into().into(), to.into().into(), t.clamp(0., 1.)).into()
}

/// Delay for item `index` of a staggered group: 22 ms apart, capped so long lists never feel slow.
pub fn stagger(index: usize) -> Duration {
    Duration::from_millis(22 * index.min(8) as u64)
}

pub trait Enter: IntoElement + Styled + Sized + 'static {
    /// Fades in and rises 4 px once, after [`stagger`]`(index)`. Sets `opacity` and `top`.
    fn enter(self, id: impl Into<ElementId>, index: usize) -> AnimationElement<Self> {
        let delay = stagger(index).as_secs_f32();
        let total = delay + 0.22;
        self.with_animation(
            id,
            Animation::new(Duration::from_secs_f32(total)).with_easing(move |t| {
                1. - (1. - ((t * total - delay) / (total - delay)).clamp(0., 1.)).powi(3)
            }),
            |element, t| element.opacity(t).top(px(4. * (1. - t))),
        )
    }
}

impl<E: IntoElement + Styled + 'static> Enter for E {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Empty, Render, SpringState, TestAppContext, Window, div, prelude::*, rgb};

    #[test]
    fn springs_match_their_documented_feel() {
        for (spring, seconds, may_overshoot) in [
            (SNAP, 0.15, false),
            (SETTLE, 0.3, false),
            (DRIFT, 0.5, true),
        ] {
            let at = |t: f32| spring.step(SpringState::default(), 1., t).position;
            assert!(
                (at(seconds) - 1.).abs() < 0.05,
                "{spring:?} is {} at {seconds}s",
                at(seconds)
            );
            let peak = (0..200).map(|i| at(i as f32 / 100.)).fold(0., f32::max);
            assert_eq!(peak > 1.01, may_overshoot, "{spring:?} peaks at {peak}");
            assert!(peak < 1.06);
        }
    }

    #[test]
    fn mix_is_clamped_and_keeps_gray_gray() {
        let (gray, light) = (rgb(0x080808), rgb(0xdcdcdc));
        assert!(mix(gray, light, 0.5).s < 0.001);
        assert_eq!(mix(gray, light, 2.), light.into());
    }

    #[test]
    fn stagger_is_capped() {
        assert_eq!(stagger(1), Duration::from_millis(22));
        assert_eq!(stagger(8), stagger(5000));
    }

    struct Panel {
        open: bool,
        phase: std::rc::Rc<std::cell::Cell<f32>>,
    }

    impl Render for Panel {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let phase = self.phase.clone();
            div()
                .with_spring("panel", settle(self.open), move |el, p| {
                    phase.set(p.0);
                    el
                })
                .child(Empty)
        }
    }

    /// Runs frames until the window stops asking for them.
    fn frames(cx: &mut gpui::VisualTestContext, limit: usize) -> usize {
        (0..limit)
            .take_while(|_| {
                cx.executor().advance_clock(Duration::from_millis(8));
                let asked = cx.update(|window, cx| window.simulate_next_frame(cx));
                cx.run_until_parked();
                asked > 0
            })
            .count()
    }

    #[gpui::test]
    fn springs_interrupt_then_stop_requesting_frames(cx: &mut TestAppContext) {
        let phase = std::rc::Rc::new(std::cell::Cell::new(-1.));
        let (panel, cx) = cx.add_window_view({
            let phase = phase.clone();
            |_, _| Panel { open: false, phase }
        });
        assert_eq!(frames(cx, 10), 0, "a mounted spring rests at its target");

        let set = |cx: &mut gpui::VisualTestContext, open| {
            panel.update(cx, |panel, cx| {
                panel.open = open;
                cx.notify();
            });
            cx.run_until_parked();
        };
        set(cx, true);
        assert_eq!(frames(cx, 10), 10);
        let interrupted = phase.get();
        assert!(interrupted > 0.1 && interrupted < 0.95, "{interrupted}");

        set(cx, false);
        assert!(
            (phase.get() - interrupted).abs() < 0.05,
            "reversing must not jump"
        );
        let count = frames(cx, 500);
        assert!(count < 100, "settled after {count} frames");
        assert_eq!(phase.get(), 0.);

        cx.update(|_, cx| set_preference(MotionPreference::Reduced, cx));
        set(cx, true);
        assert_eq!(phase.get(), 1.);
        assert_eq!(frames(cx, 10), 0);
    }

    #[gpui::test]
    fn preference_overrides_the_system(cx: &mut TestAppContext) {
        cx.update(|cx| {
            init(cx);
            assert_eq!(preference(cx), MotionPreference::System);
            assert_eq!(cx.reduce_motion(), system_reduces_motion());
            set_preference(MotionPreference::Reduced, cx);
            assert!(cx.reduce_motion());
            set_preference(MotionPreference::Full, cx);
            assert!(!cx.reduce_motion());
        });
    }
}
