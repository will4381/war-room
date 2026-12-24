#!/bin/bash
# Only the signing Mac uploads. Actions verifies the draft, then publishes it.
# Alchemy deploys only the highest stable version downloaded back from GitHub.
set -euo pipefail
unset CLOUDFLARE_API_TOKEN CLOUDFLARE_API_KEY
export LC_ALL=C GH_HOST=github.com GH_PROMPT_DISABLED=1
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
repo=will4381/war-room
api="repos/$repo"
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
die() { echo "github-release: $*" >&2; exit 1; }
command=${1-} tag=${2-}
case "$command:$#" in
  ready:2|prepare:3|publish:2|pull:1|pull:2) ;;
  *) die "usage: $0 ready TAG | prepare TAG DIRECTORY | publish TAG | pull [EXPECTED_TAG]" ;;
esac
n='(0|[1-9][0-9]{0,8})'
stable="^v${n}[.]${n}[.]${n}$"
if [[ $# -ge 2 && ! $tag =~ $stable ]]; then
  [[ $command != publish ]] || { echo "Skipping non-stable tag"; exit 0; }
  die "expected vX.Y.Z"
fi
gh api "$api" | jq -e --arg repo "$repo" '.private and .full_name == $repo and .default_branch == "main"' >/dev/null ||
  die "expected the private $repo repository on GitHub"
gh api --paginate "$api/releases?per_page=100" | jq -s 'add // []' >"$work/list"
# GitHub's Latest pointer can be moved independently of version order.
latest=$(jq -r --arg stable "$stable" '
  [.[] | select(.draft == false and .prerelease == false and .published_at != null)
   | .tag_name | select(test($stable))] | max_by(.[1:] | split(".") | map(tonumber)) // ""' "$work/list")
if [[ $command == pull ]]; then
  [[ -n $latest && $latest =~ $stable ]] || die "no published stable release"
  [[ -z $tag || $tag == "$latest" ]] || die "expected $tag, latest stable is $latest"
  tag=$latest
  for file in target/worker-releases/releases/*/latest.json; do
    [[ -f $file ]] || continue
    jq -e --arg tag "$tag" 'def numeric: split(".") | map(tonumber);
      (.version | numeric) <= ($tag[1:] | numeric)' "$file" >/dev/null || die "refusing to roll the feed back to $tag"
  done
else
  head=$(git rev-parse HEAD)
  [[ $head == "$(gh api "$api/commits/main" --jq .sha)" ]] || die "release commit must be on the tip of main"
  for product in cli desktop; do
    version=$(awk -F'"' '/^version = / {print $2; exit}' "crates/$product/Cargo.toml")
    [[ v$version == "$tag" ]] || die "crates/$product does not match $tag"
  done
  if [[ -n $latest && $latest != "$tag" ]]; then
    jq -en --arg a "$latest" --arg b "$tag" 'def v: .[1:] | split(".") | map(tonumber);
      ($a|v) < ($b|v)' >/dev/null || die "a newer stable release already exists"
  fi
fi
jq --arg tag "$tag" '[.[] | select(.tag_name == $tag)] |
  if length > 1 then error("duplicate release") else .[0] end' "$work/list" >"$work/release"
id=$(jq -r '.id // empty' "$work/release")
if [[ -n $id ]]; then
  jq -e '.prerelease == false' "$work/release" >/dev/null || die "$tag is a prerelease"
  if [[ $command != pull ]]; then
    jq -e '.draft == true' "$work/release" >/dev/null || die "$tag is already published"
    [[ $(jq -r .target_commitish "$work/release") == "$head" ]] || die "draft targets a different commit"
  fi
fi
if [[ $command == ready ]]; then exit 0; fi
if [[ $command == publish ]]; then
  [[ $head == "$(gh api "$api/commits/$tag" --jq .sha)" ]] || die "tag does not point to the checked commit"
  if [[ -z $id ]]; then
    gh release create "$tag" --repo "$repo" --draft --target "$head" --title "War Room $tag" \
      --notes "Waiting for the signed War Room bundles."
    echo "::notice::Draft created. Finish on the signing Mac with scripts/release.sh $tag."
    exit 0
  fi
fi

names=(install.sh)
bundles=()
for target in macos-aarch64 linux-aarch64 linux-x86_64; do
  file=war-room-${tag#v}-$target.warroom
  names+=("$file" "$file.sig")
  bundles+=("$file")
done
# Never use a remote filename as a path or execute the downloaded installer.
verify_installer() {
  grep -v -e '^#' -e '^[[:space:]]*$' packaging/allowed_signers >"$work/signers"
  awk -v signers="$work/signers" '/^@SIGNERS@$/ {while ((getline line < signers) > 0) print line; next} 1' \
    scripts/install.sh | cmp - "$1/install.sh" || die "installer does not match the pinned keys and source"
}
if [[ $command == prepare ]]; then
  directory=$(cd "$3" && pwd)
  verify_installer "$directory"
  (cd "$directory"; "$root/scripts/stage-releases.sh" --verify "${bundles[@]}")
  notes="$work/notes"
  if [[ -z ${WAR_RELEASE_NOTES-} ]]; then
    printf 'Signed War Room builds for Apple Silicon and Linux (arm64 and x86_64).\n\nExisting users can select **Check for Updates** in War Room or run \x60war update --online\x60.\n' >"$notes"
  else
    cat "$WAR_RELEASE_NOTES" >"$notes"
  fi
  if [[ ${WAR_PENDING_NOTARY-} == 1 ]]; then
    printf '\nThe macOS build is Developer ID signed. Apple notarization is pending.\n' >>"$notes"
  fi
  if [[ -z $id ]]; then
    gh release create "$tag" --repo "$repo" --draft --target "$head" --title "War Room $tag" --notes-file "$notes"
  else
    gh release edit "$tag" --repo "$repo" --notes-file "$notes"
  fi
  # Resume a partial upload without replacing existing assets.
  for name in "${names[@]}"; do
    digest=$(jq -r --arg n "$name" '.assets[]? | select(.name == $n) | .digest' "$work/release")
    if [[ -z $digest ]]; then
      gh release upload "$tag" --repo "$repo" "$directory/$name"
    elif [[ $digest != "sha256:$(shasum -a 256 <"$directory/$name" | cut -d' ' -f1)" ]]; then
      die "$name differs from the existing draft"
    fi
  done
  exit 0
fi

[[ $id =~ ^[0-9]+$ ]] || die "missing release"
jq -e --args '([.assets[].name] | sort) == ($ARGS.positional | sort)' "${names[@]}" \
  <"$work/release" >/dev/null || die "expected exactly the installer and three signed bundles"
mkdir "$work/assets"
for name in "${names[@]}"; do
  case "$name" in
    install.sh) limit=65536 ;;
    *.sig) limit=4096 ;;
    *) limit=67108864 ;;
  esac
  asset=$(jq -er --arg n "$name" --argjson limit "$limit" '.assets[] |
    select(.name == $n and .state == "uploaded" and (.size > 0 and .size <= $limit)) |
    .id | numbers' "$work/release") || die "$name is incomplete or too large"
  gh api -H 'Accept: application/octet-stream' "$api/releases/assets/$asset" >"$work/assets/$name"
  hash=$(shasum -a 256 <"$work/assets/$name" | cut -d' ' -f1)
  jq -e --arg n "$name" --arg hash "sha256:$hash" 'any(.assets[]; .name == $n and .digest == $hash)' \
    "$work/release" >/dev/null || die "$name does not match its GitHub digest"
done
verify_installer "$work/assets"
(cd "$work/assets"; "$root/scripts/stage-releases.sh" "${bundles[@]}")
scripts/stage-releases.sh --check
if [[ $command == publish ]]; then
  # Reject an edited draft or moved reference during verification.
  gh api "$api/releases/$id" | jq -e --slurpfile old "$work/release" '
    def snapshot: [.tag_name,.target_commitish,.draft,.prerelease,([.assets[] | [.id,.name,.digest]] | sort)];
    snapshot == ($old[0] | snapshot)' >/dev/null || die "draft changed during verification"
  [[ $head == "$(gh api "$api/commits/$tag" --jq .sha)" ]] || die "tag moved"
  gh api -X PATCH "$api/releases/$id" -F draft=false -f make_latest=true --jq .html_url
else
  echo "Using $repo $tag from GitHub Releases"
fi
