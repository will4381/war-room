#!/bin/bash
# Build the three user-facing files or recover the signed updates from those files.
set -euo pipefail
unset CLOUDFLARE_API_TOKEN CLOUDFLARE_API_KEY GH_TOKEN GITHUB_TOKEN
root=$(cd "$(dirname "$0")/.." && pwd)
die() { echo "downloads: $*" >&2; exit 1; }
case "${1-}:$#" in
  build:5|unpack:4) ;;
  build:6) [[ $6 == --local ]] || die "expected --local" ;;
  unpack:5) [[ $5 == --local ]] || die "expected --local" ;;
  *) die "usage: $0 build VERSION DIR LINUX_DIR IDENTITY [--local] | unpack VERSION DIR NEW_DIR [--local]" ;;
esac
version=$2
[[ $version =~ ^[0-9]+[.][0-9]+[.][0-9]+$ ]] || die "expected X.Y.Z"
dir=$(cd "$3" && pwd)
dmg="$dir/War-Room-macOS.dmg"
work=$(mktemp -d)
mounted=false
cleanup() {
  if $mounted; then hdiutil detach "$work/mount" -quiet || return; fi
  rm -rf "${work:?}"
}
trap cleanup EXIT
export CARGO_TARGET_DIR=$root/target
(cd "$root" && cargo build --quiet --locked --release -p war-pack)
pack="$CARGO_TARGET_DIR/release/war-pack"
# Check the disk image before mounting. Signature verification of the reconstructed
# archives with the independent release key still follows for all three platforms.
developer='anchor apple generic and certificate leaf[subject.OU] = "HAS3TRVNSF" and certificate leaf[field.1.2.840.113635.100.6.1.13] exists'
identifier=io.github.will4381.war-room
check_code() {
  codesign --verify --strict --deep -R "=$developer and identifier \"$2\"" "$1"
}
linux_name() {
  if [[ $1 == aarch64 ]]; then echo war-linux-arm64.tar.gz; else echo war-linux-x86_64.tar.gz; fi
}

if [[ $1 == build ]]; then
  identity=$5
  app="$dir/War Room.app"
  check_code "$app" "$identifier"
  check_code "$app/Contents/MacOS/war" "$identifier.cli"
  [[ $("$app/Contents/MacOS/war" --version) == "war $version" ]] || die "wrong app version"
  [[ $(lipo -archs "$app/Contents/MacOS/war") == arm64 ]] || die "expected Apple Silicon"
  mkdir "$work/updates"
  prefix=$work/updates/war-room-$version
  "$pack" bundle "$version" macos-aarch64 "$dir" "$prefix-macos-aarch64.warroom"
  for arch in aarch64 x86_64; do
    src=$work/linux-$arch
    mkdir -p "$src/skills/war-room"
    install -m 755 "$4/linux-$arch/war" "$src/war"
    install -m 644 "$root/skills/war-room/SKILL.md" "$src/skills/war-room/"
    "$pack" bundle "$version" "linux-$arch" "$src" "$prefix-linux-$arch.warroom"
  done
  "$root/scripts/sign-keychain.sh" sign "${@:6}" "$work/updates/"*.warroom
  for arch in aarch64 x86_64; do
    cp "$prefix-linux-$arch.warroom.sig" "$work/linux-$arch/release.sig"
    "$pack" linux "$work/linux-$arch" "$dir/$(linux_name "$arch")"
  done

  jq -n --arg app "$app" --arg sig "$prefix-macos-aarch64.warroom.sig" \
    --arg icon "$root/assets/AppIcon.icns" --arg art "$root/packaging/Install.png" '
    {
      title: "War Room", icon: $icon, background: $art, "icon-size": 120, "text-size": 14,
      window: {position: {x: 240, y: 160}, size: {width: 660, height: 420}},
      contents: [
        {path: $app, x: 168, y: 215},
        {path: "/Applications", type: "link", x: 492, y: 215},
        {path: $sig, name: ".release.sig", x: 28, y: 25, hidden: true}
      ]
    }' > "$work/layout.json"
  uvx --from dmgbuild==2.0.0 --with ds-store==1.3.4 --with mac-alias==2.2.4 \
    dmgbuild -s "$work/layout.json" "War Room" "$dmg"
  codesign --sign "$identity" --timestamp --identifier "$identifier.disk" "$dmg"
  if [[ ${6-} != --local ]]; then
    "$root/scripts/notarize.sh" "$dmg" "${WAR_NOTARY_PROFILE:-war-room}"
  fi
  check_code "$dmg" "$identifier.disk"
else
  mkdir "$4"
  prefix=$4/war-room-$version
  check_code "$dmg" "$identifier.disk"
  # Check the actual downloads on the signing Mac, in Actions and before staging.
  # Only a local build rehearsal can opt out. A disk ticket alone is insufficient
  # because the updater extracts the app and distributes it without the disk.
  if [[ ${5-} != --local ]]; then
    xcrun stapler validate -q "$dmg" || die "the disk image needs a valid stapled Apple ticket"
  fi
  mkdir "$work/mount"
  hdiutil attach -quiet -readonly -nobrowse -noautoopen -mountpoint "$work/mount" "$dmg"
  mounted=true
  app="$work/mount/War Room.app"
  [[ $(readlink "$work/mount/Applications") == /Applications ]] || die "wrong Applications alias"
  [[ -f $work/mount/.release.sig && ! -L $work/mount/.release.sig ]] || die "missing update signature"
  check_code "$app" "$identifier"
  check_code "$app/Contents/MacOS/war" "$identifier.cli"
  if [[ ${5-} != --local ]]; then
    xcrun stapler validate -q "$app" || die "the app needs a valid stapled Apple ticket"
  fi
  [[ $(plutil -extract CFBundleShortVersionString raw "$app/Contents/Info.plist") == "$version" ]] || die "wrong app version"
  "$pack" bundle "$version" macos-aarch64 "$work/mount" "$prefix-macos-aarch64.warroom"
  cp "$work/mount/.release.sig" "$prefix-macos-aarch64.warroom.sig"
  hdiutil detach -quiet "$work/mount"
  mounted=false
  for arch in aarch64 x86_64; do
    src=$work/linux-$arch
    "$pack" extract-linux "$dir/$(linux_name "$arch")" "$src"
    "$pack" bundle "$version" "linux-$arch" "$src" "$prefix-linux-$arch.warroom"
    cp "$src/release.sig" "$prefix-linux-$arch.warroom.sig"
  done
fi
