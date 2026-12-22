#!/usr/bin/env python3
"""Tables for the output of bench/onoff.py: bench/onoff_summary.py <outdir> > results.md"""
import json, statistics as st, sys
R = [json.loads(l) for l in open(f'{sys.argv[1]}/runs.jsonl')]
rng = lambda x: f'{min(x):g}' if min(x) == max(x) else f'{min(x):g}–{max(x):g}'
def step(r):
    t = {m[:12]: s for s, m in r['lines']}
    return round(t['Booting the s'[:12]] - t['Reconfigurin'], 3) if 'Reconfigurin' in t and 'Booting the ' in t else None
def row(c, label, vals, rows, d=2):
    host = ' | '.join(rng([r[k] for r in rows]) for k in ('load', 'pressure', 'booted'))
    return f'| {c} | {label} | {len(vals)} | {st.median(vals):.{d}f} | {min(vals):.{d}f} | {max(vals):.{d}f} | {host} |'
H = '| Command | Tool | Runs | Median (s) | Min (s) | Max (s) | Load | Pressure level | Booted sims |\n|---|---|--:|--:|--:|--:|---|---|---|'
print('## on and off\n'); print(H.replace(' |\n', ' | Median ratio | Min ratio |\n', 1) + '--:|--:|')
for c in ('on', 'off'):
    v = {t: [r for r in R if r['part'] == 'onoff' and r['case'] == c and r['tool'] == t] for t in ('simslim', 'leansim')}
    s = {t: [r['s'] for r in x] for t, x in v.items()}
    for t in v:
        ratio = f" {st.median(s['simslim']) / st.median(s['leansim']):.2f}x | {min(s['simslim']) / min(s['leansim']):.2f}x |" if t == 'leansim' else ' | |'
        print(row(f'`{c}`', t, s[t], v[t]) + ratio)
print('\n### The step that writes the overrides\n\nTime from the "Reconfiguring" line to the "Booting" line.\n')
print(H.replace('Command', 'Command').replace('Median (s)', 'Median (s)'))
for c in ('on', 'off'):
    for t in ('simslim', 'leansim'):
        rows = [r for r in R if r['part'] == 'onoff' and r['case'] == c and r['tool'] == t and step(r) is not None]
        print(row(f'`{c}`', t, [step(r) for r in rows], rows, 3))
B = [r for r in R if r['part'] == 'boot']
print('\n## Stock and slim boots\n')
print('Boot is `simctl boot` plus `bootstatus -b`. The rest was read after a 60 s settle, with only that simulator booted:')
print('memory is the summed phys_footprint and CPU the summed %CPU of its processes, from `leansim measure --json`.\n')
print('| | Samples | Boot median (s) | Boot min–max (s) | Memory median (MiB) | Memory min–max (MiB) | Processes median | Processes min–max | CPU median (%) | CPU min–max (%) | Services off | Load | Pressure level | Booted sims |')
print('|---|--:|--:|--:|--:|--:|--:|--:|--:|--:|---|---|---|---|')
for kind in ('stock', 'slim'):
    rows = [r for r in B if r['case'] == kind]
    cols = [[r['s'] for r in rows], [r['measure']['bytes'] / 2**20 for r in rows], [r['measure']['processes'] for r in rows], [r['measure']['cpu'] for r in rows]]
    cells = []
    for c, d in zip(cols, (2, 0, 0, 0)):
        cells += [f'{st.median(c):.{d}f}', f'{min(c):.{d}f}–{max(c):.{d}f}']
    off = rng([r['status']['managedDisabled'] for r in rows]) + ' of ' + str(rows[0]['status']['managedTotal'])
    host = ' | '.join(rng([r[k] for r in rows]) for k in ('load', 'pressure', 'booted'))
    print(f"| {kind} | {len(rows)} | {' | '.join(cells)} | {off} | {host} |")
med = {k: {f: st.median([r['measure'][f] for r in B if r['case'] == k]) for f in ('bytes', 'processes', 'cpu')} for k in ('stock', 'slim')}
bt = {k: st.median([r['s'] for r in B if r['case'] == k]) for k in ('stock', 'slim')}
print(f"\nSlim against stock (medians): boot {bt['stock'] / bt['slim']:.2f}x faster, memory {med['stock']['bytes'] / med['slim']['bytes']:.2f}x less, "
      f"{med['stock']['processes'] - med['slim']['processes']:.0f} fewer processes, and CPU {med['stock']['cpu']:.0f}% against {med['slim']['cpu']:.0f}% (stock was still busy after the settle, so no ratio).")
