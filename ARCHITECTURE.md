# leansim architecture (phase 1)

leansim is our Rust rewrite of [simslim](https://github.com/MobAI-App/simslim) (MIT, Go).
It slims iOS, tvOS, watchOS and visionOS simulators by disabling launchd daemons
they do not need. Phase 1 has full parity with simslim **minus `auto`**, and must
be at least 2x faster in wall time on every hot command. The Android backend supports read-only inspection.
A safe on-demand mode remains future work.

## Non-negotiables

1. **Nothing an EDR would flag.** No code injection (`DYLD_INSERT_LIBRARIES`,
   interposing), no writing `LaunchDaemons`/`LaunchAgents` anywhere, no compiling
   or codesigning at runtime, no loading private frameworks, no helper binaries
   dropped to disk, no privilege escalation. leansim runs `xcrun -f simctl`,
   `simctl` (including `launchctl` inside the simulator) and the `footprint`
   probe described below. Android measurement can query an existing
   loopback adb server with the checks below. Every write site is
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

## Android inspection on macOS

The CLI dispatches `android` before Apple option parsing, simulator discovery
or tool selection. The Android crate exposes read-only operations directly.
There is no shared backend trait yet (see "Backend seam" below).

```
leansim android list [--json]
leansim android measure <serial|avd> [--json]
leansim android profiles [--api 34] [--host macos-arm64] [--json]
leansim android doctor [<serial|avd>] [--json]
```

- Discovery merges AVD roots by name in environment precedence order. Account
  lookup and Darwin process inspection are shared with Apple. A verified instance
  requires matching PID, start time, SDK qemu path, registration, AVD directory
  and both listening IPv4 loopback ports. Discovery only opens canonical PID
  names under a pinned registration directory. It excludes duplicate ports.
  Multiple instances of one AVD require an exact serial for measurement.
- `leansim-host` owns the Darwin process calls and cancellation. Apple retains
  its simulator identity, tree traversal, rounding, output and error mapping.
  Android measures only qemu, returning raw footprint bytes, summed decaying
  thread CPU percentage, total CPU seconds and monotonic elapsed seconds.
  Both time values use the Mach timebase.
- The design in `docs/design/android.md` on `origin/claude/android-research`
  proposes running the SDK adb program. Even a successful last-moment version
  check cannot prevent that program from starting or replacing a server
  between check and use. Instead, a small read-only smart-socket client talks
  directly to the configured loopback server. It records the protocol version,
  selects a numeric transport ID, verifies the mapping again, and sends one
  fixed service over the same selected connection. There is no subprocess.
  [SECURITY.md](SECURITY.md#android-read-only-access) lists every request,
  identity check and limit. A failed guest read preserves host data.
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

## Process inspection

- `list`, `status`, `verify`, `doctor` with a device, `measure`, `top`, `size`,
  `disk-plan`, `disk-clean`, `boot`, `shutdown`, `on`, `off`, `enable`, `disable`,
  `clone`, `repair-clone`, `rename`, `erase`, `delete`, `watch` and the read-only
  `state_probe` example can inspect processes for device discovery.
  `proc_listpids(PROC_UID_ONLY, getuid())` enumerates the current user's PIDs.
  `proc_pidinfo(PROC_PIDTBSDINFO)` supplies ownership, parent, state and start
  time. On permission denial `PROC_PIDT_SHORTBSDINFO` supplies a partial record
  without a start time, insufficient to verify identity. Names come only from
  `proc_pidpath`. No process arguments or environments are requested.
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
- `clone` and `repair-clone` also inspect the matched tree's vnode descriptors
  with the same calls, working directories and roots with
  `proc_pidinfo(PROC_PIDVNODEPATHINFO)` and file-backed mappings with
  `proc_pidinfo(PROC_PIDREGIONPATHINFO)`. An unreadable live process fails the audit.
- On Intel builds, Android checks `sysctl.proc_translated` for Rosetta when
  choosing a native ABI. Apple reads the host build (`CTL_KERN/KERN_OSVERSION`)
  for dyld cache checks in `measure`, `boot` and `on`. The runner uses
  `waitid` and child waits only for its own children. `watch` uses `kqueue`
  and `kevent` for directory changes.

## Workspace layout

```
crates/
  leansim-core/     # pure logic, no I/O, no unsafe: profiles, features, delta, profile files, JSON types
  leansim-apple/    # the Apple simulator backend: device sets, simctl, launchctl, store, libproc, disk, clone
  leansim-host/     # shared macOS libproc, bounded child runner and cancellation
  leansim-android/  # read-only AVD discovery, profiles, doctor and measurement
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
  `DeviceSets`, `Session`) directly, and `leansim-android` exposes its read-only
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
`watch`, `disk-clean --preserve-boot-state`, plus global `--set`, `--boot-timeout`, `--spawn-timeout`, and the
`SIMSLIM_*` env vars (also accepted as `LEANSIM_*`). `auto` is absent and the
name is reserved.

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
- Gate per PR: `cargo test`, `cargo clippy -D warnings`. JSON parity vs simslim
  on real simulators (`tests/parity/parity.sh`) and the
  benchmark (`bench/`) are run on a Mac mini but are not in CI yet.
