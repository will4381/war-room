//! Silent: the output of a test build only writes down what it was asked to play.

use gpui::{Context, Empty, TestAppContext, VisualTestContext, px};

use super::*;

const ALL: [Cue; 9] = [
    Cue::Navigate,
    Cue::Select,
    Cue::Arrival,
    Cue::Discovery,
    Cue::Decision,
    Cue::Objective,
    Cue::Deployed,
    Cue::Assignment,
    Cue::Question,
];

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// An active window, and audio with these settings.
fn start(settings: AudioSettings, cx: &mut TestAppContext) -> &mut VisualTestContext {
    let (_, cx) = cx.add_window_view(|_, _| Page);
    cx.update(|window, cx| {
        window.activate_window();
        install(settings, cx);
    });
    cx.run_until_parked();
    cx
}

fn ask(cx: &mut VisualTestContext, cues: &[Cue]) {
    cx.update(|_, cx| cues.iter().for_each(|cue| play(*cue, cx)));
}

/// Asks, lets the burst end, and returns what was heard since the last time.
fn hear(cx: &mut VisualTestContext, cues: &[Cue]) -> Vec<Cue> {
    ask(cx, cues);
    pass(cx, GATHER);
    heard(cx)
}

fn heard(cx: &mut VisualTestContext) -> Vec<Cue> {
    let heard = cx.update(|_, cx| std::mem::take(&mut cx.global_mut::<Audio>().output.heard));
    heard.into_iter().map(|(cue, _)| cue).collect()
}

fn pass(cx: &mut VisualTestContext, time: Duration) {
    cx.executor().advance_clock(time);
    cx.run_until_parked();
}

#[test]
fn samples_are_restrained_and_distinct() {
    let sounds = ALL.map(|cue| (cue, render(cue)));
    for (cue, samples) in &sounds {
        assert_eq!(*samples, render(*cue), "{cue:?} is not deterministic");
        assert!(samples.iter().all(|s| s.is_finite()), "{cue:?}");
        let peak = samples.iter().fold(0f32, |max, s| max.max(s.abs()));
        assert!((0.1..=0.33).contains(&peak), "{cue:?} peaks at {peak}");
        let ms = samples.len() as u32 * 1000 / RATE;
        let longest = if cue.is_interface() { 90 } else { 650 };
        assert!((30..=longest).contains(&ms), "{cue:?} takes {ms} ms");
        // No click at either end, and no offset that would move the speaker.
        assert!(samples[0].abs() < 0.01, "{cue:?} starts at {}", samples[0]);
        assert_eq!(samples.last(), Some(&0.), "{cue:?}");
        let mean = samples.iter().sum::<f32>() / samples.len() as f32;
        assert!(mean.abs() < 0.01, "{cue:?} has an offset of {mean}");
    }
    let energy = |s: &[f32]| s.iter().map(|s| s * s).sum::<f32>().sqrt();
    for (i, (a, x)) in sounds.iter().enumerate() {
        for (b, y) in &sounds[..i] {
            let dot: f32 = x.iter().zip(y).map(|(x, y)| x * y).sum();
            let alike = dot.abs() / (energy(x) * energy(y));
            assert!(alike < 0.5, "{a:?} and {b:?} are alike: {alike}");
        }
    }
}

#[test]
fn macos_reads_every_sound() {
    for cue in ALL {
        let samples = render(cue);
        let sound = sound(cue).unwrap_or_else(|| panic!("{cue:?} is not a sound"));
        let seconds = samples.len() as f64 / f64::from(RATE);
        assert!((sound.duration() - seconds).abs() < 0.001, "{cue:?}");
        assert!(!sound.isPlaying());
    }
}

#[test]
fn settings_survive_a_file() {
    let settings = AudioSettings {
        muted: true,
        interface: Level::Off,
        silenced: [Cue::Arrival].into(),
        ..Default::default()
    };
    let json = serde_json::to_string(&settings).unwrap();
    assert_eq!(
        serde_json::from_str::<AudioSettings>(&json).unwrap(),
        settings
    );
    // Written before there were sounds.
    assert_eq!(
        serde_json::from_str::<AudioSettings>("{}").unwrap(),
        AudioSettings::default()
    );
}

#[test]
fn a_steady_stream_grows_quieter_and_then_recovers() {
    let start = Instant::now();
    let mut pace = Pace::default();
    let sounded: Vec<_> = (0..200)
        .filter(|s| pace.notification(Cue::Assignment, start + Duration::from_secs(*s)))
        .collect();
    assert_eq!(sounded, [0, 4, 12, 28, 60, 120, 180]);
    let later = start + Duration::from_secs(180) + LONGEST_REST * 2;
    assert!(pace.notification(Cue::Assignment, later));
    assert!(pace.notification(Cue::Assignment, later + REST));
}

