#!/usr/bin/env python3
"""Checks `leansim pool` on real simulators that it creates and deletes itself.

  tests/pool/accept.py <leansim> [--max 3] [--keep-going] [--out results.json]

Exit codes: 0 every step passed, 1 a step or the cleanup failed, 2 wrong arguments, 3 not run (memory, disk or no
simulator to use), 4 nothing failed but leansim's memory or disk guard stopped a step, 128+n ended by signal n.

Other simulators on the Mac are only listed. A simulator is deleted only if it was not there at the start and its
name is a random one this run chose, or a clone label from the record of this run's pool.
"""
import argparse, collections, hashlib, json, os, plistlib, pwd, re, secrets, signal, subprocess, sys, tempfile, time
from pathlib import Path

HOME = Path(pwd.getpwuid(os.getuid()).pw_dir)
XCRUN = "/usr/bin/xcrun"
STORES = Path("/private/var/tmp")
LATE_CLONE = 61  # LATE_CLONE in record.rs, plus one second for rounding
SETTLE = 60
APP_WAIT = 2
MIN_DISK = 10 << 30
APP = "com.apple.Preferences"
UDID = re.compile(r"[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")
GUARD = re.compile(r"memory pressure is (at the warning level|critical)|GiB of disk is free")
GUARDED = "stopped by the guard"
CODES = {"passed": 0, "failed": 1, "not run": 3, GUARDED: 4}

Done = collections.namedtuple("Done", "code out err")
signalled = []


class Failed(Exception): pass
class Guard(Exception): pass
class NotRun(Exception): pass
class Stop(Exception): pass


def check(ok, message):
    if not ok:
        raise Failed(message)


def pressure():
    return int(subprocess.run(["/usr/sbin/sysctl", "-n", "kern.memorystatus_vm_pressure_level"],
                              capture_output=True, text=True, check=True).stdout)


def disk_free():
    s = os.statvfs(HOME)
    return s.f_bavail * s.f_frsize


def has_child(parent, *texts):
    """Whether a child of this process has one of the texts in its command line."""
    ps = subprocess.run(["/bin/ps", "-axo", "ppid=,command="], capture_output=True, text=True).stdout
    rows = (line.split(None, 1) for line in ps.splitlines())
    return any(len(r) == 2 and r[0] == str(parent) and any(t in r[1] for t in texts) for r in rows)


def differences(old, new):
    lines = []
    for key in sorted(old.keys() | new.keys()):
        if old.get(key) != new.get(key):
            lines.append(f"{key}: {old.get(key, 'absent')} -> {new.get(key, 'absent')}")
    more = [f"and {len(lines) - 5} more"] if len(lines) > 5 else []
    return "; ".join(lines[:5] + more)


def choose_simulator(found):
    """The newest usable iOS runtime and its newest plain iPhone."""
    runtimes = [r for r in found["runtimes"] if r.get("isAvailable") and ".SimRuntime.iOS-" in r["identifier"]]
    if not runtimes:
        raise NotRun("no iOS runtime is installed")
    runtime = max(runtimes, key=lambda r: [int(n) for n in re.findall(r"\d+", r["version"])])
    types = runtime.get("supportedDeviceTypes") or found["devicetypes"]
    phones = [t for t in types if t["name"].startswith("iPhone")]
    if not phones:
        raise NotRun(f"no iPhone type for {runtime['name']}")

    def rank(phone):
        plain = re.fullmatch(r"iPhone (\d+)", phone["name"])
        return int(plain[1]) if plain else 0
    return runtime, max(phones, key=rank)


