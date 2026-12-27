# Working on leansim

Checks run on your own machine. There is no hosted CI.

```sh
tools/check.py --hooks   # once per clone: commits and pushes then run what they need
tools/check.py           # everything, before a merge
tools/check.py --merge 7 # merge pull request 7 by pushing its exact commit to main, if it has passed. Don't use GitHub's merge button: it can publish your private address
```

| When | What has to pass | About |
| --- | --- | --- |
| Commit | Formatting | under a second |
| Push | Clippy, the tests, the setup scripts | a minute |
| Merge to main | Also the installer for real, and a build with the oldest Rust we support | a few minutes |

Only what changed since the last pass runs again. A watcher on the maintainer's Mac checks each pull request from a branch of this repository that is no longer a draft, as it would be merged, and sets the status `checks`. Pull requests from forks aren't checked automatically. A merge needs a Mac, because the Apple code only runs there, with Colima for the tests on Linux: `brew install cargo-zigbuild colima`. `tools/checks.py` lists every check.

If you open the clone in Claude Code, it sets up the git hooks by itself, only in this clone, formats each Rust file it edits and has to fix Clippy's findings before it finishes (`.claude/settings.json`).

A test has to fail when the behavior it describes breaks. To find code whose tests wouldn't notice, install [cargo-mutants](https://mutants.rs) and run `cargo mutants --in-diff <(git diff main)`.

## Releasing

Push the tag that matches the version in `Cargo.toml`, such as `v0.2.0`. Run `tools/release.sh` on a Mac at that commit.
Read the draft on GitHub, check the files and publish it. New installs and updates get a fix only after you release it.
