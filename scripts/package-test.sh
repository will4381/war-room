#!/bin/bash
# Tests packaging, signing and installation with throwaway programs and keys, in a temporary directory.
# Needs rustc, tar and ssh-keygen. Compiles no War Room code and uses no signing identity.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(cd "$(mktemp -d)" && pwd -P)
trap 'rm -rf "${work:?}"' EXIT
# rustup must not look for toolchains in the temporary home.
export RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" HOME="$work/home"
mac=false
[ "$(uname -s)" != Darwin ] || mac=true

# A copy of the repository's packaging files, so that fixture keys and assets never touch the real ones.
root="$work/root"
mkdir -p "$HOME" "$root/assets/fonts" "$root/skills/war-room" "$work/bin"
mkdir -p "$root/assets/avatars" "$root/assets/effects"
echo "Open Bot Avatar" >"$root/assets/avatars/LICENSE-open-bot-avatar.txt"
echo "Libraries.dev" >"$root/assets/effects/LICENSE-libraries-dev.txt"
cp -R "$repo/scripts" "$repo/packaging" "$root/"
# Exercise unsigned and test-signed builds independently of the real release key.
: >"$root/packaging/allowed_signers"
printf 'icns' >"$root/assets/AppIcon.icns"
for font in Grotesque Mono; do echo "$font license" >"$root/assets/fonts/OFL-Relative$font.txt"; done
echo skill >"$root/skills/war-room/SKILL.md"
for key in key other; do ssh-keygen -q -t ed25519 -N '' -C test -f "$work/$key"; done
signer="release namespaces=\"war-room-release\" $(cut -d' ' -f1,2 "$work/key.pub")"

# compile VERSION [EXTRA]: programs that contain the key, as the real ones do.
compile() {
  printf 'fn main() { std::hint::black_box(r#"\n%s\n%s"#); println!("war %s"); }' "$signer" "${2-}" "$1" >"$work/war.rs"
  rustc -o "$work/bin/war" "$work/war.rs"
  cp "$work/bin/war" "$work/bin/war-desktop"
}
count=0
# bundle VERSION: compiles, packages and signs; sets $bundle and $release (the directory that a person downloads).
bundle() {
  compile "$1"
  count=$((count + 1))
  release="$work/release $count"
  source="$work/bin"
  if $mac; then
    "$root/scripts/package-app.sh" "$work/bin" "$work/app $count" - 2>/dev/null >&2
    source="$work/app $count/War Room.app"
  fi
  bundle=$("$root/scripts/package.sh" "$source" "$release")
  ssh-keygen -q -Y sign -f "$work/key" -n war-room-release "$bundle"
}
refuses() { # REASON COMMAND...
  local reason=$1 out
  shift
  if out=$("$@" 2>&1); then echo "FAILED: accepted: $*" >&2; exit 1; fi
  grep -qF -- "$reason" <<<"$out" || { echo "FAILED: expected '$reason', got: $out" >&2; exit 1; }
  echo "ok: refuses: $reason"
}
prefix="$work/prefix" apps="$work/My Apps"
install_war() { sh "$release/install.sh" --local --prefix "$prefix" --apps "$apps" "$@"; }
installed() { # VERSION
  [ "$("$prefix/bin/war" --version)" = "war $1" ] || { echo "FAILED: $1 is not installed" >&2; exit 1; }
  [ -z "$(find "$work" -name '.war-room-install.*')" ] || { echo "FAILED: temporary files remain" >&2; exit 1; }
  echo "ok: $1 is installed"
}

# Packaging
source="$work/bin"
compile 0.1.0
if $mac; then
  "$root/scripts/package-app.sh" "$work/bin" "$work/app" - >/dev/null 2>&1
  source="$work/app/War Room.app"
  plist="$source/Contents/Info.plist"
  plutil -lint -s "$plist"
  [ "$(plutil -extract CFBundleShortVersionString raw "$plist")" = 0.1.0 ]
  [ "$(plutil -extract CFBundleURLTypes.0.CFBundleURLSchemes.0 raw "$plist")" = warroom ]
  [ -x "$source/Contents/MacOS/$(plutil -extract CFBundleExecutable raw "$plist")" ]
  [ -f "$source/Contents/Resources/$(plutil -extract CFBundleIconFile raw "$plist").icns" ]
  [ -f "$source/Contents/Resources/skills/war-room/SKILL.md" ]
  for font in Grotesque Mono; do
    cmp "$root/assets/fonts/OFL-Relative$font.txt" "$source/Contents/Resources/OFL-Relative$font.txt"
  done
  for license in "$root"/assets/*/LICENSE-*.txt; do
    cmp "$license" "$source/Contents/Resources/${license##*/}"
  done
  refuses "must be the full name" "$root/scripts/package-app.sh" "$work/bin" "$work/app 0" "Apple Development: x"
  refuses "no Developer ID signature" "$root/scripts/notarize.sh" "$source" none
fi
refuses "no release key" "$root/scripts/package.sh" "$source" "$work/out"
echo "$signer" >>"$root/packaging/allowed_signers"
bundle 0.1.0
tar -tvzf "$bundle" >"$work/listing"
! grep -q -e "$(id -un)" -e '\._' "$work/listing" || { echo "FAILED: local data in the bundle" >&2; exit 1; }
echo "release $(cut -d' ' -f1,2 "$work/other.pub")" >>"$root/packaging/allowed_signers"
refuses "built without the keys" "$root/scripts/package.sh" "$source" "$work/out"
sed -i.bak '$d' "$root/packaging/allowed_signers"
if ! $mac; then
  compile 0.1.0 WAR_DEV_KEYSTORE
  refuses "test features" "$root/scripts/package.sh" "$source" "$work/out"
