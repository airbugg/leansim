# Faster builds with `leansim build`

Xcode can keep compiler results and reuse them, but by default each build folder has its own cache, so a new one starts empty. `leansim build` gives all your simulator builds one shared cache. We have not measured the gain yet.

What a build can reuse depends on Xcode:

| | C and Objective-C files | Swift files |
| --- | --- | --- |
| Xcode 26 to 27.1 | From any build folder | Only if the build folder (DerivedData) has the same path as before, for example after you empty it. A new path compiles all Swift files again. |
| Xcode 27.2 or later | From any build folder | From any build folder |

Both rows are for the same checkout. For checkouts in different folders, see `--worktrees`. Swift packages that Xcode downloads into DerivedData get a new source path with each new build folder, so they are like a different checkout.

Put it in front of the command you already use. It needs Xcode 26 or later, which leansim does not check. Your project is not edited:

```sh
leansim build -- npx detox build -c ios.sim.debug
leansim build --test-build -- xcodebuild build-for-testing -scheme App -destination "id=<udid>"
```

| Option | What it does |
| --- | --- |
| `--test-build` | Skips work that simulator tests don't need: dSYM files, the index and other architectures. Xcode builds one architecture only if the destination is one simulator, such as `id=<udid>`. With `generic/platform=iOS Simulator` it still builds all of them. Don't use it for an XCFramework or anything else you distribute, or if you upload dSYM files from that build. |
| `--worktrees` | Lets checkouts in different folders share more results. Needs Xcode 27.2 or later. Breakpoints may not work in that build, so use it for tests, not for debugging. `#filePath` and `__FILE__` may not be the real path either, which snapshot tests can depend on. |
| `--cache-limit 20G`, `--cache-dir <path>` | Change the size limit or the folder. The default folder is `~/Library/Caches/leansim/build/CompilationCache.noindex`. You can delete it whenever no build is running. |
| `--print-env` | Prints the settings for CI: `settings="$(leansim build --print-env)" \|\| exit 1`, then `eval "$settings"`. With both in one line, the shell would hide a failure. |

- **Device builds stay as they are.** The settings apply only to simulator SDKs, so device builds and archives ignore them. Every simulator build uses them, including the simulator part of an XCFramework. leansim also refuses `xcodebuild archive` and `-exportArchive`. It can't see an archive step inside a script, `fastlane` or `sh -c "…"`, but the simulator limit still holds there.
- Linking, asset catalogs and script phases are not cached, so expect little from it after a small edit.
- If `XCODE_XCCONFIG_FILE` is already set, leansim includes that file and adds its own settings after it. The path must be absolute. If the file comes from an earlier `--print-env`, only the options of the new command count.
- Turn off React Native's `USE_CCACHE=1` to use this. Its wrapper stops Xcode from caching C and C++ files.
