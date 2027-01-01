#!/bin/sh
# Builds leansim for Apple silicon and Intel on this Mac and puts it on GitHub as a draft, for a person to publish:
#
#   git tag v0.2.0 && git push origin v0.2.0 && tools/release.sh
set -eu
cd "$(dirname "$0")/.."
PATH="$PATH:$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/opt/homebrew/bin"
export PATH
die() { echo "release: $*" >&2; exit 1; }

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)
tag=v$version
commit=$(git rev-parse HEAD)
[ -n "${DRY_RUN:-}" ] || {
  enabled=$(gh api repos/airbugg/leansim/immutable-releases --jq .enabled) ||
    die "GitHub doesn't say whether releases are immutable."
  [ "$enabled" = true ] ||
    die "Enable immutable releases in repository Settings, General, Releases before building."
  [ "$(git ls-remote origin "refs/tags/$tag^{}" "refs/tags/$tag" | sort -k2 | tail -1 | cut -f1)" = "$commit" ] ||
    die "Cargo.toml says $version, but $tag on GitHub is not this commit."
  if found=$(gh release view "$tag" 2>&1); then die "$tag is already released, or a draft of it exists."; fi
  [ "$found" = "release not found" ] || die "GitHub doesn't say whether $tag is released: $found"
}
tools/check.py

out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
sh tools/stamp_install.sh "$commit" > "$out/install.sh"
# Rust writes the paths of its sources into the program. They would show the name of this Mac's account.
cargo_home=${CARGO_HOME:-$HOME/.cargo}
CARGO_ENCODED_RUSTFLAGS=$(printf -- '--remap-path-prefix=%s=/build\037--remap-path-prefix=%s=/cargo\037--remap-path-prefix=%s=/leansim' \
  "$HOME" "$cargo_home" "$PWD")
export CARGO_ENCODED_RUSTFLAGS
# So every source, a dependency's too, must be in one of these three folders, whatever Cargo's settings say.
cargo metadata --locked --format-version 1 | jq -e --arg home "$HOME/" --arg cargo "$cargo_home/" --arg clone "$PWD/" \
  'all(.packages[].manifest_path; startswith($home) or startswith($cargo) or startswith($clone))' > /dev/null ||
  die "A source is outside the home folder, the Cargo folder and this clone, so its path would be published."
for target in aarch64-apple-darwin x86_64-apple-darwin; do
  rustup target add "$target"
  cargo build --release --locked -p leansim-cli --target "$target"
done
lipo -create target/aarch64-apple-darwin/release/leansim target/x86_64-apple-darwin/release/leansim -output "$out/leansim"
# Before signing, which sends the program to Apple. grep answers 1 only when it has read it all and found nothing.
found=0
LC_ALL=C grep -aqF -e /Users/ -e /Volumes/ -e "$HOME/" -e "$cargo_home/" -e "$PWD/" "$out/leansim" || found=$?
[ "$found" = 1 ] || die "The program holds paths from this Mac, or can't be searched."
if [ -n "${APPLE_CERTIFICATE:-}" ]; then
  tools/sign-mac.sh "$out/leansim"
else
  codesign --force -s - "$out/leansim"
fi
codesign --verify --strict --all-architectures "$out/leansim"
"$out/leansim" version | grep -F "build $version (commit $commit)"
cp NOTICE "$out/"
cd "$out"
shasum -a 256 leansim > leansim.sha256
[ -z "${DRY_RUN:-}" ] || { ls -l; exit; }
gh release create "$tag" leansim leansim.sha256 install.sh --repo airbugg/leansim --draft --verify-tag \
  --title "leansim $tag" --notes-file NOTICE
