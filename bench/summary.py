#!/usr/bin/env python3
"""Turn the raw output of bench/run.sh into markdown: bench/summary.py <rawdir> [<other rawdir>]

With a second directory, adds its mean and the speedup of the second over the first.
"""
import csv, json, pathlib, statistics, sys

ORDER = """profiles ref-simctl-list on-first-boot on-cold on-noop on-no-reboot enable-icloud disable-icloud off
list-1 status-1 measure-1 top-1 list-4 status-4 measure-4 top-4""".split()


def walls(raw, case):
    path = raw / f"{case}.json"
    if not path.exists():
        return None
    runs = json.loads(path.read_text())["results"][0]["measurements"]
    return [r["time_wall_clock"]["value"] for r in runs]


def fmt(s):
    return f"{s * 1000:.1f} ms" if s < 1 else f"{s:.2f} s"


def main():
    raws = [pathlib.Path(a) for a in sys.argv[1:3]]
    if not raws:
        sys.exit(__doc__)
    a = raws[0]
    cond = {}
    if (a / "conditions.tsv").exists():
        cond = {r["case"]: r for r in csv.DictReader((a / "conditions.tsv").open(), delimiter="\t")}
    head = ["case", "runs", "mean", "stdev", "min", "max", "sims booted on host", "1-min load"]
    if len(raws) == 2:
        head += ["other mean", "speedup"]
    print("| " + " | ".join(head) + " |\n|" + "---|" * len(head))
    for case in ORDER:
        w = walls(a, case)
        if not w:
            continue
        c = cond.get(case, {})
        row = [case, len(w), fmt(statistics.mean(w)), fmt(statistics.stdev(w)) if len(w) > 1 else "-",
               fmt(min(w)), fmt(max(w)), c.get("booted_sims", "?"), (c.get("load_1_5_15", "?").split() or ["?"])[0]]
        if len(raws) == 2:
            o = walls(raws[1], case)
            row += [fmt(statistics.mean(o)), f"{statistics.mean(w) / statistics.mean(o):.1f}x"] if o else ["-", "-"]
        print("| " + " | ".join(map(str, row)) + " |")
    print("\n| memory after settling | processes | footprint |\n|---|---|---|")
    for raw in raws:
        for state in ("stock", "slim"):
            p = raw / f"memory-{state}.json"
            if p.exists():
                m = json.loads(p.read_text())
                m = m.get("measurement", m)
                print(f"| {raw.name if len(raws) == 2 else ''} {state} | {m['processes']} | {m['bytes'] / 2**20:.0f} MiB |")


main()