#[gpui::test]
fn a_burst_is_one_sound(cx: &mut TestAppContext) {
    let cx = start(AudioSettings::default(), cx);
    ask(cx, &[Cue::Arrival, Cue::Assignment, Cue::Arrival]);
    assert_eq!(heard(cx), []);
    pass(cx, GATHER);
    assert_eq!(heard(cx), [Cue::Assignment]);
    // Only something more urgent is worth another sound so soon.
    assert_eq!(hear(cx, &[Cue::Assignment, Cue::Decision]), []);
    assert_eq!(hear(cx, &[Cue::Question]), [Cue::Question]);
    // What was dropped does not come back later.
    pass(cx, LONGEST_REST);
    assert_eq!(heard(cx), []);
    assert_eq!(hear(cx, &[Cue::Arrival]), [Cue::Arrival]);
}

#[gpui::test]
fn a_held_key_sounds_once(cx: &mut TestAppContext) {
    let cx = start(AudioSettings::default(), cx);
    for _ in 0..20 {
        ask(cx, &[Cue::Navigate]);
        pass(cx, GESTURE / 2);
    }
    assert_eq!(heard(cx), [Cue::Navigate]);
    pass(cx, GESTURE);
    ask(cx, &[Cue::Select]);
    assert_eq!(heard(cx), [Cue::Select]);
}

#[gpui::test]
fn settings_decide_what_is_heard(cx: &mut TestAppContext) {
    let settings = AudioSettings {
        interface: Level::Off,
        notifications: Level::High,
        silenced: [Cue::Arrival].into(),
        ..Default::default()
    };
    let cx = start(settings.clone(), cx);
    // A silenced kind does not use up the silence of the others.
    assert_eq!(hear(cx, &[Cue::Navigate, Cue::Arrival]), []);
    ask(cx, &[Cue::Discovery]);
    pass(cx, GATHER);
    let loud = cx.update(|_, cx| cx.global::<Audio>().output.heard.clone());
    assert_eq!(loud, [(Cue::Discovery, 1.)]);
    heard(cx);

    // Muting ends the burst that was still gathering.
    ask(cx, &[Cue::Question]);
    let muted = AudioSettings {
        muted: true,
        ..settings
    };
    cx.update(|_, cx| configure(muted, cx));
    pass(cx, GATHER);
    assert_eq!(hear(cx, &ALL), []);
    assert!(cx.update(|_, cx| cx.global::<Audio>().output.stopped));
}

#[gpui::test]
fn an_inactive_window_is_silent(cx: &mut TestAppContext) {
    let cx = start(AudioSettings::default(), cx);
    // Leaving while a burst gathers counts too.
    ask(cx, &[Cue::Question]);
    cx.deactivate_window();
    pass(cx, GATHER);
    assert_eq!(heard(cx), []);
    assert_eq!(hear(cx, &ALL), []);
    let settings = AudioSettings {
        in_background: true,
        ..Default::default()
    };
    cx.update(|_, cx| configure(settings, cx));
    assert_eq!(hear(cx, &ALL), [Cue::Question]);
}

#[gpui::test]
fn without_install_nothing_happens(cx: &mut TestAppContext) {
    cx.update(|cx| {
        play(Cue::Question, cx);
        configure(AudioSettings::default(), cx);
        assert!(!cx.has_global::<Audio>());
    });
}

struct Rows(AudioSettings);

impl Render for Rows {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let this = cx.weak_entity();
        controls(
            &self.0,
            false,
            Button::new("customize", "Customize"),
            move |settings, _, cx| {
                this.update(cx, |this, cx| {
                    this.0 = settings.clone();
                    cx.notify();
                })
                .ok();
            },
        )
    }
}

#[gpui::test]
fn the_controls_change_settings(cx: &mut TestAppContext) {
    cx.update(war_ui::init);
    let (rows, cx) = cx.add_window_view(|_, _| Rows(AudioSettings::default()));
    cx.run_until_parked();
    // The only checkbox of the first row.
    let click = |cx: &mut VisualTestContext| {
        cx.simulate_click(gpui::point(px(170.), px(22.)), gpui::Modifiers::default());
        cx.run_until_parked();
    };
    click(cx);
    assert!(rows.read_with(cx, |rows, _| rows.0.muted));
    click(cx);
    assert_eq!(
        rows.read_with(cx, |rows, _| rows.0.clone()),
        AudioSettings::default()
    );
}
