//! The whole app with its real text, drawn by Metal without a window. `WAR_UI_SHOTS=<directory>` keeps the frames.

use std::{cell::Cell, env, ops::Range, path::PathBuf, time::Duration};

use gpui::{
    AnyWindowHandle, AppContext as _, Entity, HeadlessAppContext, Modifiers,
    PlatformHeadlessRenderer, Result, TestAppContext, VisualTestContext,
};
use image::RgbaImage;
use tokio::runtime::Runtime;
use war_motion::MotionPreference;

use super::*;
use crate::{app::Root, demo, input, keys, lists::View, room::BAR, session::Session};

const FRAME: Duration = Duration::from_micros(16_667);

thread_local! {
    /// Shows what GPUI made, without the wave.
    static PLAIN: Cell<bool> = const { Cell::new(false) };
    /// How many glyphs of the last frame were bent.
    static BENT: Cell<usize> = const { Cell::new(0) };
    static COST: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Puts the wave between GPUI and Metal, as `platform::Framed` does in a real window.
struct Through(Box<dyn PlatformHeadlessRenderer>);

impl Through {
    fn show<T>(
        &mut self,
        scene: &Scene,
        show: impl FnOnce(&mut dyn PlatformHeadlessRenderer, &Scene) -> T,
    ) -> T {
        if PLAIN.get() {
            return show(&mut *self.0, scene);
        }
        let (atlas, mut shown) = (self.0.sprite_atlas(), None);
        let start = Instant::now();
        draw(
            None,
            scene,
            || atlas,
            |scene| {
                COST.set(start.elapsed());
                let bent = |sprite: &&MonochromeSprite| {
                    let [[a, b], [c, d]] = sprite.transformation.rotation_scale;
                    (a - 1.).abs().max(b.abs()).max(c.abs()).max((d - 1.).abs()) > 0.001
                };
                BENT.set(scene.monochrome_sprites.iter().filter(bent).count());
                shown = Some(show(&mut *self.0, scene));
            },
        );
        shown.expect("every frame is shown")
    }
}

impl PlatformHeadlessRenderer for Through {
    fn render_scene_to_image(
        &mut self,
        scene: &Scene,
        size: Size<DevicePixels>,
    ) -> Result<RgbaImage> {
        self.show(scene, |metal, scene| {
            metal.render_scene_to_image(scene, size)
        })
    }

    fn render_scene(&mut self, scene: &Scene, size: Size<DevicePixels>) -> Result<()> {
        self.show(scene, |metal, scene| metal.render_scene(scene, size))
    }

    fn sprite_atlas(&self) -> Arc<dyn PlatformAtlas> {
        self.0.sprite_atlas()
    }
}

struct Desktop {
    window: AnyWindowHandle,
    session: Entity<Session>,
    app: HeadlessAppContext,
    _runtime: Runtime,
}

impl Desktop {
    fn open(scene: demo::Scene, scale: f32) -> Self {
        let mut app = HeadlessAppContext::with_platform(
            Arc::new(gpui_platform_apple::AppleTextSystem::new()),
            Arc::new(war_ui::Assets),
            || {
                Ok(gpui_platform::current_headless_renderer()?
                    .map(|metal| Box::new(Through(metal)) as _))
            },
        );
        app.allow_parking();
        let runtime = Runtime::new().expect("Tokio starts");
        let session = app.new(|_| Session::new(runtime.handle().clone(), None));
        app.update(|cx| {
            war_ui::init(cx);
            war_motion::set_preference(MotionPreference::Full, cx);
            input::init(cx);
            keys::init(cx);
            Session::share(session.clone(), cx);
            demo::open(scene, &session, cx);
        });
        let shown = session.clone();
        let window = app.open_window(size(px(1180.), px(760.)), |window, cx| {
            cx.new(|cx| Root::new(shown, window, cx))
        });
        let window = window.expect("a headless window opens").into();
        app.simulate_window_scale_factor_change(window, scale);
        app.run_until_parked();
        let mut this = Self {
            window,
            session,
            app,
            _runtime: runtime,
        };
        this.wait(60);
        this
    }

    fn hands(&self) -> VisualTestContext {
        let mut cx = TestAppContext::single();
        cx.app = self.app.app.clone();
        cx.background_executor = self.app.background_executor.clone();
        cx.foreground_executor = self.app.foreground_executor.clone();
        VisualTestContext::from_window(self.window, &cx)
    }

    fn press(&self, keys: &str) {
        self.hands().simulate_keystrokes(keys);
    }

    fn click(&self, index: usize) {
        let place = with(|stage| stage.sources.borrow()[&index]).center();
        let mut hands = self.hands();
        hands.simulate_mouse_move(place, None, Modifiers::none());
        hands.simulate_click(place, Modifiers::none());
    }

    /// Shows the next frame, and returns how many more the app wants.
    fn frame(&mut self) -> usize {
        self.app.advance_clock(FRAME);
        let asked = self
            .app
            .update_window(self.window, |_, window, cx| window.simulate_next_frame(cx));
        self.app.run_until_parked();
        self.picture();
        asked.expect("the window is open")
    }

    fn wait(&mut self, frames: usize) {
        for _ in 0..frames {
            self.frame();
        }
    }

    fn picture(&mut self) -> RgbaImage {
        self.app
            .capture_screenshot(self.window)
            .expect("Metal draws")
    }

    /// The same frame without the wave.
    fn plain(&mut self) -> RgbaImage {
        PLAIN.set(true);
        let picture = self.picture();
        PLAIN.set(false);
        picture
    }
}

fn with<T>(look: impl FnOnce(&Stage) -> T) -> T {
    look(
        &STAGE
            .with_borrow(Weak::upgrade)
            .expect("a workspace is on screen")
            .borrow(),
    )
}

fn runs() -> bool {
    with(|stage| stage.run.is_some())
}

fn keep(image: &RgbaImage, name: &str) {
    if let Some(directory) = env::var_os("WAR_UI_SHOTS") {
        image
            .save(PathBuf::from(directory).join(format!("wave-{name}.png")))
            .expect("the directory exists");
    }
}

/// How much of these rows differs.
fn changed(a: &RgbaImage, b: &RgbaImage, rows: Range<u32>) -> f32 {
    let all = rows.len() as f32 * a.width() as f32;
    let differ = rows.flat_map(|y| (0..a.width()).map(move |x| (x, y)));
    differ
        .filter(|&(x, y)| a.get_pixel(x, y) != b.get_pixel(x, y))
        .count() as f32
        / all
}

/// How visible a border is between the row and the one above: the mean difference, without the few columns where
/// something of the content begins.
fn border(image: &RgbaImage, row: u32) -> f32 {
    let step = |x| {
        let (a, b) = (image.get_pixel(x, row - 1).0, image.get_pixel(x, row).0);
        (0..3)
            .map(|i| a[i].abs_diff(b[i]) as f32)
            .fold(0., f32::max)
    };
    let mut steps: Vec<f32> = (0..image.width()).map(step).collect();
    steps.sort_by(f32::total_cmp);
    steps.truncate(steps.len() * 98 / 100);
    steps.iter().sum::<f32>() / steps.len() as f32
}

/// The glyphs and icons in the header.
fn header(scene: &Scene, bar: ScaledPixels) -> Vec<(AtlasTile, Rect)> {
    let sprites = scene.monochrome_sprites.iter();
    let glyphs = sprites.map(|s| (s.tile, moved(&s.transformation, s.bounds)));
    glyphs
        .filter(|(_, bounds)| bounds.center().y < bar)
        .collect()
}

/// The wave passes through the header, and leaves its controls where they are and on top.
fn check_header(desktop: &mut Desktop, picture: &RgbaImage, name: &str) {
    let plain = desktop.plain();
    let scale = picture.height() as f32 / 760.;
    let bar = (f32::from(BAR) * scale) as u32;
    let edge = border(picture, bar);
    assert!(border(&plain, bar) == 0., "{name}: a line below the header");
    assert!(edge < 2.5, "{name}: a border of {edge} below the header");

    // The picture without the wave has just been taken, but `bent` is still the frame before it.
    with(|stage| {
        let bar = stage.bar.scale(stage.scale);
        let still = stage
            .run
            .as_ref()
            .expect("it runs")
            .still
            .map(|control| control.scale(stage.scale));
        let (controls, shown) = (header(&stage.seen, bar), header(&stage.bent, bar));
        assert!(controls.len() > 30, "{name}: {} glyphs", controls.len());
        let mut sharp = 0;
        for (tile, bounds) in controls {
            let same = shown.iter().filter(|(t, _)| *t == tile);
            let off = same.map(|(_, to)| (to.center() - bounds.center()).map(|v| v.0));
            let off = off.map(|by| by.x.hypot(by.y)).fold(f32::INFINITY, f32::min) / stage.scale;
            assert!(
                off <= 10.,
                "{name}: a control moves {off} pixels away from where it is clicked"
            );
            if still
                .iter()
                .any(|control| control.contains(&bounds.center()))
            {
                assert!(off == 0., "{name}: the pressed control moves {off} pixels");
                sharp += 1;
            }
        }
        assert!(sharp >= 10, "{name}: {sharp} glyphs of the pressed control");
        // The label of the open tab is opaque. If the light were above it, it would have another color.
        for control in still {
            let (from, to) = (control.origin, control.bottom_right());
            for y in from.y.0 as u32..to.y.0 as u32 {
                for x in from.x.0 as u32..to.x.0 as u32 {
                    if plain.get_pixel(x, y).0[..3] == [0xdc; 3] {
                        assert_eq!(
                            picture.get_pixel(x, y),
                            plain.get_pixel(x, y),
                            "{name}: {x}, {y}"
                        );
                    }
                }
            }
        }
    });
}

/// Follows one wave to its end.
fn follow(desktop: &mut Desktop, name: &str) {
    let (mut bent, mut top, mut bar, mut view) = (0, 0f32, 0f32, 0f32);
    for index in 1..=40 {
        desktop.frame();
        let picture = desktop.picture();
        if index <= 30 {
            keep(&picture, &format!("{name}-{index:02}"));
        }
        if !runs() {
            assert!(index > 10, "{name} is over after {index} frames");
            assert!(picture == desktop.plain(), "{name} leaves something behind");
            assert!(bent > 10, "{name} bends {bent} glyphs");
            assert!(top > 0.5, "{name} changes {top} of the top of the window");
            assert!(bar > 0.5, "{name} changes {bar} of the header");
            assert!(view > 0.5, "{name} changes {view} of the content");
            assert_eq!(
                with(|stage| (stage.bent.len(), stage.light.is_some())),
                (0, false)
            );
            return;
        }
        bent = bent.max(BENT.get());
        check_header(desktop, &picture, &format!("{name}-{index:02}"));
        let plain = desktop.plain();
        let below = f32::from(BAR) as u32 * picture.height() / 760;
        // Below the thin line on the edge of the window.
        top = top.max(changed(&picture, &plain, 4..8));
        bar = bar.max(changed(&picture, &plain, 0..below));
        view = view.max(changed(&picture, &plain, below..picture.height()));
    }
    panic!("{name} does not end");
}

#[test]
fn a_wave_carries_one_view_into_the_next_through_the_header() {
    let mut desktop = Desktop::open(demo::Scene::Inbox, 2.);
    keep(&desktop.picture(), "before");
    desktop.click(View::Tasks.wave_index());
    follow(&mut desktop, "forward");
    desktop.press("1");
    follow(&mut desktop, "back");
    desktop.press("4");
    follow(&mut desktop, "keyboard");
}

#[test]
fn an_empty_workspace_shows_the_same_wave() {
    let mut desktop = Desktop::open(demo::Scene::Empty, 1.);
    desktop.press("1");
    desktop.wait(60);
    desktop.click(View::Tasks.wave_index());
    follow(&mut desktop, "empty-forward");
    desktop.click(0);
    follow(&mut desktop, "empty-back");
}

#[test]
fn the_header_is_clicked_during_a_wave() {
    let mut desktop = Desktop::open(demo::Scene::Inbox, 1.);
    let from = |index: usize| {
        with(|stage| {
            stage
                .run
                .as_ref()
                .is_some_and(|run| run.still[1] == stage.sources.borrow()[&index])
        })
    };
    desktop.click(View::Tasks.wave_index());
    for view in [View::Inbox.wave_index(), 0, View::Tasks.wave_index()] {
        desktop.wait(5);
        assert!(runs() && !from(view));
        desktop.click(view);
        assert!(from(view), "the click does not arrive");
    }
}

#[test]
fn a_still_window_costs_nothing() {
    let mut desktop = Desktop::open(demo::Scene::Empty, 1.);
    desktop.press("2");
    desktop.wait(60);
    assert!(!runs());
    assert_eq!(
        desktop.frame(),
        0,
        "nothing moves, but something asks for frames"
    );
    // The tab that is open already.
    desktop.click(View::Tasks.wave_index());
    assert!(!runs());
}

#[test]
fn interruptions_stay_bounded() {
    let mut desktop = Desktop::open(demo::Scene::ManyTasks, 1.);
    let mut most = 0;
    for index in 0..60 {
        desktop.press(["3", "2", "4", "1"][index % 4]);
        desktop.wait(1 + index % 3);
        let count = with(|stage| stage.run.as_ref().map_or(0, |run| run.before.len()));
        most = most.max(count);
        if index == 6 {
            keep(&desktop.picture(), "interrupted");
        }
    }
    println!("at most {most} primitives of the view before");
    assert!(most > 0 && most < MOST_PRIMITIVES);
    desktop.wait(40);
    assert!(!runs());
    assert!(desktop.picture() == desktop.plain());
}

#[test]
fn a_wave_ends_at_once_when_its_place_or_its_view_is_gone() {
    let empty =
        || with(|stage| stage.frame.is_none() && stage.seen.len() == 0 && stage.run.is_none());
    let mut desktop = Desktop::open(demo::Scene::Inbox, 1.);
    let start = |desktop: &mut Desktop, key: &str| {
        desktop.press(key);
        desktop.wait(4);
        assert!(runs());
    };

    start(&mut desktop, "3");
    desktop.hands().simulate_resize(size(px(1000.), px(700.)));
    desktop.wait(1);
    assert!(!runs(), "resized");
    start(&mut desktop, "1");
    desktop
        .app
        .simulate_window_scale_factor_change(desktop.window, 2.);
    desktop.wait(1);
    assert!(!runs(), "another display");

    // What can show a secret is not remembered.
    for keys in ["cmd-k", "cmd-,", "cmd-n"] {
        start(&mut desktop, if keys == "cmd-," { "1" } else { "3" });
        desktop.press(keys);
        desktop.wait(1);
        assert!(empty(), "{keys}");
        desktop.press("escape");
        desktop.wait(2);
        desktop.press("1");
        desktop.wait(40);
        desktop.press("2");
        desktop.wait(40);
    }

    desktop
        .app
        .update(|cx| war_motion::set_preference(MotionPreference::Reduced, cx));
    desktop.press("3");
    desktop.wait(1);
    assert!(empty(), "reduced motion");
    assert!(desktop.picture() == desktop.plain());
    desktop
        .app
        .update(|cx| war_motion::set_preference(MotionPreference::Full, cx));
    desktop.press("2");
    desktop.wait(2);

    // The workspace is left in the middle of a wave.
    start(&mut desktop, "4");
    let session = desktop.session.clone();
    session.update(&mut desktop.app, |session, cx| session.onboard(cx));
    assert!(empty(), "before the next frame");
    desktop.wait(1);
    // The room waits behind the onboarding, in case somebody comes back.
    assert!(empty(), "onboarding");
    assert!(desktop.picture() == desktop.plain());
    let window = desktop.window;
    desktop
        .app
        .update_window(window, |_, window, _| window.remove_window())
        .expect("the window is open");
    desktop.app.run_until_parked();
    assert!(
        STAGE.with_borrow(Weak::upgrade).is_none(),
        "the window is closed, but its last frame is not gone"
    );
}

/// See docs/wave.md.
#[test]
#[ignore = "a measurement"]
fn cost() {
    let mut desktop = Desktop::open(demo::Scene::ManyTasks, 2.);
    desktop.press("3");
    desktop.wait(60);
    println!("the same frame again: {:?}", COST.get());
    for key in ["4", "3"] {
        desktop.press(key);
        let costs: Vec<_> = (0..30)
            .map(|_| (desktop.frame(), COST.get().as_micros()).1)
            .collect();
        println!(
            "a wave: {costs:?} µs per frame, {} glyphs",
            with(|stage| stage.seen.monochrome_sprites.len())
        );
    }
}
