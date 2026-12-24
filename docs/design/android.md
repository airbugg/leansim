# leansim Android backend: design (draft 3, with round 3 results)

Draft 3, 2026-12-21. Built from four research passes (Claude, Codex Astra 6.3 `gpt-6.3-astra`,
Gemini Neon `gemini-4-neon-xhigh`, Grok 4.7), three independent reviews of draft 1, and a benchmark on a Mac mini
([`bench-android.md`](../research/android/bench-android.md), rounds 1 and 2), and two rounds of
reviews of drafts 1 and 2. Draft 1's central idea, many
read-only copies sharing one snapshot's RAM, **does not work on macOS** and is dropped.

## What we measured (Mac mini, M4 16 GB, emulator 37.3.10 classic engine, API 34 google_apis)

| Setup | phys_footprint | Dirty | Ready |
| --- | --- | --- | --- |
| Stock (emulator picked software GPU) | 5.3 GB | 2.8 GB | 37 s |
| Stock + `-gpu host` | 5.1 GB | 2.6 GB | 36 s |
| Guest slimming (`avdslim on`) | 4.0 GB | 1.9 GB | 39 s |
| Guest slimming + `-lowram -memory 1536` | 3.2 GB | 1.6 GB | 32 s |
| Restore from default snapshot | 3.2 GB | 2.4 GB | 6 s |
| Restore from named snapshot | 3.6 GB | 2.5 GB | 4 s |

Idle, nothing installed, busy host (swap 5.6-9.2 GB), medians of 2-3 runs. Three `-read-only`
copies cost the same each as one alone with either snapshot type: **no sharing**. Forcing
`-feature QuickbootFileBacked` hung the guest 2 of 2 times.

Round 2 (same Mac, small sample app, 60 s of scrolling; footprint):

| Setup | Idle | CPU while scrolling | After scrolling |
| --- | --- | --- | --- |
| Stock (software GPU) | 5388 MB | 5.97 cores | 5480 MB |
| Stock + `-gpu host` | 5190 MB | 0.86 cores | 5440 MB |
| `ci` profile (slim, host GPU, 2560 MB, 2 cores, 720p) | 3842 MB | 0.74 cores | 4227 MB |
| `ci-lowram` (same, 1536 MB + `-lowram`) | 3070 MB | 0.67 cores | 3338 MB |

Round 3 (Now in Android, 11 UI tests x 3 passes, API 34, medians):

| Setup | Passed | Wall time per pass | CPU time per pass | Peak footprint |
| --- | --- | --- | --- | --- |
| Stock | 33/33 | 39.4 s | 275 s | 5880 MB |
| `ci` | 33/33 | 18.5 s | 27 s | 4610 MB |
| `ci-lowram` | 33/33 | 23.3 s | 37 s | 3499 MB |

30 kill-and-relaunch resets on `ci-lowram`: p50 3.7 s, p95 4.8 s, max 4.9 s, no cold boots; a
marker file, a changed setting and the installed app were gone after every reset. Two stock
emulators together ran fewer tests per minute than one (13.5 vs 18.9) and swapped 3 GB. The
`ci-lowram` concurrency sweep could not get past one member on the busy host.

What that means:

- **A real suite runs 2.1x faster with ~10x less CPU time on `ci`**, and passes on `ci-lowram`
  at 1.7x lower peak memory. The host was busier during the profile runs than during stock.

- **CPU: ~8x less under load, almost all from `-gpu host`.** Headless emulators on this Mac
  fall back to software rendering by default. This is the single biggest win and costs nothing.

- **Per-emulator memory: ~1.7x less than stock** today (5.3 -> 3.2 GB footprint, 2.8 -> 1.6 GB
  dirty), from guest slimming plus lower guest RAM. Guest slimming alone was ~25%, much more than
  the research predicted, so it moves up the build order.
- **Boot: ~6-9x faster** from snapshot restore (37 s -> 4-6 s). But a restored guest has ~0.8 GB
  more dirty memory than a cold-booted one with the same flags. Fast restore and lowest memory
  pull in opposite directions; profiles choose.
- `-gpu host` barely moves memory (4%); its win is CPU.
- Memory near 2x needs `ci-lowram` (1.75x idle, 1.6x after scrolling); `ci` at the RAM floor is
  1.4x.
