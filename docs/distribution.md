# Distribution and updates

War Room ships as signed bundles. The initial installer reads local files.
Stable builds come from [private GitHub Releases](https://github.com/will4381/war-room/releases).
The release command mirrors them through the existing authenticated workspace connection.
Only the publisher needs GitHub access. The app and CLI never handle GitHub credentials.
The same pinned release key verifies both sources.

## What people do

Download `install.sh`, `war-room-VERSION-TARGET.warroom` and its `.sig` to one folder. Get `install.sh` from a source
you trust. Use the generated installer from a release. The repository template has no embedded release key.

```sh
sh ~/Downloads/install.sh            # first installation; no administrator rights
war update --check                   # later: put the new bundle and its .sig in ~/Downloads
war update
war update --online --check          # see what the signed-in workspace offers for this platform
war update --online                 # fetch, verify and install a newer version
```

In the installed Mac app, choose **Check for Updates…** or open **Settings → Preferences**.
The app checks on launch, on connection, once an hour while open, and when you return after at least a minute.
It checks local builds first. Automatic checks of Downloads start after the first manual check.
A person signed into the workspace can also fetch the latest build over the existing protected socket.
The server refuses agents. No public download URL is required.

The app offers **Install** only after checking the release. Installation repeats verification and leaves
the running app open. Choose **Relaunch** when ready to use the new code. War Room waits for sends to
finish and asks before discarding drafts or open form edits. You can continue with the current version
until then. A CLI update also takes effect in the desktop on the next launch.

- `WAR_UPDATE_BUNDLE` can name a bundle or another folder instead of `~/Downloads`.
- `install.sh --local` accepts a locally built macOS app pending notarization. It verifies the release and code
  signatures and refuses quarantined downloads. Use a notarized release for other Macs.
- `--skills ~/.claude/skills` links the War Room skill for agents. `--prefix` and `--apps` change the locations.
- Linux needs the OpenSSH client (`ssh-keygen`), `tar` and `gzip`. The 0.1.4 Linux builds require glibc 2.39 or newer.
- If macOS blocks `war update`, allow the terminal in System Settings > Privacy & Security > App Management.

## Files

| | macOS | Linux (headless) |
| --- | --- | --- |
| Target | `macos-aarch64`, `macos-x86_64` | `linux-x86_64`, `linux-aarch64` |
| Bundle contents | `release.json`, `War Room.app` | `release.json`, `war`, `skills/war-room/SKILL.md` |
| Program | `/Applications/War Room.app` or `~/Applications/…` | `~/.local/bin/war` |
| Command | `~/.local/bin/war` → `…/Contents/MacOS/war` | the program |
| Skill | `…/Contents/Resources/skills/war-room/SKILL.md` | `~/.local/share/war-room/skills/war-room/SKILL.md` |

`War Room.app/Contents` has `Info.plist`, `MacOS/war-desktop` (the app), `MacOS/war` (the CLI),
`Resources/AppIcon.icns`, licenses for the bundled fonts, avatars and motion effects, and the skill. `war` finds the app by resolving its own path.

A bundle is a gzip-compressed tar file. Its own extension stops browsers from unpacking it, which would break the signature.

## What is checked

The updater and the installer copy the bundle to a private directory and verify the OpenSSH signature (`ssh-keygen -Y verify`,
namespace `war-room-release`) against the pinned keys before they read anything in it. Then they check:

- the signed version and target against the file name or the new program; an older version is refused
- that it has only the expected paths, and only plain files and directories
- that the new `war` starts on this computer and reports the signed version
- macOS: the app and its embedded CLI must both match the installed Developer ID identity when one is present
- macOS, `install.sh` without `--local`: that Gatekeeper accepts the app

Any failure leaves the installed copy unchanged. `war update` replaces it with one atomic rename: the whole app on macOS, the
program on Linux. `install.sh` over an existing macOS app uses two renames and restores the old app if it is interrupted.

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
that. If a key was stolen, everyone must get a new `install.sh` and bundle through a trusted channel.

## Release from a tag

On the signing Mac, use the existing Alchemy deployment checkout. You need Docker with x86_64 emulation,
the pinned Rust toolchain, Developer ID, the existing release key, `gh` signed in to the private repo with
permission to push tags and run Actions, and the four [production variables](deployment.md#production).
If more than one signing identity is available, set `WAR_SIGNING_IDENTITY` to its full name.

1. Set the CLI and desktop package versions to the same new X.Y.Z, update `Cargo.lock`, test and push the
   commit to `main`. Start from a clean checkout. To write custom release notes, set `WAR_RELEASE_NOTES`
   to a Markdown file outside the checkout.
2. Run **one** of these commands with the matching version. Keep the command running through deployment.

```sh
WAR_NOTARY_PROFILE=war-room scripts/release.sh v0.1.4    # notarize with a saved Apple profile
scripts/release.sh v0.1.4 --local                       # private build pending notarization
```

The Mac builds the app and both Linux CLIs, signs them, uploads the installer and six bundle files to
a draft and pushes the tag. [GitHub Actions](../.github/workflows/release.yml) checks the tag against
the tip of main and both versions, downloads the exact seven files, checks digests, pinned signatures,
signed metadata and the installer, then publishes. It uses only the job token. A stable tag pushed
without signed assets creates a draft. Run the same release command on the signing Mac to finish.
Previews, branch pushes and malformed tags never publish.

The command waits for publication, pulls the highest stable version from GitHub, checks the Alchemy
plan and deploys only a Worker update with unchanged bindings. An interrupted upload can be retried
with the same command. Keep the cached files under `target/github-releases/` until it succeeds.
If the release is already published, run `scripts/release.sh v0.1.4 --sync` to resume delivery.
Use a new version for any corrected build. Never replace a published asset or move a tag.

Verify the published version with `war update --online --check` from a signed-in human profile.
The offline rehearsal is `scripts/github-release-test.sh`. It uses a fake GitHub API and temporary keys.

## Build individual packages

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

**With Developer ID and notarization.** Needs an Apple Developer Program membership and a *Developer ID Application*
certificate. Store the notary login once; it asks for the app-specific password:

```sh
xcrun notarytool store-credentials war-room --apple-id APPLE_ID --team-id TEAMID
```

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
For a first install, provide the generated installer, bundle and signature through a trusted private channel.
For later updates, follow the [private feed deployment steps](deployment.md#production).
Verify the updated version and `war doctor` on each platform you distribute.

The bundle identifier in `packaging/Info.plist`, `io.github.will4381.war-room`, must not change after the first release.

## Tests

```sh
cargo test -p war-cli update        # updater
cargo test -p war-cli --features insecure-loopback --test online
cargo test -p war-desktop --features demo updates::
scripts/stage-releases-test.sh
scripts/package-test.sh             # packaging, signing and installation; the Keychain is a mock
```

These tests use disposable fixtures. To check a staged bundle in the local runtime,
set `WAR_TEST_BUNDLE` and run [the acceptance suite](acceptance.md).
