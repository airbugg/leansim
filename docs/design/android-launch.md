# Android slice 2: launch and stop with a profile

Status: spec for implementation. Follows [android.md](android.md), build order step 2
("profiles"). Measurement, doctor and profile data already exist (read-only).
This slice adds the first commands that act: start an AVD with a lean profile, and stop an
emulator leansim can verify. Guest slimming (`on`/`off`) is slice 3; the pool is slice 4.

## Why this slice first

Round 2-4 showed the profile flags are the biggest wins and need no guest changes and no file
writes: `-gpu host` alone cut CPU ~8x under load; `ci` ran a real suite 2.1x faster single and
2.9x at two emulators. Everything comes from emulator command-line flags, so this slice can ship
without touching `config.ini`, snapshots or the guest.

## Commands

```
leansim android start <avd> --profile dev|ci|ci-atd|ci-lowram
                      [--read-only] [--port <even 5554-5584>] [--wait [<seconds>]]
                      [--experimental] [--json]
leansim android stop <serial|avd> [--timeout <seconds>] [--json]
```

### start

1. Resolve `<avd>` by exact name through the existing discovery (`Paths::discover`). No
   aliases, no serials, no prefix match.
2. Read API and ABI from the AVD (already parsed). Refuse, before executing anything, when:
   - the image ABI is not the host's native ABI (would run under TCG);
   - the profile is `unavailable` for that API (e.g. `ci-lowram` on API 37);
   - the profile is `experimental` and `--experimental` was not given;
   - `ci-atd` is chosen for a non-ATD image, or a non-ATD profile for an ATD image;
   - the AVD already has a verified running instance and `--read-only` was not given
     (two writable instances of one AVD corrupt it).
