#!/usr/bin/env python3
"""A stand-in for simctl and leansim that test_accept.py runs. Its state is in $FAKE, its deliberate bug in $BUG."""
import contextlib, fcntl, json, os, plistlib, shutil, signal, subprocess, sys, time, uuid
from pathlib import Path

ROOT, BUG = Path(os.environ["FAKE"]), os.environ.get("BUG", "")
POOLS = ROOT / "Library/Application Support/leansim/pools"
RUNTIME = "com.apple.CoreSimulator.SimRuntime.iOS-27-2"
stopped = []


@contextlib.contextmanager
def state():
    with open(ROOT / "lock", "w") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        path = ROOT / "sims.json"
        sims = json.loads(path.read_text())
        yield sims
        path.write_text(json.dumps(sims))


def add(name):
    udid = str(uuid.uuid4()).upper()
    folder = ROOT / "Devices" / udid
    (folder / "data").mkdir(parents=True)
    (folder / "data/app").write_text("installed")
    (folder / "device.plist").write_bytes(plistlib.dumps({"name": name}))
    with state() as sims:
        sims[udid] = {"name": name, "state": "Shutdown", "slim": False}
    return udid


def slim(udid, value=None):
    with state() as sims:
        if value is not None:
            sims[udid]["slim"] = value
        return sims[udid]["slim"]


def simctl(verb, *args):
    with open(ROOT / "calls", "a") as calls:
        calls.write(" ".join([verb, *args]) + "\n")
    if verb == "list":
        with state() as sims:
            devices = [{"udid": u, "dataPath": str(ROOT / "Devices" / u / "data"), **d} for u, d in sims.items()]
        types = [{"name": f"iPhone {n}", "identifier": f"iPhone-{n}"} for n in (9, 17, "17 Pro")]
        runtimes = [{"name": f"iOS {v}", "identifier": f"com.apple.CoreSimulator.SimRuntime.iOS-{v.replace('.', '-')}",
                     "version": v, "isAvailable": v != "28.0", "supportedDeviceTypes": types} for v in ("9.3", "27.2", "28.0")]
        print(json.dumps({"devices": {RUNTIME: devices}, "runtimes": runtimes, "devicetypes": types}))
    elif verb == "create":
        assert args[1:] == ("iPhone-17", RUNTIME), args
        print(add(args[0]))
        if BUG == "busy neighbour":
            with state() as sims:
                sims["OTHER"] = {"name": "iPhone of another job", "state": "Booted"}
    elif verb == "clone":
        if BUG in ("late clone", "forgets clones"):  # CoreSimulator goes on after its command was killed.
            child = os.fork()
            if child == 0:
                os.setsid()
                time.sleep(1)
                add(args[1])
                os._exit(0)
            os.waitpid(child, 0)  # It takes longer on a busy Mac.
            with state() as sims:
                print(*[u for u, d in sims.items() if d["name"] == args[1]])
        else:
            time.sleep(0.5)
            print(add(args[1]))
    elif verb == "launch":
        print(f"{args[1]}: {os.getppid()}")
    elif verb == "bootstatus":
        time.sleep(0.3)
    elif verb != "terminate":
        with state() as sims:
            if verb == "rename":
                sims[args[0]]["name"] = args[1]
            elif verb == "delete":
                del sims[args[0]]
                shutil.rmtree(ROOT / "Devices" / args[0])
            elif verb == "erase":
                sims[args[0]]["slim"] = False
            else:
                sims[args[0]]["state"] = {"boot": "Booted", "shutdown": "Shutdown"}[verb]


def tool(*args):
    """Like leansim: the child has its own process group and is killed after Ctrl-C."""
    p = subprocess.Popen([sys.executable, __file__, "simctl", *args], stdout=subprocess.PIPE, text=True, start_new_session=True)
    while p.poll() is None:
        if stopped:
            p.kill()
            p.wait()
            raise KeyboardInterrupt
        time.sleep(0.01)
    assert p.returncode == 0, args
    return p.stdout.read().strip()


class Pool:
    def __init__(self, name):
        self.path = POOLS / name / "pool.json"
        self.name, self.data = name, json.loads(self.path.read_text()) if self.path.exists() else None
        self.out = {"name": name, "wanted": 0, "ready": [], "deleted": [], "failed": [], "leftAlone": []}

    def save(self):
        self.path.parent.mkdir(parents=True, exist_ok=True)
        temp = self.path.with_name(".leansim-1")
        temp.write_text(json.dumps(self.data))
        temp.replace(self.path)

    def reconcile(self):
        with state() as sims:
            sims = dict(sims)
        for m in list(self.data["members"]):
            if m["stage"] == "cloning":
                found = [u for u, d in sims.items() if d["name"] == m["label"]]
                if BUG == "forgets clones":
                    self.data["members"].remove(m)
                elif found:
                    m.update(stage="unfinished", udid=found[0])
                else:
                    m["lostSince"] = m["lostSince"] or int(time.time())
                    if time.time() - m["lostSince"] > 1:
                        self.data["members"].remove(m)
            if m["stage"] == "unfinished":
                self.delete(m)
            elif m["stage"] == "ready" and sims[m["udid"]]["name"] != self.name and BUG != "takes renamed":
                self.out["leftAlone"].append({"udid": m["udid"], "reason": f"its name is now {sims[m['udid']]['name']}"})
        self.save()

    def delete(self, m):
        tool("shutdown", m["udid"])
        tool("delete", m["udid"])
        self.data["members"].remove(m)
        self.save()
        self.out["deleted"].append(m["udid"])

    def add(self):
        if len(self.data["members"]) >= int(os.environ.get("ROOM", 99)):
            self.out["stopped"] = "memory pressure is at the warning level"
            return False
        m = {"stage": "cloning", "label": f"leansim clone {uuid.uuid4().hex[:16]}", "lostSince": None}
        self.data["members"].append(m)
        self.save()
        udid = tool("clone", self.data["golden"], m["label"])
        m.update(stage="unfinished", udid=udid)
        self.save()
        slim(udid, True)
        tool("rename", udid, self.name)
        tool("boot", udid)
        tool("bootstatus", udid, "-b")
        m.clear()
        m.update(stage="ready", udid=udid)
        self.save()
        self.out["ready"].append(udid)
        return True

    def finish(self):
        print(json.dumps(self.out))
        done = not self.out["failed"] and not self.out["leftAlone"] and (not self.out["wanted"] or self.out["ready"])
        return 0 if done and not stopped else 1


