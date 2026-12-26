#!/usr/bin/env bash
# Checks with the real `war` that a workspace survives a restart of the local Worker. See docs/restart.md.
#
#   WAR_TEST_BIN=target/debug/war scripts/test-restart.sh
#
# Builds nothing. Everything it writes is in one temporary directory, which it deletes.
set -euo pipefail
umask 077

root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
bundle=$root/crates/worker/build/index_bg.wasm
usage() { echo "test-restart: $*" >&2; exit 2; }
[[ -f ${WAR_TEST_BIN:-} && -x $WAR_TEST_BIN ]] || usage "set WAR_TEST_BIN to a war built with --features insecure-loopback"
[[ -s $bundle && -x $root/infra/node_modules/.bin/alchemy ]] || usage "no Worker build; run scripts/worker.sh build first"
for tool in curl jq nc pgrep uuidgen; do command -v "$tool" >/dev/null || usage "$tool is not installed"; done

work='' worker='' watcher='' inbox='' wake='' port='' step='setup'
build=$(cksum <"$bundle")

fail() { echo "test-restart: $*" >&2; exit 1; }
pass() { echo "ok: $*"; }
# A process and all its descendants. Never by name: other projects run workerd on this machine too.
tree() { local pid; for pid in $(pgrep -P "$1"); do tree "$pid"; done; echo "$1"; }
alive() { local pid; for pid in "$@"; do ! kill -0 "$pid" 2>/dev/null || echo "$pid"; done; }

# SIGTERM lets Alchemy stop its helpers and workerd, which are in other process groups. Up to 10 s.
stop_worker() {
  [[ -n $worker ]] || return 0
  local pids left end=$((SECONDS + 20))
  pids=$(tree "$worker")
  kill "$worker" 2>/dev/null || true
  worker=''
  # shellcheck disable=SC2086 # a list of process IDs
  while left=$(alive $pids) && [[ -n $left ]]; do
    if ((SECONDS >= end)); then kill -9 $left 2>/dev/null || true; break; fi
    sleep 0.2
  done
}

