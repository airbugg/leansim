# Android slice 3: guest slimming (`on` / `off` / `status`)

Status: spec for implementation. Follows [android.md](android.md) step 2 and
[android-launch.md](android-launch.md). Round 1 measured this lever alone at about 25% less
host footprint (5.3 -> 4.0 GB) and 33% less dirty memory on API 34 `google_apis`; with the
low-RAM launch flags, 1.7x. It is SimSlim's model ported to Android packages.

## Commands

```
leansim android on <serial|avd> [--except <category,...>] [--include aggressive]
                    [--keep <package,...>] [--json]
leansim android off <serial|avd> [--json]
leansim android status <serial|avd> [--json]
leansim android categories [--json]          # catalog, no device needed
```

`<serial|avd>` must resolve to exactly one verified running emulator (existing `running()`).
Physical devices are impossible by construction: only instances that pass discovery's qemu,
registration and loopback-listener checks are reachable.

## Catalog (compiled in, like the Apple label catalog)

The default categories are assistant, ai-wellbeing, media-apps, telephony,
accessibility-speech, printing, telemetry-screensavers and ads-sandbox. Package names come
from avdslim's MIT list (credit in the source and `NOTICE`).

`--include aggressive` adds Chrome (`com.android.chrome`), the Play Store
(`com.android.vending`), `com.android.emulator.multidisplay` and
`com.google.android.healthconnect.controller`. The `categories` command warns that disabling
Chrome and the Play Store stops Custom Tabs, browser intents and Play-backed GMS APIs from
working. JSON includes this warning on the `aggressive` category.

No category includes `com.google.android.setupwizard`, `com.android.setupwizard` or
`com.google.android.partnersetup`. This slice leaves `device_provisioned` and
`user_setup_complete` alone.

### Protected packages

No category may contain a protected name. The following prefixes protect all names beginning
with the literal prefix, including the prefix itself.

- `com.android.providers.`, `com.google.android.providers.`, `com.google.android.inputmethod.`
- `com.google.android.trichromelibrary`, `com.google.android.webview`
- `com.android.networkstack`, `com.google.android.networkstack`

The following exact names are also protected.

- `android`, `com.android.systemui`, `com.android.launcher`, `com.android.launcher2`,
  `com.android.launcher3`, `com.google.android.apps.nexuslauncher`, `com.android.shell`,
  `com.android.settings`, `com.android.inputmethod.latin`, `com.android.inputdevices`
- `com.google.android.gms`, `com.google.android.gsf`, `com.android.webview`,
  `com.android.phone`, `com.android.server.telecom`, `com.android.location.fused`
- `com.google.android.bluetooth` and `com.android.bluetooth` (Android 16+ boot loop),
  `com.android.connectivity.resources`, `com.google.android.connectivity.resources`,
  `com.android.wifi.resources`, `com.google.android.wifi.resources`, `com.android.proxyhandler`
- `com.android.packageinstaller`, `com.google.android.packageinstaller`,
  `com.android.permissioncontroller`, `com.google.android.permissioncontroller`,
  `com.android.keychain`, `com.android.certinstaller`
- `com.android.ext.services`, `com.google.android.ext.services`, `com.android.ext.shared`,
  `com.google.android.ext.shared`, `com.android.modulemetadata`, `com.google.android.modulemetadata`
- `com.android.intentresolver`, `com.android.externalstorage`, `com.android.documentsui`,
  `com.google.android.documentsui`, `com.android.photopicker`, `com.google.android.photopicker`,
  `com.android.localtransport`, `com.android.fallback`
- `com.android.sdksandbox`, `com.google.android.sdksandbox`. PackageManagerService requires
  exactly one SDK sandbox (`getRequiredSdkSandboxPackageName()` on API 34–37).
  `ads-sandbox` lists AdServices targets only.

Every name belongs to at most one category and matches
`^[A-Za-z][A-Za-z0-9_]*(\.[A-Za-z][A-Za-z0-9_]*)+$` (the list includes
`com.android.DeviceAsWebcam`). The request builder rechecks this syntax, catalog membership
and protected-set exclusion for each name, including names read back from the journal.

## How a change is made (no root, no host file writes)

Checked against AOSP `PackageManagerShellCommand`, `SettingsService`/`SettingsState` and adbd's
`shell_service` on API 34-37, and against avdslim v1.0.18, which hit the same failure modes.

