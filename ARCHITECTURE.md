# leansim architecture (phase 1)

leansim is our Rust rewrite of [simslim](https://github.com/MobAI-App/simslim) (MIT, Go).
It slims iOS, tvOS, watchOS and visionOS simulators by disabling launchd daemons
they do not need. Phase 1 has full parity with simslim **minus `auto`**, and must
be at least 2x faster in wall time on every hot command. The Android backend supports
inspection, profiled launches, shutdown and reversible guest package changes.
A safe on-demand mode remains future work.

## Non-negotiables

1. **Nothing an EDR would flag.** No code injection (`DYLD_INSERT_LIBRARIES`,
   interposing), no writing `LaunchDaemons`/`LaunchAgents` anywhere, no compiling
   or codesigning at runtime, no loading private frameworks, no helper binaries
   dropped to disk, no privilege escalation. leansim runs `xcrun -f simctl`,
   `simctl` (including `launchctl` inside the simulator) and the `footprint`
   probe described below, and `leansim build` runs the command its user gives it.
   Android guest operations use an existing
   loopback adb server with the checks below. Every host file write site is
   listed in `SECURITY.md` and gated by one module (`apple::fs_writes`).
2. **Same safety invariants as simslim** (see its CLAUDE.md). Categories exclude
   forbidden labels. Only managed labels are mutated except when re-enabling
   originals recorded by a legacy installation (see `SECURITY.md`). Destructive
   commands resolve an exact UDID first. Disk cleanup only removes allowlisted
   per-device directories and requires `--confirm`.
3. **JSON is a contract.** `--json` output is field-for-field compatible with
   simslim's `output.go` structs, so simslim's SwiftUI app and existing scripts work
   with leansim as a drop-in. Golden tests diff both binaries' JSON.
4. **Single static binary**, with Xcode tools for Apple and an optional existing adb server for Android guest data.

## Where simslim spends wall time, and what we do instead

| Hot path | simslim | leansim | Expected |
|---|---|---|---|
| Device discovery (`list`, every command that resolves a UDID) | `xcrun simctl list devices -j` per device set (~0.1-1.5 s, plus xcrun resolution) | Read device plists and check runtime readiness, device type, OS range, product families and excluded models. State 1 requires known launchd_sim absence. State 3 requires a verified launchd_sim with a CoreSimulatorBridge child. Use simctl for an explicit developer directory, uncertainty, other states, changes during sampling or tied list sort keys. Mutations confirm the exact pinned device with simctl. Deduplicate roots by device and inode. Skip another set only if the pinned directory exists and that set is missing or has a standard layout with no case-insensitive UDID match. | 10-100x |
| Tool resolution | Every spawn goes through `xcrun` | Check the current `DEVELOPER_DIR` or xcode-select link, Xcode bundle mtime and executable before reuse. Re-resolve through `xcrun -f simctl` on a cache miss. Device discovery requires a valid tool even for file reads. | 1.2-2x on spawn-heavy paths |
| Memory (`measure`, `top`, `list --json`) | `pgrep` + `ps` + `top -l 1` + `footprint` probe | Use the process snapshot below. Round each physical footprint like `top` before summing. Sum decaying per-thread CPU usage like `ps`. | 10-50x |
| launchd reads | `simctl spawn launchctl print-disabled` and `launchctl list`, each with retry ladder 1/2/4/8 s | Live state always comes from `print-disabled`/`list` on a booted device (`status` and `verify` on a shut-down device stay errors, as upstream). The host-side override store supplies pre-boot state for shut-down devices. `list` omits live fields for those devices. Independent reads run concurrently; the retry ladder starts at 100 ms and backs off. | 2-5x |
| Mutations (`on --no-reboot`, `enable`, `disable`) | batch `launchctl unload -w`/`load -w` chunks of 64, then per-label pool of 8; label from each plist via `plutil` spawn | Parse plists in-process (`plist` crate), batch up to 64 paths at once and use up to eight per-label workers. A batch exiting 0 proves nothing (visionOS 27 leaves `com.apple.siri.context.service` loaded), so the disabled and loaded read-backs and the per-label fallback stay, run in parallel. | 2-4x |
| Cold `on` | offline store write + one boot (~33 s measured upstream), `simctl bootstatus -b` | Same offline path, and a shut-down device whose store already matches is still booted. The store write requires a confirmed shutdown. Read-back follows `bootstatus -b`. | 1.3-2x (boot itself is the floor) |
| No-op `on`, `verify`, `status` | spawns to read state | One live `print-disabled` read for `verify` and `status`. A booted no-op `on` also confirms the device and waits for readiness. | 5-20x |

These are estimates from before the build. The [benchmark](bench/results/2026-12-21-91bef05/results.md) has the measured numbers.

## Android commands on macOS

The CLI dispatches `android` before Apple option parsing, simulator discovery
or tool selection. The Android crate exposes these operations directly.
There is no shared backend trait yet (see "Backend seam" below).

```
leansim android list [--json]
leansim android measure <serial|avd> [--json]
leansim android profiles [--api 34] [--host macos-arm64] [--json]
leansim android doctor [<serial|avd>] [--json]
leansim android start <avd> --profile dev|ci|ci-atd|ci-lowram
                      [--read-only] [--port <even 5554-5584>] [--wait [<seconds>]]
                      [--experimental] [--json]
leansim android stop <serial|avd> [--timeout <seconds>] [--json]
leansim android categories [--json]
leansim android on <serial|avd> [--except <category,...>] [--include aggressive]
                   [--keep <package,...>] [--json]
leansim android status <serial|avd> [--json]
leansim android off <serial|avd> [--json]
leansim android template prepare <avd> --profile ci|ci-lowram [--experimental]
                         [--except ...] [--include aggressive] [--keep ...] [--settle <s>] [--json]
leansim android template check <avd> --profile ci|ci-lowram [--json]
leansim android pool up <avd> --profile ci|ci-lowram [--experimental]
                     [-n <count>|auto] [--pressure normal|warn] [--json]
leansim android pool status <avd> [--json]
leansim android pool reset <serial> [--json]
leansim android pool down <avd> [--timeout <s>] [--json]
```

- Discovery merges AVD roots by name in environment precedence order. Account
  lookup and Darwin process inspection are shared with Apple. A verified instance
  requires matching PID, start time, SDK qemu path, registration, AVD directory
  and both listening IPv4 loopback ports. Discovery only opens canonical PID
  names under a pinned registration directory. It excludes duplicate ports.
  Multiple instances of one AVD require an exact serial for guest operations.
- `leansim-host` owns the Darwin process calls and cancellation. Apple retains
  its simulator identity, tree traversal, rounding, output and error mapping.
  Android measures only qemu, returning raw footprint bytes, summed decaying
  thread CPU percentage, total CPU seconds and monotonic elapsed seconds.
  Both time values use the Mach timebase.
- [The design](docs/design/android.md)
  proposes running the SDK adb program. Even a successful last-moment version
  check cannot prevent that program from starting or replacing a server
  between check and use. A small smart-socket client talks
  directly to the configured loopback server. It records the protocol version,
  selects a numeric transport ID, verifies the mapping again, and sends one
  service over the same selected connection. There is no adb subprocess.
  [SECURITY.md](SECURITY.md#android-discovery-and-guest-access) lists every request,
  identity check and limit. A failed guest memory read preserves host data.
- `categories` exposes the compiled package catalog without discovery. The
  [slimming planner](docs/design/android-slim.md) combines the two effective
  package lists with active user-0 overrides. `on` records original overrides
  in the guest's `leansim_slim` setting before disabling packages. `off` restores
  only overrides still set to disabled-user. Both wait for the delayed package
  write and verify live overrides before finalizing the journal. `status` shows
  journaled packages that have been re-enabled and enabled packages in the
  default selection. No host journal or profile file is involved.
- The [warm pool](docs/design/android-pool.md) serializes Quick Boot loads
  with an advisory directory lock. Offline comparison uses the same display
  fallback as launch. Preparation verifies a new save and reloads it without
  saving again. Pool starts and resets require a fresh success trace, guest
  readiness and an applied journal with live overrides. Only the exact
  read-only argument vector identifies a member. Host pressure, memory
  and disk samples govern admission. All state is rediscovered each run.
- Doctor distinguishes installed and running revisions. Engine requires explicit
  evidence. A fresh hardware record for a single instance supplies startup
  settings. Missing GPU mode defaults to auto unless disabled. A software
  startup mode with configured auto or host sets `software_fallback`. An
  explicit software configuration with software recorded sets it false.
  Other cases are unknown. This comparison cannot see command-line overrides
  or subsequent driver changes. The recorded mode never proves live rendering.
- Only recognized ordinary phone profiles get RAM floors. Unknown form factors
  and other device classes leave them null. The comparison names its source,
  preferring fresh hardware settings over configured RAM. Minor and extension
  SDK targets use the major API. Snapshots report unreadable hardware metadata
  separately. Compare normalized SDK-relative or absolute system image paths
  and available hardware fields. Matching hardware cannot establish matching
  builds, engine, image revision or slimming version.
- Profiles default to API 34 and the host OS and architecture. Use `macos` or
  `linux` with `arm64` or `x86_64`. Linux CI assumes no GPU and a modern
  emulator supporting `-gpu software`. Image names use SDK tags (`google_apis`,
  `aosp_atd`, `google_atd`). The ordinary phone policy covers API 34–36 at
  2560 MiB and 37 at 4096 MiB. Dev uses four cores and 1080×1920. Unattended
  CI uses two cores and 720×1280 at 320 dpi. Display, image, ABI and slimming
  policy are data separate from the emulator flags. Experimental `ci-lowram`
  requests 1536 MiB with `-lowram` and is unavailable on API 37. Profiles
  describe the design without probing or launching the installed emulator.
  Linux is a profile target only in this macOS workspace.

## `leansim build`

The CLI dispatches `build` before it raises the descriptor limit or installs
signal handlers, because the wrapped command inherits this process through `exec`.

- `leansim_core::build` is pure: the xcconfig text, its content-derived file
  name, path rules, archive detection and version comparison.
- `leansim_apple::build` checks an existing `XCODE_XCCONFIG_FILE`, which becomes
  an `#include` before our settings. A relative path is refused, because Xcode may
  start in another folder. If the file is one we wrote (its name is the hash of its
  content), only the caller's file inside it is included. So repeated `--print-env`
  calls do not nest, and the options of one run never reach the next.
  `fs_writes::build` stores the file and leaves an identical one untouched, since
  Xcode compares modification times.
- `XCODE_XCCONFIG_FILE` overrides project, target and command-line settings and
  passes through wrappers such as Detox. Each setting carries
  `[sdk=*simulator*]`. As a result, code built for the Mac during a simulator
  build, such as Swift macros, does not use the shared cache.
- Setting names and formats come from
  [swift-build](https://github.com/swiftlang/swift-build).
- Swift's cache key is the frontend command line without the options marked
  `CacheInvariant`. It holds build folder paths: the list of explicit modules, the
  `-const-gather-protocols-file` and the bridging header's PCH. From Xcode 27.2 we
  set `SWIFT_ENABLE_PREFIX_MAPPING` and map `OBJROOT` and `SYMROOT`. Any mapping also
  makes the driver leave folders out of the module list (`shouldUseAbstractPath` in
  [swift-driver](https://github.com/swiftlang/swift-driver)). Project source paths stay
  real, so breakpoints need no help. The Swift 6.3 driver in Xcode 26 passes the
  module list, `-module-cache-path` and `-const-gather-protocols-file` unmapped, so
  no setting helps there.
- `--worktrees` also maps
  only the SDK, toolchain, project, workspace and build folders. Sources outside
  the project folder, such as CocoaPods pointing into `node_modules`, stay
  unmapped and may miss the cache in another checkout.

## Process inspection

- `list`, `status`, `verify`, `doctor` with a device, `measure`, `top`, `size`,
  `disk-plan`, `disk-clean`, `boot`, `shutdown`, `on`, `off`, `enable`, `disable`,
  `clone`, `repair-clone`, `rename`, `erase`, `delete`, `pool`, `watch` and the read-only
  `state_probe` example can inspect processes for device discovery.
  `proc_listpids(PROC_UID_ONLY, getuid())` enumerates the current user's PIDs.
  `proc_pidinfo(PROC_PIDTBSDINFO)` supplies ownership, parent, state and start
  time. On permission denial `PROC_PIDT_SHORTBSDINFO` supplies a partial record
  without a start time, insufficient to verify identity. Names come only from
  `proc_pidpath`. Apple commands never request process arguments or environments.
- For same-user `launchd_sim` candidates, `proc_pidinfo(PROC_PIDLISTFDS)` and
  `proc_pidfdinfo(PROC_PIDFDVNODEPATHINFO)` look for a writable descriptor at
  exactly `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/launchd.log`.
  Only a valid UDID is accepted. Start time is checked before and after inspection.
  The log supplies no set identity. Unresolved candidates or conflicting matches
  make the snapshot unknown. Discovery falls back to simctl on uncertainty,
  including possible duplicates across sets. Watch also tracks boot identities.
  Disk cleanup requires known absence. Clone audits require a verified match.
  Mutations require a unique device confirmed by simctl in the pinned set.
- `list --json`, `measure` and `top` sample the identified tree with
  `proc_pid_rusage(RUSAGE_INFO_V4)` for physical footprint and start time and
  `proc_pidinfo(PROC_PIDLISTTHREADS)` and `proc_pidinfo(PROC_PIDTHREADINFO)`
  for CPU. Ambiguous trees are never assigned to a device. `measure` may run
  `/usr/bin/footprint -p <pid>` on `sharingd` with start-time checks.
- `clone`, `repair-clone` and `pool` also inspect the matched tree's vnode descriptors
  with the same calls, working directories and roots with
  `proc_pidinfo(PROC_PIDVNODEPATHINFO)` and file-backed mappings with
  `proc_pidinfo(PROC_PIDREGIONPATHINFO)`. An unreadable live process fails the audit.
- On Intel builds, Android checks `sysctl.proc_translated` for Rosetta when
  choosing a native ABI. Apple reads the host build (`CTL_KERN/KERN_OSVERSION`)
  for dyld cache checks in `measure`, `boot`, `on` and `pool up`. `pool` reads the memory
  pressure level (`kern.memorystatus_vm_pressure_level`) and free disk. The runner uses
  `waitid` and child waits only for its own children. `watch` uses `kqueue`
  and `kevent` for directory changes.

## Workspace layout

```
crates/
  leansim-core/     # pure logic, no I/O, no unsafe: profiles, features, delta, profile files, JSON types
  leansim-apple/    # the Apple simulator backend: device sets, simctl, launchctl, store, libproc, disk, clone
  leansim-host/     # shared macOS libproc, bounded child runner and cancellation
  leansim-android/  # AVD discovery, profiles, launch, stop, doctor, measurement, slimming and warm pools
  leansim-cli/      # the `leansim` binary: clap CLI, output, top TUI (ratatui), wizard
tools/
  gen-catalog/      # Go program that imports simslim and dumps Categories/Features/descriptions to JSON
```

- `leansim-core` holds the catalog as generated data (`catalog.json` from
  `tools/gen-catalog`, embedded and parsed once into a process-wide `catalog()`),
  so the label allowlist matches simslim exactly and updating it is one command.
  Label sets are `BTreeSet<String>`; interning was planned but has not been
  needed so far. The catalog, `Platform` and the watchOS/visionOS exceptions are
  still Apple-specific.
- Backend seam: none yet. The CLI calls `leansim-apple` types (`Simctl`,
  `DeviceSets`, `Session`) directly, and `leansim-android` exposes its
  operations directly. The single `Backend` trait first sketched here does not
  fit Apple's offline-store `configure` flow, so the plan is to extract
  capability traits from what both backends actually share (discovery and
  measurement first) once Android has a second implementation.
- Concurrency: plain `std::thread` + scoped threads and a bounded worker pool; no
  async runtime (keeps the binary small and startup under 2 ms).
- Errors: `thiserror` in libraries, one `leansim: <msg>` exit-1 path in the CLI,
  including invalid options and arguments. Missing and unknown commands exit 2.
- Dependencies (keep it short): `clap`, `serde`, `serde_json`, `plist`, `libc`,
  `thiserror`, `ratatui`+`crossterm` (top only), `kqueue` via `libc` for `watch`.

## Commands (parity list)

`list`, `profiles`, `profile` (wizard), `status`, `verify`, `doctor`, `measure`,
`top`, `size`, `disk-categories`, `disk-plan`, `disk-clean`, `clone`,
`repair-clone`, `rename`, `boot`, `shutdown`, `erase`, `delete`, `on`
(`--profile/--except/--keep/--no-reboot`), `off`, `enable`, `disable` (`--save`),
`watch`, `disk-clean --preserve-boot-state`, `build` (leansim only), plus global `--set`, `--boot-timeout`, `--spawn-timeout`, and the
`SIMSLIM_*` env vars (also accepted as `LEANSIM_*`). `auto` is absent and the
name is reserved.

`pool up|status|reset|down|args` is a leansim addition, described below.

### Simulator pools

`manage::pool` is a layer over the existing clone and boot steps, which `clone`
shares with it: `Created::run`, `detach` (rebase and check the shut-down clone),
`seed_store`, `start` (configure, boot, audit) and `delete_clone`. Unlike `clone`,
it takes the profile from its flags, so the golden simulator never boots.

- `record.rs` holds the types. A member is `Cloning { label }`, `Unfinished { udid, label }`
  or `Ready { udid }`. Only `Ready` members are used, and `Unfinished` ones can only
  be deleted. The label exists because `simctl clone` returns the UDID after the
  device exists. It is written first and names the device, so a crash in between
  leaves a device that can be attributed.
- Each command takes the pool's lock, brings the record in line with one simctl
  listing, and then converges to the wanted members. Running it again after a
  crash is the recovery path.
- Clones are made one at a time on the main thread. At most `--boot-jobs` scoped
  threads boot them. The next clone is made while those boot and then waits, shut
  down, for its turn. Admission runs before each clone and again before it boots:
  pressure level 1 and at least 6 GiB free on the device set's volume (1 GiB for the
  member, 5 GiB reserve). Boots raise the pressure for a while, so a refusal counts
  only once none is running. Members that are already booted are verified without
  it, and started again only if they are no longer slim. A stop for
  admission exits 0 if at least one member is ready.
- `reset` deletes an old member only when its replacement is ready, and stops after the
  first one that fails. Until then both run, so at most `--boot-jobs` extra,
  plus one clone that is shut down.
- Detox finds devices through `applesimutils --list --byName`, which ignores case
  and accents, and takes the first one that no other worker holds
  ([SimulatorAllocDriver](https://github.com/wix/Detox/blob/master/detox/src/devices/allocation/drivers/ios/SimulatorAllocDriver.js)).
  So all members share one name, and `up`, `reset` and `args` refuse when another
  simulator in the set has it, or a member that is not ready. `args` also refuses while a
  member's live or stored overrides differ from the pool's profile. There are no Unicode
  tables: a non-ASCII character in the other name matches any one character or
  none, so an accented letter is never missed. applesimutils reads only the default set.
- Whether `xcodebuild -parallelize-tests-among-destinations` still clones the
  simulators it is given is unverified.

### Device set selection

`--only-set <name|path>[,...]` is a leansim addition. It can be repeated and
selects exactly those existing directories. `default` and `testing` are explicit
names. Empty values and mixing it with additive `--set` are errors. Without
`--only-set` the default and testing sets remain in scope, including for watch.

One `DeviceSets` value supplies discovery, process attribution, runtime queries,
watch notifications and passes, mutations and cleanup. Exclusive selection keeps
the first token per directory identity and fails if a selected root disappears
or changes. The only cross-scope check is a metadata lookup for conflicting
UDIDs before mutations, described in `SECURITY.md`.

## How we build it

- Codex Astra 6.3 implements each crate/module on its own branch, one PR per
  verifiable unit, with simslim's Go unit tests ported alongside.
- Every PR gets a Codex review plus a Claude review; Gemini Neon and Grok review
  the risky ones (launchd mutation, disk-clean, store writes, clone).
- Order: core (catalog, delta, profiles, JSON types) → device discovery → simctl
  and launchctl → `status`/`verify`/`doctor` → `on`/`off` → live `enable`/`disable`
  → `measure`/`top` → disk + clone → `watch`.
- `tests/pool/accept.py <leansim>` checks `leansim pool` on real simulators that it creates and deletes,
  as part of `tools/check.py`. `tests/pool/test_accept.py` checks that script against fake tools.
- Gate per PR: `tools/check.py` passes on a Mac at the PR's commit. It runs every check locally, and
  `tools/check.py --hooks` makes git run what a commit, a push or a merge needs: formatting before a commit, what
  the branch changed before a push, everything for `main` and tags. `tools/check.py --merge <PR>` merges only a commit
  that passed everything. `tools/checks.py` lists the checks. Claude Code sets the hooks up by itself, formats each
  Rust file it edits and has to fix Clippy's findings before it finishes (`.claude/settings.json`).
  No checks run on GitHub, and `tools/release.sh` builds a release on a Mac.
  JSON parity vs simslim on real simulators (`tests/parity/parity.sh`) and the
  benchmark (`bench/`) are separate runs.
