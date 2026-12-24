# Android slice 4: prepared templates and a warm pool

Status: spec for implementation, revised after a source check (emulator classic `emu-main-dev`,
AOSP 14-17, XNU, libc 0.2.192; see "Source check" at the end). Builds on slices 2 (`start`/`stop`) and 3 (`on`/`off`). Design background: [android.md](android.md) "Warm pool". Measured basis: kill-and-relaunch
reset p50 3.7 s / p95 4.8 s with no leakage (round 3); `ci` x3 is the sweet spot on a shared
16 GB Mac (round 4); a live `on` frees guest RAM but not host footprint, so slimming must happen
before the snapshot (acceptance run, 2026-12-22).

## Commands

```
leansim android template prepare <avd> --profile ci|ci-lowram [--experimental]
                                       [--include ...] [--except ...] [--keep ...]
                                       [--settle <seconds>] [--json]
leansim android template check <avd> --profile ci|ci-lowram [--json]
leansim android pool up <avd> --profile ci|ci-lowram [--experimental] [-n <count>|auto]
                        [--pressure normal|warn] [--memory estimate|pressure] [--json]
leansim android pool status <avd> [--json]
leansim android pool reset <serial> [--json]
leansim android pool down <avd> [--timeout <seconds>] [--json]
```

Pool profiles are `ci` and `ci-lowram` only (`ci-lowram` still needs `--experimental`, as in
slice 2). `dev` has no window-less pool use and `ci-atd` has no slimming; both are refused.

These commands use the verified SDK `emulator`, SIGTERM and the adb smart socket from slices
2 and 3. The additional guest requests and host reads are listed under Security.
**leansim writes no host files** in this slice. The emulator keeps its own normal host writes
(registration, `snapshot.trace`, overlays, snapshots). State comes from discovery, the guest
journal and the guest's prepared marker.

## Shared rules

**Serialized per AVD.** Every launch, stop and reset of one AVD, across concurrent leansim runs,
holds an advisory `flock(LOCK_EX)` on a descriptor of the AVD's existing directory (opened
`O_DIRECTORY | O_NOFOLLOW`, no file created) from before launch until load verification is done.
Classic Quick Boot rewrites `snapshot.pb` in place (`O_TRUNC`, no lock) and replaces the shared
`snapshot.trace` on every load, so two loads at once can race. Members therefore start one at a
time.

**Snapshot-load proof.** The classic emulator deletes `<avd>/snapshot.trace` at launch
(`main-emulator.cpp`) and writes `load_succeeded` to it after a successful Quick Boot load
(`Quickboot::load`). A launch proves a snapshot load only if, while the AVD lock is held, a
regular file `<avd>/snapshot.trace` exists, is not the file seen before launch (different
inode, or a modification time after launch start), was read descriptor-safely (no symlink,
at most 4 KiB), and contains exactly `load_succeeded` (an optional trailing newline allowed).
Anything else (missing, unchanged, other content) means not loaded. A detached
`start --read-only` releases the lock at registration, before its load finishes, so a pool
launch refuses while any running instance of the AVD has no `snapshot.trace` yet. Guest uptime
and launch-to-ready time are reported as diagnostics and never used as proof: a late uptime read after a cold boot
passes, and a short-lived snapshot after a slow launch fails.

**Guest readiness.** prepare, `pool up` and `reset` require `guest_ready == true` from slice 2's
`--wait`, which needs an adb server that is already running. Host-only readiness fails these
commands with a clear message; leansim still never starts an adb server.
Launch and readiness share 120 s. Each slimming or journal status operation has a single
90 s budget. Each separate marker operation during prepare or verification, uptime request
and old transport lookup has an 8 s budget. An expired budget fails that step. A malformed
uptime value is omitted.