class Run:
    def __init__(self, args):
        self.leansim_path = os.path.abspath(args.leansim)
        self.args = args
        base = "leansim-accept-" + secrets.token_hex(6)
        self.pool, self.golden_name, self.other_name = base + "-pool", base + "-golden", base + "-renamed"
        self.root = HOME / "Library/Application Support/leansim/pools"
        self.before, self.created, self.labels = {}, {}, set()
        self.golden = self.fingerprint = None
        self.cleaning = False
        self.step = {}
        self.results = {"status": "running", "pool": self.pool, "maxMembers": args.max, "steps": [], "created": self.created}

    # Commands

    def run(self, *cmd, limit=300, tick=None, log=True, finish=False):
        """Waits for one command. `finish`: a signal to this script waits for it too."""
        start = time.monotonic()
        with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
            # In its own session, so Ctrl-C reaches only this script, which then ends the command.
            p = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=out, stderr=err, start_new_session=True)
            try:
                while p.poll() is None:
                    if tick:
                        tick(p.pid)
                    if signalled and not self.cleaning and not finish:
                        raise Stop
                    if time.monotonic() - start > limit:
                        raise Failed(f"{' '.join(cmd[1:4])} took longer than {limit} s")
                    time.sleep(0.02)
            finally:
                if p.poll() is None:
                    p.send_signal(signal.SIGINT)
                    try:
                        p.wait(60)
                    except subprocess.TimeoutExpired:
                        p.kill()
                        p.wait()
                if log:
                    self.step.setdefault("commands", []).append({
                        "command": [os.path.basename(cmd[0]), *cmd[1:]], "exit": p.returncode,
                        "seconds": round(time.monotonic() - start, 2)})
            texts = []
            for f in (out, err):
                f.seek(0)
                texts.append(f.read().decode(errors="replace"))
        return Done(p.returncode, *texts)

    def ok(self, *cmd, **kw):
        r = self.run(*cmd, **kw)
        check(r.code == 0, f"{' '.join(cmd[1:4])} exited {r.code}: {(r.err or r.out).strip()[-600:]}")
        return r.out

    def simctl(self, *args, **kw):
        return self.ok(XCRUN, "simctl", *args, **kw)

    def leansim(self, *args, **kw):
        return self.ok(self.leansim_path, *args, **kw)

    def sleep(self, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end:
            if signalled and not self.cleaning:
                raise Stop
            time.sleep(0.05)

    # What exists, and what is ours

    def devices(self):
        """Every simulator in the default set, after noting the ones this run made."""
        found = json.loads(self.simctl("list", "-j", "devices", log=False))["devices"]
        devices = {d["udid"]: {"name": d["name"], "state": d["state"], "runtime": runtime}
                   for runtime, ds in found.items() for d in ds}
        self.data = {d["udid"]: d.get("dataPath") for ds in found.values() for d in ds}
        self.note()
        ours = {self.pool, self.golden_name, self.other_name} | self.labels
        for udid, d in devices.items():
            if udid not in self.before and d["name"] in ours:
                self.created.setdefault(udid, d["name"])
        return devices

    def record(self):
        try:
            return json.loads((self.root / self.pool / "pool.json").read_text())
        except FileNotFoundError:
            return None

    def stages(self):
        return (self.record() or {}).get("members", [])

    def note(self, _=None):
        """Remember the clone labels on record. leansim writes each one before it starts that clone."""
        self.labels.update(m["label"] for m in self.stages() if "label" in m)

    def strays(self, devices):
        """New half-made clones that neither our record nor another pool's record has."""
        records = []
        for path in self.root.glob("*/pool.json"):
            try:
                records.append(path.read_text())
            except OSError:
                pass  # Another pool went down meanwhile.
        return [u for u, d in devices.items() if u not in self.before and d["name"].startswith("leansim clone ")
                and not any(d["name"] in r or u in r for r in records)]

    def create(self, name):
        kind = self.results["deviceType"], self.results["runtime"]
        udid = self.simctl("create", name, *kind, finish=True).strip()
        check(UDID.fullmatch(udid) and udid not in self.before, f"simctl create returned {udid!r}")
        self.created[udid] = name
        self.save()
        return udid

    def delete(self, udid):
        if udid in self.before or udid not in self.created or not UDID.fullmatch(udid):
            raise Failed(f"refusing to delete {udid}: this run did not create it")
        d = self.devices().get(udid)
        if d is None:
            return
        if d["state"] != "Shutdown":
            self.run(XCRUN, "simctl", "shutdown", udid)
        self.simctl("delete", udid)

    # Pool commands

    def command(self, *args, tick=None):
        r = self.run(self.leansim_path, "pool", *args, "--json", limit=1800, tick=tick or self.note)
        self.devices()
        return r, json.loads(r.out) if r.out.strip() else None

    def judge(self, r, out):
        """Accepts only a command that did all it was asked to."""
        check(out is not None, f"exited {r.code}: {r.err.strip()[-600:]}")
        problems = out["failed"] + out["leftAlone"]
        check(not problems, "; ".join(f"{p.get('udid', 'no UDID')}: {p['reason']}" for p in problems))
        stopped = out.get("stopped", "")
        if GUARD.search(stopped):
            raise Guard(f"{stopped} ({len(out['ready'])} of {out['wanted']} ready)")
        check(r.code == 0 and not stopped, f"exited {r.code}: {stopped or r.err.strip()[-600:]}")
        check(len(out["ready"]) == out["wanted"], f"{len(out['ready'])} of {out['wanted']} ready")
        return out

    def up_command(self, count, tick=None):
        return self.command("up", self.golden, "--name", self.pool, "-n", str(count), tick=tick)

    def up(self, count):
        out = self.judge(*self.up_command(count))
        ids = self.members(count)
        check(sorted(out["ready"]) == sorted(ids), f"reported {out['ready']}, recorded {ids}")
        return out, ids

    def members(self, count):
        """The UDIDs of a pool that is complete: recorded, booted, named after it, and nothing else around."""
        devices, record = self.devices(), self.record()
        check(record, "the pool has no record")
        check(all(m["stage"] == "ready" for m in record["members"]), f"unfinished members: {record['members']}")
        ids = [m["udid"] for m in record["members"]]
        check(len(ids) == count == record["count"], f"wanted {count} members, the record has {len(ids)}")
        named = [u for u, d in devices.items() if d["name"].casefold() == self.pool.casefold()]
        check(sorted(named) == sorted(ids), f"named after the pool: {named}, recorded: {ids}")
        down = [u for u in ids if devices[u]["state"] != "Booted"]
        check(not down, f"not booted: {down}")
        strays = self.strays(devices)
        check(not strays, f"clones that are on no record: {strays}")
        return ids

    def gone(self, ids):
        devices = self.devices()
        left = [u for u in ids if u in devices]
        check(not left, f"not deleted: {left}")

    def wait_for_late_clone(self):
        """Whether the record still waits for an interrupted clone. Then it sleeps until leansim gives up on it."""
        lost = [m.get("lostSince") or time.time() for m in self.stages() if m["stage"] == "cloning"]
        if lost:
            self.sleep(max(1, max(lost) + LATE_CLONE - time.time()))
        return bool(lost)

    def recover(self, count, keep=()):
        """Repeats one `pool up` until the record holds only ready members. Its first run must already succeed.
        Returns the members and what was deleted."""
        problems, deleted = [], []
        for _ in range(4):
            try:
                deleted += self.judge(*self.up_command(count))["deleted"]
            except Failed as e:
                problems.append(str(e))
                self.sleep(2)
            if not self.wait_for_late_clone() and all(m["stage"] == "ready" for m in self.stages()):
                break
        check(not problems, f"`pool up` failed {len(problems)} times before it recovered: {problems[:1]}")
        ids = self.members(count)
        check(set(keep) <= set(ids), f"replaced a ready member: had {keep}, has {ids}")
        return ids, deleted

    def ensure(self, count):
        try:
            return self.members(count)
        except Failed:
            return self.recover(count)[0]

    def take_down(self):
        for _ in range(4):
            r, out = self.command("down", self.pool)
            if not self.wait_for_late_clone():
                break
        return r, out

    def all_ready(self, ids):
        status = json.loads(self.leansim("pool", "status", self.pool, "--json"))
        check(sorted(m.get("udid", "") for m in status["members"]) == sorted(ids), f"status shows {status['members']}")
        check(all(m["state"] == "ready" for m in status["members"]), f"status shows {status['members']}")
        for udid in ids:
            self.leansim("verify", udid)
        return status

    # The golden simulator

    def golden_print(self):
        d = self.devices().get(self.golden)
        check(d, "the golden simulator is gone")
        folder = Path(self.data[self.golden]).parent
        found = {"simctl": d, "device.plist": plistlib.loads((folder / "device.plist").read_bytes())}
        store = STORES / f"com.apple.CoreSimulator.SimDevice.{self.golden}/disabled.plist"
        found["launchd store"] = hashlib.sha256(store.read_bytes()).hexdigest() if store.exists() else None
        for top, dirs, files in os.walk(folder):
            for name in dirs + files:
                path = Path(top, name)
                key = str(path.relative_to(folder))
                if key == "device.plist":
                    continue
                s = path.lstat()
                found[key] = [s.st_mode] if name in dirs else [s.st_mode, s.st_size, s.st_mtime_ns]
        return found

    def golden_unchanged(self):
        now = self.golden_print()
        check(now == self.fingerprint, f"the golden simulator changed: {differences(self.fingerprint, now)}")

    # Steps

    def prepare(self):
        self.golden = self.create(self.golden_name)
        self.leansim("on", self.golden, limit=1800)
        self.leansim("shutdown", self.golden)
        for _ in range(30):
            last, self.fingerprint = self.fingerprint, self.golden_print()
            if last == self.fingerprint and last["simctl"]["state"] == "Shutdown":
                return
            self.sleep(1)
        raise Failed(f"the golden simulator does not settle: {differences(last, self.fingerprint)}")

    def up_two(self):
        _, ids = self.up(2)
        self.step["members"] = {}
        for udid in ids:
            self.leansim("verify", udid)
            memory = json.loads(self.leansim("measure", udid, "--json"))
            check(memory["processes"] > 0 and memory["bytes"] > 0, f"nothing measured for {udid}: {memory}")
            self.step["members"][udid] = memory
        for udid in ids:
            started = re.search(r": (\d+)\s*$", self.simctl("launch", udid, APP))
            check(started, f"{APP} did not report a process on {udid}")
            self.sleep(APP_WAIT)
            try:
                os.kill(int(started[1]), 0)
            except ProcessLookupError:
                raise Failed(f"{APP} ended at once on {udid}")
            self.simctl("terminate", udid, APP)
        self.step["note"] = ", ".join(f"{m['processes']} processes and {m['bytes'] / 2**20:.0f} MiB"
                                      for m in self.step["members"].values())

    def status_and_args(self):
        ids = self.ensure(2)
        status = self.all_ready(ids)
        check((status["name"], status["golden"], status["count"], status["set"])
              == (self.pool, self.golden, 2, "default"), f"status shows {status}")
        config, _, flag = self.leansim("pool", "args", self.pool, "--for", "detox").strip().partition("\n")
        # members() has checked that exactly the members have this name.
        check(json.loads(config) == {"type": "ios.simulator", "device": {"name": self.pool}}, f"detox entry: {config}")
        check(flag == "--maxWorkers 2", f"detox flag: {flag}")
        words = self.leansim("pool", "args", self.pool, "--for", "xcodebuild").split()
        named = [w[3:] for flag, w in zip(words, words[1:]) if flag == "-destination" and w.startswith("id=")]
        check(sorted(named) == sorted(ids) and words.count("-destination") == 2, f"xcodebuild flags: {words}")
        check(words[:2] == ["-parallel-testing-enabled", "YES"], f"xcodebuild flags: {words}")

    def stock_members(self):
        first, second = ids = self.ensure(2)

        def expect(*states):
            status = json.loads(self.leansim("pool", "status", self.pool, "--json"))
            found = {m.get("udid"): m["state"] for m in status["members"]}
            check(found == dict(zip(ids, states)), f"wanted {states}, status shows {status['members']}")
            for runner in ("detox", "xcodebuild"):
                r = self.run(self.leansim_path, "pool", "args", self.pool, "--for", runner)
                check(r.code == 1 and not r.out and first in r.err,
                      f"`pool args` exited {r.code} although {first} is not slim: {r.out or r.err}")
        self.leansim("off", first, limit=1800)
        expect("not slim", "ready")
        self.leansim("shutdown", second)
        expect("not slim", "down")
        # Whether the overrides survive an erase is up to CoreSimulator. What matters is that status knows.
        self.leansim("erase", second)
        status = json.loads(self.leansim("pool", "status", self.pool, "--json"))
        shown = next(m["state"] for m in status["members"] if m.get("udid") == second)
        self.simctl("boot", second)
        self.simctl("bootstatus", second, "-b", limit=1800)
        boots = "slim" if self.run(self.leansim_path, "verify", second).code == 0 else "stock"
        self.step["note"] = f"an erased member boots {boots}"
        check(shown == {"slim": "down", "stock": "not slim"}[boots],
              f"an erased member boots {boots}, but `pool status` showed it as {shown}")
        expect("not slim", {"slim": "ready", "stock": "not slim"}[boots])
        _, now = self.up(2)
        check(sorted(now) == sorted(ids), f"had {ids}, has {now}")
        self.all_ready(ids)

    def resize_up(self):
        old = self.ensure(self.args.max - 1)
        out, ids = self.up(self.args.max)
        check(set(old) < set(ids) and not out["deleted"], f"had {old}, has {ids}, deleted {out['deleted']}")
        self.all_ready(ids)

    def resize_down(self):
        old = self.ensure(self.args.max)
        out, ids = self.up(self.args.max - 1)
        check(set(ids) < set(old) and set(out["deleted"]) == set(old) - set(ids),
              f"had {old}, has {ids}, deleted {out['deleted']}")
        self.gone(out["deleted"])
        self.all_ready(ids)

    def interrupt_a_clone(self):
        # simctl needs a moment to pass the request on, but a fast Mac may be done with the clone soon after.
        for delay in (0.3, 0.15, 0.05):
            keep, seen, sent = self.ensure(1), [], []
            folders = Path(self.data[self.golden]).parents[1]
            before = set(os.listdir(folders))

            def tick(pid):
                self.note()
                if sent or not any(m["stage"] == "cloning" for m in self.stages()):
                    return
                if not seen and has_child(pid, f" clone {self.golden} "):
                    seen.append(time.monotonic())
                if seen and (time.monotonic() - seen[0] > delay or set(os.listdir(folders)) - before):
                    os.kill(pid, signal.SIGINT)
                    sent.append(time.monotonic() - seen[0])
            r, out = self.up_command(2, tick)
            if not sent:
                self.judge(r, out)
                continue
            # Still "cloning" on record: the signal came before simctl had returned the UDID.
            hit = any(m["stage"] == "cloning" for m in self.stages())
            check(r.code not in (0, -signal.SIGINT), f"exited {r.code} after Ctrl-C")
            appears_until = time.monotonic() + LATE_CLONE
            _, deleted = self.recover(2, keep)
            self.step["note"] = (f"signal {sent[0]:.2f} s after simctl clone started; "
                                 f"the interrupted clone {'was deleted' if deleted else 'never appeared'}")
            if hit and not deleted:
                # The clone has not turned up. Wait for it even if leansim already took it off the record.
                self.sleep(max(0, appears_until - time.monotonic()))
                self.members(2)
            if hit:
                return
        raise Failed("no signal arrived while simctl was cloning, in 3 attempts")

    def kill_a_first_boot(self):
        keep, victims = self.ensure(1), []

        def tick(pid):
            self.note()
            for udid in (m["udid"] for m in self.stages() if m["stage"] == "unfinished"):
                if not victims and has_child(pid, f" boot {udid}", f" bootstatus {udid}"):
                    os.kill(pid, signal.SIGKILL)
                    victims.append(udid)
        for _ in range(3):  # on a busy Mac a boot can end between two looks
            r, out = self.up_command(2, tick)
            if victims:
                break
            self.judge(r, out)
            keep = self.ensure(1)
        else:
            raise Failed("saw no first boot to interrupt")
        check(r.code == -signal.SIGKILL, f"exited {r.code} before it was killed")
        stages = {m.get("udid"): m["stage"] for m in self.stages()}
        check(stages.get(victims[0]) == "unfinished", f"on record after the kill: {stages}")
        self.recover(2, keep)
        self.gone(victims)

    def reset_one(self):
        old = self.ensure(2)
        out = self.judge(*self.command("reset", self.pool, old[0]))
        ids = self.members(2)
        check(out["deleted"] == old[:1] and old[0] not in ids and old[1] in ids, f"had {old}, has {ids}: {out}")
        self.gone(old[:1])
        self.all_ready(ids)

    def reset_all(self):
        old = self.ensure(2)
        out = self.judge(*self.command("reset", self.pool))
        ids = self.members(2)
        check(sorted(out["deleted"]) == sorted(old) and not set(old) & set(ids), f"had {old}, has {ids}: {out}")
        self.gone(old)
        self.all_ready(ids)

    def renamed_member(self):
        changed, *others = self.ensure(2)
        self.simctl("rename", changed, self.other_name)
        try:
            before = self.devices()[changed]
            r, out = self.command("down", self.pool)
            check(out is not None and r.code != 0, f"`pool down` exited {r.code} although a member was renamed")
            alone = [p.get("udid") for p in out["leftAlone"]]
            check(alone == [changed] and self.other_name in out["leftAlone"][0]["reason"], f"left alone: {out}")
            check(out["deleted"] == others and not out["failed"], f"deleted {out['deleted']}, wanted {others}")
            check(self.devices().get(changed) == before, "`pool down` touched the renamed simulator")
        finally:
            if changed in self.devices():
                self.simctl("rename", changed, self.pool)
        out = self.judge(*self.command("down", self.pool))
        check(out["deleted"] == [changed], f"deleted {out['deleted']}, wanted {changed}")
        self.gone([changed, *others])
        check(self.record() is None, "the record is still there after `pool down`")

    def foreign_namesake(self):
        if self.record():
            self.judge(*self.take_down())
        foreign = self.create(self.pool)
        try:
            before = self.devices()
            r, out = self.up_command(1)
            check(r.code == 1 and out is None and foreign in r.err, f"`pool up` exited {r.code}: {out or r.err}")
            now = self.devices()
            mine = {u: d for u, d in now.items() if u in self.created}
            check(mine == {u: d for u, d in before.items() if u in self.created}, "`pool up` changed simulators")
            check(self.record() is None and not self.strays(now), "the refused `pool up` left something behind")
        finally:
            self.delete(foreign)

    def nothing_left(self):
        if self.record():
            self.judge(*self.take_down())
        check(not (self.root / self.pool).exists(), "the pool's folder is still there")
        for _ in range(10):
            now = self.devices()
            now.pop(self.golden)
            ours = sorted((set(self.created) & set(now)) | set(self.strays(now)))
            if not ours:
                break
            self.sleep(1)
        check(not ours, f"this run's own simulators are still there: {[(u, now[u]['name']) for u in ours]}")
        if now != self.before:  # Other jobs share this Mac, so this says nothing about leansim.
            self.step["note"] = f"other simulators changed meanwhile: {differences(self.before, now)}"

    STEPS = [
        ("make a slim golden simulator", prepare),
        ("up with 2 members", up_two),
        ("status and args", status_and_args),
        ("members that are no longer slim", stock_members),
        ("resize up", resize_up),
        ("resize down", resize_down),
        ("Ctrl-C during a clone", interrupt_a_clone),
        ("SIGKILL during a first boot", kill_a_first_boot),
        ("reset one member", reset_one),
        ("reset all members", reset_all),
        ("down with a renamed member", renamed_member),
        ("up next to a foreign simulator with the pool's name", foreign_namesake),
        ("nothing left behind", nothing_left),
    ]

    # The run

    def save(self):
        if self.args.out:
            out = Path(self.args.out)
            with tempfile.NamedTemporaryFile("w", dir=out.parent, prefix=out.name + ".", delete=False) as temp:
                temp.write(json.dumps(self.results, indent=2) + "\n")
            os.replace(temp.name, out)
        summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if summary:
            Path(summary).write_text(self.table())

    def table(self):
        r = self.results
        lines = [f"### leansim pool: {r['status']}", "",
                 " · ".join(str(r[k]) for k in ("reason", "leansim", "runtimeName", "deviceTypeName") if r.get(k)), "",
                 "| Step | Result | Seconds | Details |", "|---|---|---:|---|"]
        for s in r["steps"]:
            note = re.sub(r"\s+", " ", s.get("note", "")).replace("|", "\\|")
            lines.append(f"| {s['step']} | {s['status']} | {s.get('seconds', '')} | {note[:300]} |")
        return "\n".join(lines) + "\n"

    def settle(self):
        end = time.monotonic() + SETTLE
        while pressure() != 1 and time.monotonic() < end:
            self.sleep(1)

    def admit(self):
        self.settle()
        level, free = pressure(), disk_free()
        self.results["host"] = {"memoryPressure": level, "diskGiB": round(free / 2**30, 1), "cores": os.cpu_count(),
                                "memoryGiB": round(os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") / 2**30, 1)}
        if level != 1:
            raise NotRun(f"memory pressure is above normal (level {level})")
        if free < MIN_DISK:
            raise NotRun(f"only {free / 2**30:.1f} GiB of disk is free, this needs {MIN_DISK >> 30}")
        self.results["leansim"] = " ".join(self.leansim("version", log=False).split())
        runtime, phone = choose_simulator(json.loads(self.simctl("list", "-j", log=False)))
        self.results.update(runtime=runtime["identifier"], runtimeName=runtime["name"],
                            deviceType=phone["identifier"], deviceTypeName=phone["name"])
        self.before = self.devices()

    def do(self, name, action):
        self.step = {"step": name, "status": "running"}
        self.results["steps"].append(self.step)
        self.save()
        print(f"{time.strftime('%T')} {name} ...", flush=True)
        start = time.monotonic()
        try:
            self.settle()
            self.step.update(memoryPressure=pressure(), diskGiB=round(disk_free() / 2**30, 1))
            start = time.monotonic()
            action(self)
            self.golden_unchanged()
            self.step["status"] = "passed"
        except Guard as e:
            self.step.update(status=GUARDED, note=str(e))
        except Stop:
            self.step["status"] = "interrupted"
            raise
        except Exception as e:
            self.step.update(status="failed", note=str(e) if isinstance(e, Failed) else repr(e))
        finally:
            self.step["seconds"] = round(time.monotonic() - start, 1)
            print(f"{time.strftime('%T')} {name}: {self.step['status']} {self.step.get('note', '')}", flush=True)
            self.save()
        return self.step["status"]

    def steps(self):
        for i, (name, action) in enumerate(self.STEPS):
            status = self.do(name, action)
            if status == "failed" and (i == 0 or not self.args.keep_going):
                self.results["steps"] += [{"step": n, "status": "skipped"} for n, _ in self.STEPS[i + 1:]]
                break
        states = [s["status"] for s in self.results["steps"]]
        if all(s == "passed" for s in states):
            return "passed"
        return "failed" if "failed" in states else GUARDED

    def clean_up(self):
        """Deletes what this run made, and returns what it could not."""
        self.cleaning = True
        self.step, problems = {}, []

        def attempt(action, *args):
            try:
                return action(*args)
            except Exception as e:
                problems.append(f"{e or repr(e)}")
        attempt(self.devices)
        if (self.root / self.pool).exists():
            attempt(self.take_down)
        devices = attempt(self.devices)
        for udid in list(self.created):
            if devices is None or udid in devices:
                attempt(self.delete, udid)
        if (self.root / self.pool).exists():
            attempt(self.take_down)
            if (self.root / self.pool).exists():
                problems.append(f"the pool's record is still in {self.root / self.pool}")
        devices = attempt(self.devices) or {}
        problems += [f"{u} ({devices[u]['name']}) was not deleted" for u in self.created if u in devices]
        problems += [f"{u} ({devices[u]['name']}) is on no record, so it was left alone" for u in self.strays(devices)]
        self.results["cleanup"] = self.step.get("commands", [])
        return problems

    def main(self):
        status, code = "failed", None
        try:
            try:
                self.admit()
            except (NotRun, Failed, OSError, subprocess.SubprocessError, ValueError, KeyError) as e:
                self.results["reason"] = str(e) or repr(e)
                status = "not run"
            else:
                status = self.steps()
        except Stop:
            status, code = "interrupted", 128 + signalled[0]
        finally:
            if self.created or self.results["steps"]:
                print("Cleaning up ...", flush=True)
                problems = self.clean_up()
                if problems:
                    self.results["cleanupProblems"] = problems
                    self.results["reason"] = "cleanup: " + "; ".join(problems)
                    status = "failed" if code is None else status
            self.results["status"] = status
            self.save()
            print("\n" + self.table(), flush=True)
        return CODES[status] if code is None else code


def members(text):
    n = int(text)
    if n < 2:
        raise argparse.ArgumentTypeError("needs at least 2")
    return n


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("leansim")
    parser.add_argument("--max", type=members, default=3, help="largest pool to make; `reset` briefly runs 2 more")
    parser.add_argument("--keep-going", action="store_true", help="continue after a failed step")
    parser.add_argument("--out", help="write the results to this JSON file after every step")
    args = parser.parse_args()
    for n in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
        signal.signal(n, lambda number, _: signalled.append(number))
    return Run(args).main()


if __name__ == "__main__":
    sys.exit(main())
