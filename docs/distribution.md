# Distribution and updates

Choose one [platform download](../README.md#install) from [private GitHub Releases](https://github.com/will4381/war-room/releases).
The Mac disk image contains the app, its CLI and agent guide. Open it and drag War Room to Applications.
For Linux, extract the archive into a writable prefix. For example, on an x86_64 machine, run

```sh
mkdir -p "$HOME/.local"
tar -xzf ~/Downloads/war-linux-x86_64.tar.gz -C "$HOME/.local"
"$HOME/.local/bin/war" --version
```

Use `war-linux-arm64.tar.gz` on ARM64. An initial download requires repository access or a trusted
copy of the same file. For subsequent updates only the publisher needs GitHub access. War Room uses
the authenticated workspace connection and never handles GitHub credentials.

## Updates

```sh
war update --online --check          # see what your workspace offers
war update --online                  # verify and install a newer release
```

In the installed Mac app, choose **Check for Updates…** or open **Settings**.
The app checks on launch, on connection, once an hour while open, and when you return after at least a minute.
It checks local builds first. Automatic checks of Downloads start after the first manual check.
A person signed into the workspace can also fetch the latest build over the existing protected socket.
The server refuses agents. No public download URL is required.

The app offers **Install** only after checking the release. Installation repeats verification and leaves
the running app open. Choose **Relaunch** when ready to use the new code. War Room waits for sends to
finish and asks before discarding drafts or open form edits. You can continue with the current version
until then. A CLI update also takes effect in the desktop on the next launch.

- For offline testing, put the internal `.warroom` update and matching `.sig` in `~/Downloads` and run
  `war update --check`, then `war update`. `WAR_UPDATE_BUNDLE` can name a file or another directory.
- Linux needs glibc 2.39 or newer, the OpenSSH client (`ssh-keygen`), `tar` and `gzip`.
- If macOS blocks `war update`, allow the terminal in System Settings > Privacy & Security > App Management.

## Files

| | macOS | Linux (headless) |
| --- | --- | --- |
| Target | `macos-aarch64` | `linux-x86_64`, `linux-aarch64` |
| Bundle contents | `release.json`, `War Room.app` | `release.json`, `war`, `skills/war-room/SKILL.md` |
| Program | `/Applications/War Room.app` or `~/Applications/…` | `~/.local/bin/war` |
| Command | `…/Contents/MacOS/war` | the program |
| Skill | `…/Contents/Resources/skills/war-room/SKILL.md` | `~/.local/share/war-room/skills/war-room/SKILL.md` |

`War Room.app/Contents` has `Info.plist`, `MacOS/war-desktop` (the app), `MacOS/war` (the CLI),
`Resources/AppIcon.icns`, licenses for the bundled fonts, avatars and motion effects, and the skill. `war` finds the app by resolving its own path.

## What is checked

Each Mac disk image is Developer ID signed, as are the app and CLI inside it. Its hidden `.release.sig`
signs the internal update. Linux carries that signature in `share/war-room/release.sig`. The Rust
`war-pack` tool regenerates the same update bytes from just the download, using sorted paths, normalized
permissions and fixed timestamps. The signing Mac, GitHub Actions and the machine staging updates use the
locked tool. They verify the update with the pinned OpenSSH release key before publication or staging.
The Linux check also reproduces the outer archive exactly, and rejects extra files, links and trailing data.

Starting with 0.1.6, the signing Mac submits the app to Apple first and staples the ticket before signing
the update archive. It then submits and staples the finished disk image. This keeps the app's own ticket
intact for offline launches and in-app updates. Both the signing Mac and the GitHub release job verify
the disk image before mounting it read-only. They check both stapled tickets, the Developer ID team,
bundle identifiers, app version, embedded CLI and Applications link. The Finder background uses a still frame
of War Room’s distortion wave and border beam. Both native-resolution artworks live under `packaging/`.

For a first install, Finder uses macOS verification. Extracting a Linux archive by hand relies on your
trusted download source. For updates, the app and CLI verify the OpenSSH signature (`ssh-keygen -Y verify`,
namespace `war-room-release`) against the pinned keys before unpacking. They check the version, target,
paths and executable. On Mac, both executables must preserve the installed signing identity.
The update replaces the app on macOS or the CLI on Linux with an atomic rename.

`war --version` must print `war X.Y.Z`. Versions have exactly three numbers.

## Release key (once)

On the Mac that signs releases:

```sh
scripts/sign-keychain.sh init                                  # prints the public line
scripts/sign-keychain.sh public >> packaging/allowed_signers   # then commit it
```

The key is an encrypted OpenSSH Ed25519 file in `~/Library/Application Support/War Room Release Signing`. A random secret in
the login Keychain decrypts it. The secret never appears in arguments, output or files. macOS asks before each use: choose
**Allow**, not Always Allow. `init --unattended` turns that question off, and then any program of the same user can sign
releases. `init` never replaces a key.

Without this Mac, no update can be signed. Before the first release, add a second public line for a backup key that is kept
offline, for example from `ssh-keygen -t ed25519 -f KEY` with a passphrase. `scripts/release-sign.sh KEY BUNDLE` signs with it.

To replace a key, add the new line, publish a release signed with the old key, and remove the old line in the release after
that. If a key was stolen, obtain a fresh platform download with the replacement key through a trusted channel.

## Release from a tag

On the signing Mac, use the existing Alchemy deployment checkout. You need `uvx` for the pinned Finder layout tool, Docker with x86_64 emulation,
the pinned Rust toolchain, Developer ID, the existing release key, `gh` signed in to the private repo with
permission to push tags and run Actions, and the four [production variables](deployment.md#production).
If more than one signing identity is available, set `WAR_SIGNING_IDENTITY` to its full name.

Set up the notary profile once on the signing Mac. Generate an
[app-specific password](https://support.apple.com/en-us/102654) for the developer account and enter it
at the secure prompt. Apple validates it before saving it in the local Keychain.

```sh
xcrun notarytool store-credentials war-room --apple-id APPLE_ID --team-id HAS3TRVNSF
```

The build checks the profile before compiling. Set `WAR_NOTARY_PROFILE` to use a different saved profile.
Apple credentials stay on the signing Mac. GitHub needs only the finished downloads to check the tickets.

1. Set the CLI and desktop package versions to the same new X.Y.Z, update `Cargo.lock`, test and push the
   commit to `main`. Start from a clean checkout. To write custom release notes, set `WAR_RELEASE_NOTES`
   to a Markdown file outside the checkout.
2. Run the release command with the matching version. Keep it running through deployment.

```sh
scripts/release.sh v0.1.6
```

The Mac builds, signs and uploads one disk image and two Linux archives to a draft, then pushes
the tag. [GitHub Actions](../.github/workflows/release.yml) verifies the tag against the tip of
main and both package versions. It downloads exactly those three files, checks their GitHub digests,
reconstructs and verifies the signed updates, then publishes. It uses only the job token. A stable tag pushed
without signed assets creates a draft. Run the same release command on the signing Mac to finish.
Previews, branch pushes and malformed tags never publish.

The command waits for publication, pulls the highest stable version from GitHub, checks the Alchemy
plan and deploys only a Worker update with unchanged bindings. An interrupted upload can be retried
with the same command. Keep the cached files under `target/github-releases/` until it succeeds.
If the release is already published, run `scripts/release.sh v0.1.6 --sync` to resume delivery.
Use a new version for any corrected build. Never replace a published asset or move a tag.

For an interrupted Apple submission, check the printed ID with
`xcrun notarytool info ID --keychain-profile war-room`. For a refusal, inspect
`xcrun notarytool log ID --keychain-profile war-room`. The local rehearsal flag
`scripts/build-release.sh DIRECTORY --local` skips notarization. Those files cannot pass the release checks.

Verify the published version with `war update --online --check` from a signed-in human profile.
The offline rehearsal is `scripts/github-release-test.sh`. It uses a fake GitHub API and temporary keys.

## Build individual offline updates

These lower-level commands generate local test bundles and the optional offline installer. The GitHub release workflow handles the user-facing downloads.

Set identical versions in `crates/cli/Cargo.toml` and `crates/desktop/Cargo.toml`, update `Cargo.lock` and commit. The public key must be in `packaging/allowed_signers` before the
build, because `war` contains it. Run this on a Mac:

```sh
export WAR_DEFAULT_ENDPOINT=wss://YOUR-WORKER-HOST
export RUSTFLAGS="--remap-path-prefix=$HOME=/build" CARGO_PROFILE_RELEASE_STRIP=symbols
cargo build --release --locked -p war-cli -p war-desktop       # never with --features
```

**Testing on the build Mac before notarization**

```sh
scripts/package-app.sh target/release dist "Developer ID Application: NAME (TEAMID)"
scripts/package.sh "dist/War Room.app" dist
scripts/sign-keychain.sh sign --local dist/war-room-*-macos-*.warroom
sh dist/install.sh --local
```

For local testing without an Apple account, replace the signing identity with `-`. With an ad hoc signature
macOS ties Keychain permissions to the exact build of the app, so it asks again after each update.

**With Developer ID and notarization.** Use the [saved profile](#release-from-a-tag) and a
*Developer ID Application* certificate from the same team.

```sh
scripts/package-app.sh target/release dist "Developer ID Application: NAME (TEAMID)"
scripts/notarize.sh "dist/War Room.app" war-room               # submits, waits, staples, checks Gatekeeper
scripts/package.sh "dist/War Room.app" dist
scripts/sign-keychain.sh sign dist/war-room-*-macos-*.warroom  # refuses an app that is not notarized
```

**Headless Linux.** Build on the oldest distribution that you support, once for each architecture, with the same `export`
lines. Copy the bundle to the Mac and sign it there:

```sh
cargo build --release --locked -p war-cli
scripts/package.sh target/release dist
```

Sign each Linux bundle with `scripts/sign-keychain.sh sign dist/war-room-VERSION-linux-ARCH.warroom`.
First installs use the [single platform download](../README.md#install). Keep these individual bundles for offline update checks.
For later updates, follow the [private feed deployment steps](deployment.md#production).
Verify the updated version and `war doctor` on each platform you distribute.

The bundle identifier in `packaging/Info.plist`, `io.github.will4381.war-room`, must not change after the first release.

## Tests

```sh
cargo test -p war-pack              # download round-trips
scripts/github-release-test.sh      # private release API fixture
cargo test -p war-cli update        # updater
cargo test -p war-cli --features insecure-loopback --test online
cargo test -p war-desktop --features demo updates::
scripts/stage-releases-test.sh
scripts/package-test.sh             # packaging, signing and installation; the Keychain is a mock
```

These tests use disposable fixtures. To check a staged bundle in the local runtime,
set `WAR_TEST_BUNDLE` and run [the acceptance suite](acceptance.md).
