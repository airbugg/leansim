# simslim and leansim on a Mac mini, 2026-12-21

leansim build 91bef05 against simslim 2af7893 (v0.18.0), on a Mac mini (M4, 16 GB) with macOS 27.0 and an iOS 27.2 simulator.
A ratio is simslim's time divided by leansim's: above 1 means leansim was faster. "2x" needs both ratios to be at least 2.
Load is the one-minute load average. Pressure level 1 is normal and 2 is macOS's memory warning.

## Commands that only read

The tools alternated run by run on the same booted simulator, 10 runs each after one warm-up. **The Mac was not idle:** memory
pressure was at the warning level throughout, and other simulators and an Android emulator were running. Both tools ran under the same conditions.

| Command | Tool | Runs | Median (s) | Min (s) | Max (s) | Load | Pressure level | Booted sims | Median ratio | Min ratio |
|---|---|--:|--:|--:|--:|---|---|---|--:|--:|
| `list --json` | simslim | 10 | 1.4707 | 1.4382 | 1.7318 | 8.7–10.8 | 2 | 3 |  |  |
| `list --json` | leansim | 10 | 0.2974 | 0.2815 | 0.3166 | 8.7–10.8 | 2 | 3 | 4.94x | 5.11x |
| `list --booted --json` | simslim | 10 | 1.4980 | 1.4568 | 1.5824 | 7–8.7 | 2 | 3 |  |  |
| `list --booted --json` | leansim | 10 | 0.3229 | 0.3004 | 0.3802 | 7–8.2 | 2 | 3 | 4.64x | 4.85x |
| `measure --json` | simslim | 10 | 0.7191 | 0.6430 | 0.7658 | 5.6–6.2 | 2 | 3 |  |  |
| `measure --json` | leansim | 10 | 0.1385 | 0.1330 | 0.1520 | 5.6–5.8 | 2 | 3 | 5.19x | 4.83x |
| `disk-plan --json` | simslim | 10 | 1.1019 | 1.0250 | 1.5768 | 8.7–10.5 | 2 | 3 |  |  |
| `disk-plan --json` | leansim | 10 | 0.5229 | 0.4940 | 0.5843 | 9.3–10.5 | 2 | 3 | 2.11x | 2.07x |
| `top --json` | simslim | 10 | 1.5996 | 1.3870 | 4.8063 | 5.6–12 | 2 | 3 |  |  |
| `top --json` | leansim | 10 | 1.0363 | 0.7664 | 2.8723 | 6.1–12 | 2 | 3 | 1.54x | 1.81x |
| `status --json` | simslim | 10 | 0.3688 | 0.3597 | 0.3945 | 6.2–6.7 | 2 | 3 |  |  |
| `status --json` | leansim | 10 | 0.2785 | 0.2671 | 0.2844 | 6.2–6.7 | 2 | 3 | 1.32x | 1.35x |
| `size --json` | simslim | 10 | 0.3831 | 0.3422 | 0.4975 | 10.5–11.7 | 2 | 3 |  |  |
| `size --json` | leansim | 10 | 0.4052 | 0.3501 | 0.4822 | 11–11.7 | 2 | 3 | 0.95x | 0.98x |
| `profiles --json` | simslim | 10 | 0.0042 | 0.0039 | 0.0074 | 10.8–11.3 | 2 | 3 |  |  |
| `profiles --json` | leansim | 10 | 0.0033 | 0.0031 | 0.0048 | 10.8–11.3 | 2 | 3 | 1.29x | 1.26x |

`list`, `list --booted`, `measure` and `disk-plan` are at least 2x faster by both ratios. The others are not, and `size` shows no gain.

## on and off (partial, busy Mac)

**Don't use these for a speed claim.** The run stopped after 13 of 20 planned runs, the Mac was busy, and load differed between the runs being compared.

| Command | Tool | Runs | Median (s) | Min (s) | Max (s) | Load | Pressure level | Booted sims | Median ratio | Min ratio |
|---|---|--:|--:|--:|--:|---|---|---|--:|--:|
| `on` | simslim | 3 | 5.1 | 3.9 | 6.3 | 8.4–25.8 | 1 | 2 |  |  |
| `on` | leansim | 3 | 6.4 | 4.4 | 7.5 | 15.6–61.8 | 1 | 2–3 | 0.80x | 0.87x |
| `off` | simslim | 3 | 9.5 | 5.4 | 16.7 | 10.9–15.1 | 1 | 2–3 |  |  |
| `off` | leansim | 4 | 15.8 | 5.7 | 17.4 | 13.4–35.9 | 1 | 2–4 | 0.60x | 0.95x |

leansim's median is slower for both. With 3 or 4 runs and this much spread, that shows neither a gain nor a reliable loss.
Most of the time, and most of the variation, is iOS booting. A full repeat on a quiet Mac is still to do.

## Files

- `reads.jsonl`: all 160 timed read-only runs, one per line, with load, pressure level and booted simulators.
- `on-off-partial.jsonl`: the 13 on/off runs, with the time of each output line. It starts with 20 earlier `profiles` runs from the same script, which are not in the tables.
- `machine.txt`: the system, and checksums of both binaries. Its load averages are from the start of the read-only runs.

Made with `bench/compare.py`. The read-only part used a copy that left out `verify`.
