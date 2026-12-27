# What the installer does

The [one-liner](../README.md#install) runs `install.sh` from the latest published release. Run it again to update.
Add `--no-claude` to install only the command.

```sh
curl -fsSL https://github.com/airbugg/leansim/releases/latest/download/install.sh | sh -s -- --no-claude
```

The installer checks for Xcode. If Rust is missing, it runs `brew install rust`, which may also update other Homebrew
packages. It fetches the release commit into a private temporary folder and checks that the full commit hash matches
the one in the installer. Then it runs `setup/install.sh` and deletes the folder.

`setup/install.sh` builds leansim from the source it sits in and sets up Claude Code to use it. It needs Xcode with a
simulator runtime, and Rust 1.95 or later.

## On a work Mac

To install only code that your security team has reviewed, give them `SECURITY.md` and this page.
Then use a clone at the commit they approved.

```sh
commit=<the full 40-character commit they approved>
git clone https://github.com/airbugg/leansim &&
  cd ./leansim &&
  git checkout --detach "$commit" &&
  test "$(git rev-parse HEAD)" = "$commit" &&
  setup/install.sh --no-claude
```

The lines are chained, so nothing is installed unless the checkout is exactly that commit. `--no-claude` installs only the
leansim command. Leave it out if they also approve the Claude Code changes below.

## Other ways to install

To build from a clone, run `setup/install.sh` in it. For only the command, with stable Rust installed:

```sh
cargo install --locked --path crates/leansim-cli
```

### Install the prebuilt command

Download `leansim` and `leansim.sha256` from the same [release](https://github.com/airbugg/leansim/releases). The executable runs on Apple silicon and Intel. Keep both filenames unchanged and run this check in their directory.

```sh
shasum -c leansim.sha256
```

Continue only if the check prints `leansim: OK`. The checksum verifies that the file matches the published digest. The ad-hoc signature does not identify the developer. The download is not notarized. Gatekeeper and some corporate security tools may block it. If that happens, follow your organization's software approval process or build from source if permitted.

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 leansim "$HOME/.local/bin/leansim"
"$HOME/.local/bin/leansim" version
```

Add `$HOME/.local/bin` to your `PATH` if needed.

## What it changes

| What | Where |
|---|---|
| The leansim binary, built from this source. Replaces an existing one. | `~/.local/bin/leansim` |
| A skill with the commands to use | `~/.claude/skills/leansim-simulators/SKILL.md` |
| A marked block telling Claude to follow that skill, in every project | `~/.claude/CLAUDE.md` |
| A hook program, and its entry under `hooks.PreToolUse` | `~/.claude/hooks/leansim-guard.py`, `~/.claude/settings.json` |

The Claude Code part runs if `~/.claude` exists, `CLAUDE_CONFIG_DIR` is set or the `claude` command is found. If
`CLAUDE_CONFIG_DIR` is set, that folder is used instead of `~/.claude`. `--no-claude` and `--no-hooks` skip a part. They
don't remove what an earlier run added.

`setup/install.sh` checks the Claude files before it builds. If one is malformed, it stops before changing anything,
though the one-liner may already have installed Rust. A changed file is first copied to
`<file>.bak-leansim-<time>-<random>`, with the same permissions. If `CLAUDE.md` or `settings.json` is a link, for example into a folder of dotfiles, setup changes the file it points to. If the skill or the hook is a link, it stops. Setup also searches installed skills and plugins for the
words simctl, simulator and emulator, and prints the matching file names. Cargo downloads the locked Rust
dependencies from crates.io.

## The hook

Claude Code passes every Bash command to the hook before running it. The hook stores and sends nothing, runs no
other program, and allows anything it can't parse. It is a reminder, not a security boundary. It blocks, naming
the command to use instead:

- `simslim …`
- `xcrun simctl boot …`
- `emulator -avd …` or `emulator @…` without `-gpu`

Set `LEANSIM_GUARD=off` to turn it off for one session. It doesn't see Xcode's own test runs, which boot
simulators themselves. A simulator slimmed with `leansim on` stays slim across those boots on iOS 18.5 and later,
but the copies Xcode makes for parallel testing start unslimmed.

## Uninstall

1. Delete your pools with `leansim pool down <name>`, and cancel jobs that `leansim queue status` still shows.
   Run `leansim off <udid> --preserve-boot-state` on each simulator you want back to normal.
2. Remove the `leansim-guard.py` entry from `~/.claude/settings.json`, and the block between the `leansim` markers
   from `~/.claude/CLAUDE.md`.
3. Delete the hook `~/.claude/hooks/leansim-guard.py` and the skill `~/.claude/skills/leansim-simulators/SKILL.md`. If
   you had your own hook or skill at that path, restore it from the `.bak-leansim-…` copy beside it.
4. Delete `~/.local/bin/leansim`, and if they exist `~/Library/Caches/leansim`, `~/.config/leansim` and
   `~/Library/Application Support/leansim`. The last one holds the logs of your queued jobs, with whatever they printed.
5. Delete the `.bak-leansim-…` copies in `~/.claude` once you no longer need them.

If you set `CLAUDE_CONFIG_DIR`, use that folder instead of `~/.claude`. If you once installed leansim with
`cargo install`, also run `cargo uninstall leansim-cli`. Rust stays installed.

## Tests

`python3 setup/test_setup.py` checks the hook, the file changes and the installers in temporary folders.