fi

# Release signing
unsigned="$work/unsigned/$(basename "$bundle")"
mkdir "$work/unsigned" && cp "$bundle" "$unsigned"
if $mac; then refuses "not notarized" "$root/scripts/release-sign.sh" "$work/key" "$unsigned"; fi
refuses "not in packaging/allowed_signers" "$root/scripts/release-sign.sh" --local "$work/other" "$unsigned"
[ ! -e "$unsigned.sig" ]
"$root/scripts/release-sign.sh" --local "$work/key" "$unsigned" >/dev/null 2>&1
refuses "already signed" "$root/scripts/release-sign.sh" --local "$work/key" "$unsigned"

# Release key in the Keychain. A mock replaces `security`; the real Keychain is never used.
if $mac; then
  mock="$work/keychain"
  mkdir "$mock"
  cat >"$mock/security" <<'MOCK'
#!/bin/bash
cd "$(dirname "$0")"
echo "$*" >>log
if [ "$1" = -i ]; then
  read -r line
  [ -e secret ] || { sed 's/.* -w "\([^"]*\)".*/\1/' <<<"$line" >secret && echo "${line#*\" -T}" >access; }
elif [ ! -e secret ]; then exit 44
elif [ "${!#}" = -w ]; then [ ! -e deny ] || exit 128; cat secret
fi
MOCK
  chmod +x "$mock/security"
  sed -i.bak "s#/usr/bin/security#$mock/security#g" "$root/scripts/sign-keychain.sh"
  keychain="$root/scripts/sign-keychain.sh"
  stored="$HOME/Library/Application Support/War Room Release Signing"
  refuses "there is no release key" "$keychain" public
  touch "$mock/deny"
  refuses "did not give the release secret" "$keychain" init
  [ ! -e "$stored" ]
  refuses "already has" "$keychain" init
  rm "$mock/deny" "$mock/secret"
  "$keychain" init >"$work/public" 2>"$work/messages"
  [ "$(cat "$mock/access")" = ' ""' ]
  [ "$(wc -c <"$mock/secret")" -eq 45 ]
  ! grep -rqF -f "$mock/secret" "$mock/log" "$work/public" "$work/messages" "$stored" ||
    { echo "FAILED: the secret leaked" >&2; exit 1; }
  [ "$(stat -f %Lp "$stored" "$stored/key" | xargs)" = "700 600" ]
  cp "$stored/key" "$work/before"
  refuses "never replaced" "$keychain" init
  cmp "$stored/key" "$work/before"
  mv "$stored" "$stored.away"
  refuses "already has" "$keychain" init
  mv "$stored.away" "$stored"
  # The real sequence: the printed line goes into the pinned keys, then the bundle is signed.
  cp "$root/packaging/allowed_signers" "$work/pinned"
  "$keychain" public >>"$root/packaging/allowed_signers"
  mkdir "$work/keychain signed" && cp "$bundle" "$work/keychain signed/"
  signed="$work/keychain signed/$(basename "$bundle")"
  refuses "not notarized" "$keychain" sign "$signed"
  touch "$mock/deny"
  refuses "did not give the release secret" "$keychain" sign --local "$signed"
  [ ! -e "$signed.sig" ]
  rm "$mock/deny"
  "$keychain" sign --local "$signed" >/dev/null 2>&1
  ssh-keygen -q -Y verify -f "$work/public" -I release -n war-room-release -s "$signed.sig" <"$signed"
  cp "$work/pinned" "$root/packaging/allowed_signers"
  echo "ok: Keychain key: created once, encrypted, signs"
fi

# Installation
refuses "no release key" sh "$repo/scripts/install.sh" "$bundle"
if $mac; then
  refuses "Gatekeeper did not accept" sh "$release/install.sh" --prefix "$prefix" --apps "$apps"
  downloaded="$work/browser-download.warroom"
  cp "$bundle" "$downloaded"
  cp "$bundle.sig" "$downloaded.sig"
  xattr -w com.apple.quarantine "0081;00000000;Test;" "$downloaded"
  refuses "local builds only" install_war "$downloaded"
  xattr -p com.apple.quarantine "$downloaded" >/dev/null
  [ ! -e "$apps/War Room.app" ]
fi
install_war --skills "$work/agent skills" >/dev/null
installed 0.1.0
[ "$(cat "$work/agent skills/war-room/SKILL.md")" = skill ]
install_war >/dev/null
installed 0.1.0
old=$bundle
bundle 0.2.0
install_war "$bundle" >/dev/null
installed 0.2.0
refuses "is newer than 0.1.0" install_war "$old"
bundle 0.3.0
mv "$bundle.sig" "$work/good.sig"
refuses "is missing" install_war
ssh-keygen -q -Y sign -f "$work/other" -n war-room-release "$bundle"
refuses "not a genuine" install_war
cp "$work/good.sig" "$bundle.sig"
printf x >>"$bundle"
refuses "not a genuine" install_war
installed 0.2.0
rm "$prefix/bin/war"
echo mine >"$prefix/bin/war"
if ! $mac; then rm -r "$prefix/share"; fi
bundle 0.3.0
refuses "move it away" install_war
[ "$(cat "$prefix/bin/war")" = mine ]
echo "all packaging tests passed"
