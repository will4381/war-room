//! Renders faces with Metal, without opening a window. Set `WAR_UI_SHOTS` to a directory to keep the images.
#![cfg(target_os = "macos")]

use std::{sync::Arc, time::Duration};

use gpui::{
    AnyElement, AnyWindowHandle, Context, Div, Entity, HeadlessAppContext, IntoElement,
    NoopTextSystem, Render, Window, div, prelude::*, px, size,
};
use image::{Rgba, RgbaImage, imageops};
use war_motion::MotionPreference;
use war_ui::{Presence, avatar::portrait, color};

struct Page(Box<dyn Fn() -> AnyElement>, usize);

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.1 += 1;
        div().size_full().bg(color::BG).child((self.0)())
    }
}

struct Stage {
    cx: HeadlessAppContext,
    window: AnyWindowHandle,
    page: Entity<Page>,
}

impl Stage {
    fn new<E: IntoElement>(
        (width, height): (f32, f32),
        scale: f32,
        motion: MotionPreference,
        build: impl Fn() -> E + 'static,
    ) -> Self {
        let mut cx = HeadlessAppContext::with_platform(
            Arc::new(NoopTextSystem::new()),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        cx.update(|cx| war_motion::set_preference(motion, cx));
        let window = cx
            .open_window(size(px(width), px(height)), |_, cx| {
                cx.new(|_| Page(Box::new(move || build().into_any_element()), 0))
            })
            .unwrap();
        let page = cx.update(|cx| window.entity(cx).unwrap());
        cx.simulate_window_scale_factor_change(window.into(), scale);
        cx.run_until_parked();
        Self {
            cx,
            window: window.into(),
            page,
        }
    }

    /// Lets time pass in 10 ms steps and returns how often the page was rendered.
    fn play(&mut self, time: Duration) -> usize {
        let renders = |stage: &mut Self| stage.cx.update(|cx| stage.page.read(cx).1);
        let before = renders(self);
        for _ in 0..time.as_millis() / 10 {
            self.cx.advance_clock(Duration::from_millis(10));
            self.cx.run_until_parked();
        }
        renders(self) - before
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

const STATES: [Presence; 4] = [
    Presence::Active,
    Presence::Online,
    Presence::Away,
    Presence::Offline,
];
const SECOND: Duration = Duration::from_secs(1);

/// Someone of every shape, in the order of `SHAPES`, and in all colors.
fn cast() -> impl Iterator<Item = String> {
    const IDS: [u32; 23] = [
        341, 72, 175, 239, 64, 31, 420, 50, 100, 795, 668, 313, 61, 394, 180, 102, 242, 83, 13,
        540, 113, 277, 3,
    ];
    IDS.into_iter().map(|n| format!("id-{n}"))
}

fn face(shape: usize, state: Presence, side: f32) -> Div {
    portrait(&cast().nth(shape).unwrap(), true, Some(state), side)
}

fn row(gap: f32) -> Div {
    div().flex().flex_wrap().gap(px(gap)).p(px(gap))
}

/// The face in a cell of a grid with gaps of 10, at 2x.
fn cell(image: &RgbaImage, side: u32, column: u32, row: u32) -> RgbaImage {
    let at = |n: u32| 20 + n * (side * 2 + 20);
    imageops::crop_imm(image, at(column), at(row), side * 2, side * 2).to_image()
}

fn chroma(pixel: &Rgba<u8>) -> u8 {
    let [r, g, b, _] = pixel.0;
    r.max(g).max(b) - r.min(g).min(b)
}

/// Pixels that clearly differ.
fn changed(a: &RgbaImage, b: &RgbaImage) -> usize {
    let far = |(a, b): &(&Rgba<u8>, &Rgba<u8>)| (0..3).any(|i| a[i].abs_diff(b[i]) > 24);
    a.pixels().zip(b.pixels()).filter(far).count()
}

#[test]
fn contact_sheets() {
    let Some(directory) = std::env::var_os("WAR_UI_SHOTS") else {
        return;
    };
    for (name, state) in [
        ("avatars-awake", Presence::Online),
        ("avatars-asleep", Presence::Offline),
    ] {
        let all = move || row(12.).children((0..23).map(move |shape| face(shape, state, 128.)));
        let mut stage = Stage::new((1132., 572.), 2., MotionPreference::Full, all);
        stage.play(SECOND);
        stage.shot(name);
    }
    for scale in [1., 2.] {
        let sizes = || {
            div().flex().flex_col().children(
                [18., 20., 24., 28., 32., 40.].map(|side| {
                    row(6.).children((0..23).map(move |n| face(n, STATES[n % 4], side)))
                }),
            )
        };
        let mut stage = Stage::new((1080., 250.), scale, MotionPreference::Full, sizes);
        stage.play(SECOND);
        stage.shot(&format!("avatars-sizes-{scale}x"));
    }
    // Two seconds from left to right. Each block has a state per line.
    for side in [24., 96.] {
        let states =
            move || {
                div().flex().flex_col().children(STATES.map(|state| {
                    row(4.).children([5, 12, 18].map(|shape| face(shape, state, side)))
                }))
            };
        let (width, height) = ((side + 4.) * 3. + 4., (side + 8.) * 4.);
        let mut stage = Stage::new((width, height), 2., MotionPreference::Full, states);
        let (width, height) = (width as u32 * 2, height as u32 * 2);
        let mut strip = RgbaImage::new(width * 14, height);
        for n in 0..14 {
            let shot = stage.cx.capture_screenshot(stage.window).unwrap();
            imageops::replace(&mut strip, &shot, i64::from(width * n), 0);
            stage.play(Duration::from_millis(150));
        }
        let name = format!("avatars-motion-{side}.png");
        strip
            .save(std::path::Path::new(&directory).join(name))
            .unwrap();
    }
}

#[test]
fn the_awake_have_color_and_move_while_the_absent_sleep_in_gray() {
    let states = [
        Some(Presence::Active),
        Some(Presence::Online),
        Some(Presence::Away),
        Some(Presence::Offline),
        None,
    ];
    let page = move || {
        row(10.).children(
            cast().flat_map(move |id| states.map(|state| portrait(&id, false, state, 20.))),
        )
    };
    let mut stage = Stage::new((160., 700.), 2., MotionPreference::Full, page);
    let shots = ["states-0", "states-1", "states-2"].map(|name| {
        let shot = stage.shot(name);
        stage.play(Duration::from_millis(700));
        shot
    });
    for (person, id) in cast().enumerate() {
        for state in 0..5 {
            let [a, b, c] = [0, 1, 2].map(|n| cell(&shots[n], 20, state, person as u32));
            let count = |test: &dyn Fn(&Rgba<u8>) -> bool| a.pixels().filter(|p| test(p)).count();
            let moved = changed(&a, &b).max(changed(&b, &c));
            let who = format!("{id}, shape {person} in state {state}");
            if state < 3 {
                let colorful = count(&|pixel| chroma(pixel) > 80);
                assert!(colorful > 250, "{who} has {colorful} colorful pixels");
                assert!(moved > 40, "{who} changes {moved} pixels");
            } else {
                assert_eq!(count(&|pixel| chroma(pixel) > 2), 0, "{who} is gray");
                assert_eq!(moved, 0, "{who} holds still");
                let light = count(&|pixel| pixel[0] > 80);
                assert!(light > 200, "{who} has {light} light pixels");
            }
        }
    }
}

#[test]
fn people_and_agents_are_the_same_circle() {
    let page = || row(10.).children([true, false].map(|agent| portrait("alex", agent, None, 40.)));
    let shot = Stage::new((110., 60.), 2., MotionPreference::Full, page).shot("circles");
    let [agent, person] = [0, 1].map(|n| cell(&shot, 40, n, 0));
    assert!(agent == person);
    for (x, y, pixel) in agent.enumerate_pixels() {
        let page = pixel.0[..3] == [8, 8, 8];
        let radius = (x as f32 - 39.5).hypot(y as f32 - 39.5);
        assert!(radius < 41. || page, "a corner at {x}, {y}");
        assert!(radius > 39. || !page, "a hole at {x}, {y}");
    }
}

#[test]
fn faces_share_one_slow_clock_that_stops_when_nobody_needs_it() {
    let crowd = |state| move || row(4.).children((0..23).map(move |n| face(n, state, 20.)));
    let renders = |motion, build: Box<dyn Fn() -> Div>| {
        let mut stage = Stage::new((200., 200.), 1., motion, build);
        stage.play(SECOND)
    };
    for state in [Presence::Active, Presence::Online, Presence::Away] {
        let count = renders(MotionPreference::Full, Box::new(crowd(state)));
        assert!((19..=21).contains(&count), "{count} renders for 23 faces");
        let count = renders(MotionPreference::Reduced, Box::new(crowd(state)));
        assert_eq!(count, 0, "with reduced motion");
    }
    let count = renders(MotionPreference::Full, Box::new(crowd(Presence::Offline)));
    assert_eq!(count, 0, "nobody is awake");
    let below = || {
        let space = div().h(px(300.)).flex_none();
        let list = div().size_full().overflow_hidden().flex().flex_col();
        list.child(space).child(face(0, Presence::Active, 20.))
    };
    let count = renders(MotionPreference::Full, Box::new(below));
    assert_eq!(count, 0, "scrolled out of view");

    let mut stage = Stage::new(
        (200., 200.),
        1.,
        MotionPreference::Full,
        crowd(Presence::Online),
    );
    assert!(stage.play(SECOND) > 10);
    stage.cx.update(|cx| {
        stage.page.update(cx, |page, cx| {
            page.0 = Box::new(|| div().into_any_element());
            cx.notify();
        })
    });
    assert!(stage.play(SECOND) <= 2, "one more was due when they left");
    assert_eq!(stage.play(SECOND), 0);
}

#[test]
fn with_reduced_motion_the_awake_hold_still_in_color() {
    let page = || row(10.).children(STATES.map(|state| face(12, state, 40.)));
    let mut stage = Stage::new((210., 60.), 2., MotionPreference::Reduced, page);
    let before = stage.shot("reduced");
    stage.play(SECOND);
    assert!(before == stage.shot("reduced"));
    for n in 0..4 {
        let face = cell(&before, 40, n, 0);
        let colorful = face.pixels().filter(|pixel| chroma(pixel) > 80).count();
        assert_eq!(colorful > 1000, n < 3, "{colorful} in state {n}");
    }
}