**Read-only proof.** Discovery cannot tell a read-only instance from a writable one, and a
writable instance can have the same AVD, profile, snapshot and journal. Before `reset` or `down`
signals an existing member, leansim reads the verified qemu process's own argument vector with
`sysctl(KERN_PROCARGS2)` (current-user process only; the environment block that follows is never
read past or kept), and requires exactly slice 2's argv for some pool profile with `-read-only
-no-snapshot-save` and matching AVD and ports. Missing, unparsable or different arguments
exclude that process from the pool. Leave it running. Raw arguments are never logged, returned
or kept. An identical read-only instance started by hand is indistinguishable from a pool member.

Before each prepare boot, pool member launch or reset replacement, check every running
instance discovered for the same AVD directory, including aliases. If any fails the read-only
proof, refuse to launch and name its serial and pid. A previous stop may have timed out while
the process was saving `default_boot`. Prepare also requires all read-only instances to exit.

**Launch cleanup.** On failure or interruption, stop only the child of this launch. Use the
verified instance when registered. Allow up to 2 s of the 30 s stop budget for a late
registration, bounded by the launch deadline. If registration fails and `try_wait` still
shows a running child, send SIGTERM to that unreaped child's own pid. Wait for exit and reap
within the remaining budget. Report the serial and pid if cleanup fails.

**Engine.** Only the classic engine (`<sdk>/emulator/qemu/<host>/qemu-system-*`, which discovery
already requires) is supported. The next-generation launcher refuses snapshot loads under
`-read-only` (`SnapshotDevice::should_load_snapshot`), so an unknown engine is refused. The guest
API alone does not decide this: classic-engine API 37 AVDs are allowed within profile limits.

### template prepare

1. Hold the AVD lock. The AVD must have no running instance. Record the current
   `snapshots/default_boot` metadata (inode and mtime of `snapshot.pb` and `ram.bin`, or absent).
2. Cold boot, writable: slice 2's argv for the profile plus `-no-snapshot-load`, `--wait`, guest
   ready required.
3. Delete the guest's global `leansim_prepared` setting and verify it reads `null`. A cold
   boot can retain an earlier marker with the same package count. Run `on` with the given
   category options (slice 3) and require a nonempty applied journal with no failed disables.
4. Settle, under one monotonic `--settle` deadline (default 300 s) that starts before step 4a:
   a. Dexopt: the fixed request `shell:cmd package bg-dexopt-job`, given the remaining deadline
      and the existing output cap. It blocks until the job ends (ART Service on API 34-37:
      `ArtShellCommand.handleBgDexoptJob`; shell uid is allowed by `enforceRootOrShell`). Require
      the final line `Job finished. See logs for details` (ART) or `Success` (legacy API 34
      without ART Service). `Job cancelled...`, `Job encountered a fatal error`, any other
      output, a transport failure or the deadline fail preparation. Closing the socket does not
      cancel the guest job. This runs one background optimization pass; it does not prove every
      package compiled or all first-run work finished.
   b. CPU quiet: sample the verified qemu pid about once a second; cores = change in cumulative
      user+system CPU seconds / monotonic elapsed seconds. Require every interval below 0.15
      for 30 s in a row; a violation or a sampling gap over 3 s restarts the window; a changed
      process identity fails. If the deadline runs out first, report `settle: deadline` and
      continue (the template is still usable, only less settled).
   c. Only after CPU quiet or its deadline, put `v1:<n>` in global `leansim_prepared` and
      verify the exact read-back. `<n>` is the decimal number of packages in the applied
      journal. Failure or interruption during `on`, dexopt or CPU sampling leaves it unset.
      A dexopt timeout fails step 4a and never reaches this write.
   Report dexopt time and outcome, quiet time, and which ended the settle.
5. `stop` (SIGTERM) and wait for full exit (slice 2). Require evidence of a new save:
   `snapshots/default_boot/snapshot.pb` and `ram.bin` exist and differ (inode or mtime) from step
   1. No new save fails preparation.
6. Verification start, writable, same profile argv without `-no-snapshot-load` and **with
   `-no-snapshot-save`**, so the verification run cannot replace the snapshot it checks. Require
   guest ready, the snapshot-load proof, and slice 3's journal in state `applied` with the
   expected packages disabled (live overrides 3). Read `leansim_prepared` and require exactly
   `v1:<n>` for the live applied journal. A missing or different marker fails verification.
   Then `stop` and wait for full exit.
7. Print: dexopt outcome and time, settle outcome, packages disabled, verification ready time,
   load proof, and `template check`'s result.

Any failure triggers launch cleanup and reports the template as unverified. The cold boot may
already have saved over the previous template, so run prepare again before `pool up`.
The marker records completion of settling. It cannot attest to a later save or verification
boot, so each launch verifies the loaded guest independently. Nothing is retried automatically.
Ctrl-C during prepare triggers cleanup and reports the interrupted step. A second Ctrl-C exits
at once and prints the serial and pid.

### template check

Never boots, holds no lock. Classifies `default_boot` as:

- `missing`: no `snapshots/default_boot`, or no `snapshot.pb`, `ram.bin` or `hardware.ini`.
- `stale`: `hardware.ini` contradicts the profile's effective settings (RAM, cores, GPU mode,
  display after slice 2's display fallback, image path, ABI); lists each mismatch.
- `unknown`: a required comparison field is missing or unparsable.
- `compatible`: every required field matches.

`compatible` only means the snapshot fits the profile. It does not prove the snapshot was
prepared or slimmed. The guest journal and marker are unavailable offline and can be forged.
`pool up` requires `compatible`, then checks each member's load, live journal and marker.

### pool up

1. `template check` must say `compatible`; `stale`, `missing` and `unknown` are refused.
2. Members are read-only launches (slice 2 `start --read-only --wait`), each under the AVD lock,
   **one at a time**: the next starts only after the previous one is verified.
3. Each member must pass the snapshot-load proof and show slice 3's journal `applied` with no
   drift. Read global `leansim_prepared` and require exactly `v1:<n>` for the live applied
   journal's package count. A missing or different marker means the template is unprepared.
   Stop and report a failed member and stop adding members. Record each verified member as
   started as soon as it detaches, even if interrupted immediately afterward.
4. Admission before each member (macOS; Linux equivalents in brackets):
   - **Pressure:** `kern.memorystatus_vm_pressure_level` (undocumented, unprivileged on macOS:
     XNU checks `PRIV_VM_PRESSURE` only off macOS) read as exactly 4 bytes; 1 normal, 2 warning,
     4 critical. Default `--pressure normal` admits only 1. `--pressure warn` also admits 2
     (round 4: `ci` x2 to x4 ran under warning 100% of the time and still gained throughput up
     to 4). Critical, a failed read or any other value refuses. [PSI `some avg10` under 10.]
   - **Memory estimate:** from `host_statistics64(HOST_VM_INFO64)`:
     `(free_count - speculative_count + external_page_count) * page size`, checked arithmetic
     (free already includes speculative pages; purgeable overlaps the queues and is not added).
     Must exceed the member cost plus a 2 GiB reserve. It is a heuristic: pressure is read
     again after each launch, and a launch that raises it to critical ends `pool up`.
     [`MemAvailable`.] `--memory pressure` (opt-in; default `estimate`) skips only this check
     and member cost, for shared hosts where the estimate stays below cost plus reserve while
     the OS reports ample reclaimable memory. Pressure and disk still apply before every
     member, and pressure again after each launch. The report's `memory` field names the mode.
   - **Member cost** (binary units): the largest `phys_footprint` of this pool's running
     members if one has been up at least 60 s, else the default from round 4's single-emulator
     peaks: `ci` 4.8 GiB, `ci-lowram` 3.8 GiB.
   - **Disk:** free bytes on the AVD volume and, if different, on the emulator's temporary volume
     (`$TMPDIR`), each at least 5 GiB plus 1 GiB per member including this one. The 1 GiB per
     member is an experimental allowance for read-only overlays, not a guarantee.

   A fixed `-n <count>` requests that many **additional** members this run. The default
   `-n auto` counts already running members toward a cap of 4. Both stop on admission refusal
   and report the reason. Exit 1 if no member started, any member failed or the run was
   interrupted. Preserve the partial report. Exit 0 when at least one started and the count
   was reached or admission refused further additions.

### pool status / reset / down

- `status`: the AVD's verified instances that pass the read-only proof, with serial, pid,
  uptime, footprint and CPU. No guest writes, no signals.
- `reset <serial>`: require the read-only proof for all instances before stopping the target
  and check again before launching its replacement. Record the target's identity, profile,
  ports and adb transport id. Under the AVD lock: `stop` and wait for full exit; then, within
  30 s, wait until the old adb transport is gone from `host:devices-l` and all three ports
  (console, adb, gRPC) can be bound; then `start --read-only --wait` on the same ports with the
  same profile; require a new verified process, a fresh online transport, guest ready, the
  snapshot-load proof, the applied journal without drift and the exact `leansim_prepared`
  marker for its live package count. Report reset time and, on failure, the phase. Never
  fall back to another port. Stop a replacement that failed verification by its own child
  identity, including when it never registered or booted. Detach only a verified replacement.
- `down`: for each instance that passes the read-only proof, one at a time, rechecking identity
  right before the signal: `stop` and wait for full exit (slice 2). Instances that fail the proof
  (including every writable instance) are listed and left running. Ctrl-C between instances
  keeps the partial report, marks it `interrupted` and exits 1.

## Not in this slice

Leases and ownership records (need host writes), test sharding, the next-generation engine, Linux
CI validation, KSM, `ANDROID_AVD_HOME` relocation, `dev` and `ci-atd` pools.

## Security (SECURITY.md additions)

- Prepare uses `shell:cmd package bg-dexopt-job`. The fixed `shell:cat /proc/uptime` reads a
  diagnostic only.
- The fixed requests `settings get global leansim_prepared`,
  `settings put global leansim_prepared v1:<n>` and `settings delete global leansim_prepared`
  use slice 3's nonce framing and exit-status checks. Only prepare writes a value. Prepare
  clears it before `on`, and `android off` deletes it and checks for `null` before restoring
  packages. No guest text enters a command.
- Cleanup may SIGTERM leansim's own unreaped child before registration. It never selects
  a process to signal by serial alone.
- New host reads: `<avd>/snapshot.trace` and `snapshots/default_boot/{snapshot.pb,ram.bin}`
  metadata (descriptor-safe; `snapshot.trace` contents at most 4 KiB, other files metadata
  only), `sysctl(KERN_PROCARGS2)` for verified current-user qemu pids (argv only, never logged
  or returned), `kern.memorystatus_vm_pressure_level`, `host_statistics64`, `statfs` on the AVD
  and temporary volumes (Linux: `/proc/pressure/memory`, `/proc/meminfo`, `statvfs`).
- An advisory `flock` on the AVD directory descriptor. No new executables, signal kinds,
  sockets or file writes.

## Tests (CI, no emulator)

- Dexopt outcomes: ART finished, cancelled, fatal, legacy `Success`/`Failure`, unknown,
  truncated, deadline.
- Settle: quiet window, restart on violation and on sampling gap, identity change, deadline.
- Save evidence: new, unchanged and missing `default_boot` files.
- Load proof: fresh `load_succeeded`, stale file (same inode and mtime), other content, symlink,
  oversize, missing; uptime never decides.
- Read-only proof: exact read-only argv passes; writable argv, other ports, extra or missing
  flags, unparsable buffer and a pid owned by another user fail.
- `template check`: compatible / stale (each mismatch kind) / unknown / missing.
- Admission: pressure 1/2/4/unknown/denied with both `--pressure` modes, memory estimate math and
  overflow, `--memory pressure` skipping only the estimate, cost default vs observed, separate temporary volume, `-n auto` cap counting running
  members.
- Fake SDK and adb coverage includes marker ordering and invalidation, deadline expiry on a
  silent connection, cleanup before registration, failed replacements, interrupts after detach
  and refusal to launch alongside a possible writer. Also check sequential pool starts, reset
  waiting for transport and port release, down skipping writable instances, missing adb servers
  and unknown engines.

## Acceptance on the Mac mini (a ~30-minute slot)

Prepare `ci` on a fresh API 34 `google_apis` AVD, then `pool up -n 3 --pressure warn`. Targets,
experimental: each member ready in under 6 s with the load proof, and member footprint below run
2's unslimmed 5.4 GB, since slimming is now in the snapshot. Run 10 `reset`s on one member (p95
under 6 s, a marker file written with adb before each reset is gone after), then `down`. Report
total footprint, pressure and swap for 3 members against round 4's `ci` x3 (14,550 MiB peak).

## Source check (2026-12-22)

The first draft was checked against primary sources. Changes that caused: the snapshot-load proof
moved from uptime to `snapshot.trace`; read-only identity is proved from the process's own argv;
`template check` can say `compatible` but not `prepared`; dexopt got a deadline and outcome
parsing; the verification start adds `-no-snapshot-save`; save evidence is required; the
memory estimate no longer double-counts speculative and purgeable pages; pressure `warn` is
opt-in; the disk check covers the temporary volume; reset waits for the old transport and ports;
the next-gen engine is detected by binary, not by API 37. Confirmed as written: `cmd package
bg-dexopt-job` exists on API 34-37 and shell may run it; `kern.memorystatus_vm_pressure_level` and
`host_statistics64` are readable unprivileged on macOS, and libc 0.2.192 binds
`host_statistics64`, `vm_statistics64`, `HOST_VM_INFO64` and `sysctlbyname`; a writable
`-no-snapshot-load` start still saves Quick Boot on SIGTERM.
