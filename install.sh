#!/bin/sh
# Installs or updates leansim on a Mac:
#
#   curl -fsSL https://raw.githubusercontent.com/airbugg/leansim/main/install.sh | sh
#
# It fetches the source into a new temporary folder, installs Rust with Homebrew if there is none, runs
# setup/install.sh from that source and deletes the folder. Flags are passed on to setup/install.sh:
#   ... | sh -s -- --no-claude    only the leansim command
#   ... | sh -s -- --no-hooks     no Claude Code hook
# To install a commit you have reviewed, clone the repository instead; see setup/README.md.
set -eu

die() { echo "leansim: $*" >&2; exit 1; }

main() {
  repo=https://github.com/airbugg/leansim
  case ${HOME:-} in /?*) ;; *) die "HOME isn't set to a folder." ;; esac

  [ "$(uname -s)" = Darwin ] || die "this needs macOS."
  xcrun -f simctl >/dev/null 2>&1 ||
    die "Xcode is missing or not selected. Install it from the App Store, open it once, then rerun this."

  # Places Rust and Homebrew are often installed but not on PATH. The user's own choice comes first.
  PATH="$PATH:$HOME/.cargo/bin:/opt/homebrew/opt/rustup/bin:/usr/local/opt/rustup/bin:/opt/homebrew/bin:/usr/local/bin"
  export PATH
  if ! command -v cargo >/dev/null 2>&1; then
    command -v brew >/dev/null 2>&1 || die "Rust is missing. Install it from https://rustup.rs, then rerun this."
    echo "Installing Rust with Homebrew"
    brew install rust
  fi

  # Always a new folder, so nothing left on this Mac can end up in the build.
  src=
  trap '[ -z "$src" ] || rm -rf "$src"' EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM HUP
  # Not in /tmp: Cargo also reads settings from the folders above, and there every account could leave some.
  tmp=$(getconf DARWIN_USER_TEMP_DIR)
  src=$(mktemp -d "${tmp%/}/leansim-install.XXXXXX")
  echo "Fetching the source from $repo"
  git init -q "$src"
  git -C "$src" fetch -q --depth 1 -- "$repo" refs/heads/main
  git -C "$src" -c advice.detachedHead=false checkout -q --detach FETCH_HEAD
  sh "$src/setup/install.sh" "$@"
}

# The shell runs this only once it has read the closing brace, so a download that is cut short runs nothing.
{
  main "$@" </dev/null
}
