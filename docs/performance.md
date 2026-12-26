# Performance

`scripts/measure.sh` measures the real `war-desktop` process on this Mac. It uses GPUI's own profiler, compiled in only
with the `measure` feature, and counters that macOS keeps for one PID. Nothing runs unless you start it, and nothing is sent anywhere.

The `measure` feature enables GPUI's profiler and `crates/desktop/src/measure.rs`. Startup records the time
just inside `main`, then attaches a collector before the first window opens. The first render with a synchronized
workspace marks the loaded frame. Onboarding and connection errors do not count.

## Objective map and dispatch

The map compares the visible objective IDs and dependency edges before placing nodes. A heartbeat,
vote or title change can refresh a label without moving the graph. To measure it on macOS, run

```sh
cargo test --locked --release -p war-desktop --features demo a_full_board_and_a_broken_one -- --nocapture
cargo test --locked -p war-worker one_alarm_scan -- --nocapture
```

In two optimized runs on Apple silicon on December 26, 2026, collecting the map structure took
0.15 to 0.30 ms for 200 objectives and 576 links. The full calculation including placement and
edge paths took 1.79 to 3.16 ms. These times exclude GPUI painting. The second test checks database reads during
[scheduling](acceptance.md#results), independent of machine speed.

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
- **Idle demo** — compare `--demo empty` with `--demo tasks`. The empty inbox has no visible moving portraits.
  A populated view can show animated online people and agents. Repeat with Reduce Motion enabled to separate
  the cost of their animation from the cost of keeping the workspace connected.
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

The `--demo many-tasks` scene opens a virtualized list of 10,000 open tasks. The `--demo long-reading` scene
opens a 262,144-byte Markdown submission with headings, code, lists and tables. Both fixtures live only in memory.
Use `frames` to measure these views once they settle. The loaded frame measures the initial inbox before navigation.

```sh
scripts/measure.sh frames 15 target/war-measure --demo many-tasks
scripts/measure.sh frames 15 target/war-measure --demo long-reading
```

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

## Measurements on 23 December 2026

These measurements used an Apple M4 on macOS 27.0, on AC power with Low Power Mode off. The display ran
at 120 Hz. All times below stop at submission to Metal. They exclude the delay until the picture is visible.
The launch and large-view measurements predate the animated portraits and the transition through the header.

### Launch into a live workspace

Four launches of a Developer ID signed, optimized build with the profiler enabled used the same Keychain
identity and a nearly empty production workspace. The first launch after building included 318 ms before
`main`. With this small sample, the 300 ms splash and one-second workspace goals remain targets.

| From process start | First run | Median of next three | Range of next three |
| --- | ---: | ---: | ---: |
| First frame | 617.9 ms | 257.6 ms | 253.5–322.3 ms |
| Synchronized workspace | 1,001.5 ms | 492.6 ms | 398.4–494.3 ms |

### Large local views

The optimized demo build redrew the entire 1180 × 760 window for about 12 seconds per fixture. Each fixture
requested zero frames during the preceding 3.1 seconds at rest. No frames missed the harness deadline in
either run. The percentiles measure CPU work through frame submission. Forced redraws do not measure
scrolling, tab transitions, network latency or production synchronization.

| Fixture | Frames | Frames/s | Median | p95 | p99 | Peak |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 10,000 open tasks | 1,454 | 119.9 | 1.40 ms | 1.60 ms | 2.10 ms | 3.48 ms |
| 256 KiB Markdown | 1,478 | 119.9 | 0.54 ms | 0.59 ms | 0.81 ms | 1.32 ms |

### Installed app and live portraits

The signed build with the updated portraits and header used 67 MB with the empty inbox connected.
Over 16.1 seconds the process CPU counter did not advance at the sampling precision. The OS
reported 0.9 context switches per second. Use `scripts/measure.sh sample 15 PID` on an open window
to repeat this check.

In a separate optimized demo, the inbox showed four connected participants in several places.
Over 13.2 seconds, including a switch to full screen, the process used 9.4% of one CPU core and
reported a 194 MB footprint. This sample includes layout and rendering across the window.
The [portraits](avatars.md) share a 20 fps clock. They request no frames when offline, scrolled
out of view or using reduced motion.

On the 10,000-task fixture the full-window [wave](wave.md) took up to 5.72 ms of CPU time per
frame across two runs. GPUI layout, submission and GPU work add to this cost. The 8.3 ms frame
budget remains a target during transitions.
