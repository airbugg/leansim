#!/bin/sh
# The one-line installer for real, into empty home folders. setup/test_setup.py covers the refusals.
set -eu
work=$(mktemp -d "${TMPDIR:-/tmp}/leansim-install-check.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM HUP
export CARGO_HOME="${CARGO_HOME:-$HOME/.cargo}" RUSTUP_HOME="${RUSTUP_HOME:-$HOME/.rustup}" CARGO_TARGET_DIR="$work/target"
# Set, it would send the installer to the real Claude settings whatever HOME says.
unset CLAUDE_CONFIG_DIR

# Git fetches this copy in place of the address in install.sh.
git clone -q --no-local "$(git rev-parse --show-toplevel)" "$work/source"
cd "$work/source"
export GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0="url.file://$work/source.insteadOf" GIT_CONFIG_VALUE_0=https://github.com/airbugg/leansim
sh tools/stamp_install.sh "$(git rev-parse HEAD)" > "$work/install.sh"

export HOME="$work/plain home"; mkdir "$HOME"
sh -s -- --no-claude < "$work/install.sh"
test ! -e "$HOME/.claude"

export HOME="$work/claude home"; mkdir -p "$HOME/.claude"
sh < "$work/install.sh"
"$HOME/.local/bin/leansim" version | grep -F "(commit $(git rev-parse HEAD))"
"$HOME/.local/bin/leansim" list
test -x "$HOME/.claude/hooks/leansim-guard.py"
test -f "$HOME/.claude/skills/leansim-simulators/SKILL.md"

git -c user.name=check -c user.email=check@example.com commit -q --allow-empty -m "A newer revision"
sh tools/stamp_install.sh "$(git rev-parse HEAD)" > "$work/install.sh"
sh < "$work/install.sh"
"$HOME/.local/bin/leansim" version | grep -F "(commit $(git rev-parse HEAD))"
