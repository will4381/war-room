#!/bin/bash
# Build from the checked-out commit on the Apple Silicon signing Mac.
set -euo pipefail
unset CLOUDFLARE_API_TOKEN CLOUDFLARE_API_KEY GH_TOKEN GITHUB_TOKEN
root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"
die() { echo "build-release: $*" >&2; exit 1; }
[[ $# == 1 || ( $# == 2 && $2 == --local ) ]] || die "usage: $0 NEW_DIRECTORY [--local]"
[[ $(uname -sm) == 'Darwin arm64' ]] || die "use the Apple Silicon signing Mac"
export WAR_NOTARY_PROFILE=${WAR_NOTARY_PROFILE:-war-room}
[[ ! -e $1 ]] || die "$1 already exists"
git diff --quiet HEAD -- || die "commit your changes before building a release"
commit=$(git rev-parse HEAD)
identity=${WAR_SIGNING_IDENTITY:-$(security find-identity -v -p codesigning | awk -F'"' '$2 ~ /^Developer ID Application: / {print $2}')}
[[ -n $identity && $identity != *$'\n'* && $identity != - ]] || die "set WAR_SIGNING_IDENTITY to one Developer ID Application identity"
scripts/sign-keychain.sh public | grep -Fxf - packaging/allowed_signers >/dev/null || die "unrecognized release key"
if [[ ${2-} != --local ]]; then
  # Check the Keychain profile before spending time on either platform build.
  xcrun notarytool history --keychain-profile "$WAR_NOTARY_PROFILE" --output-format json >/dev/null ||
    die "check the Apple notary profile '$WAR_NOTARY_PROFILE' on this Mac (docs/distribution.md)"
fi

mkdir -p target "$1"
out=$(cd "$1" && pwd)
work=$(mktemp -d "$root/target/release-build.XXXXXXXX")
trap 'rm -rf "${work:?}"' EXIT
mkdir "$work/source" "$work/linux"
# No git credentials, Cloudflare state, Keychain or Mac binaries in the build containers.
git archive "$commit" Cargo.toml Cargo.lock rust-toolchain.toml .cargo crates packaging scripts skills tests |
  tar -xf - -C "$work/source"
rust=$(awk -F'"' '/^channel = / { print $2 }' rust-toolchain.toml)
mounts=(-v "$work/source:/war:ro" -v "$work/linux:/out" -w /war)
docker run --rm --platform linux/arm64 --cpus 3 --memory 4g "${mounts[@]}" \
  -e RUSTUP_TOOLCHAIN="$rust" -e CARGO_TARGET_DIR=/target -e CARGO_BUILD_JOBS=3 \
  -e CARGO_PROFILE_RELEASE_STRIP=symbols -e RUSTFLAGS=--remap-path-prefix=/root=/build \
  -e CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=x86_64-linux-gnu-gcc \
  "rust:$rust-slim-trixie" bash -euc '
    apt-get update -qq
    apt-get install -yqq --no-install-recommends gcc-x86-64-linux-gnu libc6-dev-amd64-cross >/dev/null
    rustup target add x86_64-unknown-linux-gnu
    for arch in aarch64 x86_64; do
      cargo build --release --locked -p war-cli --target "$arch-unknown-linux-gnu"
      install -Dm755 "/target/$arch-unknown-linux-gnu/release/war" "/out/linux-$arch/war"
    done
    scripts/package.sh /out/linux-aarch64 /out
  '
docker run --rm --platform linux/amd64 --network none "${mounts[@]}" amd64/debian:trixie-slim \
  bash scripts/package.sh /out/linux-x86_64 /out
# Both Linux package runs above start the built CLI in its native environment.
# Use only the verified binaries for the downloads.
version=$(awk -F'"' '/^version = / {print $2; exit}' crates/cli/Cargo.toml)
for arch in aarch64 x86_64; do
  [[ -s $work/linux/war-room-$version-linux-$arch.warroom ]] || die "wrong Linux release version"
done

cargo build --release --locked -p war-cli -p war-desktop
scripts/package-app.sh target/release "$out" "$identity"
if [[ ${2-} != --local ]]; then
  scripts/notarize.sh "$out/War Room.app" "$WAR_NOTARY_PROFILE"
fi
# Run the signers and test-feature checks on the Mac binary as well.
scripts/package.sh "$out/War Room.app" "$work/mac-check"
[[ $(git rev-parse HEAD) == "$commit" ]] || die "HEAD changed during the build"
git diff --quiet HEAD -- || die "source changed during the build"
scripts/downloads.sh build "$version" "$out" "$work/linux" "$identity" "${@:2}"
scripts/downloads.sh unpack "$version" "$out" "$work/check" "${@:2}"
scripts/stage-releases.sh --verify "$work/check/"*.warroom
echo "Verified downloads for $commit in $out"
