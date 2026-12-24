#!/usr/bin/env python3
"""Runs accept.py with stand-in tools, whole and with one fault at a time. Needs no Mac."""
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
FAULTS = {
    "cache off": {"cold", "device settings", "own xcconfig", "worktrees"},
    "cache needs the same DerivedData": {"hits", "hits Swift", "hits Objective-C", "hits C", "worktrees"},
    "Swift never cached": {"hits Swift", "same path", "worktrees"},
    "Swift not counted": {"counted"},
    "breakpoints lost": {"breakpoints"},
    "stale in second folder": {"worktree edit"},
    "architecture lost": {"same app"},
    "plist": {"same app"},
    "no tests ran": {"unit tests"},
    "stale source": {"counted", "source edit", "worktree edit"},
    "stale header": {"header edit", "worktree edit"},
    "stale flag": {"flag edit", "own xcconfig"},
    "device settings": {"device settings"},
    "archive runs": {"archive"},
    "own xcconfig ignored": {"own xcconfig"},
    "own xcconfig changed": {"own xcconfig"},
    "exit code lost": {"exit code"},
    "signal lost": {"signals"},
    "failure hidden": {"failing compile"},
}


class Accept(unittest.TestCase):
    def start(self, tmp, *args, fault="", xcode="27.2"):
        """Starts accept.py with the stand-in tools in `tmp`."""
        (tmp / "tmp").mkdir(exist_ok=True)
        for name in ("leansim", "xcodebuild", "xcrun", "sysctl", "sw_vers"):
            fake = tmp / name
            if not fake.exists():
                fake.write_text(f"#!{sys.executable}\n" + (HERE / "fake_tools.py").read_text())
                fake.chmod(0o755)
        env = {**os.environ, "PATH": f"{tmp}:{os.environ['PATH']}", "TMPDIR": str(tmp / "tmp"), "FAULT": fault, "FAKE_XCODE": xcode,
               "GITHUB_STEP_SUMMARY": str(tmp / "summary.md"), "XCODE_XCCONFIG_FILE": "/not/used"}
        return subprocess.Popen([sys.executable, str(HERE / "accept.py"), "--leansim", str(tmp / "leansim"), "--pressure-wait", "0",
                                 *map(str, args)], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)

    def accept(self, fault="", xcode="27.2"):
        """Exit status, results and simctl calls."""
        with tempfile.TemporaryDirectory() as folder:
            tmp = Path(folder)
            run = self.start(tmp, "--out", tmp / "results.json", fault=fault, xcode=xcode)
            output = run.communicate()[0]
            self.assertTrue((tmp / "results.json").exists(), output)
            self.assertEqual(list((tmp / "tmp").iterdir()), [], "temporary files")
            if not fault:
                self.assertEqual(list((tmp / "build").iterdir()), [], "settings files")
            log = tmp / "simctl.log"
            results = json.loads((tmp / "results.json").read_text())
            self.assertIn(results["verdict"], (tmp / "summary.md").read_text())
            return run.returncode, results, log.read_text().splitlines() if log.exists() else []

    def ids(self, results, status):
        return {c["id"] for c in results["checks"] if c["status"] == status}

    def test_should_pass_when_everything_works(self):
        status, results, simctl = self.accept()
        self.assertEqual((status, results["verdict"]), (0, "passed"), results)
        name = simctl[0].split()[1]
        self.assertEqual(simctl, [f"create {name} phone r27.2", f"bootstatus UDID-{name} -b", f"shutdown UDID-{name}", f"delete UDID-{name}"])

    def test_should_fail_the_check_that_covers_a_fault(self):
        with ThreadPoolExecutor() as pool:
            runs = list(pool.map(self.accept, FAULTS))
        for (fault, expected), (status, results, simctl) in zip(FAULTS.items(), runs):
            with self.subTest(fault):
                self.assertEqual((status, results["verdict"]), (1, "failed"))
                self.assertEqual(self.ids(results, "failed"), expected)
                self.assertEqual(sum(line.startswith("create") for line in simctl), sum(line.startswith("delete UDID-") for line in simctl))

    def test_should_not_call_a_skipped_check_passed(self):
        for case, skipped in ({"fault": "memory pressure"}, {"unit tests"}), ({"xcode": "26.6"}, {"hits Swift", "worktrees", "worktree edit"}):
            with self.subTest(skipped):
                status, results, _ = self.accept(**case)
                self.assertEqual((status, results["verdict"], self.ids(results, "not run")), (0, "incomplete", skipped))

    def test_should_fail_when_an_old_xcode_gets_worktrees(self):
        _, results, _ = self.accept("worktrees on old Xcode", "26.6")
        self.assertEqual(self.ids(results, "failed"), {"worktrees"})

    def test_should_keep_two_runs_with_one_log_folder_apart(self):
        with tempfile.TemporaryDirectory() as folder:
            tmp = Path(folder)
            runs = [self.start(tmp, "--out", tmp / f"{n}.json", "--logs", tmp / "logs") for n in range(2)]
            for run in runs:
                output = run.communicate()[0]
                self.assertEqual(run.returncode, 0, output)
            self.assertEqual(len(list((tmp / "logs").iterdir())), 2)
            calls = (tmp / "simctl.log").read_text().splitlines()
            names = [call.split()[1] for call in calls if call.startswith("create")]
            self.assertEqual(len(set(names)), 2)
            for name in names:
                for call in f"bootstatus UDID-{name} -b", f"shutdown UDID-{name}", f"delete UDID-{name}":
                    self.assertEqual(calls.count(call), 1, calls)

    def test_should_delete_the_simulator_when_stopped_while_creating_it(self):
        with tempfile.TemporaryDirectory() as folder:
            tmp = Path(folder)
            run = self.start(tmp, "--out", tmp / "results.json", fault="slow create")
            log = tmp / "simctl.log"
            deadline = time.monotonic() + 60
            while not log.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            run.send_signal(signal.SIGTERM)
            output = run.communicate()[0]
            self.assertEqual(run.returncode, 128 + signal.SIGTERM, output)
            calls = log.read_text().splitlines()
            name = calls[0].split()[1]
            self.assertEqual(calls[1:], [f"shutdown UDID-{name}", f"delete UDID-{name}"])
            self.assertEqual(list((tmp / "tmp").iterdir()) + list((tmp / "build").iterdir()), [])

    def test_should_keep_a_settings_file_it_did_not_make(self):
        with tempfile.TemporaryDirectory() as folder:
            tmp = Path(folder)
            own = tmp / "foreign/build/own.xcconfig"
            own.parent.mkdir(parents=True)
            own.write_text("COMPILATION_CACHE_CAS_PATH = /somewhere/else\n")
            self.start(tmp, "--out", tmp / "results.json", fault="foreign settings file").communicate()
            self.assertTrue(own.exists())


if __name__ == "__main__":
    unittest.main()
