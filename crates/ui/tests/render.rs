//! Renders with Metal, without opening a window. Set `WAR_UI_SHOTS` to a directory to keep the images.

#[path = "../examples/gallery.rs"]
mod gallery;

use std::{sync::Arc, time::Duration};

use gallery::Gallery;
use gpui::{
    AnyWindowHandle, Context, FontStyle, FontWeight, HeadlessAppContext, InputEvent, IntoElement,
    Render, Window, canvas, div, prelude::*, px, size,
};
use image::RgbaImage;
use war_motion::MotionPreference;
use war_ui::*;

#[cfg(target_os = "macos")]
fn main() {
    mark_matches_the_supplied_reference();
    fonts_resolve_to_their_own_faces();
    every_icon_draws_inside_its_box();
    gallery_renders_and_goes_idle();
    println!("render: 4 passed");
}

#[cfg(not(target_os = "macos"))]
fn main() {}

struct Page<F>(F);

impl<E: IntoElement, F: Fn() -> E + 'static> Render for Page<F> {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        (self.0)()
    }
}

fn app() -> HeadlessAppContext {
    let text_system = gpui_platform::current_platform(true).text_system();
    let mut cx = HeadlessAppContext::with_platform(
        text_system,
        Arc::new(Assets),
        gpui_platform::current_headless_renderer,
    );
    cx.update(init);
    cx
}

fn open<V: Render>(
    cx: &mut HeadlessAppContext,
    (width, height): (f32, f32),
    scale: f32,
    build: impl FnOnce(&mut Window, &mut Context<V>) -> V + 'static,
) -> AnyWindowHandle {
    let window = cx
        .open_window(size(px(width), px(height)), |window, cx| {
            cx.new(|cx| build(window, cx))
        })
        .unwrap();
    cx.simulate_window_scale_factor_change(window.into(), scale);
    cx.run_until_parked();
    window.into()
}

fn page<E: IntoElement>(
    cx: &mut HeadlessAppContext,
    side: f32,
    scale: f32,
    render: impl Fn() -> E + 'static,
) -> RgbaImage {
    let window = open(cx, (side, side), scale, |_, _| Page(render));
    cx.capture_screenshot(window).unwrap()
}

/// Delivers up to `limit` frames, 8 ms apart, and returns how many the window asked for.
fn frames(cx: &mut HeadlessAppContext, window: AnyWindowHandle, limit: usize) -> usize {
    (0..limit)
        .take_while(|_| {
            cx.advance_clock(Duration::from_millis(8));
            let asked = cx
                .update_window(window, |_, window, cx| window.simulate_next_frame(cx))
                .unwrap();
            cx.run_until_parked();
            asked > 0
        })
        .count()
}

fn keep(image: &RgbaImage, name: &str) {
    if let Some(directory) = std::env::var_os("WAR_UI_SHOTS") {
        image
            .save(std::path::Path::new(&directory).join(name))
            .unwrap();
    }
}

/// Mean and largest difference in the red channel, out of 255.
fn difference(a: &RgbaImage, b: &RgbaImage) -> (f32, u8) {
    assert_eq!(a.dimensions(), b.dimensions());
    let each = || a.pixels().zip(b.pixels()).map(|(a, b)| a[0].abs_diff(b[0]));
    (
        each().map(f32::from).sum::<f32>() / (a.width() * a.height()) as f32,
        each().max().unwrap(),
    )
}

fn mark_matches_the_supplied_reference() {
    let mut cx = app();
    let reference = image::open(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/mark-reference.png"
    ))
    .unwrap()
    .to_rgba8();
    let black = || div().size_full().bg(gpui::black());

    let asset = page(&mut cx, 112., 1., move || {
        black().child(mark(px(112.), gpui::white()))
    });
    let path = page(&mut cx, 112., 1., move || {
        black().child(
            canvas(
                |_, _, _| (),
                |bounds, _, window, _| paint_mark(bounds, 1., gpui::white(), window),
            )
            .size_full(),
        )
    });
    for (name, image) in [("mark-svg.png", &asset), ("mark-path.png", &path)] {
        keep(image, name);
        let (mean, max) = difference(image, &reference);
        println!("{name}: mean {mean:.3}, max {max}");
        assert!(mean < 0.3 && max < 64, "{name}: mean {mean}, max {max}");
    }
}

