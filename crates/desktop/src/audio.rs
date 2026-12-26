//! The sounds of War Room: short contacts of dry material and air, never notes. Every sample is computed here the first
//! time it is needed, and `NSSound` plays it without blocking. Nothing runs while nothing sounds.

use std::{
    collections::BTreeSet,
    f32::consts::{PI, TAU},
    rc::Rc,
    time::{Duration, Instant},
};

use gpui::{App, Div, Global, Role, Task, Window, div, prelude::*, px};
use serde::{Deserialize, Serialize};
use war_ui::{checkbox, color, tab};

// ---------------------------------------------------------------- settings

/// Notifications are in order of urgency. In a burst, the most urgent one is heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Cue {
    /// Moved to another view, page or task.
    Navigate,
    /// Chose or toggled something in place.
    Select,
    /// Somebody joined the room.
    Arrival,
    /// A finding was recorded.
    Discovery,
    /// Something was decided.
    Decision,
    /// An objective is complete.
    Objective,
    /// A deployment went out.
    Deployed,
    /// Work was assigned to the user.
    Assignment,
    /// Somebody waits for an answer from the user.
    Question,
}

impl Cue {
    const NOTIFICATIONS: [(Self, &str); 7] = [
        (Self::Question, "Questions"),
        (Self::Assignment, "Assignments"),
        (Self::Deployed, "Deployments"),
        (Self::Objective, "Completed objectives"),
        (Self::Decision, "Decisions"),
        (Self::Discovery, "Discoveries"),
        (Self::Arrival, "Arrivals"),
    ];

    fn is_interface(self) -> bool {
        matches!(self, Self::Navigate | Self::Select)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Off,
    Low,
    Medium,
    High,
}

impl Level {
    const ALL: [(Self, &str); 4] = [
        (Self::Off, "Off"),
        (Self::Low, "Low"),
        (Self::Medium, "Medium"),
        (Self::High, "High"),
    ];

    fn volume(self) -> f32 {
        match self {
            Self::Off => 0.,
            Self::Low => 0.3,
            Self::Medium => 0.6,
            Self::High => 1.,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Silences everything, and keeps the other choices for later.
    pub muted: bool,
    pub interface: Level,
    pub notifications: Level,
    /// Notifications may sound while another app is in front. Interface sounds never do.
    pub in_background: bool,
    /// Notifications that make no sound.
    pub silenced: BTreeSet<Cue>,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            muted: false,
            interface: Level::Low,
            notifications: Level::Medium,
            in_background: false,
            silenced: BTreeSet::new(),
        }
    }
}

impl AudioSettings {
    /// How loud a cue is now. `None` is silence.
    fn volume(&self, cue: Cue, active: bool) -> Option<f32> {
        let (level, inactive) = match cue.is_interface() {
            true => (self.interface, false),
            false => (self.notifications, self.in_background),
        };
        let heard = !self.muted
            && level != Level::Off
            && (active || inactive)
            && !self.silenced.contains(&cue);
        heard.then(|| level.volume())
    }
}

// ---------------------------------------------------------------- pacing

/// Notifications that arrive together become one sound.
const GATHER: Duration = Duration::from_millis(140);
/// Interface sounds closer together than this are one gesture, such as a held arrow key.
const GESTURE: Duration = Duration::from_millis(120);
/// The silence after a notification. It doubles while they keep coming, up to `LONGEST_REST`.
const REST: Duration = Duration::from_secs(4);
const LONGEST_REST: Duration = Duration::from_secs(60);

/// Decides what is worth hearing. It has no clock of its own.
#[derive(Default)]
struct Pace {
    gesture: Option<Instant>,
    /// The last notification that sounded, when, and how long the silence after it is.
    last: Option<(Cue, Instant, Duration)>,
}

impl Pace {
    /// Every attempt extends the gesture, so a held key sounds once.
    fn interface(&mut self, now: Instant) -> bool {
        let before = self.gesture.replace(now);
        before.is_none_or(|before| now.duration_since(before) >= GESTURE)
    }

