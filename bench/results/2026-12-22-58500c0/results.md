# On/off, and stock against slim, on a Mac mini, 2026-12-22

leansim at main 58500c0 (release build) against simslim 2af7893 (v0.18.0), on a Mac mini (M4, 16 GB) with macOS 27.0
and new iPhone 17 simulators on iOS 27.2, created for this run and deleted afterwards. A ratio is simslim's time divided by
leansim's, so above 1 means leansim was faster. Load is the one-minute load average. Pressure level 1 is normal.

No other simulator was booted. Two pool simulators were running when the session started and had shut down before these runs.
Load still climbs past 100 while iOS boots, from the simulator's own start-up services, so it is high on most runs.

## on and off

| Command | Tool | Runs | Median (s) | Min (s) | Max (s) | Load | Pressure level | Booted sims | Median ratio | Min ratio |
|---|---|--:|--:|--:|--:|---|---|---|--:|--:|
| `on` | simslim | 8 | 8.11 | 7.43 | 9.55 | 34.8–126.2 | 1 | 1 | | |
| `on` | leansim | 8 | 8.26 | 7.96 | 8.70 | 67.2–121.1 | 1 | 1 | 0.98x | 0.93x |
| `off` | simslim | 8 | 8.11 | 7.71 | 8.95 | 4.1–97.8 | 1 | 1 | | |
| `off` | leansim | 8 | 8.00 | 7.86 | 8.37 | 33–95.6 | 1 | 1 | 1.01x | 0.98x |

### The step that writes the overrides

Time from the "Reconfiguring" line to the "Booting" line.

| Command | Tool | Runs | Median (s) | Min (s) | Max (s) | Load | Pressure level | Booted sims |
|---|---|--:|--:|--:|--:|---|---|---|
| `on` | simslim | 8 | 0.000 | 0.000 | 0.001 | 34.8–126.2 | 1 | 1 |
| `on` | leansim | 8 | 0.092 | 0.089 | 0.095 | 67.2–121.1 | 1 | 1 |
| `off` | simslim | 8 | 0.000 | 0.000 | 0.001 | 4.1–97.8 | 1 | 1 |
| `off` | leansim | 8 | 0.086 | 0.082 | 0.088 | 33–95.6 | 1 | 1 |

## Stock and slim boots

Boot is `simctl boot` plus `bootstatus -b`. The rest was read after a 60 s settle, with only that simulator booted:
memory is the summed phys_footprint and CPU the summed %CPU of its processes, from `leansim measure --json`.

| | Samples | Boot median (s) | Boot min–max (s) | Memory median (MiB) | Memory min–max (MiB) | Processes median | Processes min–max | CPU median (%) | CPU min–max (%) | Services off | Load | Pressure level | Booted sims |
|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|---|---|---|---|
| stock | 3 | 3.38 | 3.35–3.51 | 2366 | 2076–2489 | 239 | 219–250 | 575 | 6–654 | 0 of 173 | 50.4–156.1 | 1–2 | 1 |
| slim | 3 | 2.39 | 2.38–2.42 | 541 | 536–566 | 74 | 73–78 | 1 | 0–1 | 173 of 173 | 15–44.8 | 1 | 1 |

Slim against stock (medians): boot 1.42x faster, memory 4.38x less, 165 fewer processes, and CPU 575% against 1% (stock was still busy after the settle, so no ratio).

## What the numbers say

- **on and off take the same time with both tools**, within 2% at the median. Almost all of it is iOS shutting down and
  booting again.
- **The 0.09 s step:** leansim spends about 0.09 s between its "Reconfiguring" and "Booting" lines, where simslim takes under
  a millisecond. Before writing the overrides, leansim asks `simctl` once more whether the simulator is still shut down
  (`require_state` in `crates/leansim-apple/src/launchd/store.rs`). simslim writes without checking. That check is the gap.
  It is a deliberate safety check, and it doesn't change the total, which is set by the reboot.
- **Slimming pays off when the simulator runs:** after a 60 s settle, a slim simulator used about 4.4x less memory than a
  stock one, ran 165 fewer processes and was almost idle. The stock one was still busy, at 6–654% CPU. It also booted about 1 s faster.
- On/off is not the 2x claim. That holds only for the read-only commands in `bench/results/2026-12-21-91bef05`.

## Files

- `runs.jsonl`: one line per run, with the time of each output line, load, pressure level, booted simulators and free
  disk. Boot rows also hold the full `measure`, `top` and `status` JSON.
- `machine.txt`: the system, and the checksum and version of both binaries.
- `aborted/runs.jsonl`: a first attempt, stopped after 7 runs when memory pressure stayed at level 2 for 30 minutes.
  It is not in the tables.

Made with `bench/onoff.py`. The tables come from `bench/onoff_summary.py`.
