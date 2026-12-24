//! Renders orbs and beams with Metal, without opening a window. Set `WAR_UI_SHOTS` to a directory to keep the images.
#![cfg(target_os = "macos")]

use std::{sync::Arc, time::Duration};

use gpui::{
    AnyElement, AnyWindowHandle, Context, Entity, HeadlessAppContext, IntoElement, NoopTextSystem,
    Render, Window, div, prelude::*, px, rgb, size,
};
use image::RgbaImage;
use war_motion::MotionPreference;
use war_ui::{
    beam::{Palette, TURN, beam},
    orb::{Orb, OrbSize, orb},
};

struct Page(Box<dyn Fn() -> AnyElement>);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().bg(rgb(0x080808)).child((self.0)())
    }
}

struct Stage {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    page: Entity<Page>,
}

impl Stage {
    fn new(width: f32, height: f32, motion: MotionPreference) -> Self {
        let mut cx = HeadlessAppContext::with_platform(
            Arc::new(NoopTextSystem::new()),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|cx| war_motion::set_preference(motion, cx));
        let window = cx
            .open_window(size(px(width), px(height)), |_, cx| {
                cx.new(|_| Page(Box::new(|| div().into_any_element())))
            })
            .unwrap();
        let page = cx.update(|cx| window.entity(cx).unwrap());
        cx.simulate_window_scale_factor_change(window.into(), 2.);
        Self {
            cx,
            window: window.into(),
            page,
        }
    }

    fn show<E: IntoElement>(&mut self, build: impl Fn() -> E + 'static) {
        let page = self.page.clone();
        self.cx.update(|cx| {
            page.update(cx, |page, cx| {
                page.0 = Box::new(move || build().into_any_element());
                cx.notify();
            })
        });
        self.cx.run_until_parked();
    }

    /// Plays `duration` at 60 frames per second and returns how many frames were asked for.
    fn play(&mut self, duration: Duration) -> usize {
        let frame = Duration::from_micros(16_667);
        (0..duration.div_duration_f32(frame).ceil() as usize)
            .filter(|_| {
                self.cx.advance_clock(frame);
                let asked = self
                    .cx
                    .update_window(self.window, |_, window, cx| window.simulate_next_frame(cx))
                    .unwrap();
                self.cx.run_until_parked();
                asked > 0
            })
            .count()
    }

    fn shot(&mut self, name: &str) -> RgbaImage {
        let image = self.cx.capture_screenshot(self.window).unwrap();
        if let Some(directory) = std::env::var_os("WAR_UI_SHOTS") {
            let path = std::path::Path::new(&directory).join(format!("{name}.png"));
            image.save(path).unwrap();
        }
        image
    }
}

/// Pixels well above both the background and the card.
fn lit(image: &RgbaImage) -> usize {
    let bright = |p: &&image::Rgba<u8>| p.0[..3].iter().any(|v| *v > 30);
    image.pixels().filter(bright).count()
}

/// A dark card with a 1 px border, inset by 40 px.
fn card(child: impl IntoElement) -> impl IntoElement {
    div().size_full().p(px(40.)).child(
        div()
            .relative()
            .size_full()
            .rounded(px(12.))
            .bg(rgb(0x0b0b0b))
            .border_1()
            .border_color(rgb(0x161616))
            .child(child),
    )
}

const SECOND: Duration = Duration::from_secs(1);

