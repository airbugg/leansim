# leansim

leansim makes iOS simulators use about 4x less memory. A new simulator starts over 200 processes, many of them for things most apps never touch, such as Siri, News and iCloud sync. leansim turns those off, so more simulators fit on your Mac and each one is quiet once it has started. Your app, its data and Xcode are not touched, and `leansim off` puts everything back.

It also works with tvOS, watchOS and visionOS simulators, and it can measure Android emulators and print faster launch settings for them.

## Install

You need a Mac with Xcode. Paste this into Terminal:

```sh
curl -fsSL https://raw.githubusercontent.com/airbugg/leansim/main/install.sh | sh
```

It installs Rust with Homebrew if you don't have it, builds leansim from source, and puts it in `~/.local/bin`. If you use Claude Code, it also adds a skill, a short `CLAUDE.md` section and a hook, so Claude uses leansim by itself. Restart Claude Code afterwards. To skip that part, end the line with `| sh -s -- --no-claude`. If Terminal then says `command not found: leansim`, run the `export PATH` line that the installer printed and open a new window.

Run the same line again to update. [What the installer does](setup/README.md) lists every file it changes and how to uninstall. **On a work Mac, show that page and [SECURITY.md](SECURITY.md) to your security team first.** If they approve a specific commit, [install from a clone](setup/README.md#on-a-work-mac) instead of using this line.

## Slim your first simulator

```sh
leansim list          # find your simulator and copy its ID
leansim on <udid>     # slim it; it restarts once
leansim top           # see how much memory it uses now (q to quit)
```

It stays slim after restarts, so you do this once for each simulator. This needs iOS 18.5 or later. On older versions, boot the simulator first and run `leansim on <udid> --no-reboot` after every boot.

## FAQ

**OK, so what do I do now when I write a feature?**
Nothing new. Run your app from Xcode, React Native or Claude Code on the simulator you slimmed, as you always do. Only think about leansim when your feature needs a system service that is off, which is the next question.

**Something doesn't work in my slim simulator. Is it leansim?**
It might be. These are off by default:

| Your feature uses | Keep this group on |
| --- | --- |
| Remote push notifications, in-app purchases, Apple Pay | `store` |
| Universal links | `web` |
| Photo picker | `photos` |
| Contacts or calendar | `pim` |
| Widgets, Live Activities | `widgets` |
| Spotlight, recent files in the document picker | `search` |
| Sign in with Apple, iCloud | `icloud` |
| HealthKit, HomeKit | `health` |

Turn a group back on right away, then keep it on for good:

```sh
leansim enable <udid> store         # now, without a restart
leansim on <udid> --except store    # from now on
```

`leansim profiles` lists every group and what stops working without it. If you're still not sure, run `leansim off <udid>` and try again on the normal simulator.

**How do I give my whole team the same setup?**
Commit a small file, for example `leansim.json`, and use it with `leansim on <udid> --profile leansim.json`:

```json
{ "name": "our-app", "except": ["store", "web"] }
```

`leansim doctor <udid> --requires push,universal-links` fails if something your app needs is off, which is useful in CI.

**What changes when I work with Claude Code?**
You ask for what you want, such as "run the tests on a simulator". Claude creates and slims its own simulator, and asks before it changes one of yours. The hook stops it from running `simctl boot` or `simslim` directly. To turn the hook off for one session, start Claude with `LEANSIM_GUARD=off claude`.

**Do my tests get faster?**
Mostly when you run several simulators at once, because the Mac no longer runs out of memory. Slim the simulators before the run. The copies that Xcode makes for parallel testing, and the ones Detox creates itself, start as normal simulators.

**When do I have to run `leansim on` again?**
After you erase a simulator or create a new one, for example after an Xcode update brings a new iOS version.

**Should I still test on a normal simulator?**
Yes, before you release something that uses a service from the table above. Real iPhones are never affected.

**Does it help with Android?**
Partly. Our lean emulator setup ran a test suite about twice as fast. For now leansim only prints its launch settings, with `leansim android profiles --api 34`, and you start the emulator with them yourself. Disabling the emulator's extra apps, the other part of that setup, isn't in leansim yet.

**How do I undo it?**
`leansim off <udid>` returns one simulator to normal. To remove leansim, follow [Uninstall](setup/README.md#uninstall).

## Results so far

Measured on a Mac mini (M4, 16 GB, macOS 27.0, iOS 27.2, Android emulator 37.3.10, API 34) while other work was running, so treat the ratios as indicative. Nothing below is estimated.

### Against a regular simulator or emulator

| Measured | Regular | leansim | Difference |
| --- | --: | --: | --- |
| **iOS simulator** | | | |
| Memory 60 s after boot¹ | 2,366 MiB | 541 MiB | 4.4x less |
| Processes running¹ | 239 | 74 | 3.2x fewer |
| CPU after settling, all simulator processes¹ | 575% | 1% | almost none |
| Boot to ready¹ | 3.38 s | 2.39 s | 1.4x faster |
| **Android emulator** | | | |
| Tests per minute, 2 emulators each | 25.4 | 74.3 | 2.9x more |
| Best tests per minute (regular at 2 emulators, leansim at 4) | 25.4 | 98.1 | 3.9x more |
| Suite time, 1 emulator | 39.4 s | 18.5 s | 2.1x faster |
| Emulator CPU per suite pass | 275 CPU-s | 27 CPU-s | 10x less |
| CPU while scrolling a long list | 5.97 cores | 0.74 cores | 8x less |
| Memory while idle, per emulator | 5,388 MB | 3,842 MB | 1.4x less |
| Time to a ready emulator (cold boot against snapshot start) | 16 to 60 s | 1.7 to 2.7 s | seconds, not a minute |

¹ Medians of 3 boots of a new iPhone 17 simulator on iOS 27.2, one at a time, leansim's slim profile against stock. The stock simulator was still busy after 60 s, so CPU gets no ratio.

Android uses leansim's `ci` profile: 2 cores, `-gpu host`, 720x1280, 2560 MB guest RAM and 46 packages disabled. Regular is 4 cores, software GPU and 1080x2400. This version prints the launch settings but does not disable the packages for you. The tests are Now in Android's 11-test UI suite; no test failed on either.

### Against simslim

Medians of 10 alternating runs each. "2x met" means both the median and the fastest run were at least twice as fast.

| Command | simslim | leansim | Difference | 2x target |
| --- | --: | --: | --- | --- |
| `list` | 1.47 s | 0.30 s | 4.9x faster | met |
| `list --booted` | 1.50 s | 0.32 s | 4.6x faster | met |
| `measure` | 0.72 s | 0.14 s | 5.2x faster | met |
| `disk-plan` | 1.10 s | 0.52 s | 2.1x faster | met |
| `top` | 1.60 s | 1.04 s | 1.5x faster | under 2x |
| `status` | 0.37 s | 0.28 s | 1.3x faster | under 2x |
| `profiles` | 4.2 ms | 3.3 ms | 1.3x faster | under 2x |
| `size` | 0.38 s | 0.41 s | no faster | no gain |
| `on` | 8.11 s | 8.26 s | same speed | iOS reboot |
| `off` | 8.11 s | 8.00 s | same speed | iOS reboot |

`on` and `off` are medians of 8 alternating runs on a fresh simulator with nothing else booted. Both tools are within 2%, because nearly all the time is iOS rebooting. leansim spends 0.09 s on a deliberate check that the simulator is really shut down before it writes.

### Still to come

Detox end-to-end tests (regular against lean, iOS and Android).

Sources: [iOS command timings](bench/results/2026-12-21-91bef05/results.md), [on/off and stock against slim, 22 December](bench/results/2026-12-22-58500c0/results.md), and [Android rounds 1 to 4](docs/research/android/bench-android.md).

## Other ways to install

To build from a clone, run `setup/install.sh` in it. For only the command, with stable Rust installed:

```sh
cargo install --locked --path crates/leansim-cli
```

### From a release

No release is published yet. When there is one:

Download `leansim` and `leansim.sha256` from the same [release](https://github.com/airbugg/leansim/releases). The executable contains Apple silicon and Intel builds. Keep both filenames unchanged and run the check in their directory.

```sh
shasum -c leansim.sha256
```

Continue only if the check prints `leansim: OK`. The checksum verifies that the file matches the published digest. The ad-hoc signature does not identify the developer. The download is not notarized. Gatekeeper and some corporate security tools may block it. If that happens, follow your organization’s software approval process or build from source if permitted.

```sh
mkdir -p "$HOME/.local/bin"
install -m 755 leansim "$HOME/.local/bin/leansim"
"$HOME/.local/bin/leansim" version
```

Add `$HOME/.local/bin` to your `PATH` if needed.

## Commands

Start with `leansim list` to find the exact simulator UDID. Use `leansim profiles` to review the services and the effects of disabling them. Run `leansim help` or `leansim <command> --help` for arguments and options.

| Command | Purpose |
| --- | --- |
| `help` | Show commands and options. |
| `list` | List available simulators and their slim status. |
| `profiles [id]` | Show categories or the services in one category. |
| `profile [path]` | Build a JSON profile interactively. |
| `on <udid>` | Apply a profile and reboot. Use `--no-reboot` for the current session. |
| `off <udid>` | Restore managed services and reboot. |
| `enable <udid> <ids>`, `disable <udid> <ids>` | Change categories or labels on a booted simulator. Use `--save` to update a profile. |
| `watch` | Slim simulators as they start, until you press Ctrl-C. It installs nothing and runs only while you keep it open. |
| `status <udid>` | Report the state of a booted simulator. Add `--dropped` for disabled services. |
| `verify <udid>` | Check the live overrides against a profile. |
| `doctor <udid>` | Check that required features still have their services. |
| `measure <udid>`, `top [udid]` | Measure memory or monitor CPU, memory and processes. |
| `size <udid>` | Report allocated disk space. |
| `disk-categories`, `disk-plan <udid>` | Review cleanup categories and measure reclaimable space. |
| `disk-clean <udid>` | Permanently delete selected data with `--categories` and `--confirm`. |
| `clone <udid> <name>`, `repair-clone <source-udid> <clone-udid>` | Clone a simulator or repair references to the source in an existing clone. |
| `rename <udid> <name>` | Rename a simulator. |
| `boot <udid>`, `shutdown <udid>` | Boot or shut down one simulator. |
| `erase <udid>`, `delete <udid>` | Erase apps, data and settings or delete the simulator itself. |
| `version` | Print the compatibility version, build version and Git commit. |

## Differences from simslim

- leansim has no `auto` mode, which injected a library into simulator services, and contains none of its code. `status` reports existing `simslim auto` setups. Use `leansim on <udid>` to convert one to ordinary slimming or `leansim off <udid>` to restore stock. Watch skips these devices.
- **Without `--only-set`, watch also slims simulators in the default and Xcode testing sets.** Like simslim, `--set` adds a set. The leansim option `--only-set` restricts commands to existing sets you name. For example, `leansim list --only-set /path/to/pool` lists only the simulators in that pool. Repeat the option or use commas. Name `default` or `testing` to include those sets. Empty values and combining the two options are errors.
- `disk-clean --confirm=` is rejected. Review `disk-plan` before passing `--confirm`. Cleanup cannot be undone.
- The first line of `leansim version` stays `leansim 0.18.0` for scripts that read the simslim compatibility version. The second line gives the leansim workspace version and commit. A modified checkout adds `-dirty`. A source archive without Git metadata reports `unknown`.

See [SECURITY.md](SECURITY.md) for device selection, process inspection, file changes and cleanup safeguards.

## License

MIT. leansim is a Rust port of [MobAI-App’s simslim](https://github.com/MobAI-App/simslim) v0.18.0: the service catalog, profiles, command behavior and tests are based on it. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