- `-memory 1536` is below the API 34 floor (2560 MB). It must pass real app tests before it can be
  a default.

## Why SimSlim's 4x doesn't carry over

SimSlim's daemons are host macOS processes, so stopping one returns its memory to the Mac. An
Android emulator is one VM; guest pages freed inside it mostly stay mapped on the host. The ~25%
we did get from slimming is real but bounded. The other big lever, sharing RAM across copies,
is switched off in the emulator itself:

- Classic engine (`android-qemu2-glue/main.cpp`): `QuickbootFileBacked` is disabled on all macOS
  (bug 294436742), and on the newer branch on Linux too, even ext4. `-snapshot NAME` disables it
  anyway. Without it, every copy loads the snapshot into private memory.
- Next-generation engine (QEMU 11+, used for new API 37+ AVDs): `-read-only` workers **skip
  snapshot loading entirely** and cold boot (`snapshot_device.cc` 211-228). So read-only pools
  give no boot win there either.

## The plan instead: lean profiles + a warm pool

### 1. Lean profiles (largest win per emulator)

Explicit, never `auto`. The same values are used to prepare and to launch, or the snapshot is
rejected and every launch cold boots.

| Profile | GPU | Guest RAM | Cores | Display | Image | Guest slimming |
| --- | --- | --- | --- | --- | --- | --- |
| `dev` | `host` | API floor | 2-4 | 1080p | google_apis | standard |
| `ci` | `host` (Mac), `software` (GPU-less Linux) | floor | 2 | 720x1280 @ 320 dpi | google_apis | standard |
| `ci-atd` | as `ci` | floor | 2 | 720x1280 | aosp-atd / google-atd | none needed |
| `ci-lowram` | as `ci` | 1536 + `-lowram` | 2 | 720x1280 | google_apis | standard |

Plus `-no-audio`, cameras off, `-no-boot-anim`, `-no-window` for unattended use.

**Defaults from round 4:** `ci` is the default for test runs, with a pool of 3 on a shared 16 GB
Mac (88% of the 4-emulator throughput with about half the swapping). `ci-lowram` is for when
memory is tight: it passed every test but was slower than `ci` at every pool size, and peaked at
3 emulators. Native ABI always (arm64 on Apple Silicon, x86_64
on Intel/AMD), and API 37 phones can't go under 4 GB.

### 2. Guest slimming (P1, proven ~25%)

SimSlim's model ported to packages: categories of `pm disable-user --user 0` targets with
`--except` / `--keep`, plus settings (auto_sync off, bluetooth off, background process limit,
animations opt-in only). avdslim's MIT list is the starting catalog, re-measured per category.
A protected set is never touched: system_server dependencies, GMS core, WebView, SystemUI,
launcher, IME, and `com.google.android.bluetooth` on Android 16+ (boot loop). Every change is
journaled with its prior value (including "was unset") so `off` restores exactly.

**Where the memory win comes from (measured on a Mac mini).** A live `on` on a running `ci`
emulator cut guest used RAM by 23% (1,562 to 1,207 MB) and idle qemu CPU about 5x (9.5% to 1.7%),
but the host footprint did not drop (5.43 to 5.68 GB): qemu keeps the guest pages it has already
touched, so memory the guest frees is not returned to macOS. Round 1's ~25% host saving came from
booting with slimming already applied. So the memory win needs slimming *before* the snapshot:
cold boot, `on`, settle, save. That is the template prepare step in the pool (below, slice 4).
A live `on` is still worth it for CPU, and for a guest that is short of RAM.

### 3. Warm pool instead of a shared fleet (P1, after measurement and profiles)

Each emulator pays full memory on a Mac, so the pool is small. Its win is time: clean state in
seconds instead of a 30-60 s cold boot, reinstall or wipe.

**Reset by kill and relaunch** (measured 3.4-5.1 s, ~3.6 GB after): each pool member runs
`-read-only -no-snapshot-save` from the template; on release, kill it and launch again from the
same snapshot. All changes are discarded. A live `adb emu avd snapshot load` is refused under
`-read-only` (console returns `KO:` while `adb` exits 0), and on a writable emulator it was faster
(1.5-1.9 s) but memory grew with every reset (to ~4.4 GB) and changes are not discarded, so it is
not the default.