#[test]
fn every_orb_draws_inside_its_box() {
    let mut stage = Stage::new(9. * 80., 160., MotionPreference::Full);
    stage.show(|| {
        div().children([OrbSize::Large, OrbSize::Inline].map(|size| {
            div().flex().children(Orb::ALL.map(|state| {
                div()
                    .size(px(80.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(orb((state.label(), size.px().as_f32() as usize), state, size).still())
            }))
        }))
    });
    let image = stage.shot("orbs");
    for (column, state) in Orb::ALL.into_iter().enumerate() {
        for (row, side) in [64, 20].into_iter().enumerate() {
            let cell =
                |x: u32, y: u32| *image.get_pixel(column as u32 * 160 + x, row as u32 * 160 + y);
            let (mut inside, mut outside) = (0, 0);
            for (x, y) in (0..160).flat_map(|x| (0..160).map(move |y| (x, y))) {
                if cell(x, y)[0] > 40 {
                    let near = |v: u32| v.abs_diff(80) <= side;
                    *if near(x) && near(y) {
                        &mut inside
                    } else {
                        &mut outside
                    } += 1;
                }
            }
            assert!(
                inside > side as usize * 2,
                "{state:?} at {side} px has {inside} lit pixels"
            );
            assert_eq!(outside, 0, "{state:?} at {side} px spills over");
        }
    }
}

#[test]
fn orbs_move_only_while_they_should() {
    let mut stage = Stage::new(64., 64., MotionPreference::Full);
    stage.show(|| orb("orb", Orb::Working, OrbSize::Large));
    let before = stage.shot("orb-loop-0");
    assert_eq!(stage.play(SECOND), 60, "a loop runs on every frame");
    assert_ne!(before, stage.shot("orb-loop-1"));

    stage.show(|| orb("orb", Orb::Working, OrbSize::Large).once(2 * SECOND));
    let asked = stage.play(3 * SECOND);
    assert!(
        (115..=125).contains(&asked),
        "a burst asked for {asked} frames"
    );
    let end = stage.shot("orb-once-end");
    assert_eq!(stage.play(SECOND), 0);
    assert_eq!(
        end,
        stage.shot("orb-once-later"),
        "a burst holds its last frame"
    );
    assert!(lit(&end) > 500);

    stage.show(|| orb("orb", Orb::Working, OrbSize::Large).still());
    assert_eq!(stage.play(SECOND), 0);
}

#[test]
fn an_inline_loop_is_capped_and_stops_with_its_element() {
    let mut stage = Stage::new(20., 20., MotionPreference::Full);
    stage.show(|| orb("orb", Orb::Searching, OrbSize::Inline));
    let before = stage.shot("orb-inline-0");
    assert_eq!(
        stage.play(SECOND),
        0,
        "it waits on a timer, not on every frame"
    );
    assert_ne!(before, stage.shot("orb-inline-1"));

    stage.show(div);
    let empty = stage.shot("orb-gone");
    assert_eq!(stage.play(SECOND), 0);
    assert_eq!((lit(&empty), empty), (0, stage.shot("orb-gone-later")));
}

#[test]
fn a_beam_fades_in_turns_and_goes_idle() {
    let mut stage = Stage::new(400., 280., MotionPreference::Full);
    let show = |stage: &mut Stage, active| {
        stage.show(move || card(beam("beam", px(12.)).outset(px(1.)).active(active)))
    };
    show(&mut stage, false);
    let dark = stage.shot("beam-off");
    assert_eq!(stage.play(SECOND), 0, "an inactive beam never starts");

    show(&mut stage, true);
    assert_eq!(stage.play(SECOND), 60);
    let first = stage.shot("beam-on-1");
    let (on, off) = (lit(&first), lit(&dark));
    assert!(on > off + 500, "{on} lit pixels, {off} without the beam");
    stage.play(SECOND / 2);
    assert_ne!(first, stage.shot("beam-on-2"));

    show(&mut stage, false);
    let asked = stage.play(3 * SECOND);
    assert!(
        (20..=120).contains(&asked),
        "fading out took {asked} frames"
    );
    assert_eq!(dark, stage.shot("beam-off-again"));
}

#[test]
fn a_beam_burst_ends_by_itself() {
    let mut stage = Stage::new(400., 280., MotionPreference::Full);
    stage.show(|| card(div()));
    let dark = stage.shot("burst-none");
    stage.show(|| {
        card(
            beam(("beam", 1usize), px(12.))
                .palette(Palette::Ocean)
                .once(TURN),
        )
    });
    stage.play(SECOND);
    assert_ne!(dark, stage.shot("burst-middle"));
    stage.play(SECOND);
    assert_eq!(dark, stage.shot("burst-end"));
    assert_eq!(stage.play(SECOND), 0);
}

#[test]
fn a_beam_stays_inside_its_rounded_bounds() {
    let mut stage = Stage::new(400., 280., MotionPreference::Full);
    for (width, height, radius, palette) in [
        (320., 200., 12., Palette::Colorful),
        (200., 32., 16., Palette::Colorful),
        (61., 29., 6., Palette::Colorful),
        (320., 200., 12., Palette::Mono),
        (320., 200., 12., Palette::Ocean),
        (320., 200., 12., Palette::Sunset),
    ] {
        stage.show(div);
        stage.show(move || {
            let shape = div().relative().w(px(width)).h(px(height));
            let beam = beam("beam", px(radius)).palette(palette);
            div().p(px(40.)).child(shape.child(beam))
        });
        for quarter in 0..4 {
            stage.play(TURN / 4 + SECOND);
            let image = stage.shot(&format!("beam-{palette:?}-{width}x{height}-{quarter}"));
            for (x, y, pixel) in image.enumerate_pixels() {
                // Distance outside the rounded rectangle, in device pixels.
                let axis = |v: u32, length: f32| {
                    ((v as f32 + 0.5 - 80. - length).abs() - length + 2. * radius).max(0.)
                };
                let outside = axis(x, width).hypot(axis(y, height)) - 2. * radius;
                let clean = pixel.0[..3].iter().all(|v| v.abs_diff(8) <= 2);
                assert!(
                    outside < 1.5 || clean,
                    "{width}x{height} leaks {outside} px out at {x}, {y}"
                );
            }
        }
    }
}

#[test]
fn reduced_motion_never_asks_for_frames() {
    let mut stage = Stage::new(400., 280., MotionPreference::Reduced);
    stage.show(|| card(div()));
    let dark = stage.shot("reduced-none");
    stage.show(|| card(beam("burst", px(12.)).once(TURN)));
    assert_eq!(dark, stage.shot("reduced-burst"));
    assert_eq!(stage.play(SECOND), 0);

    stage.show(|| {
        card(
            div()
                .size_full()
                .child(orb("loop", Orb::Connecting, OrbSize::Large))
                .child(orb("inline", Orb::Connecting, OrbSize::Inline))
                .child(orb("once", Orb::Connecting, OrbSize::Large).once(SECOND))
                .child(beam("beam", px(12.)).outset(px(1.)).active(true)),
        )
    });
    let still = stage.shot("reduced-loops");
    assert_ne!(dark, still, "they show one still frame");
    assert_eq!(stage.play(SECOND), 0);
    assert_eq!(still, stage.shot("reduced-loops-later"));
}
