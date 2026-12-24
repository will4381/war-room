#!/bin/sh
# Installs War Room from a signed release bundle. Needs no administrator rights and no network.
#
#   sh install.sh [--local] [--prefix DIR] [--apps DIR] [--skills DIR] [BUNDLE]
#
# BUNDLE      default: the only war-room-*.warroom for this computer next to this script
# --local     macOS: allow a locally built, signed bundle before notarization
# --prefix    where bin/war goes; default ~/.local
# --apps      macOS: where "War Room.app" goes; default /Applications, or ~/Applications if that is not writable
# --skills    also link the War Room skill into this directory of agent skills, such as ~/.claude/skills
set -eu
umask 022
user_path=$PATH
PATH=/usr/bin:/bin:/usr/sbin:/sbin
export PATH LC_ALL=C

# Release keys. scripts/package.sh writes them here from packaging/allowed_signers.
signers() {
  cat <<'KEYS'
@SIGNERS@
KEYS
}

die() { echo "error: $*. War Room was not changed." >&2; exit 1; }

# True if version $1 is older than version $2.
older() {
  awk -v a="$1" -v b="$2" 'BEGIN {
    split(a, x, "."); split(b, y, ".")
    for (i = 1; i <= 3; i++) if (x[i] + 0 != y[i] + 0) exit !(x[i] + 0 < y[i] + 0)
    exit 1
  }'
}

app='' stage=''
cleanup() {
  # Stopped between the two renames: put the previous app back.
  if [ -n "$app" ] && [ -e "$stage/old" ] && [ ! -e "$app" ] && ! mv "$stage/old" "$app"; then
    echo "error: the previous app is in $stage/old" >&2
    return
  fi
  rm -rf "${stage:?}"
}

