# leansim commands

Start with `leansim list` to find the exact simulator UDID. Use `leansim profiles` to review the services and the effects of disabling them. Run `leansim help` or `leansim <command> --help` for arguments and options.

| Command | Purpose |
| --- | --- |
| `help` | Show commands and options. |
| `list` | List available simulators and their slim status. |
| `profiles [id]` | Show categories or the services in one category. |
| `profile [path]` | Build a JSON profile interactively. |
| `on <udid>` | Apply a profile and reboot. Use `--no-reboot` for the current session. |
| `off <udid>` | Restore managed services and reboot. |
| `enable <udid> <ids>`, `disable <udid> <ids>` | Change categories or labels on a booted simulator. Use `--save` to update a profile. |
| `watch` | Slim simulators as they start, until you press Ctrl-C. It installs nothing and runs only while you keep it open. |
| `status <udid>` | Report the state of a booted simulator. Add `--dropped` for disabled services. |
| `verify <udid>` | Check the live overrides against a profile. |
| `doctor <udid>` | Check that required features still have their services. |
| `measure <udid>`, `top [udid]` | Measure memory or monitor CPU, memory and processes. |
| `size <udid>` | Report allocated disk space. |
| `disk-categories`, `disk-plan <udid>` | Review cleanup categories and measure reclaimable space. |
| `disk-clean <udid>` | Permanently delete selected data with `--categories` and `--confirm`. |
| `restore [<udid>...]` | Make simulators slim again after a macOS update. Boots none. |
| `pool up <udid> --name <name> -n <count>` | Make slim copies of a shut-down simulator and boot them. Run it again to change the count. |
| `pool status <name>`, `pool reset <name> [udid]`, `pool down <name>` | Show the copies, replace them with fresh ones, or delete them. |
| `pool args <name> --for detox\|xcodebuild` | Print what to pass to the test runner. See [Pools](pools.md). |
| `queue run`, `queue submit`, `queue status`, `queue cancel`, `queue first` | Run a job when the Mac has room for it, and see what waits. See [the queue](design/queue.md). |
| `queue acquire`, `queue renew`, `queue grow`, `queue release` | Hold places in the queue for work that no single command runs. |
| `build -- <command>` | Run a build command with one shared Xcode cache. See [Faster builds](builds.md). |
| `android …` | List, measure, start and slim Android emulators, or run several. See [Android emulators](android.md). |
| `clone <udid> <name>`, `repair-clone <source-udid> <clone-udid>` | Clone a simulator or repair references to the source in an existing clone. |
| `rename <udid> <name>` | Rename a simulator. |
| `boot <udid>`, `shutdown <udid>` | Boot or shut down one simulator. |
| `erase <udid>`, `delete <udid>` | Erase apps, data and settings or delete the simulator itself. |
| `version` | Print the compatibility version, build version and Git commit. |

## Differences from simslim

- leansim has no `auto` mode, which injected a library into simulator services, and contains none of its code. `status` reports existing `simslim auto` setups. Use `leansim on <udid>` to convert one to ordinary slimming or `leansim off <udid>` to restore stock. Watch skips these devices.
- **Without `--only-set`, watch also slims simulators in the default and Xcode testing sets.** Like simslim, `--set` adds a set. The leansim option `--only-set` restricts commands to existing sets you name. For example, `leansim list --only-set /path/to/pool` lists only the simulators in that pool. Repeat the option or use commas. Name `default` or `testing` to include those sets. Empty values and combining the two options are errors.
- `disk-clean --confirm=` is rejected. Review `disk-plan` before passing `--confirm`. Cleanup cannot be undone.
- The first line of `leansim version` stays `leansim 0.18.0` for scripts that read the simslim compatibility version. The second line gives the leansim workspace version and commit. A modified checkout adds `-dirty`. A source archive without Git metadata reports `unknown`.

See [SECURITY.md](../SECURITY.md) for device selection, process inspection, file changes and cleanup safeguards.
