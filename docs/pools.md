# Pools: several slim simulators at once

`leansim pool` makes several slim copies of one simulator and boots them. Prepare that simulator once: create it, slim it with `leansim on`, install or set up what every test needs, and shut it down. The pool only copies it.

```sh
leansim shutdown <udid>
leansim pool up <udid> --name "Slim Pool" -n 4     # add the --profile, --except or --keep you used with `on`
leansim pool args "Slim Pool" --for detox          # prints the config entry and --maxWorkers
leansim pool args "Slim Pool" --for xcodebuild     # prints the -destination flags
leansim pool reset "Slim Pool"                     # fresh copies, when tests left something behind
leansim pool down "Slim Pool"                      # deletes the copies, never your own simulator
```

- All copies share one name. Detox looks for simulators by name and gives each worker its own. When none is free, because there are more workers than copies or a second Detox session is running, it creates normal simulators named `<name>-Detox`. So don't use more workers than `pool args` prints, and run one session per pool.
- After a restart of the Mac, new copies are slow at first until the original has run once for about 30 seconds. `pool up` tells you when that is the case.
- Detox's `resetContentAndSettings()` erases a copy. In our test with iOS 27.2 an erased simulator stayed slim, but the apps and settings you prepared are gone. `pool reset` brings them back. If a copy is ever no longer slim, `pool status` says so, `pool args` fails, and running `pool up` again makes it slim.
- If `leansim watch` runs at the same time, give it the same `--profile`, `--except` and `--keep` as the pool. Otherwise it changes the copies to its own.
- leansim stops adding copies when the Mac runs short of memory or has less than 6 GiB of free disk, and tells you how many are ready. It exits with 0 if at least one is, so a script should read the number, for example with `--json`. `pool args` counts only those that exist.
- `pool args` works only for pools in the default device set, because Detox and Xcode look nowhere else.
- The pool keeps running until `pool down`. Nothing stays in the background to manage it. If a command is interrupted, run it again.
- **Not verified yet:** Xcode may still copy the simulators you pass to it for parallel testing, and such copies start as normal simulators. While tests run, `leansim list --only-set testing` shows them.
- **iOS 27.2:** Apple says that copying such a simulator [can fail because of leftover files](https://developer.apple.com/documentation/xcode-release-notes/xcode-27_2-release-notes) (188407822). leansim then lists the files and how to delete them. It doesn't delete them itself.
