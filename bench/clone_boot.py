#!/usr/bin/env python3
"""Compares two leansim builds on making one slim, booted clone that lists its apps.

  bench/clone_boot.py <udid of a shut-down simulator> <old leansim> <new leansim> --out results.json [--pairs 5]

Each run is `leansim pool up -n 1` (clone and first boot), `simctl listapps`, then `leansim pool down`. The builds take
turns. A run also records every change to the clone's app database and the CPU time its processes had used when the
apps were listed, and checks that each app and container the clone lists exists inside the clone. Runs that fail are recorded and repeated, twice at most.

Exit codes: 0 all runs valid and every clone has the same, correct apps; 1 not so, or a clone is left; 3 memory pressure never calmed down.
"""
import argparse, contextlib, ctypes, json, os, plistlib, re, secrets, signal, statistics, subprocess, sys, threading
import time
from pathlib import Path
from urllib.parse import unquote, urlparse

XCRUN = "/usr/bin/xcrun"
DEVICES = Path.home() / "Library/Developer/CoreSimulator/Devices"
UDID = re.compile(r"[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")
SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)


class Invalid(Exception): pass


def run(*args, timeout=300):
    done = subprocess.run([str(a) for a in args], capture_output=True, timeout=timeout)
    if done.returncode:
        raise Invalid(f"{' '.join(map(str, args[:4]))}: {(done.stderr or done.stdout).decode(errors='replace').strip()}")
    return done.stdout