cleanup() {
  local code=$?
  set +e
  trap - EXIT
  trap '' INT TERM HUP
  # shellcheck disable=SC2046 # a list of process IDs
  [[ -z $watcher ]] || kill $(tree "$watcher") 2>/dev/null
  # shellcheck disable=SC2046 # a list of process IDs
  [[ -z $inbox ]] || kill $(tree "$inbox") 2>/dev/null
  # shellcheck disable=SC2046 # a list of process IDs
  [[ -z $wake ]] || kill $(tree "$wake") 2>/dev/null
  stop_worker
  if ((code > 0 && code < 128)); then
    echo "test-restart: FAILED during: $step" >&2
    [[ ! -s $work/worker.log ]] || { echo "--- end of the Worker log" >&2; tail -n 15 "$work/worker.log" >&2; }
  fi
  if [[ -n $port ]] && nc -z 127.0.0.1 "$port" 2>/dev/null; then
    echo "test-restart: something still listens on port $port" >&2
    code=1
  fi
  if [[ $(cksum <"$bundle") != "$build" ]]; then
    echo "test-restart: crates/worker/build changed during the run, so this result does not count" >&2
    code=1
  fi
  [[ -z $work ]] || rm -rf "$work"
  ((code != 0)) || echo "all restart checks passed (process restart, not hibernation)"
  exit "$code"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

wait_for() { # SECONDS WHAT COMMAND...
  local end=$((SECONDS + $1)) what=$2
  shift 2
  until "$@"; do
    ((SECONDS < end)) || fail "timed out waiting for $what"
    sleep 0.2
  done
}

healthy() {
  kill -0 "$worker" 2>/dev/null || fail "the Worker process ended"
  curl -q --silent --fail --noproxy '*' --max-time 2 --output /dev/null "http://127.0.0.1:$port/health"
}

# The empty environment keeps credentials out. The empty home keeps this Worker out of the registry that all
# local Alchemy processes of this user share.
start_worker() {
  env -i PATH="$PATH" HOME="$work/home" TMPDIR="$work/tmp" WAR_SKIP_BUILD=1 WAR_DEV_PORT="$port" \
    WAR_DEV_STATE="$work/state" WAR_WORKSPACE_CREATORS="$ana_key" \
    "$root/scripts/worker.sh" dev --no-input </dev/null >>"$work/worker.log" 2>&1 &
  worker=$!
  disown
  wait_for 90 "the Worker to start" healthy
}

# One person's computer is one directory with a configuration and a key file.
war() { # MACHINE ARG...
  local dir=$work/$1
  shift
  env -i HOME="$dir" WAR_CONFIG_DIR="$dir/config" WAR_DEV_KEYSTORE="$dir/keys" \
    WAR_ENDPOINT="ws://127.0.0.1:$port" "$work/war" --json --timeout 20s "$@"
}
error() { jq -er '.error | "\(.code) (\(.reason // "no reason")): \(.message)"' "$work/err" 2>/dev/null || echo "no error"; }
ok() { # MACHINE ARG...
  war "$@" >"$work/out" 2>"$work/err" || fail "$1: war $2 ${3:-}: $(error)"
}
refused() { # EXIT_CODE REASON MACHINE ARG...
  local want="$1 $2" code=0
  shift 2
  war "$@" >"$work/out" 2>"$work/err" || code=$?
  [[ "$code $(jq -r '.error.reason // "-"' "$work/err" 2>/dev/null)" == "$want" ]] ||
    fail "$1: war $2 ${3:-}: expected '$want', got exit code $code, $(error)"
}
get() { jq -er "$1" "$work/out" || fail "the answer has no $1"; }

seen() { # JQ_CONDITION: the watcher printed such a line
  kill -0 "$watcher" 2>/dev/null || fail "the watcher ended: $(cat "$work/watch.err")"
  jq -es "any(.[]; $1)" "$work/events" >/dev/null 2>&1
}
delivered() {
  kill -0 "$inbox" 2>/dev/null || fail "the inbox listener ended: $(cat "$work/inbox.err")"
  jq -es "any(.[]; $1)" "$work/inbox" >/dev/null 2>&1
}
woken() {
  kill -0 "$wake" 2>/dev/null || fail "the wake listener ended: $(cat "$work/wake.err")"
  jq -es "any(.[]; $1)" "$work/wake" >/dev/null 2>&1
}
# Everything that was committed so far, as the server tells it.
record() {
  ok ana task "$long"
  jq -S .data "$work/out"
  ok ana member list
  jq -S .data "$work/out"
  ok ana activity --limit 100
  jq -S .data "$work/out"
}

work=$(mktemp -d "${TMPDIR:-/tmp}/war-restart.XXXXXX")
mkdir "$work/home" "$work/tmp" "$work/state" "$work/ana" "$work/ben"
# With a recent check on file, Alchemy does not ask npm for its newest version.
echo '{"checkedAt":9999999999999}' >"$work/state/version-check.json"
# A private copy, because another build in this checkout can replace the original at any time.
cp "$WAR_TEST_BIN" "$work/war"
# Below the range for outgoing connections, and never the default port 18787.
port=$((20000 + RANDOM % 20000))
while nc -z 127.0.0.1 "$port" 2>/dev/null; do port=$((20000 + RANDOM % 20000)); done

step='the build of war'
# Before any command that needs a key: any other build would open the real Keychain.
war ana doctor >/dev/null 2>"$work/err" || true
jq -e '.error.details.development_build == true' "$work/err" >/dev/null 2>&1 ||
  fail "WAR_TEST_BIN was built without insecure-loopback"

step='first setup'
ok ana init
ana_key=$(get .data.fingerprint)
ok ben init
ben_key=$(get .data.fingerprint)
ben_public=$(get .data.public_identity)
start_worker
workspace=$(uuidgen | tr '[:upper:]' '[:lower:]')
refused 4 forbidden ben --op-id "$workspace" workspace create Lab --as Ben
# The same ID, so this also shows that the refused attempt left nothing behind.
ok ana --op-id "$workspace" workspace create Lab --as Ana
[[ $(get '"\(.data.workspace.id) \(.data.member.role) \(.data.duplicate)"') == "$workspace admin false" ]] ||
  fail "Ana did not found the workspace"
ana_member=$(get .data.member.id)
pass "only the listed key can create a workspace"

ok ana invite "$ben_public"
get .data.invitation >"$work/invitation"
ok ben join --file "$work/invitation" --as Ben
[[ $(get '"\(.data.member.role) \(.data.inviter)"') == "member $ana_key" ]] || fail "Ben did not join as Ana's guest"
ben_member=$(get .data.member.id)
pass "Ben joined by invitation"

step='inbox before the restart'
ok ana agent create helper --can work
ok ana agent capabilities helper --enable --category work
ok ana create "Before the restart" --assignee helper
earlier=$(get .data.subject_id)
ok ana create "Shared after expiry" --assignee me
shared=$(get .data.subject_id)
ok ana claim "$shared" --lease 1m
war ana --profile helper inbox --wait >"$work/inbox" 2>"$work/inbox.err" &
inbox=$!
disown
wait_for 20 "the initial inbox" delivered '.type == "ready"'
jq -es --arg first "$earlier" '[.[] | select(.type == "item").item.task_id] == [$first]' "$work/inbox" >/dev/null ||
  fail "the agent should only see the available assignment"

# The only runner is this local stand-in. Existing assignments are deliberately skipped.
cat >"$work/runner" <<'SH'
#!/bin/sh
set -eu
test "$#" = 1 && test "$WAR_PROFILE" = helper || exit 1
test -n "${WAR_CLAIM_ID:-}" && test -n "${WAR_RUN_ID:-}" || exit 1
printf '%s\n' "$WAR_TASK_ID" >>"$HOME/started"
SH
chmod 700 "$work/runner"
war ana --workspace "$workspace" --profile helper agent wake --exec "$work/runner" >"$work/wake" 2>"$work/wake.err" &
wake=$!
disown
wait_for 20 "the wake listener" woken '.type == "ready"'

step='live events before the restart'
war ana watch >"$work/events" 2>"$work/watch.err" &
watcher=$!
disown
wait_for 20 "the watcher to connect" seen '.state == "ready"'
ok ana create "Short lease"
short=$(get .data.subject_id)
ok ana create "Long lease"
long=$(get .data.subject_id)
ok ben comment "$long" "Kept across the restart: 日本語"
printf 'Binary proof\000with a newline\n' >"$work/proof.bin"
ok ben attach "$long" "$work/proof.bin"
file_link=$(get .data.url)
ok ben claim "$long"
long_claim=$(get '.data.changes[].task.claim.id')
ok ben claim "$short" --lease 1m # the shortest lease that the server accepts
short_claim=$(get '.data.changes[].task.claim.id')
expires=$(get '.data.changes[].task.claim.expires_at')
refused 5 already_claimed ana claim "$short"
wait_for 20 "the live event" seen ".kind == \"task_claimed\" and .task_id == \"$short\""
pass "the watcher is live, and Ben holds two claims"

step='key replacement'
cp -R "$work/ben" "$work/old"
ok ben identity rotate
[[ $(get .data.fingerprint) != "$ben_key" ]] || fail "the key did not change"
refused 4 revoked old status
pass "Ben has a new key, and the old one is refused"

step='the restart'
record >"$work/before"
stop_worker
wait_for 20 "the watcher to notice" seen '.state == "offline"'
wait_for 20 "the inbox to notice" delivered '.state == "offline"'
wait_for 20 "the wake listener to notice" woken '.state == "offline"'
refused 6 - ana status
start_worker
record >"$work/after"
diff "$work/before" "$work/after" >&2 || fail "the restart changed committed data"
ok ana download "$file_link" --output "$work/received.bin"
cmp "$work/proof.bin" "$work/received.bin" || fail "the file changed across a restart"
pass "tasks, attachments, comments, people and history are the same after the restart"

ok ana create "After the restart" --assignee helper
later=$(get .data.subject_id)
wait_for 60 "the watcher to catch up" seen ".subject_id == \"$later\""
wait_for 20 "the inbox to catch up" delivered ".item.task_id == \"$later\""
wait_for 20 "one run for the new assignment" woken ".type == \"finished\" and .success and .item.task_id == \"$later\""
pass "the watcher, inbox and wake listener reconnected by themselves"

refused 4 revoked old status
ok ben status
[[ $(get .data.me.member_id) == "$ben_member" ]] || fail "the new key is not Ben"
ok ben claim "$long" --renew
[[ $(get '.data.changes[].task.claim.id') == "$long_claim" ]] || fail "Ben's claim was replaced"
refused 5 already_claimed ana claim "$long"
pass "the new key has Ben's membership and claim, and the old key is still refused"

step='the lease'
echo "waiting for the one-minute lease to expire"
while (($(date +%s) * 1000 <= expires)); do sleep 1; done
# There has been no event since Ben renewed his claim. An expiry must wake the listener.
wait_for 10 "the agent to see the expired lease" delivered ".item.task_id == \"$shared\""
jq -es --arg a "$earlier" --arg b "$later" --arg c "$shared" \
  '[.[] | select(.type == "item").item.task_id] == [$a, $b, $c]' "$work/inbox" >/dev/null ||
  fail "inbox missed, reordered or repeated an assignment"
pass "the agent caught up once and saw a lease expire without a new event"
ok ana claim "$short"
[[ $(get '.data.changes[].task.claim.id') != "$short_claim" ]] || fail "the old claim is still active"
refused 5 claim_lost ben submit "$short" "Too late" --claim "$short_claim"
pass "Ana took over the expired claim, and Ben's late result was refused"

step='the event stream'
wait_for 20 "the takeover event" \
  seen ".kind == \"task_claimed\" and .task_id == \"$short\" and .actor.member_id == \"$ana_member\""
jq -es '[.[] | select(.type == "event").seq] as $seq
  | $seq == [range($seq[0]; $seq[0] + ($seq | length))] and all(.[]; .type != "resync")' "$work/events" >/dev/null ||
  fail "the event stream has a gap, a repeat or a resync"
[[ $(cat "$work/ana/started") == "$later" ]] || fail "wake started extra work"
pass "one watcher process saw every event once, in order"
pass "wake started only the direct assignment received after the restart"
