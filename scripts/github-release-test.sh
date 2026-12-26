#!/bin/bash
# A private fixture repository and offline GitHub API. No shared feed, signing key or network.
set -euo pipefail
repo=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d)
trap 'rm -rf "${work:?}"' EXIT
cd "$work"
mkdir -p scripts packaging bin assets crates/cli crates/desktop
cp "$repo/scripts/"{github-release,stage-releases,downloads,release}.sh scripts/
export PATH="$work/bin:$PATH" FIXTURE="$work"
unset GH_TOKEN GITHUB_TOKEN
ssh-keygen -q -t ed25519 -N '' -f key
echo "release namespaces=\"war-room-release\" $(cut -d' ' -f1,2 key.pub)" >packaging/allowed_signers
for product in cli desktop; do echo 'version = "1.10.0"' >"crates/$product/Cargo.toml"; done
git init -q
git -c user.name=test -c user.email=test@example.invalid -c commit.gpgsign=false commit -qm fixture --allow-empty
head=$(git rev-parse HEAD)
cat >bin/gh <<'MOCK'
#!/bin/bash
set -euo pipefail
cd "$FIXTURE"
case "$*" in
  "api repos/will4381/war-room") cat repo.json ;;
  "api repos/will4381/war-room/commits/"*) git rev-parse HEAD ;;
  "api --paginate "*) cat list ;;
  *"/releases/assets/"*) cat "assets/$(jq -r --arg id "${!#}" '.[0].assets[] | select(.id == ($id | split("/") | last | tonumber)) | .name' list)" ;;
  "api repos/will4381/war-room/releases/17") jq '.[0]' list ;;
  "api -X PATCH repos/will4381/war-room/releases/17 -F draft=false -f make_latest=true --jq .html_url") touch published ;;
  "release create "*|"release upload "*|"release edit "*) echo "$*" >>calls ;;
  *) echo "unexpected gh command: $*" >&2; exit 1 ;;
esac
MOCK
chmod +x bin/gh
run() { scripts/github-release.sh "$@"; }
refuses() {
  local message=$1
  shift
  if run "$@" >log 2>&1 || ! grep -qF "$message" log; then
    echo "expected '$message' for $*"; cat log; exit 1
  fi
}
change() { jq "$1" list >new && mv new list; }
echo '[]' >list
echo '{"id":1509478137,"full_name":"will4381/war-room","default_branch":"main","private":false,"fork":false,"archived":false}' >original.json
for change in '.id=42' '.full_name="other/war-room"' '.default_branch="other"' '.fork=true' '.archived=true'; do
  jq "$change" original.json >repo.json
  refuses 'expected the original' ready v1.10.0
done
cp original.json repo.json
refuses 'expected vX.Y.Z' ready v01.10.0
refuses 'does not match' ready v1.9.0
refuses 'no published stable' pull
run publish v1.10.0-rc.1
[[ ! -e calls ]]
run publish v1.10.0
grep -q -- '--draft' calls
run ready v1.10.0
# A local rehearsal must never turn into a published Mac download. Stub
# the native tools to exercise both rejection paths, even on Linux.
if scripts/release.sh v1.10.0 --local >log 2>&1; then exit 1; fi
grep -q 'require Apple notarization' log
for tool in cargo codesign hdiutil xcrun; do
  cat >"bin/$tool" <<'NATIVE'
#!/bin/bash
set -eu
case "${0##*/}:$*" in
  cargo:build*|codesign:--verify*|hdiutil:detach*) ;;
  hdiutil:attach*)
    while [[ $1 != -mountpoint ]]; do shift; done
    mount=$2
    ln -s /Applications "$mount/Applications"
    touch "$mount/.release.sig"
    ;;
  xcrun:stapler\ validate\ -q\ *.dmg) [[ $MISSING == app ]] ;;
  xcrun:stapler\ validate\ -q\ *.app) exit 1 ;;
  *) echo "unexpected native call: $*" >&2; exit 1 ;;
esac
NATIVE
  chmod +x "bin/$tool"
done
MISSING=dmg refuses 'disk image needs a valid stapled Apple ticket' prepare v1.10.0 assets
MISSING=app refuses 'app needs a valid stapled Apple ticket' prepare v1.10.0 assets
[[ $(wc -l <calls) -eq 1 && ! -e published ]]
rm bin/{cargo,codesign,hdiutil,xcrun}
# Stub only native unpacking. The release signatures, manifests and feed are real.
cat >scripts/downloads.sh <<'UNPACK'
#!/bin/bash
set -euo pipefail
[[ $# == 4 && $1 == unpack && $2 == 1.10.0 ]]
mkdir "$4"
while read -r target name; do
  out=$4/war-room-$2-$target.warroom
  cp "$3/$name" "$out"
  cp "$FIXTURE/$target.sig" "$out.sig"
done <"$FIXTURE/platforms"
UNPACK
chmod +x scripts/downloads.sh
cat >platforms <<'PLATFORMS'
macos-aarch64 War-Room-macOS.dmg
linux-aarch64 war-linux-arm64.tar.gz
linux-x86_64 war-linux-x86_64.tar.gz
PLATFORMS
while read -r target name; do
  f=assets/$name
  printf '{"version":"1.10.0","target":"%s"}\n' "$target" >release.json
  tar -czf "$f" release.json
  ssh-keygen -q -Y sign -f key -n war-room-release "$f"
  mv "$f.sig" "$target.sig"
done <platforms
run prepare v1.10.0 assets
for asset in assets/*; do grep -qF "$asset" calls; done
[[ $(grep -c 'release upload' calls) == 3 && ! -e target/worker-releases ]]
jq -n --arg head "$head" '[
  {id:17, tag_name:"v1.10.0", draft:true, prerelease:false, target_commitish:$head, assets:[]},
  {tag_name:"v1.9.0", draft:false, prerelease:false, published_at:"now"},
  {tag_name:"v2.0.0", draft:false, prerelease:true, published_at:"now"},
  {tag_name:"v3.0.0", draft:true, prerelease:false},
  {tag_name:"v4.0.0-rc.1", draft:false, prerelease:false, published_at:"now"}]' >list
index=0
for path in assets/*; do
  index=$((index+1))
  hash=$(shasum -a 256 <"$path" | cut -d' ' -f1)
  change ".[0].assets += [{id:$index, name:\"${path##*/}\", digest:\"sha256:$hash\", size:$(wc -c <"$path"), state:\"uploaded\"}]"
done
refuses 'latest stable is v1.9.0' pull v1.10.0
run prepare v1.10.0 assets
[[ $(grep -c 'release upload' calls) == 3 ]]
run publish v1.10.0
[[ -e published ]]
change '.[0] += {draft:false, published_at:"now"}'
refuses 'already published' prepare v1.10.0 assets
run pull
feed=target/worker-releases
cp -R "$feed" before
change '.[0].draft=true'
refuses 'refusing to roll' pull
change '.[0].draft=false'
file=assets/war-linux-x86_64.tar.gz
echo changed >>"$file"
refuses 'GitHub digest' pull
hash=$(shasum -a 256 <"$file" | cut -d' ' -f1)
change "(.[0].assets[] | select(.name==\"${file##*/}\")).digest=\"sha256:$hash\""
refuses 'is damaged' pull
change '.[0].assets[0].size=999999999'
refuses 'too large' pull
change '.[0].assets[0].name="../War-Room-macOS.dmg"'
refuses 'expected exactly' pull
change '.[0].assets |= .[1:]'
refuses 'expected exactly' pull
diff -r "$feed" before
echo 'All GitHub release checks passed.'
