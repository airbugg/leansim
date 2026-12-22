#!/usr/bin/env python3
"""On/off timing of two tools, then stock against slim boots, on simulators made here and deleted at the end.

  bench/onoff.py <simslim> <leansim> <outdir> [--runs 8] [--samples 3] [--settle 60]

Part 1 alternates the tools run by run on one new simulator: each run is `off` then `on`, and every output line
is timed, so the step between "Reconfiguring" and "Booting" (writing the launchd overrides) can be read apart.
Part 2 boots a stock and a slimmed simulator in turn, timing `simctl boot` + `bootstatus -b`, and after a settle
saves `leansim measure` and `leansim top` for it, with only one of them booted at a time.
Before each boot it waits for normal memory pressure and 40 GB of free disk, and holds a pool boot slot.
Every run is one line in runs.jsonl with load, pressure and the number of booted simulators.
"""
import argparse, fcntl, json, os, signal, subprocess as sp, sys, time
ap = argparse.ArgumentParser(); ap.add_argument('old'); ap.add_argument('new'); ap.add_argument('out')
ap.add_argument('--runs', type=int, default=8); ap.add_argument('--samples', type=int, default=3); ap.add_argument('--settle', type=int, default=60)
a = ap.parse_args(); os.makedirs(a.out, exist_ok=True)
TOOLS = {'simslim': os.path.abspath(a.old), 'leansim': os.path.abspath(a.new)}; LS = TOOLS['leansim']
RT, DT = 'com.apple.CoreSimulator.SimRuntime.iOS-27-2', 'com.apple.CoreSimulator.SimDeviceType.iPhone-17'
SLOTS = os.path.expanduser('~/Library/Caches/simpool'); mine = []
def sh(*c): return sp.run(c, capture_output=True, text=True).stdout.strip()
def pressure(): return int(sh('sysctl', '-n', 'kern.memorystatus_vm_pressure_level'))
def disk(): s = os.statvfs(os.path.expanduser('~')); return s.f_bavail * s.f_frsize / 2**30
def booted(): return sh('xcrun', 'simctl', 'list', 'devices', 'booted').count('(Booted)')
def log(*m): print(time.strftime('%T'), *m, flush=True)
def ready():
    end = time.time() + 1800
    while pressure() != 1 or disk() < 40:
        if time.time() > end: raise SystemExit(f'host not ready after 30 min: pressure {pressure()}, disk {disk():.1f} GB')
        time.sleep(5)
class Slot:
    def __enter__(s):
        ready()
        while os.path.isdir(SLOTS):
            for n in (0, 1):
                s.f = open(f'{SLOTS}/boot{n}.lock', 'a')
                try: fcntl.flock(s.f, fcntl.LOCK_EX | fcntl.LOCK_NB); return
                except OSError: s.f.close()
            time.sleep(1)
    def __exit__(s, *_): getattr(s, 'f', None) and s.f.close()
def record(**r):
    r.update(load=round(os.getloadavg()[0], 1), pressure=pressure(), booted=booted(), disk_gb=round(disk(), 1), at=time.strftime('%T'))
    open(f'{a.out}/runs.jsonl', 'a').write(json.dumps(r) + '\n'); return r
def timed(cmd):
    t = time.perf_counter(); marks = []
    p = sp.Popen(cmd, stdout=sp.PIPE, stderr=sp.STDOUT, text=True)
    for l in p.stdout: marks.append((round(time.perf_counter() - t, 3), l.strip()[:70]))
    rc = p.wait(); return round(time.perf_counter() - t, 3), rc, marks
def create(name):
    ready(); u = sh('xcrun', 'simctl', 'create', f'leansim-bench-{name}', DT, RT); assert len(u) == 36, u; mine.append(u); log('created', name, u); return u
def quiet(*c): sp.run(c, stdout=sp.DEVNULL, stderr=sp.DEVNULL, check=True)
signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
try:
    open(f'{a.out}/machine.txt', 'w').write('\n'.join([sh('sw_vers'), sh('sysctl', '-n', 'machdep.cpu.brand_string', 'hw.memsize'), sh('uptime'),
        *(f'{k} {sh("shasum", "-a", "256", p).split()[0]} {sh(p, "version")}' for k, p in TOOLS.items())]) + '\n')
    u = create('onoff')
    with Slot(): quiet(TOOLS['simslim'], 'on', u)   # first boot, so every timed run starts from a warm slim simulator
    time.sleep(30)
    for i in range(a.runs):
        for tool in (('simslim', 'leansim') if i % 2 == 0 else ('leansim', 'simslim')):
            for cmd in ('off', 'on'):
                with Slot():
                    s, rc, marks = timed([TOOLS[tool], cmd, u])
                r = record(part='onoff', case=cmd, tool=tool, round=i, s=s, rc=rc, lines=marks); log(cmd, tool, s, 'load', r['load'])
                if rc: raise SystemExit(f'{tool} {cmd} exit {rc}: {marks[-3:]}')
                time.sleep(10)
    quiet('xcrun', 'simctl', 'shutdown', u); quiet('xcrun', 'simctl', 'delete', u); mine.remove(u); log('deleted', u)
    sims = {'stock': create('stock'), 'slim': create('slim')}
    for kind, v in sims.items():   # first boots are slower; keep them out of the samples
        with Slot():
            quiet('xcrun', 'simctl', 'boot', v); quiet('xcrun', 'simctl', 'bootstatus', v, '-b')
            if kind == 'slim': quiet(LS, 'on', v)
        quiet('xcrun', 'simctl', 'shutdown', v)
    for i in range(a.samples):
        for kind in (('stock', 'slim') if i % 2 == 0 else ('slim', 'stock')):
            v = sims[kind]
            with Slot():
                t = time.perf_counter(); quiet('xcrun', 'simctl', 'boot', v); quiet('xcrun', 'simctl', 'bootstatus', v, '-b'); s = round(time.perf_counter() - t, 3)
            time.sleep(a.settle)
            m = json.loads(sh(LS, 'measure', v, '--json')); top = json.loads(sh(LS, 'top', '--json'))
            st = json.loads(sh(LS, 'status', v, '--json'))
            r = record(part='boot', case=kind, tool='simctl', round=i, s=s, rc=0, measure=m, top=top, status=st); log('boot', kind, s, 'load', r['load'])
            quiet('xcrun', 'simctl', 'shutdown', v); time.sleep(10)
finally:
    signal.signal(signal.SIGTERM, signal.SIG_IGN); signal.signal(signal.SIGINT, signal.SIG_IGN)
    for u in mine: sp.run(['xcrun', 'simctl', 'shutdown', u], capture_output=True); log('deleted' if sp.run(['xcrun', 'simctl', 'delete', u]).returncode == 0 else 'NOT DELETED', u)