def pool(verb, first, *args):
    if verb == "up":
        name, count = args[1], int(args[3])
        p = Pool(name)
        members = [m.get("udid") for m in p.data["members"]] if p.data else []
        with state() as sims:
            others = [u for u, d in sims.items() if d["name"] == name and u not in members]
        if others and BUG != "accepts namesakes":
            print(f"leansim: simulator {others[0]} is also named {name}", file=sys.stderr)
            return 1
        p.data = p.data or {"golden": first, "members": []}
        p.reconcile()
        p.data["count"] = p.out["wanted"] = count
        ready = [m for m in p.data["members"] if m["stage"] == "ready"]
        for m in ready[count:]:
            p.delete(m)
        if BUG == "replaces members" and count > len(ready) > 1:
            p.delete(ready.pop(0))
        p.out["ready"] = [m["udid"] for m in ready[:count]]
        for udid in p.out["ready"]:
            slim(udid, True)
            tool("boot", udid)
        p.save()
        try:
            while len(p.out["ready"]) < count and p.add():
                pass
        except KeyboardInterrupt:
            p.out["stopped"] = "interrupted; run the command again to continue"
        if BUG == "changes golden":
            (ROOT / "Devices" / first / "data/app").write_text("changed!")
        return p.finish()
    p = Pool(first)
    if verb == "status":
        with state() as sims:
            sims = dict(sims)

        def shown(m):
            if m["stage"] == "ready" and not sims[m["udid"]]["slim"] and BUG != "trusts the record":
                return "not slim"
            return "down" if m["stage"] == "ready" and sims[m["udid"]]["state"] == "Shutdown" else m["stage"]
        print(json.dumps({"name": first, "golden": p.data["golden"], "set": "default", "count": p.data["count"],
                          "members": [{"udid": m.get("udid"), "state": shown(m)} for m in p.data["members"]]}))
        return 0
    if verb == "args":
        ids = [m["udid"] for m in p.data["members"]]
        stock = [u for u in ids if not slim(u)]
        if stock and BUG not in ("trusts the record", "args trusts the record"):
            print(f"leansim: {stock[0]} is not slim", file=sys.stderr)
            return 1
        if args[1] == "detox":
            print(json.dumps({"type": "ios.simulator", "device": {"name": first}}) + f"\n--maxWorkers {len(ids)}")
        else:
            print("-parallel-testing-enabled YES -parallelize-tests-among-destinations"
                  + "".join(f" -destination id={u}" for u in ids))
        return 0
    if p.data is None:
        return p.finish()
    p.reconcile()
    old = [m for m in p.data["members"] if m["stage"] == "ready" and m["udid"] not in [x["udid"] for x in p.out["leftAlone"]]]
    if verb == "reset":
        old = [m for m in old if args[0] in ("--json", m["udid"])]
        p.out["wanted"] = len(old)
    for m in old:
        if verb == "reset" and not p.add():
            break
        p.delete(m)
    if verb == "down" and not p.data["members"]:
        shutil.rmtree(p.path.parent)
    elif verb == "down" and any(m["stage"] == "cloning" for m in p.data["members"]):
        p.out["leftAlone"].append({"reason": "an interrupted clone may still be finishing"})
    return p.finish()


def leansim(verb, *args):
    for n in (signal.SIGINT, signal.SIGTERM):
        signal.signal(n, lambda number, _: stopped.append(number))
    if verb == "pool":
        return pool(*args)
    if verb == "version":
        print("leansim fake")
    elif verb in ("on", "off"):
        tool("boot", args[0])
        slim(args[0], verb == "on")
    elif verb == "erase":
        tool("erase", args[0])
    elif verb == "verify":
        return 0 if slim(args[0]) else 1
    elif verb == "shutdown":
        tool("shutdown", args[0])
    elif verb == "measure":
        print(json.dumps({"processes": 100, "bytes": 400 << 20, "cpu": 0}))
    return 0


if __name__ == "__main__":
    sys.exit({"simctl": simctl, "leansim": leansim}[sys.argv[1]](*sys.argv[2:]))
