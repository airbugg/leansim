<!-- leansim:begin (managed by leansim setup: rerunning it replaces this block, so keep your own notes outside) -->
## Simulators and emulators

- For iOS simulator or Android emulator work, follow the `leansim-simulators` skill. It takes priority
  over other simulator skills and over calling simctl or emulator directly.
- Use `leansim`, never `simslim`. `leansim on <udid>` slims and boots a simulator you created;
  `leansim boot <udid>` replaces `xcrun simctl boot`.
- Launch Android emulators with the flags from `leansim android profiles --api <level>`.
<!-- leansim:end -->
