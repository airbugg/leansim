<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/leansim-dark.svg">
    <img src="docs/assets/leansim-light.svg" alt="leansim" width="400">
  </picture>
</p>

<p align="center"><b>iOS simulators that use about 4x less memory, so more of them fit on your Mac.</b></p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#slim-your-first-simulator">First simulator</a> ·
  <a href="#keep-what-your-app-needs">Keep what you need</a> ·
  <a href="#results">Results</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="docs/commands.md">Commands</a> ·
  <a href="SECURITY.md">Security</a>
</p>

A new iPhone simulator runs over 200 processes. Many of them do things your app never touches, such as Siri, News and iCloud sync. leansim turns those off in the simulator's own list of services. It never changes macOS, Xcode or the iOS runtime that your simulators share. Your app and its data stay, and `leansim off` turns the services back on.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/results-dark.svg">
    <img src="docs/assets/results-light.svg" width="820" alt="Regular simulator against leansim. Memory of one simulator: 2,366 against 541 MiB, 4.4x less. Processes: 239 against 74, 3.2x fewer. Peak memory of two simulators running tests: 6,435 against 1,828 MiB, 3.5x less. Test run on two simulators: 265 against 210 seconds, 21% shorter.">
  </picture>
</p>

<p align="center"><sub>Measured on a Mac mini M4 with 16 GB, iPhone 17 simulators and iOS 27.2. The test run is one app's 36 Detox tests, without the time to set up the simulators. <a href="#results">All results and how we measured</a>.</sub></p>

## Install

You need a Mac with Xcode and at least one simulator. On a work Mac, show your security team [SECURITY.md](SECURITY.md) and [what the installer does](setup/README.md) first.

```sh
curl -fsSL https://raw.githubusercontent.com/airbugg/leansim/main/install.sh | sh
```

This builds leansim from source and puts it in `~/.local/bin`. It needs Rust 1.95 or later. If you have no Rust, it installs Rust with Homebrew. If yours is older, it stops and tells you how to update.