    /// Only something more urgent interrupts the silence.
    fn notification(&mut self, cue: Cue, now: Instant) -> bool {
        let rest = match self.last {
            Some((last, at, rest)) => {
                let since = now.duration_since(at);
                if since < rest && cue <= last {
                    return false;
                }
                if since < LONGEST_REST * 2 {
                    (rest * 2).min(LONGEST_REST)
                } else {
                    REST
                }
            }
            None => REST,
        };
        self.last = Some((cue, now, rest));
        true
    }
}

// ---------------------------------------------------------------- playing

struct Audio {
    settings: AudioSettings,
    pace: Pace,
    /// The most urgent notification of the current burst, and the one-shot timer that ends the burst.
    gathering: Option<(Cue, Task<()>)>,
    output: Output,
}

impl Global for Audio {}

/// Until this is called, `play` does nothing.
pub fn install(settings: AudioSettings, cx: &mut App) {
    cx.set_global(Audio {
        settings,
        pace: Pace::default(),
        gathering: None,
        output: Output::default(),
    });
}

/// Applies changed settings. Muting also ends what is sounding. Equal settings cost nothing.
pub fn configure(settings: AudioSettings, cx: &mut App) {
    if cx
        .try_global::<Audio>()
        .is_none_or(|audio| audio.settings == settings)
    {
        return;
    }
    let audio = cx.global_mut::<Audio>();
    if settings.muted {
        audio.gathering = None;
        audio.output.stop();
    }
    audio.settings = settings;
}

/// Asks for a sound and returns at once. Call it for every event: bursts and repeats are thinned out here.
pub fn play(cue: Cue, cx: &mut App) {
    if !cx.has_global::<Audio>() {
        return;
    }
    let active = cx.active_window().is_some();
    let now = cx.background_executor().now();
    let audio = cx.global_mut::<Audio>();
    let Some(volume) = audio.settings.volume(cue, active) else {
        return;
    };
    if cue.is_interface() {
        if audio.pace.interface(now) {
            audio.output.play(cue, volume);
        }
        return;
    }
    if let Some((gathered, _)) = &mut audio.gathering {
        *gathered = cue.max(*gathered);
        return;
    }
    let timer = cx.background_executor().timer(GATHER);
    let task = cx.spawn(async move |cx| {
        timer.await;
        cx.update(finish_burst);
    });
    cx.global_mut::<Audio>().gathering = Some((cue, task));
}

fn finish_burst(cx: &mut App) {
    let active = cx.active_window().is_some();
    let now = cx.background_executor().now();
    let audio = cx.global_mut::<Audio>();
    let Some((cue, task)) = audio.gathering.take() else {
        return;
    };
    // This runs inside that task, which is about to end by itself.
    task.detach();
    // The settings or the window may have changed since.
    if let Some(volume) = audio.settings.volume(cue, active)
        && audio.pace.notification(cue, now)
    {
        audio.output.play(cue, volume);
    }
}

/// Tests write down what would sound.
#[cfg(test)]
#[derive(Default)]
struct Output {
    heard: Vec<(Cue, f32)>,
    stopped: bool,
}

#[cfg(test)]
impl Output {
    fn play(&mut self, cue: Cue, volume: f32) {
        self.heard.push((cue, volume));
    }

    fn stop(&mut self) {
        self.stopped = true;
    }
}

#[cfg(not(test))]
#[derive(Default)]
struct Output {
    /// Made on first use, then kept: all of them together are a few hundred kilobytes.
    sounds: std::collections::BTreeMap<Cue, objc2::rc::Retained<objc2_app_kit::NSSound>>,
}

#[cfg(not(test))]
impl Output {
    fn play(&mut self, cue: Cue, volume: f32) {
        use std::collections::btree_map::Entry;
        let sound = match self.sounds.entry(cue) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => match sound(cue) {
                Some(sound) => entry.insert(sound),
                None => return,
            },
        };
        sound.setVolume(volume);
        // Returns immediately. Without an output device it does nothing, which is all we could do as well.
        sound.play();
    }

    fn stop(&mut self) {
        for sound in self.sounds.values() {
            sound.stop();
        }
    }
}

/// Makes the native sound without playing it.
fn sound(cue: Cue) -> Option<objc2::rc::Retained<objc2_app_kit::NSSound>> {
    use objc2::AnyThread;
    let data = objc2_foundation::NSData::with_bytes(&wav(&render(cue)));
    objc2_app_kit::NSSound::initWithData(objc2_app_kit::NSSound::alloc(), &data)
}

// ---------------------------------------------------------------- synthesis

const RATE: u32 = 48_000;
/// How long a contact is computed after its attack, in decays. It has faded by 52 dB then.
const TAIL: f32 = 6.;
/// The ends of a sound fade to exact silence, so that it cannot click.
const FADE: usize = RATE as usize / 250;

