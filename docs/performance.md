# Performance

`scripts/measure.sh` measures the real `war-desktop` process on this Mac. It uses GPUI's own profiler, compiled in only
with the `measure` feature, and counters that macOS keeps for one PID. Nothing runs unless you start it, and nothing is sent anywhere.

Status: **no app measurements yet.** The runner's arithmetic and system counters have been tried on other processes.
`measure.rs` has only been compiled against a stub with GPUI's signatures, not against GPUI.

## Integration

`crates/desktop/Cargo.toml`, under `[features]`. It adds `hdrhistogram` to `Cargo.lock`, so build once without `--locked`:

```toml
# Frame times for scripts/measure.sh. Never enabled in a release. See docs/performance.md.
measure = ["gpui/profiler"]
```

`src/main.rs`:

```rust
#[cfg(feature = "measure")]
mod measure;

fn main() {
    #[cfg(feature = "measure")]
    measure::start();                      // first statement
    gpui_platform::application().run(|cx| {
        #[cfg(feature = "measure")]
        measure::attach(cx);               // before the first window opens
        // …
    });
}
```

In the root view's `render`, on the branch that draws the workspace, which is when `Session::phase()` is `Phase::Ready`:

```rust
#[cfg(feature = "measure")]
crate::measure::loaded();                  // cheap; only the first call counts
```

Call it in `render`, not when the phase changes. GPUI draws and submits in one step, so the next submitted frame is
then the one that contains the workspace. Do not call it for the splash, onboarding or an error.

## Running

Keep two builds: the profiler costs memory and some CPU, so never take idle numbers from a `measure` build.

```sh
cargo build --release -p war-desktop --features demo && cp target/release/war-desktop target/war-plain
cargo build --release -p war-desktop --features demo,measure && cp target/release/war-desktop target/war-measure

scripts/measure.sh launch 11 target/war-measure --demo      # quits by itself after each run
scripts/measure.sh frames 30 target/war-measure --demo      # redraws everything for 30 s, then quits
scripts/measure.sh manual target/war-measure --demo         # scroll, type, switch views; then Cmd-Q
scripts/measure.sh idle 60 target/war-plain --demo          # settles for 15 s, samples for 60 s, then stops the app
```

For production numbers, leave out `--features demo` and `--demo`. The app then opens your real profile and Keychain;
`WAR_CONFIG_DIR` selects another configuration. The runner labels demo results, and they are not production results.

Before a run: AC power, Low Power Mode off, no builds running, the window in front and uncovered. The runner prints the
power state, load and binary hash. Compare results only if machine, display, window size and workload are equal.

- **30 fps caps:** GPUI limits inactive windows and Low Power Mode to 30 fps, and serious heat to 60 fps. A covered window gets no frames.
- **First launch:** `launch` lists run 1 but leaves it out of the summary, because macOS checks new binaries. It is a
  true cold start only right after a reboot.
- **Idle demo:** the demo has agents that are working, whose status dots animate at up to 30 fps. `--demo empty` has none, so it is the baseline.
- **Long `manual` runs:** GPUI keeps the last 16 MiB of frame events. Stay under 5 minutes, or the launch frames are lost.

## What the numbers mean

| Number | Meaning | Kind |
| --- | --- | --- |
| `main` | From just before `exec` to `main` | wall time |
| First / loaded frame | From just before `exec` until GPUI has submitted that frame to Metal. Not yet visible | wall time |
| Work until submitted | From the display's signal, or the change if later, to the start of submission. GPUI's measure of lateness | UI thread, wall time |
| Late | Work took longer than one refresh, or 8.33 ms on displays above 120 Hz | count |
| Draw, and its phases | Rendering, layout and painting into GPUI's scene | UI thread, wall time |
| Submit | Encoding Metal commands. Includes waiting for a free drawable, so a high value is not always CPU work | UI thread, wall time |
| Input until submitted | First input event of a frame to the end of its submission. Only `manual` has it | wall time |
| Main thread / process CPU | CPU time from `ps`, in steps of 10 ms. 1000 ms/s is one full core | CPU time |
| GPU | Growth of `accumulatedGPUTime` for this PID in `ioreg`. Undocumented by Apple, assumed to be ns | **estimate** |
| Memory footprint | From `top`. Activity Monitor calls it Memory | bytes |
| Drawn at rest | Frames drawn from 2 s after loading until the redraws. Should be 0, except when data arrives | count |

`frames` calls `Window::refresh`, which renders every view without its cache on every refresh of the display. That is
the most expensive repeat of the current view, not scrolling or typing. Use `manual` for those.

## Data limits

The demo is small. No fixture reaches the limits below, so no result here covers them. To test them, fill a separate
test workspace and record its counts (`war status`) with the result.

| In memory after a snapshot | Limit |
| --- | --- |
| Open tasks | 10,000 tasks in total |
| Closed tasks / activity rows | 500 / 500 |
| Members / keys / projects | 200 / 1,000 / 200 |
| One submission in the reader | 256 KiB of Markdown |

Limits come from `war_core::limits`. The interesting cases are the task list at 10,000 rows, the reader at 256 KiB, and
memory after opening many submissions.

## Not covered

- **When a frame becomes visible, and exact GPU time.** GPUI does not expose either for a window. Use Instruments on an unpackaged build:
  `xcrun xctrace record --template 'Metal System Trace' --attach PID --time-limit 10s --output war.trace`.
  Not tried yet. The trace can also show other processes, so keep it local and delete it.
- **WindowServer.** Its work to show our window is not in our CPU or GPU numbers.
- **Frames that only move a GPU animation.** They are missing from the frame list, but count in the `idle` CPU and GPU numbers.
- **Memory by category:** run `footprint -p PID`.

## Results

None yet. Paste the whole output, including its conditions.
