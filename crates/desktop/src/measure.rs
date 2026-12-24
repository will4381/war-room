//! Real frame times from GPUI's own profiler, for `scripts/measure.sh`. See docs/performance.md.
//!
//! Compiled only with the `measure` feature, and idle unless `WAR_MEASURE` names an output file. It writes that file
//! once, when the app quits: times only, no workspace content.

use std::{
    collections::HashMap,
    env,
    fmt::Write as _,
    fs,
    future::ready,
    path::PathBuf,
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{
    App, Window,
    profiler::{FrameEvent, FrameTimingCollector, set_trace_enabled},
};

/// From `attach` to the forced redraws or the end. The script relies on it.
const SETTLE: Duration = Duration::from_secs(5);

struct Run {
    file: PathBuf,
    main: Instant,
    /// From just before `exec` to `main`, in ms: process creation and the dynamic linker.
    before_main: f64,
}

static RUN: OnceLock<Run> = OnceLock::new();
static LOADED: OnceLock<Instant> = OnceLock::new();
static REDRAW: OnceLock<Instant> = OnceLock::new();

/// The first statement of `main`.
pub fn start() {
    let Some(file) = env::var_os("WAR_MEASURE") else {
        return;
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0., |d| d.as_secs_f64());
    let spawned = env::var("WAR_MEASURE_T0")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(now);
    RUN.set(Run {
        file: file.into(),
        main: Instant::now(),
        before_main: (now - spawned) * 1e3,
    })
    .ok();
    set_trace_enabled(true);
}

/// Inside `run`, before the first window opens.
pub fn attach(cx: &mut App) {
    let Some(run) = RUN.get() else { return };
    let mut frames = FrameTimingCollector::new();
    cx.on_app_quit(move |cx| {
        let text = report(run, frames.collect_unseen()) + &inputs(cx);
        if let Err(error) = fs::write(&run.file, text) {
            eprintln!("measure: {}: {error}", run.file.display());
        }
        ready(())
    })
    .detach();

    // Without a number of seconds, the person who uses the app decides when to quit.
    let Some(seconds) = env::var("WAR_MEASURE_REDRAW")
        .ok()
        .and_then(|s| s.parse().ok())
    else {
        return;
    };
    cx.spawn(async move |cx| {
        cx.background_executor().timer(SETTLE).await;
        if seconds > 0 {
            REDRAW.set(Instant::now()).ok();
            cx.update(|cx| {
                for window in cx.windows() {
                    window.update(cx, |_, window, _| redraw(window)).ok();
                }
            });
            cx.background_executor()
                .timer(Duration::from_secs(seconds))
                .await;
        }
        cx.update(|cx| cx.quit());
    })
    .detach();
}

/// In the root view's `render`, on the branch that draws a loaded workspace. Only the first call counts.
pub fn loaded() {
    if RUN.get().is_some() {
        LOADED.get_or_init(Instant::now);
    }
}

/// Renders every view again for every refresh of the display, without cached views.
fn redraw(window: &mut Window) {
    window.refresh();
    window.on_next_frame(|window, _| redraw(window));
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1e3
}

/// Tab-separated. Points in time are ms since the spawn, and marks come before frames.
fn report(run: &Run, events: Vec<FrameEvent>) -> String {
    let at = |t: Instant| run.before_main + ms(t.saturating_duration_since(run.main));
    let mut out = format!("main\t{:.3}\n", run.before_main);
    for (name, mark) in [("loaded", &LOADED), ("redraw", &REDRAW)] {
        if let Some(t) = mark.get() {
            writeln!(out, "{name}\t{:.3}", at(*t)).ok();
        }
    }
    let mut drawn = HashMap::new();
    for event in events {
        match event {
            FrameEvent::Draw(frame) => drop(drawn.insert(frame.window_id, frame)),
            FrameEvent::Present(present) => {
                let Some(frame) = drawn.remove(&present.window_id) else {
                    continue;
                };
                let start = present.present_start;
                writeln!(
                    out,
                    "frame\t{:.3}\t{:.3}\t{:.3}\t{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{:.3}",
                    at(present.present_end),
                    ms(frame.draw_duration()),
                    ms(present.present_duration()),
                    frame
                        .work(start)
                        .map_or("-".into(), |work| format!("{:.3}", ms(work))),
                    frame
                        .is_late(start)
                        .map_or("-", |late| if late { "1" } else { "0" }),
                    frame.refresh_interval.map_or(0., ms),
                    ms(frame.phases.request_layout),
                    ms(frame.phases.prepaint),
                    ms(frame.phases.paint),
                )
                .ok();
            }
        }
    }
    out
}

/// From the first input event of a frame to the end of its submission, for windows that are still open.
fn inputs(cx: &mut App) -> String {
    let mut out = String::new();
    for window in cx.windows() {
        window
            .update(cx, |_, window, _| {
                let latency = window.input_latency_snapshot().latency_histogram;
                let at = |quantile| latency.value_at_quantile(quantile) as f64 / 1e6;
                if !latency.is_empty() {
                    let (p50, p95, max) = (at(0.5), at(0.95), at(1.));
                    writeln!(
                        out,
                        "input\t{}\t{p50:.3}\t{p95:.3}\t{max:.3}",
                        latency.len()
                    )
                    .ok();
                }
            })
            .ok();
    }
    out
}