**Requests.** All guest access goes through the already-running adb server, never starting one.
A plain `shell:` request returns merged stdout/stderr without an exit status. Guest text
can include newlines supplied by an APK, for example in a `versionName`. Each request gets a
fresh 16-hex-digit nonce from eight OS random bytes (`arc4random_buf` on macOS, `getrandom`
on Linux). Each command saves its own status before printing a separator and marker.

```
pm list packages -s -d --user 0; s=$?; echo; echo __LS_<nonce>_D:$s
```

The parser removes exactly the separator newline, preserving any newline from the command.
It requires one complete marker line per command with the request's nonce, expected tag and
decimal exit status. A missing, duplicate, unexpected, out-of-order, malformed or mid-line
marker, or any bytes after the last marker, invalidates the entire batch. Reads, journal
updates and the flush require all statuses to be zero and all bodies to parse. For changes,
invalid framing marks every package in that batch failed. With valid framing, only the
commands with nonzero status or an unexpected reply fail. In both cases leansim still
flushes and reads live overrides to determine which changes took effect.

Requests use fixed templates, validated catalog names and generated markers. Each request
fits in 65535 bytes including `shell:` (the smart socket's four-hex-digit length).

**Package state.** Read both `pm list packages -s -d --user 0` and
`pm list packages -s -e --user 0` as disjoint lists of `package:<name>` lines. Only system
packages in these lists are eligible for dumps or changes. A user-installed APK reusing an
absent catalog name is skipped. Each `dumpsys package <pkg>` command has its own marker.
In the active `Packages:` section, select the `  Package [<name>] (` block and require one
`    User 0: ` record with exactly four leading spaces, a space after the colon and
`installed=true`. Reject an unexpected unindented line or another package header before
that record. Ignore hidden system copies. The user-0 enabled override is 0 (default),
1 (enabled), 2 (disabled), 3 (disabled-user) or 4 (disabled-until-used).

**Journal in the guest.** `settings global leansim_slim`, value
`v2:<state>:<pkg>=<original override>,...` with `<state>` one of `applying`, `applied`,
`restoring`. It records each planned change and its original override (0 or 1) before
the change, then keeps only confirmed disables or unresolved restores. The journal travels
with the device state. A `-read-only` emulator discards its changes on exit and a snapshot
restore rewinds them. This slice writes no host files. An unset key reads as exactly `null`.
Every put is verified by an exact read-back, every delete by reading `null` again. The value
is at most 32768 ASCII bytes (SettingsState's limit since 14 QPR3). A larger plan is refused
before any change. A journal that fails validation blocks `on`, `off` and `status`.
This includes older journals naming packages that have since left the catalog.

Run only one operation at a time per guest. Immediately before each put or delete, re-read
the setting. Require the exact value read during planning for the first write, then the
exact value this run last wrote. On mismatch, leave the setting untouched and report
`another leansim run changed leansim_slim`. Guest settings offer no strict mutual exclusion.
Another writer can still intervene between the read and write. Any guest principal with
global settings write access can forge or erase the journal.

**`on`**
1. Read state and the journal. Refuse if the journal is `applying` or `restoring`.
   Use `off` to recover an interrupted run.
2. Select the default categories plus `aggressive` only when requested, minus `--except`
   categories and `--keep` packages. Change only installed system packages that are
   effectively enabled with override 0 or 1. Preserve the first original override for
   packages already in the journal.
3. If there are no package changes, prune entries for packages now absent or whose live
   override is no longer 3. Save the pruned `applied` journal, deleting it if empty.
   Skip the write if no entries were pruned. Return without the package flush.
4. Otherwise put the merged journal with state `applying`, read it back and abort on mismatch.
5. Run `pm disable-user --user 0 <p>` per package. Expect
   `Package <p> new state: disabled-user` and report failures as described above.
6. Package restrictions are written to disk about 10 s later
   (`scheduleWritePackageRestrictions`). Run `sleep 11` followed by
   `pm wait-for-background-handler --timeout 30000` and require `Success`.
7. Verify each override is now 3. Keep only entries with that live override in the
   `applied` journal, deleting the journal if empty. Report packages still enabled that
   should be disabled.

**`off`** (also recovers an interrupted `on` or `off`)
1. Read the journal and each journaled package's live override. Put state `restoring`.
2. Restore only packages whose live override is still 3: original 0 with
   `pm default-state --user 0 <p>` (prints `Package <p> new state: default`), original 1 with
   `pm enable --user 0 <p>` (prints `... new state: enabled`). A package the user changed since
   is left as the user set it and its entry is released. (A user setting disabled-user on a
   journaled package themselves cannot be told apart from leansim's change.)
3. Flush as in `on` step 6, re-read the overrides, and keep any entry whose override is not the
   original. Delete the journal only when every entry is resolved, and verify the delete;
   otherwise put the remaining entries back with state `restoring` and exit 1.

`on` and `off` end with `sleep 3; sync`, even when they had nothing to change, because an
earlier run may have failed at this point. Android writes settings to disk some time after a
change, so an emulator stopped at once could cold boot with the old journal, and
`template prepare` would refuse it as interrupted. In our tests waiting 3 s was not always
enough and waiting 3 s plus `sync` was. If this step fails, the command fails and says that
the journal may not be on disk yet. Running the same command again repeats it, but only after
checking that the AVD, serial and pid in the message still belong together: the serial may
have gone to another emulator.

`status` reports journal state and contents, installed catalog system packages with their
effective states and user overrides, and drift (journaled but re-enabled or selected by
default but enabled).

## Settings (deliberately not in this slice)

avdslim also sets `background_process_limit`, `activity_manager_constants` (`max_cached_processes=4`), `auto_sync` and
bluetooth. They change app behavior under test, and restoring "was unset" exactly needs the
journal to carry prior values. Slice 3 measures packages alone on the Mac mini first; settings
come later only if the numbers justify them.

## Safety rules

- New guest requests (SECURITY.md table), all fixed, framed templates over validated catalog
  names: `pm list packages -s -d|-e --user 0`, `dumpsys package <p>`, `pm disable-user --user 0
  <p>`, `pm default-state --user 0 <p>`, `pm enable --user 0 <p>`, `sleep 11; pm
  wait-for-background-handler --timeout 30000`, `sleep 3; sync`, and `settings get|put|delete global
  leansim_slim`. No `am`, `cmd appops`, `device_config`, `setprop`, `su`, root, or arbitrary
  shell.
- Bounded: whole operation under one deadline (default 90 s, it includes the 11 s flush
  wait); guest output capped (existing 4 MiB cap).
- Every request re-checks that the instance is still the verified one (existing
  `current()` closure), between reading and applying.
- No host file writes, so no change to the `fs_writes` rule.

## Tests (no emulator, CI on macOS)

- Catalog invariants: no protected package in any category; regex; no package in two
  categories; `aggressive` excluded by default; credit to avdslim present.
- Planner: except/keep/include; already-disabled packages left out; not-installed skipped.
- Request text: golden strings for read, apply, flush and off; every command framed; a name
  that fails the regex, is not in the catalog or is protected can't be turned into a request
  (even if injected into the catalog or the journal in a test); requests over 65535 bytes are
  refused.
- Framing covers nonce changes between requests, forged markers in `dumpsys`, missing and
  misordered markers, duplicates, mid-line markers, truncation and trailing bytes.
  A malformed change batch fails as a unit while verification reads the real overrides.
- Journal: parse/merge/versioning, original overrides kept across repeated `on`, size limit;
  malformed journals block changes. Concurrent edits block final puts and deletes. A no-change
  `on` prunes stale entries and skips the write for an unchanged journal.
- End to end against the fake adb server: `on` then `status` then `off` restores exactly
  (override 0 and 1 both), a user-disabled package survives both, a package the user
  re-enabled after `on` is left alone by `off`, an `on` interrupted after the write-ahead is
  recovered by `off`, and a failed restore keeps its journal entry.

## Acceptance on the Mac mini

API 34 `google_apis` with `start --profile ci`: `on`, settle 120 s, `measure`; expect footprint
and dirty memory to drop by roughly round 1's 25%/33%. Then `off` and confirm `pm list packages
-s -d --user 0` matches the pre-`on` set and every touched package's user-0 override matches its
original. Cold-boot the AVD once slimmed and confirm it boots and `pm` answers. Run the Now in Android suite slimmed: all tests pass.
