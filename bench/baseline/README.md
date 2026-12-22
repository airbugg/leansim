# Baseline: simslim v0.18.0 on a Mac mini, 2026-12-21

Mac mini M4 (10 cores, 16 GB), macOS 27.0, Xcode 27.2, iOS 27.2, iPhone 17. simslim was built from source at 2af7893.
Full machine details are in `raw/machine.txt`, and the host state for each case is in `raw/conditions.tsv`.

**Do not use these timings for the 2x claim.** Other sessions were building code and running simulators and an
Android emulator. The 1-minute load ranged from 6 to 169 on 10 cores, and memory pressure was at "warn" for most cases.
`off`, `on-noop` and `on-no-reboot` vary too much to compare. The final comparison runs simslim and leansim back to back.

The memory result is less affected by load: after 60 s of settling, a slim simulator had 75 processes and 661 MiB,
against 213 processes and 2,009 MiB stock (one sample each).

| case | runs | mean | stdev | min | max | sims booted on host | 1-min load |
|---|---|---|---|---|---|---|---|
| profiles | 10 | 35.3 ms | 19.9 ms | 17.2 ms | 71.5 ms | 3 | 45.19 |
| ref-simctl-list | 10 | 432.5 ms | 169.4 ms | 221.0 ms | 727.4 ms | 2 | 45.19 |
| on-first-boot | 1 | 28.31 s | - | 28.31 s | 28.31 s | 1 | 5.94 |
| on-cold | 3 | 4.06 s | 736.9 ms | 3.21 s | 4.54 s | 2 | 6.62 |
| on-noop | 5 | 1.48 s | 1.03 s | 764.9 ms | 3.25 s | 2 | 52.39 |
| on-no-reboot | 3 | 44.56 s | 8.43 s | 37.76 s | 54.00 s | 2 | 169.29 |
| enable-icloud | 5 | 2.78 s | 153.8 ms | 2.62 s | 2.96 s | 2 | 54.60 |
| disable-icloud | 5 | 3.25 s | 209.4 ms | 3.00 s | 3.49 s | 2 | 33.04 |
| off | 3 | 17.27 s | 12.78 s | 6.78 s | 31.50 s | 2 | 22.74 |
| list-1 | 10 | 1.53 s | 122.4 ms | 1.40 s | 1.83 s | 3 | 86.94 |
| status-1 | 10 | 433.4 ms | 27.5 ms | 399.2 ms | 479.9 ms | 3 | 63.78 |
| measure-1 | 10 | 676.5 ms | 45.1 ms | 630.1 ms | 790.1 ms | 3 | 58.83 |
| top-1 | 10 | 1.57 s | 319.7 ms | 1.36 s | 2.45 s | 3 | 54.44 |
| list-4 | 10 | 2.33 s | 233.7 ms | 2.14 s | 2.87 s | 5 | 31.65 |
| status-4 | 10 | 395.7 ms | 27.3 ms | 380.1 ms | 471.0 ms | 5 | 24.61 |
| measure-4 | 10 | 652.1 ms | 10.0 ms | 637.0 ms | 666.2 ms | 5 | 22.80 |
| top-4 | 10 | 1.67 s | 101.0 ms | 1.53 s | 1.83 s | 5 | 19.60 |

| memory after settling | processes | footprint |
|---|---|---|
|  stock | 213 | 2009 MiB |
|  slim | 75 | 661 MiB |
