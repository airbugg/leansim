#!/usr/bin/env python3
"""Runs accept.py against fake.py, once as it should be and once per deliberate bug. Needs no Mac."""
import json, os, signal, subprocess, sys, tempfile, time, unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
FAKE = HERE / "fake.py"
MINE = "11111111-2222-3333-4444-555555555555"
START = """
import os, sys
from pathlib import Path
sys.path.insert(0, sys.argv.pop(1))
import accept
root = Path(os.environ["FAKE"])
accept.HOME, accept.STORES, accept.XCRUN = root, root / "stores", str(root / "xcrun")
accept.LATE_CLONE, accept.SETTLE, accept.APP_WAIT = 3, 0, 0
accept.pressure = lambda: int(os.environ.get("PRESSURE", 1))
accept.disk_free = lambda: int(os.environ.get("DISK", 1 << 40))
sys.exit(accept.main())
"""


class Accept(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.mine = {MINE: {"name": "leansim clone 0123456789abcdef", "state": "Booted"}}
        (self.root / "sims.json").write_text(json.dumps(self.mine))
        for name, part in (("xcrun", ""), ("leansim", "leansim ")):
            (self.root / name).write_text(f'#!/bin/sh\nexec "{sys.executable}" "{FAKE}" {part}"$@"\n')
            (self.root / name).chmod(0o755)

    def start(self, *args, **env):
        self.out = self.root / "results.json"
        env = {**os.environ, "PYTHONDONTWRITEBYTECODE": "1", "FAKE": str(self.root), "GITHUB_STEP_SUMMARY": str(self.root / "summary.md"), **env}
        return subprocess.Popen([sys.executable, "-c", START, str(HERE), str(self.root / "leansim"), "--out", str(self.out), *args],
                                env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def finish(self, process):
        self.log = process.communicate(timeout=120)[0]
        # Whatever happened, only this script's own simulators changed, and none of them is left.
        self.assertEqual(json.loads((self.root / "sims.json").read_text()), self.mine, self.log)
        calls = (self.root / "calls").read_text() if (self.root / "calls").exists() else ""
        self.assertNotIn(MINE, calls)
        self.results = json.loads(self.out.read_text())
        self.steps = {s["step"]: s["status"] for s in self.results["steps"]}
        return process.returncode

    def run_it(self, *args, **env):
        return self.finish(self.start(*args, **env))

    def failed(self):
        return [name for name, status in self.steps.items() if status == "failed"]

    def test_should_pass_and_leave_the_mac_as_it_was(self):
        for largest in ("2", "3"):
            with self.subTest(largest):
                self.assertEqual(self.run_it("--max", largest), 0, self.log)
                self.assertEqual(set(self.steps.values()), {"passed"})
                self.assertEqual(len(self.steps), 13)
                self.assertEqual(self.results["runtimeName"], "iOS 27.2")
                self.assertIn("100 processes and 400 MiB", (self.root / "summary.md").read_text())

    def test_should_wait_for_a_clone_that_appears_late(self):
        self.assertEqual(self.run_it(BUG="late clone"), 0, self.log)
        self.assertIn("the interrupted clone was deleted", (self.root / "summary.md").read_text())

    def test_should_pass_next_to_other_jobs(self):
        self.mine["OTHER"] = {"name": "iPhone of another job", "state": "Booted"}
        self.assertEqual(self.run_it(BUG="busy neighbour"), 0, self.log)
        self.assertIn("iPhone of another job", (self.root / "summary.md").read_text())

    def test_should_go_on_after_a_failure_only_when_asked(self):
        self.assertEqual(self.run_it("--keep-going", BUG="replaces members"), 1)
        self.assertEqual(self.failed(), ["resize up"], self.log)
        self.assertEqual(self.steps["nothing left behind"], "passed")

    def test_should_fail_when_one_of_its_own_stays(self):
        self.assertEqual(self.run_it("--keep-going", BUG="forgets clones"), 1, self.log)
        self.assertEqual(self.steps["nothing left behind"], "failed", self.log)

    def test_should_not_call_a_guard_stop_a_pass(self):
        self.assertEqual(self.run_it(ROOM="2"), 4, self.log)
        self.assertEqual(self.steps["resize up"], "stopped by the guard")
        self.assertEqual(self.steps["up with 2 members"], "passed")
        self.assertEqual(self.results["status"], "stopped by the guard")

    def test_should_not_touch_other_files_next_to_the_results(self):
        other = self.root / "results.json.tmp"
        other.write_text("mine")
        self.assertEqual(self.run_it(DISK="0"), 3, self.log)
        self.assertEqual(other.read_text(), "mine")
        self.assertEqual({p.name for p in self.root.glob("results.json*")}, {"results.json", other.name})

    def test_should_not_run_under_pressure_or_without_disk(self):
        for env in ({"PRESSURE": "2"}, {"DISK": str(9 << 30)}):
            self.assertEqual(self.run_it(**env), 3, self.log)
            self.assertEqual((self.results["status"], self.steps), ("not run", {}))
            self.assertFalse((self.root / "calls").exists())

    def test_should_clean_up_after_a_signal(self):
        for number, step in ((signal.SIGINT, "up with 2 members"), (signal.SIGTERM, "resize up")):
            with self.subTest(step):
                process = self.start()
                self.addCleanup(process.stdout.close)
                for line in process.stdout:
                    if f"{step} ..." in line:
                        break
                time.sleep(0.5)
                process.send_signal(number)
                self.assertEqual(self.finish(process), 128 + number, self.log)
                self.assertEqual(self.steps[step], "interrupted")


def finds(bug, step):
    def test(self):
        self.assertEqual(self.run_it(BUG=bug), 1, self.log)
        self.assertEqual(self.failed(), [step], self.log)
        self.assertEqual(self.steps["nothing left behind"], "skipped")
    return test


for bug, step in {
    "trusts the record": "members that are no longer slim",
    "args trusts the record": "members that are no longer slim",
    "replaces members": "resize up",
    "forgets clones": "Ctrl-C during a clone",
    "takes renamed": "down with a renamed member",
    "accepts namesakes": "up next to a foreign simulator with the pool's name",
    "changes golden": "up with 2 members",
}.items():
    setattr(Accept, f"test_should_find_that_it_{bug.replace(' ', '_')}", finds(bug, step))


def run_one(name):
    result = unittest.TestResult()
    Accept(name).run(result)
    print("ok    " if result.wasSuccessful() else "FAILED", name, flush=True)
    for _, trace in result.failures + result.errors:
        print(trace, flush=True)
    return result.wasSuccessful()


if __name__ == "__main__":
    # Each test waits on programs of its own, so they run next to each other.
    with ThreadPoolExecutor(6) as pool:
        sys.exit(not all(list(pool.map(run_one, unittest.TestLoader().getTestCaseNames(Accept)))))