/// One contact: a struck body with the uneven partials of a solid bar, and the air it moves.
struct Contact {
    /// Milliseconds.
    at: f32,
    attack: f32,
    decay: f32,
    /// The pitch of the body and the center of the air slide from the first to the second.
    hz: (f32, f32),
    /// 0 is only body, 1 is only air.
    air: f32,
    gain: f32,
}

const fn contact(at: f32, attack: f32, decay: f32, hz: (f32, f32), air: f32, gain: f32) -> Contact {
    Contact {
        at,
        attack,
        decay,
        hz,
        air,
        gain,
    }
}

/// The peak of a sound at full volume, and its contacts.
fn recipe(cue: Cue) -> (f32, Vec<Contact>) {
    match cue {
        // A fingertip passes over paper.
        Cue::Navigate => (0.12, vec![contact(0., 3., 7., (1500., 1000.), 0.92, 1.)]),
        // A small key seats.
        Cue::Select => (
            0.16,
            vec![
                contact(0., 1., 4., (2300., 1700.), 0.7, 0.6),
                contact(9., 1., 9., (430., 290.), 0.25, 1.),
            ],
        ),
        // Two steps, the second one closer.
        Cue::Arrival => (
            0.22,
            vec![
                contact(0., 5., 20., (310., 210.), 0.6, 0.45),
                contact(135., 4., 26., (370., 230.), 0.5, 1.),
            ],
        ),
        // Grit turns over and catches the light, unevenly.
        Cue::Discovery => (
            0.2,
            vec![
                contact(0., 2., 9., (2150., 2080.), 0.5, 0.5),
                contact(47., 1., 12., (3270., 3190.), 0.35, 0.8),
                contact(74., 1., 8., (1730., 1690.), 0.55, 0.6),
                contact(151., 1., 24., (2790., 2740.), 0.3, 1.),
            ],
        ),
        // One stamp: the desk, and the ink block on it.
        Cue::Decision => (
            0.32,
            vec![
                contact(0., 1., 8., (980., 610.), 0.6, 0.6),
                contact(4., 2., 38., (185., 118.), 0.12, 1.),
            ],
        ),
        // Two bolts slide home, and the door settles.
        Cue::Objective => (
            0.32,
            vec![
                contact(0., 1., 8., (1240., 900.), 0.6, 0.5),
                contact(82., 1., 10., (860., 620.), 0.5, 0.65),
                contact(190., 3., 62., (225., 142.), 0.2, 1.),
            ],
        ),
        // Air gathers, leaves, and the latch falls behind it.
        Cue::Deployed => (
            0.28,
            vec![
                contact(0., 210., 34., (260., 2500.), 1., 1.),
                contact(290., 1., 26., (290., 170.), 0.3, 0.7),
            ],
        ),
        // A folder lands on the desk and its pages follow.
        Cue::Assignment => (
            0.32,
            vec![
                contact(0., 2., 30., (240., 128.), 0.3, 1.),
                contact(38., 18., 26., (1900., 850.), 1., 0.5),
            ],
        ),
        // Knuckles on wood, then a lift that stays open.
        Cue::Question => (
            0.32,
            vec![
                contact(0., 1., 15., (590., 480.), 0.3, 0.9),
                contact(108., 1., 17., (640., 520.), 0.3, 1.),
                contact(150., 70., 30., (620., 2100.), 1., 0.45),
            ],
        ),
    }
}

/// Mono samples between -1 and 1. The same cue always gives the same ones.
fn render(cue: Cue) -> Vec<f32> {
    let (peak, contacts) = recipe(cue);
    let samples = |ms: f32| (ms * RATE as f32 / 1000.) as usize;
    let end = |c: &Contact| c.at + c.attack + c.decay * TAIL;
    let mut out = vec![0f32; samples(contacts.iter().map(end).fold(0., f32::max))];
    let mut seed = 0x9e37_79b9_u32 ^ (cue as u32 + 1).wrapping_mul(0x85eb_ca51);
    for c in &contacts {
        let length = samples(end(c) - c.at);
        let mut phase = 0f32;
        // The two states of a band-pass filter.
        let (mut s1, mut s2) = (0f32, 0f32);
        for (i, out) in out[samples(c.at)..].iter_mut().take(length).enumerate() {
            let ms = i as f32 * 1000. / RATE as f32;
            let hz = c.hz.0 * (c.hz.1 / c.hz.0).powf(i as f32 / length as f32);
            let level = if ms < c.attack {
                (ms / c.attack * PI / 2.).sin().powi(2)
            } else {
                (-(ms - c.attack) / c.decay).exp()
            };

            phase += hz / RATE as f32;
            // The higher partials of a bar die first.
            let partial = |ratio: f32| (TAU * phase * ratio).sin() * level.powf(ratio);
            let body = partial(1.) + 0.35 * partial(2.76) + 0.12 * partial(5.4);

            // Xorshift.
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let noise = seed as f32 / u32::MAX as f32 * 2. - 1.;
            let g = (PI * hz / RATE as f32).tan();
            let k = 0.8;
            let band = (s1 + g * (noise - s2)) / (1. + g * (g + k));
            let low = s2 + g * band;
            (s1, s2) = (2. * band - s1, 2. * low - s2);

            // Narrow low bands carry less of the noise. This evens them out.
            let air = band * level * (3000. / hz).sqrt();
            *out += c.gain * (body * (1. - c.air) + air * c.air);
        }
    }
    let loudest = out.iter().fold(f32::EPSILON, |max, s| max.max(s.abs()));
    let length = out.len();
    for (i, sample) in out.iter_mut().enumerate() {
        let fade = ((length - 1 - i) as f32 / FADE as f32).min(1.);
        *sample *= peak / loudest * fade;
    }
    out
}