Template rules:

- Prepare once per template: cold boot with the profile, slim (`leansim android on`, so the
  pages the guest frees are never in the snapshot), let dexopt and first-run jobs finish, save
  the snapshot, then do **one writable start with exactly the same profile** before
  any read-only launch. If the AVD last ran with different settings, read-only launches silently
  cold boot (measured 12-29 s per reset).
- After every launch, confirm from the emulator log that the snapshot actually loaded, and treat
  any console `KO:` as a failure regardless of `adb`'s exit code.
- Start pool members one at a time, each after the previous one is ready. A read-only launch never
  saves guest state (`-read-only` already forces no exit save), but a successful Quick Boot load
  still rewrites `snapshots/default_boot/snapshot.pb` to count the load
  (`Snapshot::incrementSuccessfulLoads`, written in place with `O_TRUNC`, no lock). Concurrent
  loads race on that file and can leave the template's snapshot unusable.
- Templates live in leansim's own AVD directory (`ANDROID_AVD_HOME` set per launch), so Android
  Studio never lists them and can't overwrite their snapshots.
- Fingerprint: emulator build, **engine (classic or next-gen)**, image revision, ABI, RAM, cores,
  GPU mode, display, slimming profile version. Any change means a new template.
- Next-gen engine (API 37+): read-only workers skip snapshots, so pool members there need their
  own AVD copy (APFS `clonefile`); unmeasured, not in the first release.

**Admission control**, defined, not hand-waved:

- *Available* = system-wide reclaimable memory (macOS: free + inactive + purgeable from
  `host_statistics64`, refused at pressure level warning or worse; Linux: `MemAvailable`).
- *Cost per member* = measured peak footprint after the workload, not idle (e.g. `ci-lowram`
  3.3 GB after scrolling), plus a reserve for Gradle when a build runs on the same host.
- Also gate on CPU (sum of measured per-member load), free disk (at least 5 GB plus one overlay
  per member), and stagger launches so restore spikes don't overlap.

**Ownership:** a lease binds to the emulator's PID, console port, AVD path and adb transport id,
not just the serial, and every mutation re-checks it. leansim uses whatever adb server is already
running and refuses to kill or restart it; if the SDK adb and the running server disagree on
version, it stops and says so instead of taking over Android Studio's server.

Linux CI hosts get the same pool. Host KSM is documented as an admin option, never turned on by us.

### 4. Build, install and test loop (P1)

leansim audits and advises; it never rewrites the user's Gradle project.

