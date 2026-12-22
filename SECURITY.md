# What leansim does on your machine

Found a security problem? Report it [privately on GitHub](https://github.com/airbugg/leansim/security/advisories/new), not in a public issue.
This page covers the `leansim` command. [setup/README.md](setup/README.md) covers the installer and what it adds to Claude Code.

leansim is built to pass corporate endpoint security review. It never:

- injects code into any process (no `DYLD_INSERT_LIBRARIES`, no interposing, no `task_for_pid`);
- creates or modifies LaunchDaemon or LaunchAgent jobs on the host or inside a simulator. It can remove old simslim replacement files as described below;
- compiles, downloads or codesigns anything at runtime, or drops helper binaries;
- loads private frameworks or asks for elevated privileges;
- touches the host's own launchd services;
- offers simslim's `auto` mode, which injected a library into simulator services. That code is not in this repository.

`leansim watch` is not that mode. It is an ordinary command that slims simulators as they start, using the same steps
as `leansim on`. It runs only while you keep it running, stops with Ctrl-C and installs nothing.

For Apple commands it runs `/usr/bin/xcrun -f simctl` on a resolution cache miss, Xcode's `simctl`,
`launchctl` inside a simulator via `simctl spawn` and the `footprint` probe below.

## Android read-only access

No Android command executes a program, launches an emulator, modifies a guest
or writes a file. Only `android measure` can connect to a socket. It contains
a tiny read-only client for an existing adb smart socket. The four requests
below are its entire protocol. It cannot start, stop or replace a server.
There is no host shell, SDK client, console, gRPC, download or device discovery
over the network.

The account database supplies the home directory. The SDK location comes from
absolute `ANDROID_HOME`, then `ANDROID_SDK_ROOT`, then `~/Library/Android/sdk`.
This location identifies qemu executables and package metadata only.

| Read or request | Purpose and limits |
|---|---|
| `ANDROID_AVD_HOME`, `ANDROID_USER_HOME/avd`, `~/.android/avd` | Enumerate AVD pointer files in order. First valid occurrence of each name wins. |
| `<root>/<name>.ini` | Resolve absolute `path` or a sibling via `path.rel`, and read `target`. Canonicalize the .avd directory. |
| `<avd>/config.ini` | Read image location, device profile and tags, ABI, CPU, RAM, GPU and display fields. |
| `~/Library/Caches/TemporaryItems/avd/running` | Pin a current-user directory with no group or other write access. Reject symlinks throughout the path. |
| `running/pid_<pid>.ini` | Generate canonical names from positive current-user PIDs and open relative to the pinned directory. Require a current-user file without group or other write access. Select only AVD ID and path, ports, version, build and explicit engine. Skip the command line, credentials and all other values. |
| `<avd>/hardware-qemu.ini` | Read startup settings for a single verified process. Reject files predating its start. |
| `<avd>/snapshots/<name>/hardware.ini` | Enumerate snapshot directories and compare hardware fields and normalized image paths. No snapshot RAM, system image, disk or protobuf reads. |
| `<sdk>/emulator/source.properties` | Read installed emulator package revision. |
| `<sdk>/platform-tools/source.properties` | Read installed platform-tools revision for doctor. No dependency on the installed adb version. |
| `host:version` | Read and record the existing server's hexadecimal protocol version. Any parseable version is accepted. |
| `host:devices-l` | Read the server transport table twice. Require a unique online emulator serial without a USB marker and a unique positive transport ID. Discard the table without logging it. |
| `host:transport-id:<N>` | On a new connection select only the numeric ID verified for the local qemu instance. Keep this connection open while rechecking the table on another connection. |
| `shell:dumpsys meminfo` | The sole guest service, a fixed literal sent over the selected connection. Extract total, free, used and signed lost RAM in KiB. Discard raw output. |

INI and properties files must be regular, at most 128 KiB each, with no final
symlink or duplicate selected keys. Process inspection uses current-user
`proc_listpids`, full `PROC_PIDTBSDINFO` and `proc_pidpath`. Both real and
effective UIDs must match. Require a live process with a known start time and
a `qemu-system-*` executable below `<sdk>/emulator/qemu/`. Reject stale
registrations, mismatched AVD IDs or paths, and duplicate console ports.
`PROC_PIDLISTFDS` and `PROC_PIDFDSOCKETINFO` must show that PID listening
on 127.0.0.1 for both the even console port (5554–5682) and the next adb
port. No process arguments or environments are requested.

Only loopback TCP is accepted. Nonempty `ADB_SERVER_SOCKET` takes precedence
(TCP port or host and port), followed by `ANDROID_ADB_SERVER_ADDRESS` and
`ANDROID_ADB_SERVER_PORT`. Empty values are unset. Defaults are 127.0.0.1
and 5037. Map literal `localhost` to 127.0.0.1 without DNS. No fallback
endpoint, retry on another device, default transport or server control.
One eight-second deadline covers the whole guest operation, including all
connections, reads and writes. Length-prefixed host replies are at most
65535 bytes each. Guest output is capped at 4 MiB.

The configured loopback server is trusted to describe and route its transports
correctly. A transport ID binds the connection to the selected transport.
Recheck the ID, PID, start, registration, executable and listeners immediately
before sending the service. Repeat the local identity check after the read.
Failure discards guest data and reports the reason alongside the host sample.
An exit between checks is still possible. The client never reconnects to
retry the service.

Tests use temporary SDK and AVD trees, inert copies of the test executable,
synthetic qemu socket records and fake smart sockets. Private socket pairs
exercise the protocol even when a sandbox denies TCP binds. Where permitted,
additional tests use ephemeral loopback listeners and verify libproc against
the test process itself.

## Device set boundaries

By default, watch slims simulators in the default and testing sets too. `--set`
adds sets. The leansim-only `--only-set <name|path>[,...]` limits all commands,
including watch notifications, to the named sets. Repeat it or use commas.
Use `default` or `testing` to select those sets. Empty values, missing directories
and combining the two flags are errors. Directory aliases count once by device
and inode. A changed selected directory stops scoped operations.

The launchd store is shared by UDID. Before mutations leansim checks excluded
default and testing roots and the candidate UDID path using metadata only.
It refuses a collision or an inconclusive check. It never enumerates these
excluded roots, opens their devices or asks simctl to list them. Process
enumeration below remains per user because process records lack set identity.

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

## Child processes and writes

Every child process has `SIMCTL_CHILD_*` and `DYLD_*` removed from its environment. `DEVELOPER_DIR` is preserved. Runtime job paths come from simctl's runtime listing. On interruption leansim cancels outstanding commands and kills and reaps its own children. After cancellation, clone rollback and boot-state restoration run with fresh deadlines and the original identity checks. Superseding one watch pass cancels and reaps only its own children. A second interrupt exits immediately.

It writes only these files:

| Path | Why |
|---|---|
| `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` | Watch only adds missing managed disables to this store after confirming shutdown and excluding legacy installations. This is launchd_sim's override store for that simulator, written so a shut-down simulator boots already slim (merged, keeping labels leansim does not manage, and atomically replaced through a same-directory `.leansim-*` temporary file). Only a user-owned, non-symlink store is accepted. Ordinary profile changes fall back to launchctl on store failure. |
| The resolved simulator’s `data/Library/LaunchDaemons/dev.simslim.auto.*.plist` and `data/Library/simslim/` | On a shut-down simulator, `on` and `off` remove legacy replacement files, `libauto.dylib`, `auto.json`, their `.tmp` files, `ready`, `auto.log`, and numeric `started/<pid>` markers. They remove `started` and `simslim` only when empty. All deletions use directory descriptors without following symlinks. |
| A profile file you name with `--save` or `profile` | Your own profile JSON. The wizard uses exclusive creation and refuses existing files and links. `--save` uses a same-directory `.leansim-*` temporary file and atomic rename. |
| `~/Library/Caches/leansim/simctl.json` | The cached `simctl` path, developer directory and Xcode bundle mtime. Uses the account home, rejects symlinks, checks directory and file ownership and permissions, and accepts only private regular files up to 16 KiB. Written via a private `.leansim-*` file in the same directory and renamed into place. |
| Per-device directories under `<device set>/<UDID>/data` | `disk-clean --confirm` permanently removes children of selected directories through `fs_writes::clear_directory_contents`. See the disk cleanup rules below. |
| Clone `data/var/db/lsd/com.apple.LaunchServices-*.csstore*` | Remove regular generated LaunchServices stores. |
| Clone `data/Library/FrontBoard/applicationState.db` and its `-wal`, `-shm` and `-journal` files | Remove regular generated FrontBoard stores. |
| Clone `data/Library/AppleMediaServices/Engagement/internal/database`, `data/Library/Spotlight`, `data/Library/chronod/replicator`, `data/Library/com.apple.nsurlsessiond` | Clear generated indexes and task databases. |
| Clone `data/private/var/MobileAsset/AssetsV2/{locks,persisted}`, `data/private/var/db/assetsubscriptiond/history` | Clear generated asset state, keeping downloaded payloads. |
| Clone `data/var/db/diagnostics/{Persist,Special}` | Clear generated diagnostics. |
| Clone `data/Containers/Shared/AppGroup/*/replicatord` | Clear replicated indexes. |
| Clone `data/Library/Caches`, `data/tmp` | Clear system caches and transient data. |
| Regular `*.plist` files within the clone device directory | Replace source UDIDs in ASCII and UTF-16BE, ignoring ASCII case and preserving byte lengths, using a same-directory `.leansim-*` temporary file and atomic rename. |
| Symlinks within the clone device directory | Rebase direct links to the source device or its logs by same-directory `.leansim-link-*` temporary link and atomic rename. No writes to the log directory. |

Clone rows apply only to `clone` and `repair-clone` after both exact devices confirm shutdown.
Writes use pinned directories and single-component names without following symlinks.
Atomic file replacements copy extended attributes from the open original to the temporary file.
All selected database and sidecar files are validated before removal. LaunchDaemons and
LaunchAgents remain read-only during clone preparation. Verification reads their plists and
direct links and fails with the offending path if it finds the source UDID. Verification also
rejects regular files with hard links outside the verified tree.

Rollback requires a valid distinct UDID returned by this clone command, absent from the
original set listing and still listed in that set. This includes unavailable and unrecognized
devices. A changed pinned data directory blocks deletion. A timeout or malformed response
reports newly listed devices without deleting any. Repair never deletes a simulator.

Legacy removal is the only exception to the managed-label rule. It can re-enable overrides outside the catalog only from a decoded `auto.json` disabled list. This includes forbidden labels, which must never be disabled. The restore path can only enable plain launchd labels. Only a missing manifest permits orphan cleanup. In that case filenames are used solely to check for disabled unmanaged originals. If any are found, leansim refuses removal. Otherwise it warns and leaves their overrides alone. Leansim never installs or loads replacement jobs.

Both `disabled.plist` and `auto.json` must be regular files owned by the current user, at most 1 MiB, and neither group- nor world-writable. An unreadable or invalid manifest stops cleanup. The device set root may be a symlink. Leansim checks the reported root against the selected set and opens descendants relative to pinned directory descriptors without following symlinks.

Before any offline write, simctl must confirm Shutdown for the resolved UDID and data path. All replacement job files must be gone before the store is updated. If either step fails, leansim keeps the manifest for a retry and does not boot. It removes the known library files last, keeping `auto.json` until the other files are gone. After boot readiness, leansim checks launchd for any loaded replacement or any recorded original still disabled outside the requested profile.

Disk tests compare temporary fixture sizes with `/usr/bin/du -sk`. Unit tests run isolated copies of the test binary to check cancellation, environment filtering and runtime selection. They create and remove isolated `leansim-test-*` and `leansim-disk-*` directories under the system temporary directory for device, tool-cache, store, profile, clone and runtime fixtures (including a temporary user extended attribute). Job plists are simulated in memory. Legacy cleanup tests use inert files in a separate fixture directory and move obstructions aside within that directory to test retries.

## Disk cleanup and differences from simslim

- An empty boolean value counts as true as in simslim, except that `disk-clean`
  rejects `--confirm=`. Only bare `--confirm` or an explicit true value confirms
  deletion for one exact UDID and the selected cleanable categories.
- `size` measures the device directory, including files beside `data`. Planning and
  cleanup stay under `data`. These commands check the reported path against the
  selected root, the UDID and the literal `data` directory. The default and testing
  roots are `Library/Developer/CoreSimulator/Devices` and `Library/Developer/XCTestDevices`
  under the account home. A custom set can use a symlink such as `/tmp`. We pin the
  opened set root by device and inode and open components below it without following
  symlinks. Planning and deletion reject filesystem crossings.
- Name searches select `Caches`, `Logs` and `tmp`. They skip `Documents`,
  `Mobile Documents`, `Media`, `MobileAsset` and the root's `Containers/Bundle`
  by ASCII case and filesystem identity. Explicit log locations are `Library/Logs`,
  `var/log`, `var/db/diagnostics` and `var/db/uuidtext`. Only the opt-in language
  category selects `private/var/MobileAsset/AssetsV2/com_apple_MobileAsset_LinguisticData`.
  Required Siri assets are measured only.
- A symlink at a target or along its path is skipped during discovery, even when it
  points inside the device. Neither human nor JSON output lists skipped links.
  A selected directory stays in place. Its contents, including
  child symlinks themselves, are removed. An unreadable child directory can be
  removed only if empty.
- A booted device is shut down through simctl before cleanup. Leansim waits for
  simctl to confirm shutdown, rechecks the exact UDID in its pinned set after
  planning, and rescans for new targets. Before each target it checks the device
  and data identities, requires a matching shutdown record in `device.plist` and
  checks with libproc that no `launchd_sim` for that UDID is alive in any set.
  Unknown process state and changed targets stop cleanup. A concurrent boot or
  rename can still occur between checks. Only `--preserve-boot-state` restores
  a previously booted device. Identity failure prevents restoration.
- Cleanup is permanent and can fail partway through. Errors go to stderr with
  a nonzero exit. If any entries were removed, the error includes their count
  and lists completed targets where entries were removed. There is no rollback.
