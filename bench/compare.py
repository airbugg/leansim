#!/usr/bin/env python3
"""Compare two simslim-compatible tools, alternating them run by run on the same new simulators.

  bench/compare.py <old> <new> <outdir> [--fast 10] [--slow 5] [--load 12] [--reads UDID]

Only simulators made here (leansim-bench-cmp-*) are changed, and they are deleted at the end. Before each
run it waits (at most 3 minutes) for load below --load, and always for normal memory pressure and 40 GB of free disk.
Every run is one line in runs.jsonl: seconds, load, pressure, booted simulators and, for on/off, the time
of each output line. launchd.log and disabled.plist are kept for each on/off boot.
"2x" is claimed only when both median/median and min/min are at least 2.
"""
import argparse, fcntl, json, os, shutil, signal, statistics as st, subprocess as sp, sys, threading, time
ap = argparse.ArgumentParser(); ap.add_argument('old'); ap.add_argument('new'); ap.add_argument('out')
ap.add_argument('--fast', type=int, default=10); ap.add_argument('--slow', type=int, default=5); ap.add_argument('--load', type=float, default=12)
ap.add_argument('--reads', metavar='UDID', help='only time read-only commands on this booted simulator; boots and changes nothing, so it does not wait for memory')
a = ap.parse_args(); os.makedirs(a.out, exist_ok=True)
TOOLS = {'simslim': os.path.abspath(a.old), 'leansim': os.path.abspath(a.new)}
RT, DT = 'com.apple.CoreSimulator.SimRuntime.iOS-27-2', 'com.apple.CoreSimulator.SimDeviceType.iPhone-17'
SLOTS = os.path.expanduser('~/Library/Caches/simpool'); mine = []; rows = []
def sh(*c): return sp.run(c, capture_output=True, text=True).stdout.strip()
def pressure(): return int(sh('sysctl', '-n', 'kern.memorystatus_vm_pressure_level'))
def disk(): s = os.statvfs(os.path.expanduser('~')); return s.f_bavail * s.f_frsize / 2**30
def ready():
    end = time.time() + 180
    while (not a.reads and (pressure() != 1 or disk() < 40)) or (os.getloadavg()[0] > a.load and time.time() < end): time.sleep(3)
class Slot:
    def __enter__(s):
        while os.path.isdir(SLOTS):
            for n in (0, 1):
                s.f = open(f'{SLOTS}/boot{n}.lock', 'a')
                try: fcntl.flock(s.f, fcntl.LOCK_EX | fcntl.LOCK_NB); return
                except OSError: s.f.close()
            time.sleep(1)
    def __exit__(s, *_): getattr(s, 'f', None) and s.f.close()
def run(case, tool, args, lines=False, ok=(0, 1)):
    ready(); load, pr = os.getloadavg()[0], pressure()
    booted = sh('xcrun', 'simctl', 'list', 'devices', 'booted').count('(Booted)'); marks = []
    t = time.perf_counter()
    if lines:
        p = sp.Popen([TOOLS[tool], *args], stdout=sp.PIPE, stderr=sp.STDOUT, text=True)
        for l in p.stdout: marks.append((round(time.perf_counter() - t, 2), l.strip()[:60]))
        rc = p.wait()
    else: rc = sp.run([TOOLS[tool], *args], stdout=sp.DEVNULL, stderr=sp.DEVNULL).returncode
    s = time.perf_counter() - t
    r = dict(case=case, tool=tool, s=round(s, 4), rc=rc, load=round(load, 1), pressure=pr, booted=booted, lines=marks, at=time.strftime('%T')); rows.append(r)
    open(f'{a.out}/runs.jsonl', 'a').write(json.dumps(r) + '\n')
    if rc not in ok: raise SystemExit(f'{case} {tool} exit {rc}')
def order(i): return ('simslim', 'leansim') if i % 2 == 0 else ('leansim', 'simslim')
def pair(case, n, args, warm=True, **k):
    if warm:
        for t in TOOLS.values(): sp.run([t, *args], stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    for i in range(n):
        for t in order(i): run(case, t, args, **k)
def create():
    ready(); u = sh('xcrun', 'simctl', 'create', f'leansim-bench-cmp-{len(mine) + 1}', DT, RT); assert len(u) == 36; mine.append(u); return u
def quiet(*c): sp.run(c, stdout=sp.DEVNULL, stderr=sp.DEVNULL, check=True)
def keep(u, name):
    d = f'/private/var/tmp/com.apple.CoreSimulator.SimDevice.{u}'
    for f in ('launchd.log', 'disabled.plist'):
        try: shutil.copy(f'{d}/{f}', f'{a.out}/{name}.{f}')
        except OSError as e: print('not kept', name, f, e)
def reads(tag, u):
    for c, args in dict(list=['list', '--json'], booted=['list', '--booted', '--json'], status=['status', u, '--json'], verify=['verify', u, '--json'],
                        measure=['measure', u, '--json'], top=['top', '--json'], size=['size', u, '--json'], plan=['disk-plan', u, '--json']).items(): pair(f'{c}-{tag}', a.fast, args)
def report():
    print(f'{"case":<18}{"n":>3} {"simslim med (min-max)":>26} {"leansim med (min-max)":>26} {"median":>7} {"min":>6}  load')
    for c in dict.fromkeys(r['case'] for r in rows):
        v = {t: [r['s'] for r in rows if r['case'] == c and r['tool'] == t] for t in TOOLS}
        if not all(v.values()): continue
        o, n = v['simslim'], v['leansim']; m, k = st.median(o) / st.median(n), min(o) / min(n); L = [r['load'] for r in rows if r['case'] == c]
        f = lambda x: f'{st.median(x):.3f} ({min(x):.3f}-{max(x):.3f})'
        print(f'{c:<18}{len(n):>3} {f(o):>26} {f(n):>26} {m:>6.2f}x {k:>5.2f}x  {min(L):.0f}-{max(L):.0f} {"2x" if m >= 2 and k >= 2 else ""}')
signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
try:
    open(f'{a.out}/machine.txt', 'w').write('\n'.join([sh('sw_vers'), sh('sysctl', '-n', 'machdep.cpu.brand_string', 'hw.memsize'), sh('uptime'), *(f'{k} {sh("shasum", "-a", "256", p)}' for k, p in TOOLS.items())]))
    pair('profiles', a.fast, ['profiles', '--json'])
    if a.reads: reads('now', a.reads); sys.exit()
    u = create()
    with Slot(): quiet(TOOLS['simslim'], 'on', u)
    time.sleep(30)
    for i in range(a.slow):
        for t in order(i):
            for c in ('off', 'on'):
                with Slot(): run(c, t, [c, u], lines=True)
                keep(u, f'{c}.{i}.{t}'); time.sleep(12)
    pair('on-noop', a.slow, ['on', u])
    for i in range(a.slow):
        for t in order(i): run('enable', t, ['enable', u, 'icloud', '--json']); run('disable', t, ['disable', u, 'icloud', '--json'])
    time.sleep(10); reads('1sim', u)
    for _ in range(3):
        v = create()
        with Slot(): quiet(TOOLS['simslim'], 'on', v)
    time.sleep(30); reads('4sims', u)
finally:
    signal.signal(signal.SIGTERM, signal.SIG_IGN); signal.signal(signal.SIGINT, signal.SIG_IGN)
    report()
    for u in mine: sp.run(['xcrun', 'simctl', 'shutdown', u], capture_output=True); print('deleted' if sp.run(['xcrun', 'simctl', 'delete', u]).returncode == 0 else 'NOT DELETED', u)
