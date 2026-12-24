# Dependencies

Rust 1.100.1 with the `wasm32-unknown-unknown` target, pinned in `rust-toolchain.toml`; rustup installs both on first use.
`.cargo/config.toml` limits each Cargo process to 4 jobs. Pass `-j1` on a loaded machine.

## GPUI

| | |
|---|---|
| Pin | `gpui = "=0.3.0"`, `gpui_platform = "=0.3.0"` in the root `Cargo.toml` |
| Source | crates.io, published from Zed Industries' [`zed-industries/gpui`](https://github.com/zed-industries/gpui) |
| Commit | `531fd5df2f7fb9c6f8406f885c5254dfa5755ba9`, recorded in both packages |
| License | Apache-2.0 |

GPUI left the Zed repository in December 2026. Zed itself builds from a newer git revision of the new repository; we use the
latest registry release instead. Examples and docs for `main` may not match 0.3.0, so read the examples in the published crate:
`~/.cargo/registry/src/*/gpui-0.3.0/examples`.

`gpui-fast*`, `gpui-pre*`, `gpui-kit` and `gpui_macos` are different packages. Mixing one in gives incompatible GPUI types.

UI crates declare:

```toml
gpui.workspace = true
gpui_platform.workspace = true # desktop binary only
```

The app starts with `gpui_platform::application().run(|cx: &mut gpui::App| { ... })`.

- `font-kit` must stay enabled on `gpui_platform`. Without it, macOS renders no text.
- macOS builds need full Xcode and its Metal toolchain (`xcrun -f metal` must succeed). If it is missing, run
  `xcodebuild -downloadComponent MetalToolchain`. GPUI's `runtime_shaders` feature compiles shaders at launch instead; we have not tested it.
- To upgrade, change both versions together, then repeat the check below.

### Verified on 2026-12-23

On Apple silicon, macOS 27, a minimal app outside this repository used these pins, features and dev profile.
It built, opened a native AppKit window, and drew text with Metal. The binary links AppKit and Metal, and not WebKit.
A cold build took about 4.5 minutes on a heavily loaded machine.
Linux, Windows and release builds have not been checked.

## Build

```sh
cargo check                  # CLI only (default member); never compiles GPUI
cargo test -p war-core       # one crate
cargo run -p war-cli         # `war`
cargo run -p war-desktop     # `war-desktop`; compiles GPUI
cargo check --workspace      # everything, including GPUI
cargo check --target wasm32-unknown-unknown -p war-core -p war-protocol -p war-identity
```

`war-cli` must not depend on GPUI. This prints nothing when that holds:

```sh
cargo tree -p war-cli -e all | grep gpui
```

Cargo commands share `target/` and wait for each other's lock.