def pool_up(leansim, source, name):
    """Like `run`, but asks leansim to stop when it takes too long, so that it can delete its clone."""
    p = subprocess.Popen([leansim, "pool", "up", source, "--name", name, "-n", "1", "--json"],
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    try:
        try:
            out, err = p.communicate(timeout=300)
        except subprocess.TimeoutExpired:
            p.send_signal(signal.SIGINT)
            p.communicate(timeout=120)
            raise Invalid("`pool up` took over 300 s")
    except BaseException:
        if p.poll() is None:
            p.send_signal(signal.SIGINT)
            try:
                p.communicate(timeout=120)
            except subprocess.TimeoutExpired:
                p.kill()
                p.wait()
        raise
    if p.returncode:
        raise Invalid(f"pool up: {err.decode(errors='replace').strip()}")
    return json.loads(out)


def leftovers(name, before):
    """New simulators of this run, one that `pool up` had not renamed yet included."""
    listed = json.loads(run(XCRUN, "simctl", "list", "devices", "-j"))["devices"]
    return [d["udid"] for ds in listed.values() for d in ds
            if d["udid"] not in before and (d["name"] == name or d["name"].startswith('leansim clone '))]


def wait_for_calm():
    """Ten seconds in a row at normal memory pressure, within five minutes."""
    calm, end = 0, time.monotonic() + 300
    while calm < 10:
        if time.monotonic() > end:
            return False
        level = int(run("/usr/sbin/sysctl", "-n", "kern.memorystatus_vm_pressure_level"))
        calm = calm + 1 if level == 1 else 0
        time.sleep(1)
    return True


def databases(udid):
    """Size, time, file number and stored checksum of each app database. Empty while there is none."""
    found = {}
    for path in (DEVICES / udid / "data/var/db/lsd").glob("com.apple.LaunchServices-*.csstore"):
        with contextlib.suppress(FileNotFoundError):
            with path.open("rb") as f:
                head, info = f.read(8), os.fstat(f.fileno())
            found[path.name] = [info.st_ino, info.st_size, info.st_mtime, head[6:8][::-1].hex()]
    return found


class Usage(ctypes.Structure):
    """rusage_info_v1 from <sys/resource.h>. Times are in Mach ticks."""
    _fields_ = [("uuid", ctypes.c_uint8 * 16)] + [(n, ctypes.c_uint64) for n in (
        "user", "system", "idle_wakeups", "wakeups", "pageins", "wired", "resident", "footprint", "started", "exited",
        "child_user", "child_system", "child_idle_wakeups", "child_wakeups", "child_pageins", "child_elapsed")]


def cpu_seconds(udid):
    """CPU time of the simulator's launchd_sim and everything under it, processes that have ended included."""
    children, root = {}, None
    for line in run("/bin/ps", "-axo", "pid=,ppid=,args=").decode(errors="replace").splitlines():
        pid, parent, args = line.split(None, 2)
        children.setdefault(int(parent), []).append(int(pid))
        if args.startswith("launchd_sim ") and udid.lower() in args.lower():
            root = int(pid)
    if root is None:
        return None
    libc, base, ticks, todo = ctypes.CDLL(None), (ctypes.c_uint32 * 2)(), 0, [root]
    libc.mach_timebase_info(base)
    while todo:
        pid, usage = todo.pop(), Usage()
        todo += children.get(pid, [])
        if libc.proc_pid_rusage(pid, 1, ctypes.byref(usage)) == 0:
            ticks += usage.user + usage.system + usage.child_user + usage.child_system
    return round(ticks * base[0] / base[1] / 1e9, 2)


class Watch(threading.Thread):
    def __init__(self, start):
        super().__init__(daemon=True)
        self.before = {p.name for p in DEVICES.iterdir()}
        self.start_time, self.udid, self.seen, self.done = start, None, [], threading.Event()

    def run(self):
        while not self.done.wait(0.05):
            if self.udid is None:
                new = [p.name for p in DEVICES.iterdir() if UDID.fullmatch(p.name) and p.name not in self.before]
                self.udid = new[0] if len(new) == 1 else None
            else:
                now = databases(self.udid)
                if not self.seen or self.seen[-1][1] != now:
                    self.seen.append([round(time.monotonic() - self.start_time, 2), now])


def apps(listing, udid):
    """What each app is, and every path that is missing or lies outside the clone."""
    root = (DEVICES / udid).resolve()
    found, wrong = [], []
    for app, v in sorted(listing.items()):
        kind = v.get("ApplicationType")
        path = Path(v.get("Path", "/nowhere"))
        # Containers are named at random, so only the app's own file name can be compared between clones.
        found.append([app, kind, v.get("CFBundleVersion"), path.name, sorted(v.get("GroupContainers", {}))])
        inside = [v[k] for k in ("DataContainer",) if k in v] + list(v.get("GroupContainers", {}).values())
        inside = [Path(unquote(urlparse(u).path)) for u in inside] + ([path] if kind == "User" else [])
        wrong += [f"{app}: {p}" for p in [path, *inside] if not p.exists()]
        wrong += [f"{app}: {p}" for p in inside if p.exists() and not p.resolve().is_relative_to(root)]
    return found, wrong


def one(leansim, source):
    name = f"clone-boot-{secrets.token_hex(4)}"
    start = time.monotonic()
    watch = Watch(start)
    watch.start()
    try:
        outcome = pool_up(leansim, source, name)
        booted = time.monotonic()
        if len(outcome["ready"]) != 1:
            raise Invalid(f"no member is ready: {outcome}")
        udid = outcome["ready"][0]
        raw = run(XCRUN, "simctl", "listapps", udid)
        ready = time.monotonic()
        cpu = cpu_seconds(udid)
        listing = plistlib.loads(subprocess.run(["/usr/bin/plutil", "-convert", "xml1", "-o", "-", "-"], input=raw,
                                                capture_output=True, check=True).stdout)
        time.sleep(5)  # a late rebuild would show here
        watch.done.set()
        watch.join()
        if watch.udid != udid:
            raise Invalid("another simulator was made at the same time, so the app database was not watched")
        found, wrong = apps(listing, udid)
        return {"up_s": round(booted - start, 2), "ready_s": round(ready - start, 2), "cpu_s": cpu,
                "databases": watch.seen, "apps": found, "wrong_paths": wrong}
    finally:
        watch.done.set()
        old = [signal.signal(s, signal.SIG_IGN) for s in SIGNALS]
        # Its own session, so that Ctrl-C doesn't reach it.
        down = subprocess.run([leansim, "pool", "down", name], capture_output=True, text=True, start_new_session=True)
        for s, handler in zip(SIGNALS, old):
            signal.signal(s, handler)
        left = leftovers(name, watch.before)
        if left or (down.returncode and "no pool" not in down.stderr.lower()):
            sys.exit(f"Not cleaned up: pool {name}, simulators {left}. {down.stderr.strip()}")


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("source"), p.add_argument("old"), p.add_argument("new")
    p.add_argument("--pairs", type=int, default=5)
    p.add_argument("--out", type=Path, required=True)
    a = p.parse_args()
    for s in SIGNALS:
        signal.signal(s, lambda number, _: sys.exit(128 + number))
    runs, invalid = [], []
    save = lambda: a.out.write_text(json.dumps({"runs": runs, "invalid": invalid}, indent=1))
    while len(runs) < 2 * a.pairs:
        i = len(runs)
        side = ("old", "new")[(i + i // 2) % 2]
        if not wait_for_calm():
            print(f"Stopped before run {i + 1}: memory pressure stayed above normal.")
            return 3
        facts = {"build": side, "at": time.strftime("%FT%TZ", time.gmtime()), "load": os.getloadavg()[0]}
        try:
            r = facts | one(getattr(a, side), a.source)
        except (Invalid, subprocess.SubprocessError, ValueError) as e:
            invalid.append(facts | {"reason": str(e)})
            save()
            print(f"{i + 1:2} {side}: invalid, {e}", flush=True)
            if len(invalid) > 2:
                return 1
            continue
        runs.append(r)
        save()
        print(f"{i + 1:2} {side}: booted {r['up_s']} s, apps listed {r['ready_s']} s, CPU {r['cpu_s']} s, "
              f"{len(r['wrong_paths'])} wrong paths")
        for at, files in r["databases"]:
            print(f"     {at:6} s: {files or 'no app database'}", flush=True)
    for key in ("up_s", "ready_s", "cpu_s"):
        for side in ("old", "new"):
            v = [r[key] for r in runs if r["build"] == side and r[key] is not None]
            if v:
                print(f"{key} {side}: median {statistics.median(v):.2f}, {min(v)} to {max(v)}")
    bad = [i + 1 for i, r in enumerate(runs) if r["apps"] != runs[0]["apps"] or r["wrong_paths"]]
    print(f"Other apps than in run 1, or wrong paths, in runs {bad}." if bad else "Every clone has the same, correct apps.")
    return int(bool(bad))


if __name__ == "__main__":
    sys.exit(main())
