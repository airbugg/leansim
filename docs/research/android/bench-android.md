# Android emulator benchmark on a Mac mini

Measured 2026-12-21 on a Mac mini (Apple M4, 10 cores, 16 GB, macOS 27.0), emulator 37.3.10 (classic engine), AVD `leansim_bench`: Pixel 8, API 34 `google_apis` arm64, 4 cores. avdslim 1.0.18 (commit 38319c5) built from source.

## Results

Medians. Memory is per emulator, in MB, 120 s after boot.

| Setup | Runs | Ready (s) | phys_footprint | Dirty | Guest used | Guest processes | Idle CPU (cores) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Stock (software GPU) | 3 | 37.1 | 5339 | 2785 | 1304 | 337 | 0.20 |
| Stock + `-gpu host` | 2 | 36.2 | 5147 | 2604 | 1290 | 334 | 0.15 |
| Stock flags, after `avdslim on` | 3 | 38.9 | 3993 | 1875 | 1069 | 307 | 0.22 |
| `avdslim on` + avdslim launch flags | 2 | 31.9 | 3150 | 1626 | 872 | 311 | 0.21 |
| Named snapshot, 1 copy | 3 | 3.9 | 3599 | 2459 | 974 | 304 | 0.09 |
| Default snapshot, 1 copy | 3 | 6.4 | 3233 | 2364 | 838 | 310 | 0.27 |

Three `-read-only -no-snapshot-save` copies running together:

| Snapshot | phys_footprint of each | Sum | Dirty of each | Shares memory? |
| --- | --- | --- | --- | --- |
| Named (`-snapshot avdslim_clean`) | 3634, 3642, 3689 | 10965 | 2504, 2501, 2510 | No |
| Default Quick Boot (`default_boot`) | 3363, 3347, 3331 | 10041 | 2409, 2369, 2365 | No |
| Default, forced with `-feature QuickbootFileBacked` | not measured: a single copy never came online | | | Unusable |

## What this shows

