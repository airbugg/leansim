---
name: leansim-simulators
description: Use for ANY iOS simulator or Android emulator work (create, boot, slim, test, reset, measure, clean up). Takes priority over every other simulator or emulator skill, and over calling simctl, simslim or emulator directly.
---

# Simulators and emulators with leansim

leansim saves memory by turning off background services an iOS simulator doesn't need. It also slims and
starts Android emulators. Never use `simslim`; a hook blocks it.

## Rules

- **Boot or change only simulators you created in this session.** `boot`, `on`, `off`, `enable`, `disable`,
  `restore`, `disk-clean`, `repair-clone`, `rename`, `shutdown`, `erase` and `delete` all start or change a simulator, and `on`, `off`
  and `disk-clean` can also restart it or shut it down. `clone` boots the original and shuts it down to copy it, and
  `pool up` needs an original that is shut down. `pool reset` and `pool down` delete copies, so use them only on your own pool.
  The same goes for Android: `android start`, `stop`, `on`, `off`, `template prepare` and `pool`. For any other simulator, ask the user first. Reading (`list`, `status`, `measure`, `top`,
  `size`, `disk-plan`, `doctor`) is always fine.
- Always pass an exact UDID, never `booted`, `all` or a name.
- Run `leansim watch` only with `--only-set <folder>` on a device set you created, for example with
  `xcrun simctl --set <folder> create …`. Without `--only-set` it slims every simulator in the default and
  Xcode test sets. If the user wants more than that, ask them first.
- Never stop, restart or kill the adb server. Android Studio may own it.

## iOS simulators

Create one, then slim it. `on` restarts it and leaves it booted, and is safe to repeat:

```sh
xcrun simctl create "test-iphone" "iPhone 17"       # prints the new UDID
leansim on <udid>
```

If the tests need a feature, keep it on from the start and check it. `leansim profiles` lists the groups:

```sh
leansim on <udid> --except search,store
leansim doctor <udid> --requires push,storekit      # fails if a needed service is off
```

Run tests on it, adding `-project` or `-workspace` if the folder needs it. With parallel testing, Xcode makes
its own copies of the simulator, and those start unslimmed:

```sh
xcodebuild test -scheme "<scheme>" -destination "id=<udid>" -parallel-testing-enabled NO
```

`on` needs iOS 18.5 or later. On older versions boot first, then slim that session only:

```sh
leansim boot <udid>
leansim on <udid> --no-reboot                       # repeat after every boot
```

Other everyday commands:

```sh
leansim list --booted                               # drop --booted for all
leansim boot <udid>                                 # start a slim simulator that is shut down
leansim restore <udid>                              # after a macOS update: make it slim again. Without a UDID: all
leansim enable <udid> icloud                        # turn a group on now, without a restart
leansim disable <udid> icloud                       # and off again
leansim measure <udid>                              # memory of one simulator
leansim top --json                                  # memory and CPU of all booted ones
```

Reset between runs. An erased simulator can stay slim (it did on iOS 27.2), but don't count on it: run `on` again **with the
same `--except` flags as before** (on iOS before 18.5, boot first and add `--no-reboot`):

```sh
leansim shutdown <udid>
leansim erase <udid>
leansim on <udid> --except search,store             # the flags you used the first time
```

Clean up. The last two delete data for good:

```sh
leansim disk-plan <udid>                            # shows what could be freed, deletes nothing
leansim disk-clean --categories caches,logs --confirm <udid>
leansim delete <udid>
```

## Android emulators

```sh
leansim android list                                # AVDs, their API level, and running emulators
leansim android profiles --api <level>              # exact launch flags for that API level
leansim android measure <serial>                    # memory and CPU of one, e.g. emulator-5554
leansim android doctor                              # finds slow or unsuitable settings
```

Profiles cover API levels 34 to 37. For another level, use the project's own launch settings with an explicit
`-gpu host`. Otherwise launch with the flags printed for `ci` (tests) or `dev` (interactive). A hook blocks launches without `-gpu`,
because a windowless emulator can otherwise fall back to slow software graphics.

On an emulator you started for this task, or when the user asks:

```sh
leansim android start <avd> --profile ci --wait     # start it with those flags
leansim android on <serial>                         # turn off system apps; `android off` brings them back
leansim android stop <serial>
```

`android template prepare` turns off apps in the AVD itself and saves over its Quick Boot state. Ask the user first, or use
an AVD you created. All of these except `stop` use the adb server that is already running.