fn fonts_resolve_to_their_own_faces() {
    let mut cx = app();
    cx.update(|cx| {
        let text = cx.text_system();
        for family in [FONT, MONO] {
            assert!(text.all_font_names().iter().any(|name| name == family));
        }
        let face = |font: fn() -> gpui::Font, weight, style| {
            text.resolve_font(&gpui::Font {
                weight,
                style,
                ..font()
            })
        };
        let width = |face, letter| text.advance(face, px(100.), letter).unwrap().width;
        let faces = [
            face(sans, FontWeight::NORMAL, FontStyle::Normal),
            face(sans, FontWeight::MEDIUM, FontStyle::Normal),
            face(sans, FontWeight::SEMIBOLD, FontStyle::Normal),
            face(sans, FontWeight::NORMAL, FontStyle::Italic),
            face(sans, FontWeight::SEMIBOLD, FontStyle::Italic),
            face(mono, FontWeight::NORMAL, FontStyle::Normal),
            face(mono, FontWeight::MEDIUM, FontStyle::Normal),
            face(mono, FontWeight::SEMIBOLD, FontStyle::Normal),
            face(mono, FontWeight::NORMAL, FontStyle::Italic),
        ];
        for (ix, a) in faces.iter().enumerate() {
            assert!(!faces[..ix].contains(a), "face {ix} duplicates another");
        }
        assert!(width(faces[0], 'm') > 2. * width(faces[0], 'i'));
        assert!(
            width(faces[0], 'n') < width(faces[1], 'n')
                && width(faces[1], 'n') < width(faces[2], 'n'),
            "each face was cut at its own weight"
        );
        for code in &faces[5..] {
            assert_eq!(width(*code, 'm'), width(faces[5], 'i'));
        }
        for (font, semibold) in [(sans as fn() -> gpui::Font, 2), (mono, 7)] {
            let bold = face(font, FontWeight::BOLD, FontStyle::Normal);
            assert_eq!(bold, faces[semibold], "bold uses SemiBold");
        }
        assert!(!faces.contains(&text.resolve_font(&gpui::font("Menlo"))));
    });
}

fn every_icon_draws_inside_its_box() {
    let mut cx = app();
    for name in Icon::ALL {
        let image = page(&mut cx, 28., 2., move || {
            div()
                .size_full()
                .bg(gpui::black())
                .p(px(4.))
                .child(icon(*name, gpui::white()).size(px(20.)))
        });
        let lit = |x: u32, y: u32| image.get_pixel(x, y)[0] > 128;
        let ink = (0..56 * 56).filter(|i| lit(i % 56, i / 56)).count();
        assert!((20..1200).contains(&ink), "{name:?} has {ink} lit pixels");
        if *name == Icon::Search {
            // The magnifier has a transparent lens even after GPUI tints and rasterizes the SVG.
            let center = 26;
            assert!((20..32).all(|x| (20..32).all(|y| !lit(x, y))));
            assert!(lit(center, 14) && lit(14, center) && lit(39, 39));
        }
        assert!(
            (0..56).all(|i| !lit(i, 0) && !lit(i, 55) && !lit(0, i) && !lit(55, i)),
            "{name:?} spills over"
        );
    }
}

fn gallery_renders_and_goes_idle() {
    let mut cx = app();
    cx.update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
    let window = open(&mut cx, (1180., 760.), 2., Gallery::new);

    frames(&mut cx, window, 34);
    keep(
        &cx.capture_screenshot(window).unwrap(),
        "gallery-entering.png",
    );
    assert!(frames(&mut cx, window, 500) < 100, "entrances finish");
    keep(&cx.capture_screenshot(window).unwrap(), "gallery.png");

    // The loader and transmission loop on the GPU. Settled task marks request no frames, and faces have a slower clock.
    assert_eq!(frames(&mut cx, window, 5), 0);

    // Hover "Delete" and focus the first control from the keyboard.
    cx.update_window(window, |_, window, cx| {
        let position = gpui::point(px(330.), px(334.));
        window.dispatch_event(
            gpui::MouseMoveEvent {
                position,
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
        window.dispatch_keystroke(gpui::Keystroke::parse("tab").unwrap(), cx);
        window.focus_next(cx);
    })
    .unwrap();
    cx.run_until_parked();
    keep(&cx.capture_screenshot(window).unwrap(), "gallery-hover.png");

    let finish = |cx: &mut HeadlessAppContext, done| {
        cx.update_window(window, |view, _, cx| {
            view.downcast::<Gallery>()
                .unwrap()
                .update(cx, |gallery, cx| {
                    gallery.done = done;
                    cx.notify();
                })
        })
        .unwrap();
        cx.run_until_parked();
    };
    finish(&mut cx, true);
    frames(&mut cx, window, 22);
    keep(
        &cx.capture_screenshot(window).unwrap(),
        "gallery-completing.png",
    );
    assert!(frames(&mut cx, window, 500) < 100, "completion finishes");
    keep(&cx.capture_screenshot(window).unwrap(), "gallery-done.png");

    cx.update(|cx| war_motion::set_preference(MotionPreference::Reduced, cx));
    finish(&mut cx, false);
    finish(&mut cx, true);
    assert_eq!(
        frames(&mut cx, window, 5),
        0,
        "reduced motion requests no frames"
    );
    let later = |cx: &mut HeadlessAppContext| {
        cx.advance_clock(Duration::from_millis(700));
        cx.run_until_parked();
        cx.capture_screenshot(window).unwrap()
    };
    let still = later(&mut cx);
    assert_eq!(difference(&still, &later(&mut cx)).1, 0, "nobody moves");
    cx.update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
    let moving = later(&mut cx);
    assert!(difference(&moving, &later(&mut cx)).1 > 60, "faces move");
}
