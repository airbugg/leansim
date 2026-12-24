# Pools of three simulators, 24 December 2026

How long `leansim pool up -n 3` took until all three copies were ready, and `leansim pool down` to delete them.

Mac mini M4 with 16 GB, macOS 27.4 beta, Xcode 27.2, iPhone 17 simulators with iOS 27.2. The original was already slim. Other work was running on the Mac in every round, so these are everyday times, not a controlled comparison. Part of the load at the start of a round comes from the round before it.

| Build | Round | Three ready after | Deleted in | Load at the start | Complete |
| --- | --: | --: | --: | --: | --- |
| A | 1 | 44.1 s | 11.5 s | 2.0 | yes |
| A | 2 | 30.7 s | 11.0 s | 55.3 | yes |
| A | 3 | 30.2 s | 11.7 s | 72.2 | yes |
| A | 4 | | 7.8 s | 96.5 | no: stopped with two ready, because macOS reported short memory |
| A | 5 | 32.6 s | 11.2 s | 5.2 | yes |
| A | 6 | 28.0 s | 11.3 s | 66.8 | yes |
| A | 7 | 31.4 s | 11.2 s | 86.1 | yes |
| A | 8 | 24.8 s | 11.4 s | 87.4 | yes |
| A | 9 | 28.7 s | 11.5 s | 93.0 | yes |
| A | 10 | 28.6 s | 11.3 s | 99.0 | yes |
| B | 1 | 30.5 s | 11.7 s | 12.7 | yes |
| B | 2 | 29.3 s | 11.9 s | 77.7 | yes |
| B | 3 | 44.6 s | 12.0 s | 90.2 | yes |
| B | 4 | 35.8 s | not timed | 5.9 | yes |
| B | 5 | 29.1 s | not timed | 10.5 | yes |
| B | 6 | 47.7 s | not timed | 16.4 | yes |
| B | 7 | 33.6 s | not timed | 12.9 | yes |
| B | 8 | 48.7 s | not timed | 33.1 | yes |

B is A plus one change: leansim tries again when macOS briefly refuses to start a simulator. No start was refused in these rounds. The 17 complete rounds took 24.8 to 48.7 seconds, with a median of 30.7 seconds. In rounds 4 to 8 of B, a test suite ran on the copies afterwards.
