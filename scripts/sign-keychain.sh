#!/bin/bash
# Keeps the release-signing key on this Mac and signs with it. See docs/distribution.md.
#
#   scripts/sign-keychain.sh init [--unattended]          create the key; never replaces one
#   scripts/sign-keychain.sh public                       print its line for packaging/allowed_signers
#   scripts/sign-keychain.sh sign [--local] BUNDLE...     check and sign, with scripts/release-sign.sh
#
# The key is an OpenSSH Ed25519 file, encrypted with a random secret that exists only in the login Keychain. macOS
# asks before each use of the secret. With --unattended it does not ask, so any program of this user can sign.
set +x # A trace would print the secret.
set -euo pipefail
umask 077
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
die() { echo "error: $*" >&2; exit 1; }

service="War Room release signing"
dir="$HOME/Library/Application Support/War Room Release Signing"
key="$dir/key"
self="$(cd "$(dirname "$0")" && pwd)/$(basename "$0")"

find_secret() { /usr/bin/security find-generic-password -s "$service" -a release "$@"; }

# ssh-keygen starts this script to ask for the secret, so the secret passes only through a pipe between them.
if [ "${WAR_RELEASE_ASKPASS-}" = 1 ]; then
  if secret=$(find_secret -w) && [ -n "$secret" ]; then
    printf '%s\n' "$secret"
    exit
  fi
  echo "error: the Keychain did not give the release secret" >&2
  # ssh-keygen treats a failed answer as an empty one, and would write an unencrypted key. Stop it instead.
  kill "$PPID"
  exit 1
fi

# Without ssh-agent, so that only this key can answer.
with_secret() {
  env -u SSH_AUTH_SOCK SSH_ASKPASS="$self" SSH_ASKPASS_REQUIRE=force WAR_RELEASE_ASKPASS=1 "$@" </dev/null
}

abandon() {
  [ ! -e "$key" ] || return 0
  rm -f "${dir:?}/new" "${dir:?}/new.pub"
  rmdir "$dir"
  echo "No key was created. Before you try again, delete '$service' in Keychain Access if it is there." >&2
}

init() {
  local trust=' -T ""' status=0 secret
  case "$*" in
    '') ;;
    --unattended) trust='' ;;
    *) die "usage: $0 init [--unattended]" ;;
  esac
  [ ! -e "$dir" ] || die "$dir exists; a release key is never replaced"
  find_secret >/dev/null 2>&1 || status=$?
  case $status in
    44) ;; # not found
    0) die "the Keychain already has '$service'; a release key is never replaced" ;;
    *) die "cannot read the Keychain (security: $status)" ;;
  esac
  mkdir -p "$(dirname "$dir")"
  mkdir "$dir" || die "another run is in progress" # Atomic: only one run can continue.
  trap abandon EXIT

  secret=$(head -c 32 /dev/urandom | base64)
  # Through stdin of `security -i`, because arguments are visible to every process. Without -U it never overwrites.
  printf 'add-generic-password -s "%s" -a release -w "%s"%s\n' "$service" "$secret" "$trust" |
    /usr/bin/security -i >/dev/null 2>&1 || true
  secret=''
  find_secret >/dev/null 2>&1 || die "cannot add the secret to the Keychain"
  [ -z "$trust" ] || echo "macOS asks twice for the new secret. Choose Allow, not Always Allow." >&2
  with_secret ssh-keygen -q -t ed25519 -a 100 -C war-room-release -f "$dir/new" >/dev/null
  # Opens only if the file is not encrypted.
  ! ssh-keygen -y -P '' -f "$dir/new" >/dev/null 2>&1 || die "ssh-keygen did not encrypt the key"
  mv "$dir/new.pub" "$key.pub"
  mv "$dir/new" "$key"
  echo "Created $key. Add this line to packaging/allowed_signers:" >&2
  public
}

public() {
  [ -f "$key.pub" ] || die "there is no release key; run: $0 init"
  echo "release namespaces=\"war-room-release\" $(cut -d' ' -f1,2 "$key.pub")"
}

sign() {
  local mode=''
  if [ "${1-}" = --local ]; then mode=--local && shift; fi
  [ $# -ge 1 ] || die "usage: $0 sign [--local] BUNDLE..."
  [ -f "$key" ] || die "there is no release key; run: $0 init"
  with_secret "$(dirname "$self")/release-sign.sh" ${mode:+"$mode"} "$key" "$@"
}

[ "$(uname -s)" = Darwin ] || die "this script needs macOS"
action=${1-}
[ $# = 0 ] || shift
case "$action" in
  init) init "$@" ;;
  public) public ;;
  sign) sign "$@" ;;
  *) die "usage: $0 init|public|sign" ;;
esac