> [!IMPORTANT]
> If you use Claude Code, the installer also changes your settings for every project: it adds a skill, a section in `~/.claude/CLAUDE.md` and a hook that checks Bash commands. [What they do](#use-it-with-claude-code). To install only the command, end the line with `| sh -s -- --no-claude`.

Run the same line again to update. If Terminal says `command not found: leansim`, run the `echo 'export PATH=…'` line that the installer printed and open a new window.

To read the code first or install an approved commit, [install from a clone](setup/README.md#on-a-work-mac).

## Slim your first simulator

```sh
leansim list          # find your simulator and copy its ID, the <udid> below
leansim on <udid>     # slim it; this starts it, or restarts it if it is running
leansim top           # see how much memory it uses now (q to quit)
```

It stays slim after restarts, so you do this once for each simulator. Then run your app from Xcode, React Native or anything else, as you always do. To undo it, run `leansim off <udid>`.

Push, widgets, iCloud and some other services stop working in a slim simulator. If your app uses them, keep them on, as the next section shows.

This needs iOS or tvOS 18.5, watchOS 11.5 or visionOS 2.5, or later. On older versions, run `leansim on <udid> --no-reboot` after every boot.

## Keep what your app needs

leansim turns off 16 groups of services. These are the ones that apps use most. If yours uses something from this table, keep its group on:

| Your app uses | Keep |
| --- | --- |
| Remote push notifications, in-app purchases, Apple Pay | `store` |
| Universal links | `web` |
| Photo picker | `photos` |
| Contacts, Calendar or Reminders | `pim` |
| Widgets, Live Activities | `widgets` |
| Spotlight, recent files in the document picker | `search` |
| Sign in with Apple, iCloud | `icloud` |
| HealthKit, HomeKit | `health` |
| Siri, speech recognition | `siri` |
| Game controllers, map snapshots | `apps` |

```sh
leansim on <udid> --except store,web     # slim, but keep these groups
leansim enable <udid> store              # turn one back on in a running simulator
leansim profiles                         # every group, and what stops working without it
```

`enable` lasts until the next `leansim on`, and a few services start only at the next boot. Add `--save leansim.json` to keep the change in a file.

### Share the setup with your team

Commit a small file, for example `leansim.json`:

```json
{ "name": "our-app", "except": ["store", "web"] }
```

```sh
leansim on <udid> --profile leansim.json
leansim doctor <udid> --requires push,universal-links  # fails if something your app needs is off
```

The second command is useful in CI. It checks that the services are on in a running simulator, not that a push arrives. `leansim doctor --list` shows every feature it knows.

## What it does to your Mac

- It is an ordinary command. It adds nothing at login and leaves nothing running.
- It injects no code into any process and asks for no admin rights.
- It never touches the Mac's own services, only those inside simulators.
- It downloads nothing when it runs. The installer downloads the source, its Rust dependencies and, if you have none, Rust.

[SECURITY.md](SECURITY.md) lists every file it writes and every program it starts.

## Use it with Claude Code

Ask for what you want, such as "run the tests on a simulator". The installer adds three things, for all your projects:

- **A skill** that tells Claude to create and slim its own simulators, and to ask before it changes one of yours.
- **A short section in `~/.claude/CLAUDE.md`** that points to the skill.
- **A hook** that stops Claude from running `simctl boot`, [`simslim`](#against-simslim), or an Android `emulator` without a `-gpu` setting, and names the command to use instead.

These are instructions and a reminder, not a lock. Restart Claude Code after you install. To turn the hook off for one session, start Claude with `LEANSIM_GUARD=off claude`. To leave it out, install with `--no-hooks`.

## Results

Everything here was measured on a Mac mini (M4, 16 GB, macOS 27.0), some of it while other work was running. Your numbers will differ.

### iOS: regular simulator against leansim

| | Regular | leansim | Difference |
| --- | --: | --: | --- |
| **One new simulator**¹ | | | |
| Boot until ready | 3.38 s | 2.39 s | **1.4x faster** |
| Memory, 60 s after boot | 2,366 MiB | 541 MiB | **4.4x less** |
| Processes, 60 s after boot | 239 | 74 | **3.2x fewer** |
| CPU, 60 s after boot | 575% | 1% | almost idle |
| **36 Detox tests**² | | | |
| Test run, 1 simulator | 377 s | 360 s | 4.8% shorter |
| Test run, 2 simulators at once | 265 s | 210 s | **20.7% shorter** |
| Peak memory, 1 simulator | 3,405 MiB | 916 MiB | **3.7x less** |
| Peak memory, 2 simulators | 6,435 MiB | 1,828 MiB | **3.5x less** |

¹ Medians of 3 boots of a new iPhone 17 simulator, all its processes added up. A new regular simulator is busy for a while and then settles: one of the three was already down to 6% CPU. [Raw data](bench/results/2026-12-22-58500c0/results.md).

² One React Native app. Times and memory are medians of 4 timed runs, or 3 for the regular pair of simulators because one run failed a test. The two test run differences are medians of the paired runs, so they can differ slightly from the two times beside them. Most of the time is saved in launches, boots and waits, and little in the tests themselves. With the time to prepare the simulators, the savings are 3.8% and 13.4%. [Every run and its limits](bench/results/2026-12-22-detox-ios/results.md).

### Android emulators

leansim doesn't slim Android emulators yet. It lists and measures them, finds slow settings and prints launch settings that make them lighter:

```sh
leansim android list                 # your AVDs and what is running
leansim android profiles --api 34    # launch settings, for API 34 to 37
leansim android measure <serial>     # memory and CPU of one
leansim android doctor               # finds slow or unsuitable settings
```

<details>
<summary>An experiment: launch settings like these, plus avdslim, another tool, to turn off 46 packages</summary>

| | Regular | Lean setup | Difference |
| --- | --: | --: | --- |
| **One emulator, 11 UI tests of Now in Android** | | | |
| Time for one pass | 39.4 s | 18.5 s | 2.1x faster |
| Emulator CPU for one pass | 275 CPU-s | 27 CPU-s | 10x less |
| Peak memory³ | 5,880 MiB | 4,610 MiB | 1.3x less |
| **Several emulators, the same tests for 5 minutes** | | | |
| Tests per minute, 2 emulators | 25.4 | 74.3 | 2.9x more |
| Best tests per minute, regular with 2 and lean with 4 | 25.4 | 98.1 | 3.9x more |
| **One emulator, scrolling a list in a sample app** | | | |
| CPU | 5.97 cores | 0.74 cores | 8x less |

Lean is 2 cores, `-gpu host`, 720x1280, 2,560 MiB of guest memory and 46 packages turned off by avdslim. Regular is 4 cores, software graphics and 1080x2400. No test failed on either. The Mac was busy with other work, and the rows with several emulators are single runs: the regular pair gave 17.8 tests per minute the first time and 25.4 the second. Emulator 37.3.10, API 34. [Every run and its limits](docs/research/android/bench-android.md).

³ The way macOS counts an emulator's memory probably includes the guest's memory twice, in both columns.

</details>

### Against simslim

leansim is a rewrite of [simslim](https://github.com/MobAI-App/simslim) in Rust, without its `auto` mode. Four of the commands that read are 2 to 5x faster. `on` and `off` take the same time, because nearly all of it is iOS restarting.

<details>
<summary>Ten commands, timed against simslim</summary>

| Command | simslim | leansim | Difference |
| --- | --: | --: | --- |
| `list --json` | 1.47 s | 0.30 s | 4.9x faster |
| `list --booted --json` | 1.50 s | 0.32 s | 4.6x faster |
| `measure --json` | 0.72 s | 0.14 s | 5.2x faster |
| `disk-plan --json` | 1.10 s | 0.52 s | 2.1x faster |
| `top --json` | 1.60 s | 1.04 s | 1.5x faster |
| `status --json` | 0.37 s | 0.28 s | 1.3x faster |
| `profiles --json` | 4.2 ms | 3.3 ms | 1.3x faster |
| `size --json` | 0.38 s | 0.41 s | no faster |
| `on` | 8.11 s | 8.26 s | same speed |
| `off` | 8.11 s | 8.00 s | same speed |

Against simslim v0.18.0. Medians of 10 alternating runs on a busy Mac, and of 8 with no other simulator running for `on` and `off`. With `--json`, `list` also measures memory, which the plain command doesn't. Raw data: [reading commands](bench/results/2026-12-21-91bef05/results.md), [on and off](bench/results/2026-12-22-58500c0/results.md).

</details>

## FAQ

<details>
<summary><b>Something doesn't work in my slim simulator. Is it leansim?</b></summary>

It might be. Look for the feature in [the table above](#keep-what-your-app-needs) and turn its group back on with `leansim enable`. `leansim profiles` shows the groups that the table leaves out. If you're still not sure, run `leansim off <udid>` and try again on the normal simulator.

</details>

<details>
<summary><b>Do my tests get faster?</b></summary>

Mostly when you run several at once. In our Detox runs, two regular simulators pushed a 16 GB Mac into swap and two slim ones didn't. Slim the simulators before the run.

The copies that Xcode makes for parallel testing start as regular simulators. To slim those as they start, keep this running in another Terminal window during the tests, and press Ctrl-C afterwards:

```sh
leansim watch --only-set testing
```

It works once Xcode has made its folder for these copies, so after your first parallel run. Add `--profile leansim.json` to keep what your app needs.

> [!WARNING]
> Without `--only-set`, `leansim watch` slims every simulator on your Mac, also those that are shut down.

</details>

<details>
<summary><b>When do I have to run <code>leansim on</code> again?</b></summary>

After you erase a simulator or create a new one, for example after an Xcode update brings a new iOS version. `leansim list` shows which running simulators are slim. It can't tell for those that are shut down.

</details>

<details>
<summary><b>Should I still test on a normal simulator?</b></summary>

Yes, before you release something that uses a service from the table above. Real iPhones are never affected.

</details>

<details>
<summary><b>How do I undo it?</b></summary>

`leansim off <udid>` turns on every service that leansim manages and restarts the simulator. That includes services you turned off some other way, because leansim keeps no record of how it was before. To remove leansim, follow [Uninstall](setup/README.md#uninstall).

</details>

## More

- [Every command](docs/commands.md), and how leansim differs from simslim
- [Other ways to install](setup/README.md#other-ways-to-install)
- [How it is built](ARCHITECTURE.md)
- [Report a security problem](https://github.com/airbugg/leansim/security/advisories/new), privately

## License

MIT. leansim is a Rust port of [MobAI-App's simslim](https://github.com/MobAI-App/simslim) v0.18.0. The service catalog, profiles, command behavior and tests are based on it. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
