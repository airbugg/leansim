# Working on leansim

Checks run on your own machine. There is no hosted CI.

```sh
tools/check.py --hooks   # once per clone: commits and pushes then run what they need
tools/check.py           # everything, before a merge
tools/check.py --merge 7 # merge pull request 7, if its exact commit has passed
```

| When | What has to pass | About |
| --- | --- | --- |
| Commit | Formatting | under a second |
| Push | Clippy, the tests, the setup scripts | a minute |
| Merge to main | Also the installer for real, and a build with the oldest Rust we support | a few minutes |

Only what changed since the last pass runs again. A watcher on the maintainer's Mac checks each pull request that is no longer a draft, as it would be merged, and sets the status `checks`. A merge needs a Mac, because the Apple code only runs there, with Colima for the tests on Linux: `brew install cargo-zigbuild colima && colima start`. `tools/checks.py` lists every check.

Claude Code sets up the git hooks by itself, formats each Rust file it edits and has to fix Clippy's findings before it finishes (`.claude/settings.json`).

A test has to fail when the behavior it describes breaks. To find code whose tests wouldn't notice, install [cargo-mutants](https://mutants.rs) and run `cargo mutants --in-diff <(git diff main)`.

To release, push a tag such as `v0.2.0` and run `tools/release.sh` on a Mac. It uploads a draft.
