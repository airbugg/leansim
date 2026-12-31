# What leansim does on your machine

Found a security problem? Report it [privately on GitHub](https://github.com/airbugg/leansim/security/advisories/new), not in a public issue.
This page covers the `leansim` command. [setup/README.md](setup/README.md) covers the installer and what it adds to Claude Code.

leansim is built to pass corporate endpoint security review. It never:

- injects code into any process (no `DYLD_INSERT_LIBRARIES`, no interposing, no `task_for_pid`);
- creates or modifies LaunchDaemon or LaunchAgent jobs on the host or inside a simulator. It can remove old simslim replacement files as described below;
- compiles, downloads or codesigns anything itself at runtime, or drops helper binaries. `leansim build` starts [the build command you give it](#running-your-build-command);
- loads private frameworks or asks for elevated privileges;
- touches the host's own launchd services;
- offers simslim's `auto` mode, which injected a library into simulator services. That code is not in this repository.

`leansim watch` is not that mode. It is an ordinary command that slims simulators as they start, using the same steps
as `leansim on`. It runs only while you keep it running, stops with Ctrl-C and installs nothing.

For Apple commands it runs `/usr/bin/xcrun -f simctl` on a resolution cache miss, Xcode's `simctl`,
`launchctl` inside a simulator via `simctl spawn` and the `footprint` probe below.

## Running your build command

`leansim build -- <command>` runs that command, exactly as you typed it, with your own rights.

- leansim writes one settings file, sets `XCODE_XCCONFIG_FILE` to it and then replaces itself with the command (`exec`). There is no shell, daemon or background process. The exit code and signals are the command's own.
- No other variable changes. Because this is your command, `DYLD_*` and `SIMCTL_CHILD_*` variables you set are passed on, unlike for the tools leansim runs for itself.
- Every setting is limited to simulator SDKs (`[sdk=*simulator*]`). leansim never sets a code signing option. It refuses `xcodebuild` with `archive` or `-exportArchive`. It cannot detect these inside a script, another tool or a shell string.
- An `XCODE_XCCONFIG_FILE` you already set is read and included by path. It is never changed.
- It reads `Contents/version.plist` of the selected Xcode, because Swift settings depend on the version.
- Xcode, not leansim, writes and trims the compilation cache. Its contents end up in your builds, so a `--cache-dir` must be a folder that only you can write to. leansim does not check this and never deletes the cache.
- `--print-env` writes the settings file and prints the variables. It runs nothing.

## Android launch

- `android start`, template preparation and pool launches execute only `<sdk>/emulator/emulator`. This launcher
  replaces itself with qemu in the same PID. Before launch, leansim checks
  the canonical SDK directory and its `emulator`, `emulator/qemu` and
  `emulator/qemu/<os>-<arch>` directories. It does not check ownership or
  permissions above the SDK.
- leansim checks the launcher and every `qemu-system-*` entry in the host
  directory (for example, `darwin-aarch64`). At least one must exist. It
  opens directories and binaries without following symlinks and checks
  their descriptors with `fstat`. Each must belong to the current user or
  root and deny group and other writes. Binaries must be regular files
  with execute permission.
- Immediately before `execve`, the child uses `lstat` to compare the device
  and inode at the launcher's absolute path with those of the verified
  descriptor. On macOS this narrows the rename window, but the path can
  still change between `lstat` and `execve`. The launcher resolves qemu later.
- leansim binds three ports on 127.0.0.1 before launch and releases them
  before exec. The emulator listens on an even console port (5554–5584),
  the next port for adb and a loopback gRPC port (8554–8569). leansim
  passes `-grpc <g> -grpc-use-jwt` after `-port <p>` to preserve the JWT
  authentication the emulator uses by default without `-port`. leansim
  never connects to the gRPC service.
- Other arguments are `-avd`, the flags listed by `leansim android profiles`,
  conditional `-skin` and, for read-only runs, `-read-only -no-snapshot-save`.
  The emulator starts a new session and uses `/dev/null` for standard I/O.
  leansim writes no files.
- On macOS, leansim removes all `DYLD_*` variables before launch. On Linux,
  it removes `LD_PRELOAD` and `LD_AUDIT`. The emulator inherits the remaining
  environment unchanged, with nothing added.
- `android stop` calls `current()` to recheck the qemu registration, executable,
  listeners and process start time. It then sends `SIGTERM` to the bare PID.
  Another process of the same user could reuse that PID between the check
  and the signal. `android stop` waits until the PID leaves the process table
  or its start time changes, using `kill(pid, 0)` as a check that sends no signal.
- `android start --wait`, prepare, pool up and reset send `shell:getprop sys.boot_completed`. The
  adb client connects to an existing server over loopback TCP only. It
  requires a unique online `emulator-<port>` serial with no `usb:` field
  and sends the request on a connection bound to the verified transport ID.

### Android templates and pools

Each launch and stop takes an exclusive advisory `flock` on the existing AVD
directory opened with `O_DIRECTORY | O_NOFOLLOW`. Preparation, pool startup,
reset and shutdown hold it through their checks and waits. With a default
snapshot directory, even a detached `start` waits for host registration
before releasing the lock. This serializes
cooperating clients while the classic engine rewrites Quick Boot metadata.
The emulator still writes its own registration, trace, overlays and snapshots.
leansim creates no lock file, lease, fingerprint or other host file. These
operations introduce no executable, socket type or signal kind.

Prepare starts writable with `-no-snapshot-load`, clears any earlier prepared
marker, applies the selected `on` changes and runs one background optimization
job. Only after CPU quiet or its deadline does it write and verify the marker
and stop to save. The verification boot adds `-no-snapshot-save`. A failed or
interrupted preparation can leave a saved snapshot. Run prepare again before
using it. Offline compatibility says nothing about slimming. Prepare's
verification boot, every pool start and each reset replacement require a
fresh successful load, guest boot, a nonempty applied journal, live disabled-user
overrides and an exact marker for that journal's package count.

Pool membership requires the classic SDK qemu binary in the native host
directory. For verified current-user processes only, `sysctl(KERN_PROCARGS2)`
compares the argument vector with an exact `ci` or `ci-lowram` launch including
AVD, ports and `-read-only -no-snapshot-save`. The parser stops at argc and
never inspects the trailing environment. It clears the transient kernel buffer
and never logs, returns or stores raw arguments. A manually launched instance
with identical arguments is indistinguishable from a member. Reset and down
leave unproved existing instances alone. Before a prepare boot, pool start
or reset replacement, leansim refuses to launch if any discovered instance
sharing the AVD directory fails the read-only proof. A writer may still be
saving a snapshot after a stop timeout. Prepare requires a stopped AVD.
Reset checks for writers before stopping the old member and waits for the old
adb transport and all three ports to clear.

Failed launches, including failed reset replacements, use the registered
child's verified identity for cleanup. Even before registration or if it
is lost, leansim may send `SIGTERM` directly to its own unreaped child after
a short registration wait and a `try_wait` check for exit. The OS cannot
reuse that pid until the child is reaped. Cleanup waits for exit and reaps
within the remaining 30-second stop budget. It never targets a replacement
by serial.

On macOS admission reads four bytes from `kern.memorystatus_vm_pressure_level`,
VM page counts via `host_statistics64(HOST_VM_INFO64)`, the page size via
`sysconf` and available bytes via `statfs` on the AVD and temporary
(`$TMPDIR`) volumes. Member samples use the existing qemu process counters.
The memory and overlay allowances are estimates. `pool up --memory pressure`
is an explicit opt-in that skips the memory estimate (not pressure or disk).
Linux admission and process verification currently return unsupported.

## Android discovery and guest access

`android measure`, `android start --wait`, `android status`, `android on`,
`android off`, template prepare, pool up and reset use an existing adb smart
socket. Only `on`, `off` and template prepare can change
guest packages or settings. `android categories` reads the compiled catalog
without accessing a device. The client cannot start, stop or replace a server.
There is no host shell, adb program, console, gRPC, download or device discovery
over the network.

The account database supplies the home directory. The SDK location comes from
absolute `ANDROID_HOME`, then `ANDROID_SDK_ROOT`, then `~/Library/Android/sdk`.
This location identifies the launcher, qemu executables and package metadata.

| Read or request | Purpose and limits |
|---|---|
| `ANDROID_AVD_HOME`, `ANDROID_USER_HOME/avd`, `~/.android/avd` | Enumerate AVD pointer files in order. First valid occurrence of each name wins. |
| `<root>/<name>.ini` | Resolve absolute `path` or a sibling via `path.rel`, and read `target`. Canonicalize the .avd directory. |
| `<avd>/config.ini` | Read image location, device profile and tags, ABI, CPU, RAM, GPU and display fields. |
| `~/Library/Caches/TemporaryItems/avd/running` | Pin a current-user directory with no group or other write access. Reject symlinks throughout the path. |
| `running/pid_<pid>.ini` | Generate canonical names from positive current-user PIDs and open relative to the pinned directory. Require a current-user file without group or other write access. Select only AVD ID and path, ports, version, build and explicit engine. Skip the command line, credentials and all other values. |
| `<avd>/hardware-qemu.ini` | Read startup settings for a single verified process. Reject files predating its start. |
| `<avd>/snapshots/<name>/hardware.ini` | Enumerate snapshot directories and compare hardware fields and normalized image paths. No snapshot RAM, system image, disk or protobuf reads. |
| `<avd>/snapshot.trace` | Read at most 4 KiB from a regular file relative to the pinned directory. Require a new inode or modification after launch and exactly `load_succeeded` with optional newline. |
| `<avd>/snapshots/default_boot/{snapshot.pb,ram.bin}` | Open each component relative to a directory descriptor without following symlinks. Compare inode and modification time only. Never parse the protobuf or RAM. |
| `<sdk>/emulator/source.properties` | Read installed emulator package revision. |
| `<sdk>/platform-tools/source.properties` | Read installed platform-tools revision for doctor. No dependency on the installed adb version. |
| `host:version` | Read and record the existing server's hexadecimal protocol version. Any parseable version is accepted. |
| `host:devices-l` | Before guest access, read the server transport table twice. Require a unique online emulator serial without a USB marker and a unique positive transport ID. `template prepare` also reads it once before launch, only to see that the server answers. Discard the table without logging it. |
| `host:transport-id:<N>` | On a new connection select only the numeric ID verified for the local qemu instance. Keep this connection open while rechecking the table on another connection. |
| `shell:dumpsys meminfo` | Fixed literal for measurement. Extract total, free, used and signed lost RAM in KiB. Discard raw output. |
| `shell:getprop sys.boot_completed` | Require `1` for guest readiness during launch. |
| `shell:cmd package bg-dexopt-job` | Prepare only. Require the ART completion line or legacy `Success` before the settle deadline. Closing the socket cannot cancel a running guest job. |
| `shell:cat /proc/uptime` | Guest uptime diagnostic only. It cannot establish that a snapshot loaded. |
| `shell:pm list packages -s -d --user 0`, `pm list packages -s -e --user 0` | Read disabled and enabled system packages together. Require both lists to parse before treating a package as absent. |
| `shell:dumpsys package <p>` | Read a listed system package's active user-0 override. Ignore hidden system copies. |
| `shell:pm disable-user --user 0 <p>` | Only `on`, for selected, effectively enabled packages with override 0 or 1. |
| `shell:pm default-state --user 0 <p>`, `shell:pm enable --user 0 <p>` | Only `off`, to restore an original 0 or 1 when the live override is still 3. |
| `shell:sleep 11`, `pm wait-for-background-handler --timeout 30000` | Wait for delayed package restrictions writes, then require `Success` before verifying overrides. |
| `shell:sleep 3`, `sync` | Let Android write the final slimming journal to disk before the command returns. |
| `shell:settings get global leansim_slim` | Read the guest journal, check for concurrent changes before each write or deletion and verify the result. |
| `shell:settings put global leansim_slim <value>` | Save validated original overrides and recovery state in the guest. |
| `shell:settings delete global leansim_slim` | Remove the journal when no entries remain. Require a subsequent read of exactly `null`. |
| `shell:settings get global leansim_prepared` | Verify marker updates and check the loaded guest against its applied journal during prepare, pool up and reset. |
| `shell:settings put global leansim_prepared v1:<n>` | Prepare only, after settling. Generate the decimal package count from the applied journal and verify the exact read-back. |
| `shell:settings delete global leansim_prepared` | Clear any prior marker before prepare runs `on` and before `off` restores packages. Require a subsequent read of exactly `null`. |

INI and properties files must be regular, at most 128 KiB each, with no final
symlink or duplicate selected keys. Process inspection uses current-user
`proc_listpids`, full `PROC_PIDTBSDINFO` and `proc_pidpath`. Both real and
effective UIDs must match. Require a live process with a known start time and
a `qemu-system-*` executable below `<sdk>/emulator/qemu/`. Reject stale
registrations, mismatched AVD IDs or paths, and duplicate console ports.
`PROC_PIDLISTFDS` and `PROC_PIDFDSOCKETINFO` must show that PID listening
on 127.0.0.1 for both the even console port (5554–5682) and the next adb
port. Discovery itself never reads process arguments or environments.

Only loopback TCP is accepted. Nonempty `ADB_SERVER_SOCKET` takes precedence
(TCP port or host and port), followed by `ANDROID_ADB_SERVER_ADDRESS` and
`ANDROID_ADB_SERVER_PORT`. Empty values are unset. Defaults are 127.0.0.1
and 5037. Map literal `localhost` to 127.0.0.1 without DNS. No fallback
endpoint, retry on another device, default transport or server control.
Each guest memory sample, uptime request and pool marker operation has an
eight-second deadline covering all connections, reads and writes. Waiting for
the old transport to disappear in `pool reset` shares the stop budget. Boot polls also share the launch deadline.
Each `on`, `off` or `status` operation has a single 90-second deadline including
the flush wait and any marker deletion by `off`. Requests including the service
prefix and length-prefixed host replies are at most 65535 bytes each.
Guest output is capped at 4 MiB per request.

The configured loopback server is trusted to describe and route its transports
correctly. A transport ID binds the connection to the selected transport.
Recheck the ID, PID, start, registration, executable and listeners immediately
before sending the service. Repeat the local identity check after the read.
Measurement failure discards guest data and reports the reason alongside the
host sample. An exit between checks is still possible. Each boot poll and
each slimming request repeats the checks on fresh connections.

### Android package changes

Each slimming or prepared marker request uses a fresh 16-hex-digit nonce
from OS randomness.
Each command ends with `; s=$?; echo; echo __LS_<nonce>_<tag>:$s` to preserve
its exit status and put the marker on its own line. APK metadata such as
`versionName` can inject lines into `dumpsys` output. The parser strips one
separator newline and requires every expected marker exactly once, in order.
Unexpected, mid-line or malformed markers, missing markers and trailing bytes
invalidate the whole batch. For package changes, leansim reports every package
in a malformed batch as failed and still verifies the live overrides. With
intact framing it checks each command's exit status and exact reply separately.
Reads, journal and marker updates and the flush require all commands to succeed.

Only system packages listed for user 0 can be dumped or changed. A user-installed
APK cannot become a target by reusing an absent catalog name. The active package
block must contain a single `    User 0: ` record with four leading spaces.
An unexpected unindented line before the record aborts the read. The request
builder checks every package name, including journal entries, against
`^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$`, catalog membership and
the [protected set](docs/design/android-slim.md#protected-packages).
Setup wizards and Partner Setup are excluded from every category. Multi-display
and Health Connect require `--include aggressive`, which also disables Chrome
and the Play Store. There is no root access or user-supplied shell text.

The guest's global `leansim_slim` journal has the value
`v2:<state>:<package>=<original>,...`, at most 32768 ASCII bytes.
The only other setting written is global `leansim_prepared`. Its value is
`v1:` followed by an unsigned decimal count generated by leansim. It records
that settling finished, including the CPU quiet deadline. It cannot identify
packages with the same count or attest to a later verification boot.
**Any guest principal that can write global settings, including `adb shell`,
can forge or erase either setting.** Journal erasure loses the recorded originals.
A forged journal can only direct `off` to restore non-protected catalog system
packages whose live override is 3, and only to the recorded values 0 or 1.
Malformed journals block changes. A user setting the same disabled-user
override on a journaled package is indistinguishable from leansim's change.

Before changing packages, leansim writes `applying` or `restoring` and verifies
an exact read-back. Immediately before every journal put or delete, leansim re-reads
the setting and requires the exact value it initially read or most recently
wrote. A mismatch stops the run without overwriting the other value. Guest
settings provide no strict mutual exclusion. Another writer can still intervene
between the check and the write. Run one operation at a time per guest.

`on` preserves the first original override across runs and records verified
disables as `applied`. Even when no packages need changing, `on` prunes stale
entries, deleting an emptied journal and skipping an unchanged one. An
interrupted operation blocks another `on` until `off` recovers it. `off`
releases entries the user changed and retains unresolved restores for retry.

The journal travels with guest state through snapshot restores and read-only
sessions. Android slimming writes no host files and makes no changes to the
host file write rules below.

Tests use temporary SDK and AVD trees, a launcher script, inert copies of the
test executable, synthetic qemu socket records and fake smart sockets. Private socket pairs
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
  `disk-plan`, `disk-clean`, `boot`, `shutdown`, `restore`, `on`, `off`, `enable`, `disable`,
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
- To list what a queued job leaves running, the queue asks `getpgid` for the process group of this
  user's processes that started after the job.
- `android stop` falls back to `proc_listallpids`, which returns the process IDs of all
  users, to see whether the stopped PID is still listed. It reads nothing else about them.
- To find Xcode, leansim reads the link `/var/db/xcode_select_link`, unless `DEVELOPER_DIR` is set.
  To see whether a runtime's dyld cache is built, it looks into `CoreSimulator/Caches/dyld` in
  `/Library/Developer` and `~/Library/Developer`. `pool up` reads the app database
  (`data/var/db/lsd/com.apple.LaunchServices-*.csstore`) of the simulator it copies, to tell
  whether it is out of date.
- On Intel builds, Android checks `sysctl.proc_translated` for Rosetta when
  choosing a native ABI. Apple reads the host build (`CTL_KERN/KERN_OSVERSION`)
  for dyld cache checks in `measure`, `boot`, `on` and `pool up`. Before each further boot
  `pool` reads `kern.memorystatus_vm_pressure_level` and the free space of the device set's
  volume with `statfs`. The runner uses
  `waitid` and child waits only for its own children. `watch` uses `kqueue`
  and `kevent` for directory changes.

## Job queue

| Operation | Access |
|---|---|
| Admission and status | Reads the account's `~/.config/leansim/queue.json` and `limits.json`, processor ticks (`HOST_CPU_LOAD_INFO`), `hw.memsize`, `kern.bootsessionuuid`, pressure and free disk. Uses the same per-user PID list, BSD records, executable paths and physical footprints as measurement above. Counts `launchd_sim` and `qemu-system-*`. Sums simulator process trees without simctl, and walks the memory map of each emulator (`PROC_PIDREGIONINFO`: sizes and page counts, never contents). Owner checks compare PID, UID, zombie state and process start time. |
| Checking a service (off by default) | Only with `guardUrl` in `limits.json`. A plain HTTP `GET` to that address, which must be on this Mac, about every 5 seconds while a job waits. Reads the first 12 bytes of the answer and closes. Sends no credentials, follows no redirect. The queue makes no other connection. |
| Running a command | Starts this binary in a new process group with a pipe. After admission it replaces itself with the supplied command, inheriting the user's environment plus `LEANSIM_QUEUE_ID`, working directory and streams (terminal stdin becomes `/dev/null`). Nested commands can share a live grant. |
| Growing a renewable grant | Uses the admission lock and the same owner and heartbeat checks as acquire. A pending increase stores the waiting process identity and extra needs in the optional `grow` field. It never signals the grant holder. |
| Submitting a command | Starts this binary as `queue run` in a new session with `setsid`. It keeps the working directory and environment. Input is `/dev/null`, output and errors share the job log. Lists `/dev/fd` and marks other inherited descriptors close-on-exec. If interrupted before handoff, submit sends TERM to its own unreaped worker and waits for it. |
| Stopping a command | Only the parent signals its own unreaped child's group. It forwards INT, TERM and HUP, including repeated interrupts. Cancellation and timeout send TERM. It checks exit with `waitid` and membership with `proc_listpids(PROC_PGRP_ONLY)`, escalating to KILL after ten awake seconds. The cancel command only edits queue state. |

`LEANSIM_BOOT_TIMEOUT` and `LEANSIM_SPAWN_TIMEOUT` (or the same with `SIMSLIM_`) set the time limits of the flags with those names.

Debug builds alone accept `LEANSIM_QUEUE_TEST_DIR` for a private fixture folder containing state, events, `queue.json` and optional fake `host.json` readings. This also selects a synthetic boot session and shorter polling. Release builds ignore it.

## Child processes and writes

For Apple commands every child process, except commands you give to `leansim build`, `leansim queue run` or `leansim queue submit`, has `SIMCTL_CHILD_*` and `DYLD_*` removed from its environment. `DEVELOPER_DIR` is preserved. Runtime job paths come from simctl's runtime listing. On interruption leansim cancels outstanding Apple commands and kills and reaps their children. After cancellation, clone rollback and boot-state restoration run with fresh deadlines and the original identity checks. Superseding one watch pass cancels and reaps only its own children. Outside the queue a second interrupt exits immediately.

It writes only these files. `~` is the home folder from the account record, not `HOME`. Only an account whose record says `/var/empty`, which macOS gives service accounts, uses `HOME`, and only for a real folder that it owns and nobody else can write to:

| Path | Why |
|---|---|
| `/private/var/tmp/com.apple.CoreSimulator.SimDevice.<UDID>/disabled.plist` | Watch only switches off services of its profile in this store, after confirming shutdown and excluding legacy installations. That includes services you turned back on with `enable`. This is launchd_sim's override store for that simulator, written so a shut-down simulator boots already slim (merged, keeping labels leansim does not manage, and atomically replaced through a same-directory `.leansim-*` temporary file). Only a user-owned, non-symlink store is accepted. Ordinary profile changes fall back to launchctl on store failure. |
| The resolved simulator’s `data/Library/LaunchDaemons/dev.simslim.auto.*.plist` and `data/Library/simslim/` | On a shut-down simulator, `on` and `off` remove legacy replacement files, `libauto.dylib`, `auto.json`, their `.tmp` files, `ready`, `auto.log`, and numeric `started/<pid>` markers. They remove `started` and `simslim` only when empty. All deletions use directory descriptors without following symlinks. |
| `leansim.json` in the simulator's own folder, next to `data` | The services leansim switched off in this simulator, so that `restore`, `boot`, `clone`, `status` and `list` notice when a macOS update has emptied `/private/var/tmp`. leansim writes it with mode 0600 and replaces it atomically. `off` removes it; deleting the simulator does too. |
| A profile file you name with `--save` or `profile` | Your own profile JSON. The wizard uses exclusive creation and refuses existing files and links. `--save` uses a same-directory `.leansim-*` temporary file and atomic rename. |
| `~/Library/Caches/leansim/simctl.json` | The cached `simctl` path, developer directory and Xcode bundle mtime. Uses the account home, rejects symlinks, checks directory and file ownership and permissions, and accepts only private regular files up to 16 KiB. Written via a private `.leansim-*` file in the same directory and renamed into place. |
| `~/Library/Caches/leansim/build/<hash>.xcconfig` | Settings for `leansim build`. The name is a hash of the content, so different options use different files. Same rules as the row above: account home, mode 0600 in a 0700 folder, no symlinks, private temporary file and rename. An identical file is left alone. Files are kept until you delete them. |
| `~/Library/Application Support/leansim/queue/state.json` | Jobs, owners, timers, counters and the last 50 results. Atomic replacement via a same-directory `.leansim-*` file under the directory lock. At most 1 MiB. The queue directory is owner-only (0700), files 0600. Reject symlinks and other owners. |
| `queue/warning/state.json` and `queue/start/state.json` in the same folder | Only with `warningAnswers`: available memory, swapped-out pages and the last answer times of a service; the job and process whose simulator is starting at the memory warning. Each has its own lock. Same rules as the first row. |
| `warningAnswers` in `limits.json` | Reads the file at this absolute path, a regular file that is not a link, up to the size limit of the state. Never writes it. With it, the queue also reads `kern.memorystatus_level` and the count of pages swapped out. |
| `queue/overuse/state.json` in the same folder | Only with `countOveruse`: the memory that the processes of running jobs use, by job ID. Its own lock, same rules as the first row. |
| `queue/empty/state.json` in the same folder | Only with `lendMinutes`: since when a job has had an empty place, by job ID. Its own lock, same rules as the row above. |
| `queue/left/state.json` in the same folder | What the last 20 jobs left running: ID and project of the job, start time of simulators, and PID, start time, program name and memory of processes. No paths or arguments. The `left` event has the same content. Its own lock, same rules as the row above. |
| `queue/guard/state.json` and `queue/measured/state.json` in the same folder | The last processor and service reading, and the last memory reading by process start time, shared by the waiting processes. Each has its own lock. Same rules as the row above. |
| `~/Library/Application Support/leansim/queue/events.jsonl` and `events.jsonl.1` | Append job events under the same lock, rotating at 5 MB with one old file. Neither state nor events include command lines or environment variables. |
| `~/Library/Application Support/leansim/queue/logs/ID.log` | Submit creates the private logs folder (0700) and an exclusive file (0600) without following links. The log can contain anything the command prints, including secrets. |
| Removal in `queue/logs/` | On submit, remove only regular files directly inside this folder named with three lowercase hexadecimal ID fields separated by hyphens and ending in `.log`, last written over a week ago, with no active entry. Skip links and directories. |
| `metricsFile` in queue policy | Optional absolute `.prom` path in an existing folder. Each state write also tries to publish counts, project labels and wait times (0644) under the queue lock. Accept only an absent target or a regular file owned by this user starting with the line `# Generated by leansim queue`. Reject links. Rename a same-folder `.leansim-*` temporary file into place and remove it on failure. |
| `~/Library/Application Support/leansim/pools/<name>/pool.json` | The record of one `leansim pool`: golden UDID, runtime, device set and its real path, profile and members. Uses the account home. The directory has mode 0700 and the file 0600. Symlinks, other owners and any group or other access are refused. Written via a private `.leansim-*` file in the same directory and renamed into place. The directory's advisory lock lets one command change a pool at a time. `pool down` removes the file and the directory. |
| Per-device directories under `<device set>/<UDID>/data` | `disk-clean --confirm` permanently removes children of selected directories through `fs_writes::clear_directory_contents`. See the disk cleanup rules below. |
| Clone `data/var/db/lsd/com.apple.LaunchServices-*.csstore*` | Replace the source's UDID with the clone's in the app database and write its checksum again, if it is the only such file and has the known format. Otherwise remove all of them. |
| Clone `data/Library/FrontBoard/applicationState.db` and its `-wal`, `-shm` and `-journal` files | Remove regular generated FrontBoard stores. |
| Clone `data/Library/AppleMediaServices/Engagement/internal/database`, `data/Library/Spotlight`, `data/Library/chronod/replicator`, `data/Library/com.apple.nsurlsessiond` | Clear generated indexes and task databases. |
| Clone `data/private/var/MobileAsset/AssetsV2/{locks,persisted}`, `data/private/var/db/assetsubscriptiond/history` | Clear generated asset state, keeping downloaded payloads. |
| Clone `data/var/db/diagnostics/{Persist,Special}` | Clear generated diagnostics. |
| Clone `data/Containers/Shared/AppGroup/*/replicatord` | Clear replicated indexes. |
| Clone `data/Library/Caches`, `data/tmp` | Clear system caches and transient data. |
| Regular `*.plist` files within the clone device directory | Replace source UDIDs in ASCII and UTF-16BE, ignoring ASCII case and preserving byte lengths, using a same-directory `.leansim-*` temporary file and atomic rename. |
| Symlinks within the clone device directory | Rebase direct links to the source device or its logs by same-directory `.leansim-link-*` temporary link and atomic rename. No writes to the log directory. |

Clone rows apply only to `clone`, `repair-clone` and the new members of a `pool`, after both exact devices confirm shutdown.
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

## Simulator pools

`leansim pool` creates and deletes simulators, so it must know which ones are its own.

- **The golden simulator is only listed, read and cloned from.** It must be shut down. leansim never boots,
  renames, changes or deletes it, and the step that deletes a clone refuses the simulator it was cloned from.
  If cloning fails, leansim looks in it for the leftover files that Apple describes for iOS 27.2 (188407822)
  and lists them. Deleting them is up to you.
- **Every member is on record before it can be lost.** leansim first writes a random label to the pool record, then
  runs `simctl clone` with that label as the new simulator's name, then records the returned UDID. After a
  crash, a simulator with that label can only be that clone. If several have it, leansim deletes none of them.
  The member gets the pool's name later, before its first boot.
  If that simulator does not appear, the entry stays for at least a minute after leansim first notices, in case CoreSimulator is still
  finishing the clone. This also applies when `simctl clone` failed. `up` and `reset` report such a clone.
- **`down`, `reset` and a smaller `up` delete only recorded members.** simctl must still list the recorded UDID with the
  same runtime, device set and name, checked before the shutdown and again before the deletion. Anything else is
  reported and left alone, and stays on record. A UDID is dropped from the record only when simctl does not list
  it and its folder is gone.
- **A renamed member is left alone.** leansim checks the name again before each step that boots, changes or shuts down a member.
- **The device set must stay the same folder.** The record has the set's real path. If the set is a symlink that now points
  elsewhere, every pool command refuses to run.
- **Only slim members reach a test runner.** `status` and `args` compare each member's disabled services with the pool's
  profile: from launchd while it is booted, from its override store while it is shut down. `args` prints nothing if one differs,
  for example after `leansim off`. A profile that disables nothing is refused.
- The existing clone steps run while the new member is shut down: removal of source references, then its launchd
  override store, then its name. It boots after that, and the open-file audit of `clone` must pass. The final
  shutdown and second scan of `clone` do not apply, because members stay booted.
- A new member that fails is deleted. An existing member that fails to boot is kept. After Ctrl-C nothing is deleted, and the
  next `up`, `reset` or `down` deletes the unfinished member.
- Someone who gives another simulator a recorded label, or edits the record, can make leansim treat a simulator
  as a member. Both need your own user account, which can already delete simulators.
- There is no background process. Each command exits when its work is done.

Legacy removal is the only exception to the managed-label rule. It can re-enable overrides outside the catalog only from a decoded `auto.json` disabled list. This includes forbidden labels, which must never be disabled. The restore path can only enable plain launchd labels. Only a missing manifest permits orphan cleanup. In that case filenames are used solely to check for disabled unmanaged originals. If any are found, leansim refuses removal. Otherwise it warns and leaves their overrides alone. Leansim never installs or loads replacement jobs.

Both `disabled.plist` and `auto.json` must be regular files owned by the current user, at most 1 MiB, and neither group- nor world-writable. An unreadable or invalid manifest stops cleanup. The device set root may be a symlink. Leansim checks the reported root against the selected set and opens descendants relative to pinned directory descriptors without following symlinks.

Before any offline write, simctl must confirm Shutdown for the resolved UDID and data path. All replacement job files must be gone before the store is updated. If either step fails, leansim keeps the manifest for a retry and does not boot. It removes the known library files last, keeping `auto.json` until the other files are gone. After boot readiness, leansim checks launchd for any loaded replacement or any recorded original still disabled outside the requested profile.

Disk tests compare temporary fixture sizes with `/usr/bin/du -sk`. Unit tests run isolated copies of the test binary to check cancellation, environment filtering and runtime selection. They create and remove isolated `leansim-test-*` and `leansim-disk-*` directories under the system temporary directory for device, tool-cache, store, profile, clone and runtime fixtures (including a temporary user extended attribute). Job plists are simulated in memory. Legacy cleanup tests use inert files in a separate fixture directory and move obstructions aside within that directory to test retries. The `leansim build` tests run the real command, which leaves a few small settings files in `~/Library/Caches/leansim/build`.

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