/// 16-bit mono PCM.
fn wav(samples: &[f32]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut out = Vec::with_capacity(44 + size as usize);
    out.extend(b"RIFF");
    out.extend((36 + size).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // channels
    out.extend(RATE.to_le_bytes());
    out.extend((RATE * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes()); // bytes per frame
    out.extend(16u16.to_le_bytes()); // bits per sample
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    for sample in samples {
        out.extend(((sample.clamp(-1., 1.) * 32767.).round() as i16).to_le_bytes());
    }
    out
}

// ---------------------------------------------------------------- controls

/// The rows for Settings. `on_change` gets the complete new settings: save them, and pass them to `configure`.
pub fn controls(
    settings: &AudioSettings,
    on_change: impl Fn(AudioSettings, &mut Window, &mut App) + 'static,
) -> Div {
    let on_change = Rc::new(on_change);
    // What a control does to a copy of the settings that are shown.
    let edit = |edit: &dyn Fn(&mut AudioSettings)| {
        let mut next = settings.clone();
        edit(&mut next);
        let on_change = on_change.clone();
        move |_: &gpui::ClickEvent, window: &mut Window, cx: &mut App| {
            on_change(next.clone(), window, cx)
        }
    };
    let sound = checkbox("audio-on", !settings.muted, "Play sounds")
        .ml(px(-5.))
        .on_click(edit(&|s| s.muted = !s.muted));
    let all = div().w_full().child(line("Sound").child(sound));
    if settings.muted {
        return all;
    }
    let levels = |name: &'static str, now: Level, set: fn(&mut AudioSettings, Level)| {
        line(name).children(Level::ALL.map(|(level, label)| {
            tab(format!("audio-{name}-{label}"), label, now == level)
                .role(Role::RadioButton)
                .aria_label(format!("{name} sounds: {label}"))
                .on_click(edit(&|s| set(s, level)))
        }))
    };
    let all = all
        .child(levels("Interface", settings.interface, |s, level| {
            s.interface = level
        }))
        .child(levels(
            "Notifications",
            settings.notifications,
            |s, level| s.notifications = level,
        ));
    if settings.notifications == Level::Off {
        return all;
    }
    let background = checkbox(
        "audio-background",
        settings.in_background,
        "Also while another app is in front",
    );
    let kinds = Cue::NOTIFICATIONS.map(|(cue, label)| {
        checkbox(label, !settings.silenced.contains(&cue), label).on_click(edit(&|s| {
            if !s.silenced.remove(&cue) {
                s.silenced.insert(cue);
            }
        }))
    });
    all.child(
        line("In background").child(
            background
                .ml(px(-5.))
                .on_click(edit(&|s| s.in_background = !s.in_background)),
        ),
    )
    .child(
        line("Notify about").child(
            div()
                .flex_1()
                .min_w_0()
                .ml(px(-5.))
                .py(px(8.))
                .flex()
                .flex_wrap()
                .gap_x(px(10.))
                .children(kinds),
        ),
    )
}

/// The same measures as the other rows in Settings, but it grows with its content.
fn line(label: &'static str) -> Div {
    div()
        .w_full()
        .min_w_0()
        .min_h(px(44.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(6.))
        .border_t_1()
        .border_color(color::FRAME)
        .child(
            div()
                .w(px(154.))
                .flex_none()
                .text_color(color::MUTED)
                .child(label),
        )
}

#[cfg(test)]
mod tests;