- **Copies do not share memory by default, with either snapshot type.** Each costs about the same as one alone. Both snapshots are saved as `ram.bin`, which is loaded into private memory.
- **Forcing sharing on does not work here.** It saves a `ram.img` and macOS maps it copy-on-write, but the restored guest hung with adb offline in 2 of 2 tries (400 s and 90 s), using about 3 CPU cores. Both tries used one prepared snapshot. Three copies were not attempted.
- **`avdslim on` alone lowered host memory** by about 25% (footprint) and 33% (dirty) after a reboot.
- **`avdslim on` plus its launch flags gives about 1.7x** less memory than stock. Those flags include `-lowram -memory 1536`, below the 2560 MB floor.
- **Snapshot restore takes about 4-6 s** (medians; single runs 3.9-9.1 s) to a responding package manager, against 17-60 s for a stock cold boot. A restored emulator has more dirty memory than a cold-booted one with the same flags.
- **Switching stock to `-gpu host` changed idle memory by only about 4%.** Stock did pick software rendering (Lavapipe and SwiftShader). Under rendering load it matters a lot: see [Round 2](#round-2-ci-profile-pool-reset-and-load).

## Reading the memory numbers

`phys_footprint` is higher than the dirty total in the same `footprint` report by about 2,550 MB on stock (guest RAM 2,560 MB) and about 1,525 MB on the low-RAM setup (1,536 MB). It looks as if guest RAM is counted twice. That is an inference, not confirmed. Both columns are shown, and both give a similar ratio between stock and slim.

## Limits

- The Mac was busy with other work: 5.6-9.2 GB of swap in use and load averages from 7 to over 800. Boot times and CPU are noisy; memory was steadier between repeats.
- Setups ran in a fixed order, headless, with nothing installed in the guest. No tests, scrolling or app installs.
- Not tested in this round: leansim's own profile (see [Round 2](#round-2-ci-profile-pool-reset-and-load)), ATD images, API 35-37, the next-generation engine, Linux.

## Every run

| Run | Port | Boot (s) | Ready (s) | phys_footprint | Dirty | RSS | CPU | Processes | Guest used / total |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| first | 5560 | 42.0 | 42.1 | 5709 |  | 1961 | 0.09 | 335 | 1373 / 2478 |
| stock1 | 5560 | 59.7 | 60.0 | 5158 | 2604 | 1495 | 0.15 | 337 | 1304 / 2478 |
| stock2 | 5560 | 37.0 | 37.1 | 5379 | 2826 | 1559 | 0.22 | 337 | 1377 / 2478 |
| stock3 | 5560 | 17.2 | 17.3 | 5339 | 2785 | 1558 | 0.2 | 339 | 1298 / 2478 |
| stockhost1 | 5560 | 23.2 | 23.2 | 5186 | 2643 | 1657 | 0.19 | 338 | 1298 / 2478 |
| stockhost2 | 5560 | 47.5 | 49.2 | 5108 | 2564 | 1436 | 0.11 | 331 | 1281 / 2478 |
| slim1 | 5560 | 38.8 | 38.9 | 4457 | 2163 | 831 | 0.14 | 315 | 1074 / 2478 |
| slim2 | 5560 | 31.8 | 32.9 | 3993 | 1875 | 850 | 0.22 | 307 | 1069 / 2478 |
| slim3 | 5560 | 40.3 | 41.7 | 3962 | 1849 | 848 | 0.25 | 305 | 1065 / 2478 |
| slimlow1 | 5560 | 12.5 | 12.6 | 3148 | 1630 | 727 | 0.13 | 312 | 827 / 1475 |
| slimlow2 | 5560 | 50.6 | 51.1 | 3152 | 1621 | 639 | 0.29 | 310 | 917 / 1475 |
| named1-1 | 5560 | 3.8 | 3.9 | 3593 | 2456 | 583 | 0.09 | 304 | 1056 / 1475 |
| named1-2 | 5560 | 8.9 | 9.1 | 3599 | 2459 | 812 | 0.09 | 304 | 961 / 1475 |
| named1-3 | 5560 | 3.8 | 3.9 | 3656 | 2521 | 754 | 0.09 | 304 | 974 / 1475 |
| named3 | 5560 | 3.7 | 3.8 | 3634 | 2504 | 793 | 0.14 | 304 | 963 / 1475 |
| named3 | 5562 | 5.2 | 5.3 | 3642 | 2501 | 683 | 0.25 | 304 | 977 / 1475 |
| named3 | 5564 | 5.5 | 5.8 | 3689 | 2510 | 743 | 0.24 | 304 | 968 / 1475 |
| default1-1 | 5560 | 8.0 | 8.3 | 3233 | 2368 | 664 | 0.12 | 311 | 836 / 1475 |
| default1-2 | 5560 | 4.6 | 4.8 | 3211 | 2323 | 870 | 0.27 | 310 | 838 / 1475 |
| default1-3 | 5560 | 6.1 | 6.4 | 3270 | 2364 | 989 | 0.34 | 310 | 930 / 1475 |
| default3 | 5560 | 4.1 | 4.3 | 3363 | 2409 | 856 | 0.15 | 291 | 848 / 1475 |
| default3 | 5562 | 2.6 | 2.7 | 3347 | 2369 | 863 | 0.08 | 290 | 851 / 1475 |
| default3 | 5564 | 3.1 | 3.2 | 3331 | 2365 | 775 | 0.07 | 292 | 856 / 1475 |

`first` is the throwaway first boot. Boot is launch to `sys.boot_completed=1`.

## Host memory before and during runs

Pressure level: 1 normal, 2 warning, 4 critical. System counters (MB) were added partway through.

| When | Point | Free % | Level | Swap used | Load | Anonymous | Wired | Compressor | File-backed |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 08:58:20 | first | 44 | 2 | 5584.75M | 3.4 |  |  |  |  |
| 09:03:00 | stock1 | 56 | 1 | 6644.12M | 8.7 |  |  |  |  |
| 09:06:38 | stock2 | 45 | 2 | 7297.69M | 54.2 |  |  |  |  |
| 09:09:52 | stock3 | 44 | 2 | 7243.00M | 8.5 |  |  |  |  |
| 09:12:47 | stockhost1 | 52 | 1 | 7211.00M | 7.0 |  |  |  |  |
| 09:15:47 | stockhost2 | 55 | 1 | 7187.00M | 31.9 |  |  |  |  |
| 09:19:28 | on-apply | 47 | 2 | 7139.00M | 252.3 |  |  |  |  |
| 09:21:45 | slim1 | 45 | 2 | 7606.69M | 332.5 |  |  |  |  |
| 09:24:59 | slim2 | 56 | 1 | 7566.69M | 28.8 |  |  |  |  |
| 09:28:07 | slim3 | 54 | 1 | 7510.62M | 13.8 |  |  |  |  |
| 09:31:24 | slimlow1 | 47 | 2 | 7510.62M | 31.9 |  |  |  |  |
| 09:34:14 | slimlow2 | 47 | 1 | 7969.62M | 15.0 |  |  |  |  |
| 09:38:10 | bake | 48 | 1 | 6902.06M | 837.3 | 4850 | 3271 | 4802 | 2860 |
| 09:39:04 | named1-1 | 44 | 2 | 6566.06M | 658.9 | 3449 | 2989 | 5716 | 3614 |
| 09:42:10 | named1-2 | 44 | 2 | 7704.06M | 652.5 | 3342 | 3087 | 5644 | 2553 |
| 09:46:24 | named1-3 | 48 | 1 | 8440.38M | 137.3 | 3634 | 3285 | 4831 | 2703 |
| 09:49:04 | named3 | 52 | 1 | 8344.38M | 157.5 | 3300 | 2434 | 5099 | 3600 |
| 09:49:17 | named3 after copy 1 | 46 | 1 | 8328.38M | 125.7 | 4640 | 3074 | 5317 | 2745 |
| 09:49:33 | named3 after copy 2 | 42 | 2 | 8328.38M | 103.1 | 3764 | 3121 | 5961 | 2935 |
| 09:49:49 | named3 after copy 3 | 32 | 2 | 8950.69M | 85.2 | 3131 | 3155 | 7559 | 1940 |
| 09:53:31 | named3 settled | 35 | 2 | 9003.38M | 14.4 | 3508 | 3282 | 6903 | 2083 |
| 09:53:42 | mkdefault | 52 | 1 | 8899.38M | 13.0 | 4976 | 3008 | 4503 | 3029 |
| 09:56:18 | default1-1 | 44 | 2 | 8555.25M | 220.8 | 2648 | 3532 | 5266 | 2858 |
| 09:59:04 | default1-2 | 44 | 2 | 7923.94M | 73.5 | 3225 | 2975 | 5733 | 2629 |
| 10:01:51 | default1-3 | 54 | 1 | 7942.06M | 17.1 | 4108 | 3224 | 3907 | 3255 |
| 10:04:34 | default3 | 42 | 2 | 7934.06M | 74.4 | 2949 | 3677 | 5339 | 2350 |
| 10:04:48 | default3 after copy 1 | 36 | 2 | 7934.06M | 59.5 | 3428 | 3873 | 6201 | 2267 |
| 10:05:01 | default3 after copy 2 | 32 | 2 | 8494.56M | 47.5 | 3301 | 4076 | 6637 | 1760 |
| 10:05:14 | default3 after copy 3 | 32 | 2 | 9170.88M | 41.9 | 3241 | 3887 | 6747 | 1908 |
| 10:09:13 | default3 settled | 38 | 2 | 8970.88M | 201.6 | 3641 | 3061 | 6602 | 2128 |
| 10:09:25 | mkfb | 59 | 1 | 8970.88M | 193.3 | 4868 | 3128 | 3228 | 3250 |
| 10:11:46 | fb1-1 | 52 | 1 | 8938.88M | 52.0 | 3397 | 3141 | 4416 | 4410 |
| 10:18:40 | fbprobe | 65 | 1 | 8602.88M | 89.1 | 5409 | 2648 | 2734 | 4933 |

Flags for every run are in [bench-android.jsonl](bench-android.jsonl); the script is [bench-android.py](bench-android.py).

# Round 2: `ci` profile, pool reset and load

Same day, Mac and AVD, 10:29-11:42. `ci` is `avdslim on` + `-no-snapshot -gpu host -memory 2560 -cores 2`, cameras off, no boot animation, 720x1280 @ 320 dpi. `ci-lowram` is the same with `-lowram -memory 1536`. Stock is 1080x2400 @ 420 dpi, 4 cores, software GPU, not slimmed.

The load is a small sample app ([source](bench-sample/)): a 20,000-row list with a generated image per row, scrolled for 60 s with `input swipe`.

## Results

Medians, MB.

| Setup | Runs | Ready (s) | Idle phys_footprint | Idle dirty | Idle CPU (cores) | **Scrolling CPU (cores)** | phys_footprint after | Dirty after | Janky frames |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Stock | 3 | 20.4 | 5388 | 2834 | 0.29 | **5.97** | 5480 | 2926 | 21% |
| Stock + `-gpu host` | 2 | 56.4 | 5190 | 2638 | 0.27 | **0.86** | 5440 | 2888 | 0.1% |
| `ci` | 3 | 19.6 | 3842 | 1687 | 0.14 | **0.74** | 4227 | 2063 | 0.5% |
| `ci-lowram` | 2 | 14.4 | 3070 | 1548 | 0.25 | **0.67** | 3338 | 1817 | 0.1% |

- **`-gpu host` is the CPU win.** On its own, with stock resolution, cores and packages, it cut scrolling CPU about 7x (5.97 to 0.86 cores). Round 1's idle test could not show this.
- **`ci` uses 1.4x less phys_footprint than stock when idle and 1.3x less after scrolling** (dirty: 1.7x and 1.4x).
- **`ci-lowram` uses 1.75x less when idle and 1.6x less after scrolling** (dirty: 1.8x and 1.6x). It ran the sample app without trouble; that is not a real app suite.

## Pool reset

| Method | Resets | Release to ready (s) | phys_footprint after | Dirty after |
| --- | --- | --- | --- | --- |
| Live `adb emu avd snapshot load`, on the cold-booted emulator that saved the snapshot | 5 | 3.1, 2.8, 2.9, 3.4, 2.2 | 5630-5740 | 3334-3443 |
| Live load, on a writable worker started from the snapshot | 3 | 1.9, 1.5, 1.5 | 4306, 4360, 4462 | 3302, 3348, 3448 |
| Kill and relaunch a `-read-only` worker from the snapshot | 5 | 5.1, 4.9, 3.7, 3.4, 5.1 | 3594-3657 | 2786-2848 |

Memory is 20 s after each reset. Ready means `pm path android` answers. Every reset removed a file created after the snapshot. The three on the second row also brought back an app uninstalled after it (not tried in the others). Guest uptime went back to the snapshot's.

- **Live reset works with `-gpu host` on 37.3.10**, on a writable emulator: 8 of 8. That is too few to prove reliability, and memory rose at each of the three resets on the second row.
- **Live reset is refused on a `-read-only` emulator**: `KO: Snapshot load is disabled because "-read-only" was specified`. `adb` still exits 0, so the output must be parsed.
- **Kill and relaunch takes about 3 s longer and uses about 0.7-0.8 GB less phys_footprint** than a live reset on a worker started from the snapshot.
- **A restored `ci` emulator has about 1.1 GB more dirty memory than a cold-booted one** (about 2.8 vs 1.7 GB); phys_footprint is slightly lower.

### Read-only workers can cold boot without failing

In the first relaunch series, all six `-read-only` starts rejected the snapshot ("different AVD configuration") and cold booted, taking 12-29 s per reset. A writable start with the same flags loaded it. The AVD's `hardware-qemu.ini` still described the previous writable run (stock size and cores), and read-only starts do not rewrite it. A three-step check agreed: read-only start with the stale file, cold boot; one writable start, restored and file updated; read-only start again, restored. The next six all restored.

So a pool must do one writable start with the exact profile before starting read-only workers, and must check for `Successfully loaded snapshot` in the emulator log rather than trusting that it booted.

## Limits

- Swap was 9.1-12.1 GB throughout and load averages ran from 4 to 128. I waited up to 2 minutes for load to drop before most runs.
- From about 11:03 another session's emulator (AVD `ci`) was running. It overlaps the stock, stock + `-gpu host`, relaunch and second live-reset runs, but not `ci` or `ci-lowram`. CPU and memory are per process; jank and ready times are more exposed to it.
- Stock + `-gpu host` settled for 60 s instead of 120 s, and its two ready times were 25.3 and 87.5 s, so that median means little.
- Every snapshot load, on a writable emulator, also reverts the AVD's disk. Two `-gpu host` runs were slimmed for that reason; they are kept as `hostslim` and left out of the medians.
- Not tested: a real app suite, ATD images, API 35-37, the next-generation engine, concurrent `ci` workers, long reset runs, Linux.

## Every round 2 run

| Run | Ready (s) | phys_footprint | Dirty | Guest used | Processes | Idle CPU | Scroll CPU | phys_footprint after | Dirty after | Frames | Janky | p90 (ms) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| ci1 | 21.5 | 3975 | 1718 | 1078 | 284 | 0.1 | 0.67 | 4323 | 2063 | 3573 | 0.48% | 24 |
| ci2 | 19.6 | 3829 | 1687 | 1085 | 290 | 0.14 | 0.86 | 4200 | 2056 | 2585 | 11.10% | 44 |
| ci3 | 19.4 | 3842 | 1686 | 1081 | 295 | 0.26 | 0.74 | 4227 | 2069 | 3567 | 0.45% | 24 |
| cilow1 | 15.1 | 3095 | 1572 | 838 | 290 | 0.25 | 0.65 | 3375 | 1852 | 3589 | 0.03% | 21 |
| cilow2 | 13.6 | 3045 | 1524 | 861 | 289 | 0.24 | 0.68 | 3301 | 1781 | 3636 | 0.17% | 23 |
| pool | 13.3 | 5642 | 3346 | 1059 | 293 | 0.24 | | | | | | |
| stock2-1 | 20.4 | 5414 | 2860 | 1376 | 335 | 0.29 | 5.97 | 5490 | 2935 | 2886 | 20.76% | 61 |
| stock2-2 | 16.1 | 5388 | 2834 | 1387 | 336 | 0.29 | 6.1 | 5464 | 2910 | 2935 | 19.22% | 61 |
| stock2-3 | 24.2 | 5384 | 2831 | 1310 | 338 | 0.26 | 4.26 | 5480 | 2926 | 1962 | 46.08% | 109 |
| hostslim1 | 13.4 | 4383 | 2019 | 1080 | 311 | 0.2 | 0.88 | 4820 | 2441 | 3569 | 0.45% | 24 |
| hostslim2 | 13.6 | 3913 | 1725 | 1074 | 311 | 0.2 | 0.8 | 4269 | 2070 | 3557 | 0.34% | 22 |
| hostload1 | 25.3 | 5229 | 2679 | 1327 | 333 | 0.24 | 0.85 | 5541 | 2991 | 3575 | 0.11% | 22 |
| hostload2 | 87.5 | 5150 | 2596 | 1344 | 343 | 0.29 | 0.86 | 5339 | 2785 | 3559 | 0.11% | 24 |

`pool` was measured after its five resets.

## Host memory before round 2 runs

| When | Point | Free % | Level | Swap used | Load | Anonymous | Wired | Compressor | File-backed |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 10:29:08 | ci1 | 39 | 2 | 9096.06M | 70.7 | 4019 | 3975 | 5582 | 2205 |
| 10:35:14 | ci2 | 45 | 1 | 9615.38M | 53.2 | 4181 | 3661 | 4940 | 2917 |
| 10:41:22 | ci3 | 55 | 1 | 9463.38M | 128.5 | 5033 | 3305 | 3703 | 3744 |
| 10:45:35 | cilow1 | 53 | 1 | 9439.38M | 11.4 | 3948 | 3882 | 3548 | 2924 |
| 10:49:29 | cilow2 | 53 | 1 | 9359.38M | 8.2 | 2545 | 3640 | 3740 | 3242 |
| 10:55:23 | pool | 40 | 2 | 9544.19M | 42.9 | 4102 | 2867 | 6455 | 2352 |
| 10:59:35 | off-apply | 58 | 1 | 10759.75M | 38.5 | 4859 | 3044 | 3462 | 2274 |
| 11:02:47 | stock2-1 | 70 | 1 | 10375.75M | 26.3 | 7219 | 2406 | 2179 | 3982 |
| 11:07:14 | stock2-2 | 51 | 1 | 12051.88M | 11.4 | 4528 | 2534 | 5094 | 2837 |
| 11:11:41 | stock2-3 | 51 | 1 | 11894.38M | 11.4 | 5117 | 2555 | 5086 | 3028 |
| 11:18:10 | relaunch-stale | 61 | 1 | 11076.38M | 20.9 | 6496 | 2350 | 3654 | 3251 |
| 11:21:35 | livereset | 60 | 1 | 11371.56M | 10.6 | 4532 | 2646 | 3534 | 3106 |
| 11:23:07 | hostslim1 | 53 | 1 | 11243.56M | 5.0 | 3366 | 2526 | 4804 | 2846 |
| 11:25:58 | hostslim2 | 45 | 2 | 11075.56M | 4.4 | 2690 | 2862 | 5773 | 2123 |
| 11:32:21 | relaunch | 47 | 2 | 10827.56M | 18.7 | 4808 | 2898 | 5353 | 2690 |
| 11:34:34 | off-apply | 41 | 2 | 11001.19M | 5.5 | 2483 | 3364 | 5895 | 1885 |
| 11:35:40 | hostload1 | 45 | 2 | 10993.19M | 5.4 | 2804 | 2798 | 5810 | 2084 |
| 11:38:46 | hostload2 | 52 | 1 | 10953.19M | 9.8 | 2518 | 2155 | 5388 | 2625 |

# Round 3: a real app's tests, concurrency and 30 resets

Same day, Mac and AVD, 11:50-12:41. The app is Google's [Now in Android](https://github.com/android/nowinandroid) (commit 2982e63, `demoDebug`), unmodified. The suite is its `:app` instrumented module, `NavigationTest`: 11 tests that drive the full app (a 12th is ignored upstream), run with `am instrument`. One pass takes 15-45 s on a single emulator, shorter than the 1-5 minutes we wanted, so each run repeats it three times. The script asks for an app-data clear before each pass.

## One emulator

Cold boot, 60 s settle, install, three passes in the same boot. Medians. As in the earlier rounds, MB means 1,048,576 bytes.

| Setup | Tests passed | Suite time (s) | CPU (cores) | CPU-seconds per pass | Peak phys_footprint | Peak dirty |
| --- | --- | --- | --- | --- | --- | --- |
| Stock | 33/33 | 39.4 | 6.91 | 275 | 5880 | 3326 |
| `ci` | 33/33 | 18.5 | 1.42 | 27 | 4610 | 2108 |
| `ci-lowram` | 33/33 | 23.3 | 1.44 | 37 | 3499 | 1975 |

- **Every test passed on every setup, including `ci-lowram`** (all 24 passes in this round logged 11 passes and one ignored test). That is one 11-test UI suite on API 34, not proof for every app.
- **The suite ran 2.1x faster on `ci` and 1.7x faster on `ci-lowram`,** using about 1/10 and 1/7.5 of stock's emulator CPU time. This happened although the Mac was busier during those runs (load up to 94-210, pressure at warning) than during stock (load about 16, pressure normal).
- **Peak phys_footprint was 1.3x lower on `ci` and 1.7x lower on `ci-lowram`** (dirty: 1.6x and 1.7x).

## Several emulators at once: not answered

Each emulator is a `-read-only` copy that installs the app and runs the suite three times, all in parallel. Stock copies cold boot; `ci-lowram` copies restore from a prepared snapshot. The rule was to stop after the first step that saw memory pressure "warning" while installing or testing (or, for stock, after 500 MB of system-wide swapping out since launch). Tests per minute covers installing and testing, not starting the emulators. Peak total is the highest sum of readings taken one after another, about every 3 s.

| Setup | Emulators | Tests passed | Tests per minute | CPU (cores, each) | Peak total phys_footprint | `memory_pressure` free % before launch | Pressure | Swapped out |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Stock | 1 | 33/33 | 18.9 | 7.5 | 5205 | 64% | normal | 0 |
| Stock | 2 | 66/66 | 13.5 | 2.6 | 10122 | 63% | warning | 3.0 GB |
| `ci-lowram`, try 1 | 1 | 33/33 | 38.2 | 1.5 | 3797 | 46% | warning | 0 |
| `ci-lowram`, try 2 | 1 | 33/33 | 31.0 | 1.3 | 3783 | 47% | warning | 0 |

- **We don't know how many `ci-lowram` emulators fit.** Other work had taken memory by then, so the Mac started at 46-47% free instead of 63-64%, and it was at warning by the time one emulator was ready, both times. Other sessions were running too, so that isn't all down to our emulator. Before the second try I waited 12 minutes for 60% free; it never came. This does not show that `ci-lowram` fits fewer emulators than stock.
- **A second stock emulator did not help**: two together ran fewer tests per minute than one, and 3 GB was swapped out. Host load was 11 before launch, 15 with one up and 147 with both up. Some of that may be other sessions' work, so the slowdown may not all be theirs.
- **One `ci-lowram` emulator ran 2.03x and 1.65x the tests per minute of one stock emulator** in the two tries. That is not enough to claim the design's 2x throughput target, which needs a sustained run and a Linux host.

## 30 kill-and-relaunch resets

`ci-lowram`, `-read-only`, from one snapshot. Each cycle installs and launches the app, writes a marker file and a global setting, kills the emulator and starts it again.

| Resets | p50 | p95 | Max | Cold boots | Leftovers found |
| --- | --- | --- | --- | --- | --- |
| 30 | 3.7 s | 4.8 s | 4.9 s | 0 | 0 |

- Time runs from the kill to the package manager answering.
- After every reset the marker file, the setting and the installed app were gone, and the emulator log said the snapshot had loaded. Those are three probes, not a full comparison. A failed file or app query would also have looked clean, but the settings query between them answered properly all 30 times.
- phys_footprint right after a reset stayed at 2772-2915 MB with no upward trend.
- 30 resets of one emulator is still short of the 100+ the design asks for, and nothing here tests several resetting at once.

## Limits

- Another session's emulator (AVD `ci`) ran throughout; it was not mine to stop. Swap in use was 9.8-13.5 GB.
- Setups ran in a fixed order, not alternated, so changes in the Mac's other work fall unevenly on them. CPU-seconds and memory are per emulator process; suite times are more exposed.
- `ci` differs from stock in GPU mode, cores, resolution and disabled packages at once. Round 2 suggests `-gpu host` accounts for most of the CPU saving.
- Peaks come from sampling about every 3 s and can miss short spikes. CPU-seconds cover the sampling window, slightly longer than the suite itself.
- Not tested: larger suites, ATD images, API 35-37, the next-generation engine, Linux.

## Every round 3 suite pass

| Setup | Pass | Passed | Time (s) | CPU (cores) | CPU-seconds | Peak phys_footprint | Peak dirty | Max host load | Pressure |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Stock | 1 | 11/11 | 44.6 | 6.14 | 275 | 5821 | 3268 | 16 | 1 |
| Stock | 2 | 11/11 | 39.4 | 6.95 | 275 | 5880 | 3326 | 17 | 1 |
| Stock | 3 | 11/11 | 39.2 | 6.91 | 272 | 5897 | 3343 | 15 | 1 |
| `ci` | 1 | 11/11 | 18.5 | 1.42 | 27 | 4541 | 2054 | 164 | 2 |
| `ci` | 2 | 11/11 | 15.6 | 1.37 | 22 | 4610 | 2108 | 119 | 2 |
| `ci` | 3 | 11/11 | 26.4 | 1.68 | 45 | 4638 | 2136 | 94 | 2 |
| `ci-lowram` | 1 | 11/11 | 28.6 | 1.44 | 42 | 3473 | 1950 | 210 | 2 |
| `ci-lowram` | 2 | 11/11 | 19.0 | 1.44 | 28 | 3535 | 2011 | 144 | 2 |
| `ci-lowram` | 3 | 11/11 | 23.3 | 1.54 | 37 | 3499 | 1975 | 108 | 2 |

## Every reset

| Reset | Kill (s) | Start to ready (s) | Total (s) | phys_footprint before | After | Pressure |
| --- | --- | --- | --- | --- | --- | --- |
| 1 | 2.15 | 2.36 | 4.5 | 3429 | 2915 | 1 |
| 2 | 0.94 | 1.93 | 2.87 | 3470 | 2857 | 1 |
| 3 | 1.88 | 1.79 | 3.67 | 3437 | 2792 | 1 |
| 4 | 0.6 | 1.66 | 2.26 | 3417 | 2792 | 1 |
| 5 | 0.71 | 1.7 | 2.41 | 3389 | 2906 | 1 |
| 6 | 0.66 | 1.65 | 2.31 | 3429 | 2910 | 1 |
| 7 | 1.99 | 1.72 | 3.71 | 3456 | 2913 | 1 |
| 8 | 2.0 | 1.66 | 3.66 | 3438 | 2801 | 1 |
| 9 | 2.07 | 1.64 | 3.7 | 3410 | 2843 | 1 |
| 10 | 2.02 | 2.64 | 4.66 | 3439 | 2798 | 1 |
| 11 | 0.75 | 2.11 | 2.86 | 3409 | 2829 | 1 |
| 12 | 2.08 | 2.13 | 4.21 | 3441 | 2914 | 1 |
| 13 | 0.26 | 2.32 | 2.58 | 3446 | 2885 | 1 |
| 14 | 1.4 | 2.6 | 4.0 | 3456 | 2902 | 2 |
| 15 | 1.45 | 2.38 | 3.83 | 3480 | 2804 | 2 |
| 16 | 0.84 | 2.67 | 3.51 | 3411 | 2811 | 2 |
| 17 | 0.48 | 2.62 | 3.09 | 3426 | 2911 | 2 |
| 18 | 0.71 | 2.14 | 2.86 | 3467 | 2813 | 2 |
| 19 | 1.87 | 2.92 | 4.78 | 3428 | 2848 | 2 |
| 20 | 0.43 | 2.26 | 2.69 | 3478 | 2813 | 2 |
| 21 | 1.84 | 2.13 | 3.97 | 3453 | 2893 | 2 |
| 22 | 1.37 | 2.16 | 3.53 | 3375 | 2772 | 2 |
| 23 | 1.93 | 3.0 | 4.93 | 3430 | 2846 | 2 |
| 24 | 0.46 | 2.31 | 2.77 | 3397 | 2891 | 2 |
| 25 | 2.09 | 2.33 | 4.42 | 3438 | 2881 | 2 |
| 26 | 1.23 | 2.48 | 3.71 | 3407 | 2825 | 2 |
| 27 | 1.83 | 2.42 | 4.25 | 3471 | 2836 | 2 |
| 28 | 2.07 | 2.31 | 4.38 | 3434 | 2902 | 2 |
| 29 | 1.23 | 2.26 | 3.49 | 3447 | 2781 | 2 |
| 30 | 1.16 | 1.96 | 3.13 | 3419 | 2910 | 2 |

## Host memory during round 3

| When | Point | Free % | Level | Swap used | Load | Anonymous | Wired | Compressor | File-backed |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 11:50:26 | r3-stock | 61 | 1 | 12181.00M | 8.8 | 3850 | 2157 | 3931 | 4096 |
| 11:54:17 | r3-sw-stock-x1 | 64 | 1 | 12101.00M | 11.3 | 4482 | 2468 | 3191 | 3712 |
| 11:54:34 | r3-sw-stock-x1 up 1 | 60 | 1 | 12101.00M | 10.7 | 5961 | 2589 | 3678 | 3544 |
| 11:56:55 | r3-sw-stock-x2 | 63 | 1 | 12061.00M | 10.9 | 4885 | 2519 | 3288 | 2977 |
| 11:57:22 | r3-sw-stock-x2 up 1 | 48 | 1 | 12037.00M | 15.3 | 3952 | 3045 | 5145 | 3644 |
| 11:58:37 | r3-sw-stock-x2 up 2 | 39 | 2 | 11997.00M | 147.3 | 4401 | 2532 | 6713 | 2056 |
| 12:04:10 | on-apply | 56 | 1 | 12829.81M | 44.6 | 5445 | 3354 | 3451 | 3532 |
| 12:07:08 | r3-ci | 42 | 2 | 11304.88M | 573.2 | 3918 | 3409 | 5715 | 2735 |
| 12:11:46 | r3-cilow | 53 | 1 | 10864.88M | 379.7 | 3043 | 2772 | 4616 | 3889 |
| 12:16:51 | template | 45 | 1 | 10632.88M | 12.6 | 4546 | 3152 | 5442 | 2586 |
| 12:19:16 | r3-sw-cilow-x1 | 46 | 1 | 10624.88M | 4.9 | 2819 | 2718 | 5775 | 2718 |
| 12:19:19 | r3-sw-cilow-x1 up 1 | 40 | 2 | 10624.88M | 4.9 | 3785 | 2999 | 6354 | 2638 |
| 12:20:49 | resets | 51 | 1 | 10584.88M | 6.0 | 4394 | 2875 | 4850 | 2987 |
| 12:24:20 | off-apply | 44 | 2 | 10039.44M | 7.8 | 1834 | 2434 | 6354 | 3152 |
| 12:38:48 | r3-sw-cilow2-x1 | 47 | 1 | 9791.44M | 11.0 | 4097 | 2515 | 5772 | 3400 |
| 12:39:01 | r3-sw-cilow2-x1 up 1 | 36 | 2 | 9759.44M | 21.9 | 3545 | 3144 | 6845 | 2244 |

The round 3 script is [bench-round3.py](bench-round3.py); it imports `bench-android.py` as `bench`. Codex Astra 6.3 recomputed the numbers and reviewed this section before it was published; its corrections are included.

# Round 4: concurrency

2026-12-21, 14:08-15:32, same Mac, `leansim_bench` recreated with the same settings. Same Now in Android build source (2982e63) and 11-test suite as round 3. At each level every emulator installs the app, then all of them loop the suite for the same 5 minutes. A test counts if its result reaches the Mac inside those 5 minutes (300.0-300.5 s measured).

- **Stock:** `-read-only`, cold booted, 4 cores, software GPU, 1080x2400, avdslim's changes not applied.
- **`ci-lowram` and `ci`:** `-read-only`, started from a prepared snapshot (the emulator log confirmed the restore on every start), 2 cores, `-gpu host`, 720x1280, 46 packages disabled by avdslim; 1536 MB and 2560 MB of guest RAM.

The window was meant to be quiet but was not: one to four iOS simulators and another Android emulator (AVD `ci`), none of them ours, were running. The load was highest during the stock and `ci-lowram` runs and lowest during `ci`. So stock with two emulators was run again at the end, when the Mac was calmer.

## Results

In order of running. MB is 1,048,576 bytes; CPU is average cores used by the emulator processes together. Peaks are the highest sampled totals. Pressure is the share of samples, about one every 3 s, at "warning". Swapping is for the whole Mac, including other work; swap change runs from launch to the end of the test.

| Setup | Emulators | Tests per minute, total | Per emulator | Passed / failed | CPU | Peak phys_footprint | Peak dirty | Samples at pressure "warning" | Swapped out in test (MB) | Swap change (MB) | Mean host load |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Stock | 1 | **13.8** | 13.8 | 69 / 0 | 5.9 | 6033 | 3478 | 7% | 0 | -184 | 43 |
| Stock | 2 | **17.8** | 8.9 | 89 / 0 | 7.3 | 11744 | 6639 | 100% | 0 | -96 | 27 |
| Stock | 3 | **10.0** | 3.3 | 50 / 0 | 5.8 | 17145 | 9474 | 100% | 6189 | +1326 | 81 |
| `ci-lowram` | 1 | **28.8** | 28.8 | 144 / 0 | 1.3 | 3895 | 2501 | 23% | 0 | -432 | 34 |
| `ci-lowram` | 2 | **52.8** | 26.4 | 264 / 0 | 3.0 | 7753 | 4957 | 58% | 193 | -23 | 20 |
| `ci-lowram` | 3 | **65.9** | 22.0 | 330 / 0 | 4.5 | 11493 | 7323 | 99% | 1894 | +806 | 22 |
| `ci-lowram` | 4 | **51.8** | 13.0 | 259 / 0 | 5.3 | 15374 | 9717 | 100% | 2774 | +1636 | 27 |
| `ci` | 1 | **41.8** | 41.8 | 209 / 0 | 1.4 | 4921 | 3253 | 23% | 326 | -1170 | 5 |
| `ci` | 2 | **74.3** | 37.2 | 372 / 0 | 3.0 | 9868 | 6521 | 100% | 1028 | +1063 | 6 |
| `ci` | 3 | **86.6** | 28.9 | 433 / 0 | 4.8 | 14550 | 9589 | 100% | 2574 | +1830 | 17 |
| `ci` | 4 | **98.1** | 24.5 | 491 / 0 | 6.7 | 19489 | 12828 | 100% | 4957 | +2043 | 14 |
| Stock, repeated last | 2 | **25.4** | 12.7 | 127 / 0 | 9.1 | 11980 | 6873 | 0% | 397 | -1782 | 21 |

- **No failures seen:** 2,837 tests passed, and the raw test output has no failure or crash. No sample showed "critical" pressure.
- **Most work done:** `ci` with 4 emulators, 98.1 tests per minute. The best stock result was 25.4, with 2 emulators in the calmer repeat. That is 3.9x.
- **Same number of emulators:** with 2 each, in the two runs closest in time, `ci` ran 74.3 against stock's 25.4, or 2.9x. `ci` was under memory pressure for that run and stock was not.
- **Stock gets worse beyond 2.** Three ran 10.0 tests per minute, fewer than one or two, with 6.0 GB swapped out across the Mac in 5 minutes. That level was not repeated on a calmer Mac.
- **`ci-lowram` peaked at 3** (65.9) and fell to 51.8 with 4. `ci` was still gaining at 4 (86.6 to 98.1), but each extra emulator added less, and 4.8 GB was swapped out across the Mac at 4. We did not try 5 `ci` emulators.
- **`ci` beat `ci-lowram` at every level, despite using more memory.** Round 3 pointed the same way. We can't say why: guest RAM, the `-lowram` flag, the order of runs and the Mac's other load all differed, and the Mac was calmer for `ci`.

## Against the design's target

The target is 2x the emulators before swap, **or** 2x the suite throughput, compared with stock.

- **Throughput: above 2x in these runs**, with `ci` at 2.9x (2 emulators each) and 3.9x (best against best). That is strong evidence, not proof: the Mac's other load was not controlled. It still needs repeats on a quiet machine, a Linux host and a larger suite.
- **Twice the emulators before swap: not shown.** The Mac already had 8-13 GB in swap, and pressure reached "warning" at some point with a single emulator of every kind. The median peak `phys_footprint` per emulator was 17% lower on `ci` and 35% lower on `ci-lowram` than on stock, short of the 50% that 2x needs.

**What this suggests for leansim:** make `ci` (2560 MB) the default for test runs, and treat `ci-lowram` as an option for tight memory rather than the faster choice. On a 16 GB Mac shared with other work, 3 `ci` emulators gave 88% of the throughput of 4 with about half the swapping.

## Limits

- Background load changed during the round, and levels ran in a fixed order. The two stock runs with 2 emulators differ by 43% (17.8 and 25.4), so results can move a lot between runs. With one repeat we can't say how much is normal variation.
- One 5-minute run per level, apart from that repeat.
- The setups differ in GPU mode, cores, resolution, disabled packages and boot type at once.
- Throughput covers the testing window only. It leaves out starting the emulators, installing the app and a 20 s settle.
- `phys_footprint` probably counts guest RAM twice (see round 1), so sums above 16 GB are not real memory use.
- Leftovers between leases were not checked in this round; round 3 did that.
- One 11-test UI suite, API 34, macOS on an M4 only.

## Details

| Setup | Emulators | Ready (s) | Tests passed, each | CPU, each | Swapped in, test (MB) | Swapped out since launch (MB) | Lowest free % | Max host load |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Stock | 1 | 16.8 | 69 | 5.91 | 172 | 0 | 37 | 101 |
| Stock | 2 | 16.2, 35.5 | 46, 43 | 3.68, 3.66 | 44 | 0 | 34 | 30 |
| Stock | 3 | 59.4, 40.1, 35.6 | 22, 16, 12 | 2.03, 1.97, 1.78 | 6472 | 11288 | 30 | 105 |
| `ci-lowram` | 1 | 2.9 | 144 | 1.32 | 417 | 0 | 32 | 90 |
| `ci-lowram` | 2 | 2.5, 2.2 | 132, 132 | 1.52, 1.51 | 225 | 193 | 31 | 31 |
| `ci-lowram` | 3 | 3.0, 4.7, 3.3 | 110, 110, 110 | 1.5, 1.48, 1.5 | 1085 | 1894 | 30 | 30 |
| `ci-lowram` | 4 | 3.9, 5.9, 4.5, 5.8 | 66, 66, 63, 64 | 1.31, 1.31, 1.32, 1.32 | 1827 | 3508 | 28 | 34 |
| `ci` | 1 | 1.9 | 209 | 1.42 | 1104 | 586 | 40 | 8 |
| `ci` | 2 | 2.5, 2.3 | 185, 187 | 1.51, 1.52 | 337 | 1447 | 30 | 8 |
| `ci` | 3 | 2.6, 2.7, 2.4 | 147, 143, 143 | 1.59, 1.59, 1.6 | 1515 | 3607 | 29 | 29 |
| `ci` | 4 | 1.8, 1.7, 2.2, 2.1 | 123, 123, 122, 123 | 1.67, 1.68, 1.67, 1.66 | 3172 | 5222 | 30 | 20 |
| Stock, repeated last | 2 | 16.6, 18.4 | 63, 64 | 4.55, 4.56 | 709 | 397 | 56 | 26 |

| When | Point | `memory_pressure` free % | Level | Swap used | Load | iOS simulators | Their CPU % | Other emulators |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 14:08:03 | first | 63 | 1 | 11336.81M | 95.0 | 3 | 540.6 | ci |
| 14:10:54 | end | 65 | 1 | 11264.81M | 16.5 | 2 | 389.6 | ci |
| 14:10:54 | r4-stock-x1 | 65 | 1 | 11264.81M | 16.5 | 2 | 396.8 | ci |
| 14:16:55 | r4-stock-x2 | 58 | 1 | 11080.81M | 32.3 | 2 | 15.6 | ci |
| 14:23:33 | r4-stock-x3 | 62 | 1 | 10984.81M | 61.1 | 3 | 854.9 | ci |
| 14:35:06 | r4-cilow-x1 | 48 | 2 | 10168.94M | 46.3 | 4 | 16.5 | ci |
| 14:40:54 | r4-cilow-x2 | 66 | 1 | 9704.94M | 43.8 | 2 | 572.2 | ci |
| 14:46:44 | r4-cilow-x3 | 62 | 1 | 9367.94M | 19.1 | 1 | 2.2 | ci |
| 14:52:41 | r4-cilow-x4 | 59 | 1 | 10157.75M | 14.3 | 3 | 684.4 | ci |
| 15:01:03 | r4-ci-x1 | 65 | 1 | 9572.44M | 7.8 | 2 | 7.5 | ci |
| 15:06:49 | r4-ci-x2 | 55 | 1 | 8401.94M | 3.7 | 2 | 32.1 | ci |
| 15:12:38 | r4-ci-x3 | 60 | 1 | 9457.19M | 5.1 | 2 | 39.4 | ci |
| 15:18:30 | r4-ci-x4 | 70 | 1 | 11247.00M | 10.4 | 1 | 20.1 | ci |
| 15:24:27 | end | 74 | 1 | 13173.00M | 12.0 | 1 | 4.1 | ci |
| 15:25:18 | r4-stock-again-x2 | 78 | 1 | 12828.88M | 7.5 | 1 | 11.0 | ci |
| 15:31:38 | anchor-end | 74 | 1 | 11038.69M | 16.0 | 1 | 3.3 | ci |

Scripts: [bench-round4.py](bench-round4.py), and [bench-round4-repeat.py](bench-round4-repeat.py) for the stock repeat. They import `bench-android.py` as `bench` and `bench-round3.py` as `round3`. Codex Astra 6.3 recomputed the numbers and reviewed this section before it was published; its corrections are included.
