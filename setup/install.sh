#!/bin/sh
# Builds leansim from this checkout and teaches Claude Code to use it. Safe to
# rerun; every step is idempotent. The one-line installer (install.sh in the
# repository root) fetches the source and runs this.
#
#   git clone https://github.com/airbugg/leansim && cd leansim && setup/install.sh
#
# Flags: --no-claude   only build and install the binary
#        --no-hooks    install the skill and CLAUDE.md snippet, but no hooks
set -eu

repo=$(cd "$(dirname "$0")/.." && pwd)
claude_dir="${CLAUDE_CONFIG_DIR:-$HOME/.claude}"
with_claude=1 with_hooks=1
for arg in "$@"; do
  case $arg in
    --no-claude) with_claude=0 ;;
    --no-hooks) with_hooks=0 ;;
    *) echo "unknown option: $arg" >&2; exit 2 ;;
  esac
done

# Without Claude Code there is nothing to set up for it.
if [ $with_claude = 1 ] && [ -z "${CLAUDE_CONFIG_DIR:-}" ] && [ ! -d "$claude_dir" ] && ! command -v claude >/dev/null 2>&1; then
  echo "Claude Code isn't installed, so only the leansim command will be. Rerun this if you add it later."
  with_claude=0
fi

say() { printf '\033[1m==>\033[0m %s\n' "$*"; }

# 1. Prerequisites. Nothing is downloaded except Rust crates from crates.io.
[ "$(uname -s)" = Darwin ] || { echo "leansim's iOS support needs macOS" >&2; exit 1; }
xcrun -f simctl >/dev/null 2>&1 || { echo "Xcode with a simulator runtime is required (xcrun simctl not found)" >&2; exit 1; }
if ! command -v cargo >/dev/null 2>&1; then
  echo "Rust is required. Install it with 'brew install rust' or from https://rustup.rs, then rerun." >&2
  exit 1
fi
# The first cargo on PATH may be old, or a rustup shim with no toolchain behind it.
need=$(sed -n 's/^rust-version = "1\.\([0-9]*\)"$/\1/p' "$repo/Cargo.toml")
for tool in cargo rustc; do
  # Asked from the source folder, where the build runs too: rustup can pick a different version per folder.
  have=$(cd "$repo" && "$tool" --version 2>/dev/null | sed -n "s/^$tool 1\\.\\([0-9]*\\)\\..*/\\1/p") || have=
  [ "${have:-0}" -lt "$need" ] || continue
  echo "leansim needs Rust 1.$need or later. $(command -v "$tool" || echo "$tool") is ${have:+1.}${have:-not working}." >&2
  echo "Update it with 'rustup default stable && rustup update stable' or 'brew upgrade rust', then rerun. Nothing was changed." >&2
  exit 1
done

configure() {
  if [ $with_hooks = 0 ]; then set -- "$@" --no-hooks; fi
  /usr/bin/python3 -I "$repo/setup/configure_claude.py" "$claude_dir" "$@"
}
# Check everything before changing anything, so a problem leaves nothing half installed.
[ $with_claude = 0 ] || configure --check
bindir="$HOME/.local/bin" probe="$HOME/.local/bin"
while [ ! -e "$probe" ]; do probe=$(dirname "$probe"); done
# Replacing the binary is a rename inside the folder, which an access list can deny without changing -w.
if [ ! -d "$probe" ] || [ ! -w "$probe" ] || [ ! -x "$probe" ] || { [ -e "$bindir/leansim" ] && [ ! -w "$bindir/leansim" ]; } \
  || /bin/ls -led "$probe" | grep -q ' deny .*delete_child'; then
  echo "leansim setup: cannot install into $bindir (check its permissions). Nothing was changed." >&2
  exit 1
fi

# 2. Build and install from source (your own build, nothing prebuilt).
say "Building leansim from $repo"
(cd "$repo" && cargo install --locked --path crates/leansim-cli --root "$HOME/.local" --force)
bin="$HOME/.local/bin/leansim"
"$bin" version
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *) say "Add $HOME/.local/bin to your PATH, e.g.: echo 'export PATH=\"\$HOME/.local/bin:\$PATH\"' >> ~/.zprofile" ;;
esac
found=$(command -v leansim || true)
if [ -n "$found" ] && ! [ "$found" -ef "$bin" ]; then
  say "Another leansim comes first on your PATH: $found. Remove it (after 'cargo install', run 'cargo uninstall leansim-cli') or put $HOME/.local/bin before it."
fi

if [ $with_claude = 0 ]; then
  say "Done. Next: 'leansim list', then 'leansim on <udid>'."
  exit 0
fi

# 3. The skill, the CLAUDE.md block and, unless --no-hooks, the guard hook. Changed files are backed up.
say "Setting up Claude Code in $claude_dir"
configure
others=$(grep -ril -e simctl -e simulator -e emulator --include=SKILL.md "$claude_dir/skills" "$claude_dir/plugins" 2>/dev/null \
  | grep -v leansim-simulators || true)
if [ -n "$others" ]; then
  say "These other skills also mention simulators. Check that they don't contradict leansim-simulators:"
  printf '%s\n' "$others" | sed 's/^/    /'
fi

say "Done. Restart Claude Code to load the changes. Next: 'leansim list', then 'leansim on <udid>'. For your security team: SECURITY.md covers the binary, setup/README.md covers this setup."