- `build-doctor`: Gradle and AGP versions, configuration cache (Gradle 9's preferred mode),
  build cache, parallel, Isolated Projects where plugins allow (1.3-2.5x faster sync on 50-100
  modules), K2 (Anki-Android clean compile 57.7 -> 29.7 s), KSP2 over kapt, daemon heap,
  R8 off for debug. AGP 9.6 needs Gradle 9.9.3 and JDK 17.
- Dev builds for the emulator's ABI only (`-Pandroid.injected.build.abi=`); the density flag was
  removed in AGP 8.0.
- Install with `adb install -r -t -g`; use `--incremental` only if the device reports support;
  use Google's `android install` delta installs where present. Never uninstall between runs.
- Shard instrumented tests by class across the pool with runtime-aware balancing (Pinterest: 36%
  shorter CI feedback). Gradle Managed Devices with ATD and shards stays the supported fallback.

## Security rules

leansim's Android backend never:

- injects code into the emulator, guest processes or Android Studio;
- modifies, wraps or replaces SDK binaries, or puts shims on `PATH` (avdslim's `install-shim` does);
- uses `adb root`, `-writable-system`, `remount`, or touches SELinux;
- changes host kernel, hypervisor, firewall or antivirus settings;
- disables Android security checks (no `verifier_verify_adb_installs 0`);
- downloads or compiles code at runtime, or ships its own adb client;
- talks to a physical phone unless `--allow-physical` is given.

It runs only the SDK's own `emulator`, `adb` and `avdmanager` (and `sdkmanager` when asked). It
writes only: AVDs and templates under its own directory, its journal under
`~/Library/Application Support/leansim/android/` (not Caches, which macOS may clear) or
`$XDG_STATE_HOME` on Linux, and profile files the user names. The binary is signed and notarized.

## Rust layout (`crates/leansim-android`)

```
adb/        runs the SDK's adb; batches a whole plan into one `adb -s <serial> shell` script
            per device; parallel across devices
sdk/        SDK discovery, emulator version, engine detection, capability probe (cached)
avd/        config.ini read/write with backup; profiles; renderer policy
template/   prepare, verify, fingerprint, generations
pool/       leases, ports, snapshot reset, admission control, stale lock cleanup
guest/      package/settings catalog, delta, journal, restore
metrics/    per process: proc_pid_rusage footprint + dirty (macOS), smaps_rollup (Linux);
            system-wide: vm_stat / memory_pressure, /proc/meminfo; guest: dumpsys meminfo, ps
build/      build-doctor, deploy, test sharding
```

**Deviation adopted in the rebuild (read-only commands):** `list`/`measure`/`doctor` don't run
the SDK's adb, because any adb client can start a server or replace one of a different version,
and no pre-check closes that race. Instead leansim talks only to an already-running loopback adb
server and sends only `host:version`, `host:devices-l`, `host:transport-id:<N>` and
`shell:dumpsys meminfo`. With no server, it reports host-side numbers only. How mutating commands
use adb is still open; the same never-start, never-replace rule should apply to them.

For mutating commands, the reviews' view was: Google's `adb` instead of our own protocol client was unanimous in review: less code, and
nothing unfamiliar for EDR to see. The speed comes from batching (one shell round trip per plan,
not one per package) and parallelism across devices. The core `Backend` trait covers guest
slimming; pool and template operations are an Android-only API.

## Commands

```
leansim android doctor                      # SDK, engine, hypervisor, ABI, GPU, template health
leansim android list | measure <serial>
leansim android on|off <serial> [--except ...] [--keep pkg]
leansim android template create|prepare <name> --profile dev|ci|ci-atd|ci-lowram --api 35
leansim android pool up <name> [-n auto] | status | down
leansim android lease <name> | release <id>       # release = snapshot reset
leansim android build-doctor [project]
leansim android test --shards auto
leansim android bench
```

## Build order

1. **Measure (P0):** `measure`, `bench`, `doctor`, with system-wide memory alongside per-process.
2. **Profiles + guest slimming (P0/P1):** the measured wins. `-gpu host` first (8x CPU), then
   slimming and RAM.
3. **Template + warm pool (P1):** kill-and-relaunch reset, ownership checks, admission control.
   Only after a reliability run: 100+ reset cycles with installs and GPU tests, checking that
   nothing leaks between leases and p95 reset time.
4. **Build/install/test loop (P1).**
5. **Later (P3):** a safe on-demand mode (predict needs from the APK manifest, re-enable on
   logcat failures, all through adb); retest RAM sharing on each new emulator release.

## Success criteria

**Status after round 4 (Mac mini, Now in Android UI suite, total tests per minute):**

| Emulators | Stock | `ci-lowram` | `ci` |
| --- | --- | --- | --- |
| 1 | 13.8 | 28.8 | 41.8 |
| 2 | 25.4 (17.8 first try) | 52.8 | 74.3 |
| 3 | 10.0 (heavy swap) | 65.9 | 86.6 |
| 4 | not run | 51.8 | 98.1 |

Suite throughput: **met** (2.9x at 2 emulators each; 3.9x best `ci` vs best stock). Twice as many
emulators before swap: **not shown**, because the Mac was already swapping, with 1-4 other iOS
simulators and another emulator running. No test failed in any run. Single runs per level except
stock x2; ratios are indicative.

Not idle memory. Measured on a Mac mini and one Linux CI host with a real app's instrumented suite:

- 2x the number of emulators running that suite at once before swap, **or** 2x suite throughput
  (tests per hour) on the same machine, vs stock emulators;
- pool reset under 10 s, no state leaking between leases;
- exact restore after `off`; no root, no injection, no SDK changes.

## Next benchmark

Not yet measured: more apps' suites, the before-swap emulator count on a truly idle Mac, the full 100-cycle
reset reliability run (30 passed), ATD images, API 36/37 and the next-gen engine, and Linux. Both rounds ran
on a busy host with 5.6-12 GB of swap; numbers are indicative, not final.
