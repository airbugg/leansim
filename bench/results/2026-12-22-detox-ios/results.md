# Detox on iOS: regular against slim, 22 December 2026

A small React Native app (React Native 0.88.2, Detox 20.51.4, Jest 29.7.0) with 36 end-to-end tests in 12 files, run on
fresh iPhone 17 simulators. Mac mini M4 (10 cores, 16 GB), macOS 27.0, Xcode 27.2, iOS 27.2, leansim commit 783f629.

"Workers" is how many simulators Detox used at the same time. "Regular" is a simulator as Xcode creates it, and "slim" is
the same kind of simulator after `leansim on`.

| Workers | | Regular | Slim | Difference between pairs |
| --: | --- | --: | --: | --- |
| 1 | Test run | 377 s | 360 s | 4.8% shorter (4 pairs) |
| 2 | Test run | 265 s | 210 s | 20.7% shorter (3 pairs) |
| 1 | Peak simulator memory | 3,405 MiB | 916 MiB | 73% less |
| 2 | Peak simulator memory | 6,435 MiB | 1,828 MiB | 72% less |

## How to read this

- A test run is timed from simulator boot until Detox exits. Figures are medians of 4 timed runs for each cell, with the
  order rotated and one warm-up pair left out. One regular run with 2 workers failed a test and is left out too, so that
  cell has 3 runs.
- Creating and slimming the simulators beforehand is not in the time. With it, the savings are about 3.8% and 13.4%.
- The tests themselves took almost the same time (0.9% and 4.6% less). The rest was saved in launches, boots and waits.
- Two regular simulators pushed the Mac into swap. Two slim ones did not. The memory sampler slowed down while the Mac
  swapped, so the regular peaks may be too low.
- One failed run in four is too few to say anything about reliability.
- No interference from other programs was detected, but averages over a whole run can miss short bursts.
- This is one app on one Mac. We have not tested whether it carries over to yours.

## Every run

| Workers | Simulator | Run | Test run (s) | Preparation (s) | Peak memory (MiB) | Tests passed |
| --: | --- | --- | --: | --: | --: | --- |
| 1 | stock | warm-up | 381.6 | 56.4 | 3,233 | 36 of 36 |
| 1 | slim | warm-up | 356.9 | 56.2 | 907 | 36 of 36 |
| 1 | stock | 1 | 376.7 | 53.1 | 3,153 | 36 of 36 |
| 1 | slim | 1 | 359.5 | 55.1 | 921 | 36 of 36 |
| 1 | slim | 2 | 356.5 | 53.9 | 910 | 36 of 36 |
| 1 | stock | 2 | 377.1 | 57.2 | 3,757 | 36 of 36 |
| 1 | stock | 3 | 379.1 | 56.2 | 3,586 | 36 of 36 |
| 1 | slim | 3 | 359.9 | 60.0 | 903 | 36 of 36 |
| 1 | slim | 4 | 360.0 | 50.0 | 934 | 36 of 36 |
| 1 | stock | 4 | 374.7 | 52.4 | 3,224 | 36 of 36 |
| 2 | stock | warm-up | 287.2 | 118.5 | 6,152 | 36 of 36 |
| 2 | slim | warm-up | 226.2 | 131.3 | 1,854 | 36 of 36 |
| 2 | stock | 1 | 254.7 | 125.8 | 6,213 | 36 of 36 |
| 2 | slim | 1 | 213.0 | 120.7 | 1,842 | 36 of 36 |
| 2 | slim | 2 | 210.4 | 108.5 | 1,818 | 36 of 36 |
| 2 | stock | 2 | 265.4 | 108.6 | 6,435 | 36 of 36 |
| 2 | stock | 3 | 290.1 | 120.1 | 6,074 | 35 of 36 |
| 2 | slim | 3 | 209.0 | 103.9 | 1,828 | 36 of 36 |
| 2 | slim | 4 | 209.9 | 125.6 | 1,828 | 36 of 36 |
| 2 | stock | 4 | 266.3 | 121.3 | 7,414 | 36 of 36 |

[runs.jsonl](runs.jsonl) has the same runs with more fields. The app and the script that ran it are not in this repository yet.
