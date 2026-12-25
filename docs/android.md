# Android emulators

| Command | Purpose |
| --- | --- |
| `android list`, `android doctor`, `android measure <serial\|avd>` | List AVDs, diagnose configuration or measure a verified emulator. |
| `android profiles`, `android start <avd> --profile <name>` | Inspect profiles or launch an AVD. Add `--wait` to wait for readiness and `--read-only` to discard changes. |
| `android stop <serial\|avd>` | Send SIGTERM to one verified emulator and wait up to 30 seconds by default. |
| `android categories` | List default and opt-in package groups without a device. |
| `android on <serial\|avd>` | Disable selected system packages for user 0. Skip groups with `--except <category,...>` or packages with `--keep <package,...>`. |
| `android status <serial\|avd>` | Show the guest journal, effective package states, user overrides and drift from the default catalog. |
| `android off <serial\|avd>` | Restore original overrides or recover an interrupted change. |
| `android template prepare <avd> --profile ci` | Slim a stopped AVD, settle, save Quick Boot and verify the saved state. Accepts the same package options as `on`. |
| `android template check <avd> --profile ci` | Check hardware compatibility offline. A compatible snapshot may still be unslimmed. |
| `android pool up <avd> --profile ci [-n auto]` | Add read-only members one at a time. Auto stops at four total. Use `--pressure warn` to allow warning pressure, `--memory pressure` to skip the memory estimate. |
| `android pool status <avd>`, `android pool reset <serial>`, `android pool down <avd>` | Inspect members, replace one on the same ports or stop verified members. |

Android commands support `--json`. To slim a running emulator, start with `leansim android categories` and keep any apps your tests need. For example, `leansim android on emulator-5554 --except telephony --keep com.google.android.apps.maps` leaves the telephony group and Maps alone. Run `leansim android off emulator-5554` to undo the changes. Launching an AVD alone does not disable packages.

**`--include aggressive` disables Chrome and the Play Store.** Custom Tabs, browser intents and Play-backed GMS APIs stop working. This option also disables emulator multi-display and the Health Connect controller. All categories leave Setup Wizard and Partner Setup alone.

`android on`, `off` and `status` require an existing loopback adb server. Run one operation at a time per emulator. The restore journal lives in guest settings, so restoring a snapshot rewinds it and ending a read-only session discards its changes. The package catalog comes from [Krunal Bhalala’s avdslim](https://github.com/kdbhalala/avdslim) under the [MIT license](../NOTICE).

> [!WARNING]
> `android template prepare` starts your AVD writable, turns off packages in it and saves over its Quick Boot state. Use an AVD you made for tests.

Template preparation, pool startup and reset require a running loopback adb server.
`start --wait` also needs one to see when Android is ready.
For `ci-lowram`, add `--experimental` to start, prepare and pool up. A manually
launched emulator with identical read-only arguments also counts as a pool member.

Preparation refuses an AVD that is already running and leaves that emulator
alone. If preparation fails later, look at `android list`. If it left its own
emulator running, with the serial and PID from the error message, run
`android off <serial>` and, once that succeeds, `android stop <serial>`. Then
prepare again. If that reports an interrupted slim, start the AVD with
`android start <avd> --profile ci --wait`, run the same two commands and prepare
once more.
