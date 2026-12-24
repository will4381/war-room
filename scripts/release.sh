#!/bin/bash
# One command from the signing Mac. GitHub gets the signed files, never the signing or Cloudflare credentials.
set -euo pipefail
die() { echo "release: $*" >&2; exit 1; }
[[ $# == 1 || $# == 2 ]] || die "usage: $0 vX.Y.Z [--sync]"
tag=$1
[[ $tag =~ ^v[0-9]+[.][0-9]+[.][0-9]+$ ]] || die "expected vX.Y.Z"
case ${2-} in
  ''|--sync) ;;
  --local) die "published Mac releases require Apple notarization. For local testing use scripts/build-release.sh DIRECTORY --local" ;;
  *) die "expected --sync" ;;
esac
for name in WAR_EXPECTED_ACCOUNT_ID CLOUDFLARE_ACCOUNT_ID CLOUDFLARE_API_TOKEN WAR_WORKSPACE_CREATORS; do
  [[ -n ${!name:-} ]] || die "set $name for Alchemy as described in docs/deployment.md"
done
token=$CLOUDFLARE_API_TOKEN
unset CLOUDFLARE_API_TOKEN CLOUDFLARE_API_KEY
cd "$(dirname "$0")/.."
repo=will4381/war-room
export GH_HOST=github.com GH_PROMPT_DISABLED=1
site=https://war-room.on-lucra-inc.workers.dev
state=infra/.alchemy/state/WarRoom/prod/Worker.json
jq -e --arg site "$site" '.attr.url == $site and .attr.workerName == "war-room" and
  .attr.accountId == env.WAR_EXPECTED_ACCOUNT_ID and .attr.accountId == env.CLOUDFLARE_ACCOUNT_ID and
  .props.env.WAR_WORKSPACE_CREATORS == env.WAR_WORKSPACE_CREATORS' "$state" >/dev/null ||
  die "expected the existing War Room deployment and unchanged creator list"
case "$(git remote get-url --push origin)" in
  "https://github.com/$repo.git"|"git@github.com:$repo.git") ;;
  *) die "unexpected push remote" ;;
esac
commit=$(git rev-parse HEAD)
check_source() {
  [[ -z $(git status --porcelain) && $(git rev-parse HEAD) == "$commit" ]] || die "release from a clean checkout"
  [[ $(gh api "repos/$repo/commits/main" --jq .sha) == "$commit" ]] || die "push this commit to main first"
}
check_source
if [[ ${2-} != --sync ]]; then
  scripts/github-release.sh ready "$tag"
  out="target/github-releases/$tag-notarized-$commit"
  if [[ ! -f $out/.signed ]]; then
    mkdir -p target/github-releases
    temp=$(mktemp -d target/github-releases/build.XXXXXXXX)
    trap 'rm -rf "${temp:?}"' EXIT
    scripts/build-release.sh "$temp/out"
    touch "$temp/out/.signed"
    mv "$temp/out" "$out"
  fi
  check_source
  previous_run() {
    gh run list -R "$repo" -w release.yml --commit "$commit" --limit 1 --json databaseId --jq '.[0].databaseId // 0'
  }
  ref="refs/tags/$tag"
  existing=$(git ls-remote --refs origin "$ref")
  if [[ -n $existing && $(gh api "repos/$repo/commits/$tag" --jq .sha) != "$commit" ]]; then
    die "the tag already points to a different commit"
  fi
  scripts/github-release.sh prepare "$tag" "$out"
  before=$(previous_run)
  existing=$(git ls-remote --refs origin "$ref")
  check_source
  if [[ -z $existing ]]; then
    git push origin "$commit:$ref"
  else
    gh workflow run release.yml --repo "$repo" --ref "$tag"
  fi
  # Wait for this run, including a manual retry after a partial upload.
  for ((i=0; i<30; i++)); do
    run=$(previous_run)
    [[ $run == "$before" ]] || break
    sleep 3
  done
  [[ $run != "$before" ]] || die "no Actions run found for $tag"
  gh run watch "$run" -R "$repo" --compact --exit-status
fi
check_source
[[ $(gh api "repos/$repo/commits/$tag" --jq .sha) == "$commit" ]] || die "tag does not match the checked-out commit"
export WAR_RELEASE_TAG="$tag"
if ! plan=$(CLOUDFLARE_API_TOKEN="$token" scripts/worker.sh plan --detailed 2>&1); then
  echo "$plan" >&2
  die "plan failed. After fixing the problem, run $0 $tag --sync"
fi
echo "$plan"
if ! grep -Eq 'Plan: 1 to update$' <<<"$plan" ||
   ! grep -Eq '\[Worker\] update$' <<<"$plan" ||
   ! grep -Eq '\[Worker/WORKSPACES\] noop$' <<<"$plan" ||
   ! grep -Eq '\[Worker/WAR_WORKSPACE_CREATORS\] noop$' <<<"$plan"; then
  die "inspect the plan manually. Automatic deployment permits only a Worker update with unchanged bindings"
fi
check_source
CLOUDFLARE_API_TOKEN="$token" scripts/worker.sh deploy --yes
curl -q -fsS --max-time 20 "$site/health" >/dev/null
for target in macos-aarch64 linux-aarch64 linux-x86_64; do
  [[ $(curl -q -sS --max-time 20 -o /dev/null -w '%{http_code}' "$site/releases/$target/latest.json") == 404 ]] ||
    die "expected 404 for unauthenticated requests to $target"
done
echo "Published https://github.com/$repo/releases/tag/$tag and refreshed the private update feed."