3. Choose an even console port `p` from 5554 to 5584, the 16 ports documented by
   `emulator -help-port` and scanned by adb. Skip verified instances' ports. For each
   candidate, bind the console (`p`), adb (`p + 1`) and gRPC (`g = 8554 + (p - 5554) / 2`,
   in the emulator's default range 8554-8569) on 127.0.0.1. Release all three before exec.
   With `--port`, check only the requested set and report any conflict. Otherwise choose
   the lowest candidate with all three ports free, or refuse if none is available.
4. Build argv as pure data (unit-tested). Start with
   `-avd <name> -port <p> -grpc <g> -grpc-use-jwt`, then append the profile's `flags`
   from `profiles.rs` and the display flags below. With `--read-only`, append
   `-read-only -no-snapshot-save`. The same AVD configuration, ports and options produce
   byte-identical argv for snapshot compatibility.

   **Registration.** In emulator 37.3.10 (`android-qemu2-glue/main.cpp` and
   `android-qemu2-glue/qemu-setup.cpp`), `-port <p>` becomes `-android-ports <p>,<p+1>`.
   With explicit ports, the emulator skips `qemu_setup_grpc()` unless given `-grpc`.
   That function calls `EmulatorAdvertisement::write` to create `pid_<pid>.ini` for
   discovery. As `emulator -help-grpc` explains, a busy port prevents gRPC startup and
   an explicit `-grpc` requires `-grpc-use-jwt` to retain JWT authentication.

   **Display.** Checked against emulator 37.3.10's help and the emulator source:
   - `-skin <w>x<h>` sets an exact framebuffer size with no device frame, and a `-skin` given
     on the command line replaces the display size from `config.ini`. Use it.
   - `-dpi-device` is obsolete ("will be ignored", `emulator -help-dpi-device`). Do not pass it.
   - No launch flag sets the screen density. It comes from `hw.lcd.density` in `config.ini`,
     which this slice does not write. So the profile's density is a target, not a flag.
   - Shrinking the screen without the density changes the layout: a Pixel 8 AVD (420 dpi) at
     720x1280 is 274 dp wide, under the 320 dp phones are designed for. So add `-skin` only
     when the AVD's own density keeps the narrow side at 320 dp or more
     (`min(w, h) * 160 / hw.lcd.density >= 320`, with `hw.lcd.density` read from the AVD's
     `config.ini`, which discovery already parses). Otherwise launch at the AVD's own display
     size and report `display: "avd"` with the reason. An AVD made from a 320 dpi device gets
     the full 720x1280 profile.
   - Not used yet: `-lcd-scaling-factor` (37.3.10, marked experimental) scales width, height
     and density together, which would keep the layout. Try it in on-device acceptance before
     adding it to a profile.
5. Execute exactly one program: `<sdk>/emulator/emulator`, where `<sdk>` comes from the same
   resolution `doctor` uses. Require: absolute, canonical path inside `<sdk>/emulator/`, regular
   file, executable, owned by the current user or root, not group/other writable. No `PATH`
   lookup, no shell, no wrapper. On macOS, leansim removes all `DYLD_*` variables. On Linux,
   it removes `LD_PRELOAD` and `LD_AUDIT`. The emulator inherits the remaining environment
   unchanged, with nothing added. Redirect stdin/stdout/stderr to `/dev/null` and start a new
   session (`setsid`) so the emulator outlives the CLI.
6. Without `--wait`: print the chosen serial (`emulator-<p>`) and the launcher pid, exit 0.
   With `--wait` (default 120 s): poll discovery every 250 ms until the AVD shows a verified
   instance on that console port (registration file + qemu pid + both loopback listeners, the
   existing checks). Then, if an adb server is already running, poll the guest with one new
   fixed request, `shell:getprop sys.boot_completed`, until it prints `1`. Report
   `ready_seconds`, the qemu pid, and whether the guest check ran. Never start an adb server; if
   none is running, report host readiness only (`guest_ready: null`).
7. If the launcher exits before an instance appears, report its exit status and fail (exit 1).

### stop

1. Resolve the target to exactly one verified running instance (existing `select`; an AVD
   name only if it has exactly one instance).
2. Send `SIGTERM` to the verified qemu pid, re-verifying identity (pid start time unchanged,
   registration current) immediately before the signal. The emulator treats SIGTERM like closing
   its window: a writable instance saves Quick Boot, a `-read-only` one discards its state.
   A read-only launch never saves guest state (`-read-only` already forces no exit save), but a
   successful Quick Boot load still rewrites `snapshots/default_boot/snapshot.pb` to count the load
   (`Snapshot::incrementSuccessfulLoads`, written in place with `O_TRUNC`, no lock). Two launches
   loading the same snapshot at once can race on that file, so read-only launches of one AVD are
   started one at a time, each after the previous one is ready.
3. Wait up to `--timeout` (default 30 s) for the process to exit. On timeout, report it and exit
   1. No `SIGKILL` in this slice.
4. Only processes that pass discovery's checks can be signalled: current-user qemu under
   `<sdk>/emulator/qemu/`, listening on its console and adb ports. Nothing else, ever: not a
   physical device, not another user's emulator, not an iOS simulator.

## Out of scope for this slice

Writing `config.ini`, creating AVDs, snapshots, `ANDROID_AVD_HOME` templates, guest package
changes, adb server control, the emulator console (it needs the auth token file, a secret),
gRPC calls, `SIGKILL`, and Windows.

## Security changes (SECURITY.md)

Replace "No Android command executes a program, launches an emulator, modifies a guest or writes
a file" with a short "Android launch" section:

- `android start` executes only the SDK's `emulator/emulator`, verified as above, with the
  arguments from step 4. It writes no files.
- `android stop` sends `SIGTERM` only to a qemu process that passes every discovery check.
- One new guest request, `shell:getprop sys.boot_completed`, a fixed literal, only during
  `start --wait`, only to an already-running adb server.

## Tests (no emulator needed, run in CI on Linux and macOS)

- argv: every profile x API 34-37 x host, read-only on and off; golden strings. No
  `-dpi-device` anywhere. `-skin` present for a 320 dpi AVD and absent, with the reason, for a
  420 dpi one.
- refusals: non-native ABI, unavailable profile, experimental without flag, ATD mismatch, second
  writable instance, odd/out-of-range/busy port.
- executable checks: missing, symlink out of the SDK, group-writable, not executable.
- launch: fake SDK scripts record argv and environment variables. Check the exact argv, filtered
  environment, null stdio, new session, and the failure report when the launcher exits early.
- stop: refuses an unverified pid; signals only the verified one (fake process fixture); timeout
  path.
- wait: fake adb server (the existing test double) answering `getprop` with `0` then `1`.

## Acceptance on a Mac mini

- `start <avd> --profile ci --wait` is ready, and `measure` shows `-gpu host` in effect
  (doctor: no software fallback).
- Round 2's `ci` numbers reproduce within noise (idle footprint ~3.8 GB, scrolling CPU < 1 core).
- `stop` exits the emulator cleanly; a writable stop saves Quick Boot, a read-only one does not.