# Everything is in a function, so that a partly downloaded script does nothing.
main() {
  here=$(cd "$(dirname "$0")" && pwd)
  prefix=$HOME/.local apps='' skills='' bundle='' notarized=true
  while [ $# -gt 0 ]; do
    case "$1" in
      --prefix | --apps | --skills)
        [ $# -ge 2 ] && [ -n "$2" ] || die "$1 needs a directory"
        case "$2" in /*) dir=$2 ;; *) dir=$PWD/$2 ;; esac
        case "$1" in --prefix) prefix=$dir ;; --apps) apps=$dir ;; *) skills=$dir ;; esac
        shift 2
        ;;
      --local) notarized=false && shift ;;
      -*) die "unknown option $1" ;;
      *) bundle=$1 && shift ;;
    esac
  done

  case "$(uname -s)" in Darwin) os=macos ;; Linux) os=linux ;; *) die "this system is not supported" ;; esac
  arch=$(uname -m)
  [ "$arch" != arm64 ] || arch=aarch64
  target=$os-$arch
  if [ -z "$bundle" ]; then
    for file in "$here"/war-room-*-"$target".warroom; do
      [ -f "$file" ] || die "there is no War Room bundle for $target in $here"
      [ -z "$bundle" ] || die "there are several bundles in $here; name one: sh install.sh BUNDLE"
      bundle=$file
    done
  fi
  [ -f "$bundle" ] || die "$bundle does not exist"
  [ -f "$bundle.sig" ] || die "$bundle.sig is missing; download it to the same folder"
  signers | grep -q '^release ' || die "this copy of install.sh has no release key; use the one from a release"
  command -v ssh-keygen >/dev/null || die "ssh-keygen is needed to verify the download; install the OpenSSH client"

  if [ $os = macos ]; then
    if [ -z "$apps" ]; then
      if [ -w /Applications ]; then apps=/Applications; else apps=$HOME/Applications; fi
    fi
    app="$apps/War Room.app"
    program="$app/Contents/MacOS/war"
    skill="$app/Contents/Resources/skills/war-room"
    place=$apps
    [ ! -e "$prefix/bin/war" ] || [ -L "$prefix/bin/war" ] || die "$prefix/bin/war is not a link; move it away"
  else
    program=$prefix/bin/war
    skill=$prefix/share/war-room/skills/war-room
    place=$prefix/bin
    [ ! -L "$program" ] || die "$program is a link; remove it"
    [ ! -e "$program" ] || [ -f "$skill/SKILL.md" ] || die "$program is not from this installer; move it away"
  fi
  if [ -n "$skills" ] && [ -e "$skills/war-room" ] && [ ! -L "$skills/war-room" ]; then
    die "$skills/war-room exists and is not a link; move it away"
  fi

  mkdir -p "$place" "$prefix/bin"
  # In the destination, because a rename is atomic only within one file system.
  stage=$(mktemp -d "$place/.war-room-install.XXXXXX")
  trap cleanup EXIT
  trap 'exit 1' HUP INT TERM

  # Verify a private copy, so that the file cannot change between the check and its use.
  cp "$bundle" "$stage/bundle"
  cp "$bundle.sig" "$stage/bundle.sig"
  signers >"$stage/signers"
  ssh-keygen -Y verify -f "$stage/signers" -I release -n war-room-release -s "$stage/bundle.sig" \
    <"$stage/bundle" >/dev/null 2>&1 || die "$bundle is damaged or is not a genuine War Room release"
  if [ "$os" = macos ] && ! "$notarized" && xattr -p com.apple.quarantine "$bundle" >/dev/null 2>&1; then
    die "--local is for local builds only. Install a notarized release for a downloaded app."
  fi

  tar -tzf "$stage/bundle" >"$stage/names"
  if [ $os = macos ]; then roots='release\.json$|War Room\.app/'; else roots='release\.json$|war$|skills/'; fi
  if grep -Ev "^($roots)" "$stage/names" || grep -E '(^|/)\.\.(/|$)' "$stage/names"; then
    die "the bundle has an unexpected path"
  fi
  mkdir "$stage/files"
  tar -xzpf "$stage/bundle" --no-same-owner -C "$stage/files"
  [ -z "$(find "$stage/files" ! -type f ! -type d)" ] || die "the bundle has a link or a special file"

  if [ $os = macos ]; then
    new="$stage/files/War Room.app/Contents/MacOS/war"
    codesign --verify --deep --strict "$stage/files/War Room.app" 2>/dev/null || die "the app's code signature is damaged"
    if $notarized; then
      spctl --assess --type execute "$stage/files/War Room.app" 2>/dev/null ||
        die "Gatekeeper did not accept this app. Use a notarized release."
    fi
  else
    new=$stage/files/war
  fi
  version=$("$new" --version) || die "War Room cannot run on this computer"
  version=${version#war }
  # scripts/package.sh writes exactly this text.
  [ "$(cat "$stage/files/release.json")" = "{\"version\":\"$version\",\"target\":\"$target\"}" ] ||
    die "the bundle is not War Room $version for $target"
  if [ -f "$program" ] && old=$("$program" --version 2>/dev/null) && older "$version" "${old#war }"; then
    die "War Room ${old#war } is installed and is newer than $version"
  fi

  if [ $os = macos ]; then
    if [ -e "$app" ]; then
      mv "$app" "$stage/old" || die "cannot replace $app"
    fi
    mv "$stage/files/War Room.app" "$app" || die "cannot write $app"
    ln -sfn "$program" "$prefix/bin/war"
  else
    mkdir -p "$skill"
    mv -f "$stage/files/skills/war-room/SKILL.md" "$skill/SKILL.md"
    mv -f "$new" "$program"
  fi

  echo "War Room $version is installed."
  [ $os = linux ] || echo "App:     $app"
  echo "Command: $prefix/bin/war"
  echo "Skill:   $skill/SKILL.md"
  if [ -n "$skills" ]; then
    mkdir -p "$skills"
    ln -sfn "$skill" "$skills/war-room"
    echo "Linked:  $skills/war-room"
  fi
  case ":$user_path:" in
    *":$prefix/bin:"*) ;;
    *) echo "To run \`war\` by name, add this line to your shell profile: export PATH=\"$prefix/bin:\$PATH\"" ;;
  esac
}

main "$@"
