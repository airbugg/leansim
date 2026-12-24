#!/usr/bin/env python3
"""Checks `leansim build` on a small real Xcode project.

    python3 tests/build/accept.py --leansim target/release/leansim --out results.json

Everything is built in a temporary folder with its own compilation cache and DerivedData. A check that
could not be made is "not run", which is not a pass. Exit status: 1 if a check failed, else 0. In the
results, `verdict` is "passed" only if every check ran and passed.
"""
from __future__ import annotations

import argparse
import contextlib
import hashlib
import json
import os
import plistlib
import re
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from typing import Any, Iterator, NamedTuple

SAMPLE = Path(__file__).resolve().parent / "sample"
BUNDLE_ID = "dev.leansim.sample"
UNIT_TESTS = 3
PREFIX_MAPPING_XCODE = (27, 2)
STOP_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
SIMULATOR = "generic/platform=iOS Simulator"
EVIDENCE = ('Xcode\'s own "N hits / M cacheable tasks" note for each build, and the "Cache hit" or "Cache miss" '
            "line that it prints under each CompileC and SwiftCompile step")
PROJECT = ["-project", "Sample.xcodeproj", "-scheme", "Sample", "-configuration", "Debug"]
MACH_O = {b"\xca\xfe\xba\xbe", b"\xcf\xfa\xed\xfe"}
SOURCES = {"Swift": ("SwiftText.swift", "SampleApp.swift"), "Objective-C": ("ObjCText.m",), "C": ("CText.c",)}
FLAG = ["GCC_PREPROCESSOR_DEFINITIONS=$(inherited) SAMPLE_FLAG=1",
        "SWIFT_ACTIVE_COMPILATION_CONDITIONS=$(inherited) SAMPLE_FLAG"]
FLAG_OFF = [f"{language} flag is switched off" for language in SOURCES]
FLAG_ON = [f"{language} flag is switched on" for language in SOURCES]

CHECKS = {
    "plain": "Plain xcodebuild builds the project",
    "cold": "leansim build with an empty cache",
    "hits": "New empty DerivedData: cache hits",
    "counted": "The hits cover every language: an edit to one file causes misses",
    "hits Swift": "New empty DerivedData, Xcode 27.2 or later: Swift files from the cache",
    "hits Objective-C": "New empty DerivedData: Objective-C files from the cache",
    "hits C": "New empty DerivedData: C files from the cache",
    "same app": "Files, architectures, bundle ID and Info.plist as in the plain build",
    "breakpoints": "Breakpoints resolve as in the plain build",
    "same path": "Same DerivedData path, emptied: all files from the cache",
    "unit tests": "Unit tests pass in a --test-build build",
    "source edit": "Edited Swift, Objective-C and C files are in the new build",
    "header edit": "An edited header is in the new build",
    "flag edit": "A changed compiler flag is in the new build",
    "worktrees": "--worktrees: hits for the same source in a second folder",
    "worktree edit": "--worktrees: an edit in one folder is in the new build of that folder only",
    "device settings": "Device build settings are the same with leansim",
    "archive": "xcodebuild archive is refused",
    "own xcconfig": "Your own XCODE_XCCONFIG_FILE applies and is not changed",
    "exit code": "The exit code is the command's",
    "signals": "Signals reach the command, and its death by a signal is visible",
    "failing compile": "A compile error fails the build",
}


class Failed(Exception):
    pass


class NotRun(Exception):
    pass


class Build(NamedTuple):
    exit: int
    log: str
    app: Path
    hits: int
    tasks: int

    def cache(self) -> str:
        return f"{self.hits} hits in {self.tasks} cacheable tasks"


def cache_counts(log: str) -> tuple[int, int]:
    found = re.findall(r"\b(\d+) hits? / (\d+) cacheable tasks?\b", log)
    return sum(int(h) for h, _ in found), sum(int(n) for _, n in found)


def file_results(log: str) -> dict[str, list[int]]:
    """Hits and misses of the compile steps of each language."""
    out = {language: [0, 0] for language in SOURCES}
    languages: list[str] = []
    for line in log.splitlines():
        text = line.strip()
        if text in ("Cache hit", "Cache miss"):
            for language in languages:
                out[language][text == "Cache miss"] += 1
            languages = []
        elif re.match(r"[A-Z]\w+ ", line):  # the next step starts
            compiles = line.startswith(("CompileC ", "SwiftCompile "))
            languages = [language for language, files in SOURCES.items()
                         if compiles and any(f"/{file}" in line for file in files)]
    return out


def language_result(build: Build, language: str) -> tuple[str, str]:
    hits, misses = file_results(build.log)[language]
    if build.tasks and build.hits == build.tasks:
        return "passed", "every cacheable task of the build was a hit"
    if hits or misses:
        return "failed" if misses else "passed", f"{hits} of {hits + misses} compile steps were hits"
    return "not run", "the log does not say whether these files came from the cache"


def expect_hits(build: Build) -> str:
    results = {language: language_result(build, language) for language in SOURCES}
    detail = "; ".join(f"{language}: {detail}" for language, (_, detail) in results.items())
    if any(status != "passed" for status, _ in results.values()):
        raise Failed(f"{build.cache()}. {detail}")
    return f"{build.cache()}. {detail}"


@contextlib.contextmanager
def signals_held() -> Iterator[None]:
    """Delivers signals that stop this script only after the block."""
    before = signal.pthread_sigmask(signal.SIG_BLOCK, STOP_SIGNALS)
    try:
        yield
    finally:
        signal.pthread_sigmask(signal.SIG_SETMASK, before)


def version(text: str) -> tuple[int, int]:
    numbers = [int(n) for n in re.findall(r"\d+", text)[:2]]
    return (numbers + [0, 0])[0], (numbers + [0, 0])[1]


def replace(file: Path, *pairs: tuple[str, str]) -> None:
    text = file.read_text()
    for old, new in pairs:
        if old not in text:
            raise Failed(f"{file.name} does not contain {old!r}")
        text = text.replace(old, new)
    file.write_text(text)


def app_files(app: Path) -> dict[str, bytes]:
    files = {str(p.relative_to(app)): p.read_bytes() for p in sorted(app.rglob("*")) if p.is_file()}
    if "Info.plist" not in files:
        raise Failed(f"no app at {app}")
    return files


def expect_texts(build: Build, present: list[str], absent: list[str]) -> None:
    contents = b"\0".join(app_files(build.app).values())
    missing = [t for t in present if t.encode() not in contents]
    stale = [t for t in absent if t.encode() in contents]
    if missing or stale:
        raise Failed(f"missing in the app: {missing}; still in the app: {stale}")


class Acceptance:
    def __init__(self, args: argparse.Namespace, tmp: Path) -> None:
        self.args, self.tmp = args, tmp
        self.cache = tmp / "cache"
        # Command output is read back from these files, so every run needs a folder of its own.
        self.logs = (args.logs.resolve() if args.logs else tmp / "logs") / tmp.name
        self.logs.mkdir(parents=True)
        self.simulator = tmp.name
        self.env = {k: v for k, v in os.environ.items() if k not in ("XCODE_XCCONFIG_FILE", "USE_CCACHE")}
        self.checks = {key: {"check": name, "status": "not run", "detail": "not reached"} for key, name in CHECKS.items()}
        self.builds: list[dict[str, Any]] = []
        self.settings: set[Path] = set()
        self.child: subprocess.Popen[bytes] | None = None
        self.count = 0
        self.xcode = self.output("xcodebuild", "-version").splitlines()[0]
        self.about = dict(xcode=self.xcode, macos=self.output("sw_vers", "-productVersion"),
                          leansim=self.output(str(args.leansim), "version"), evidence=EVIDENCE)

    # Commands

    def run(self, command: list[str], name: str, cwd: Path | None = None, env: dict[str, str] | None = None) -> tuple[int, str, str]:
        """Exit status, standard output and all output."""
        self.count += 1
        base = self.logs / f"{self.count:02}-{re.sub('[^A-Za-z0-9]+', '-', name)}"
        out, err = base.with_suffix(".out.log"), base.with_suffix(".log")
        with out.open("wb") as o, err.open("wb") as e:
            self.child = subprocess.Popen(command, cwd=cwd or self.tmp, env=env or self.env, stdin=subprocess.DEVNULL,
                                          stdout=o, stderr=e, start_new_session=True)
            try:
                status = self.child.wait(timeout=self.args.timeout)
            except subprocess.TimeoutExpired:
                raise Failed(f"{name}: no result after {self.args.timeout:g} s") from None
            finally:
                self.stop_child()
        stdout = out.read_text(errors="replace")
        return status, stdout, stdout + "\n" + err.read_text(errors="replace")

    def stop_child(self) -> None:
        if self.child and self.child.poll() is None:
            os.killpg(self.child.pid, signal.SIGKILL)
            self.child.wait()

    def output(self, *command: str) -> str:
        status, stdout, everything = self.run(list(command), " ".join(Path(c).name for c in command[:3]))
        if status:
            raise Failed(f"{shlex.join(command)} failed: {everything.strip()[-300:]}")
        return stdout.strip()

    def lean(self, *flags: str, cache: Path | None = None, env: dict[str, str] | None = None) -> list[str]:
        """The command prefix. Remembers the settings file, which is in the user's own leansim folder."""
        prefix = [str(self.args.leansim), "build", "--cache-dir", str(cache or self.cache), *flags]
        status, stdout, everything = self.run([*prefix, "--print-env"], "print-env", env=env)
        if status:
            raise Failed(f"leansim build --print-env failed: {everything.strip()}")
        self.settings.add(Path(shlex.split(stdout)[1].split("=", 1)[1]))
        return [*prefix, "--"]

    def xcodebuild(self, name: str, source: Path, folder: str, *args: str, prefix: list[str] | None = None,
                   env: dict[str, str] | None = None, destination: str = SIMULATOR, check: bool = True) -> Build:
        derived = self.tmp / "derived" / folder
        command = [*(prefix or []), "xcodebuild", *PROJECT, "-destination", destination,
                   "-derivedDataPath", str(derived), *(args or ["build"])]
        start = time.monotonic()
        status, _, log = self.run(command, name, source, env)
        seconds = round(time.monotonic() - start, 1)
        build = Build(status, log, derived / "Build/Products/Debug-iphonesimulator/Sample.app", *cache_counts(log))
        self.builds.append(dict(build=name, seconds=seconds, exit=status, hits=build.hits, tasks=build.tasks))
        print(f"  {name}: exit {status}, {seconds} s, {build.cache()}", flush=True)
        if check and status:
            errors = [line for line in log.splitlines() if "error:" in line][:3]
            raise Failed(f"{name}: xcodebuild exited with {status}. {' '.join(errors)}")
        return build

    def show_settings(self, sdk: str, *, prefix: list[str] | None = None, env: dict[str, str] | None = None) -> dict[str, Any]:
        command = [*(prefix or []), "xcodebuild", *PROJECT, "-sdk", sdk, "-derivedDataPath", str(self.tmp / "derived/settings"),
                   "-showBuildSettings", "-json"]
        status, stdout, everything = self.run(command, f"settings {sdk}", self.source, env)
        if status:
            raise Failed(f"-showBuildSettings failed for {sdk}: {everything.strip()[-300:]}")
        return {entry["target"]: entry["buildSettings"] for entry in json.loads(stdout)}

    # Checks

    def set(self, key: str, status: str, detail: str) -> None:
        self.checks[key].update(status=status, detail=detail)
        print(f"{status.upper()}: {CHECKS[key]}. {detail}", flush=True)

    def attempt(self, key: str) -> bool:
        """Runs the check method of `key`. It returns the detail of a pass, or raises."""
        try:
            detail = getattr(self, key.replace(" ", "_"))()
        except NotRun as e:
            self.set(key, "not run", str(e))
        except Exception as e:
            self.set(key, "failed", str(e) if isinstance(e, Failed) else f"{type(e).__name__}: {e}")
        else:
            self.set(key, "passed", detail)
        return self.checks[key]["status"] == "passed"

    def all(self) -> None:
        self.source = self.tmp / "checkout/Sample"
        shutil.copytree(SAMPLE, self.source)
        if not self.attempt("plain"):
            return
        if self.attempt("cold"):
            self.attempt("hits")
            if hasattr(self, "warm_build"):
                self.attempt("counted")
                self.attempt("same app")
                self.attempt("breakpoints")
            self.attempt("same path")
            self.attempt("unit tests")
            for key in ("source edit", "header edit", "flag edit"):
                self.attempt(key)
        if self.attempt("worktrees"):
            self.attempt("worktree edit")
        for key in ("device settings", "archive", "own xcconfig", "exit code", "signals", "failing compile"):
            self.attempt(key)

    def plain(self) -> str:
        self.plain_build = self.xcodebuild("plain", self.source, "plain")
        expect_texts(self.plain_build, FLAG_OFF, FLAG_ON)
        return "no leansim"

    def cold(self) -> str:
        self.cold_build = self.xcodebuild("cold", self.source, "cold", prefix=self.lean())
        if not self.cold_build.tasks or not (self.cache.is_dir() and any(self.cache.iterdir())):
            raise Failed(f"Xcode did not use the cache: {self.cold_build.cache()}, cache folder "
                         + ("exists" if self.cache.is_dir() else "missing"))
        return self.cold_build.cache()

    def hits(self) -> str:
        cold = self.cold_build
        warm = self.warm_build = self.xcodebuild("new DerivedData", self.source, "warm", prefix=self.lean())
        for language in SOURCES:
            status, detail = language_result(warm, language)
            if language == "Swift" and status == "failed" and version(self.xcode) < PREFIX_MAPPING_XCODE:
                status, detail = "not run", f"leansim does not promise this for {self.xcode}. {detail}"
            self.set(f"hits {language}", status, detail)
        if warm.hits <= cold.hits or warm.tasks - warm.hits >= cold.tasks - cold.hits:
            raise Failed(f"{warm.cache()}, after {cold.cache()} with an empty cache")
        return f"{warm.cache()}, after {cold.cache()} with an empty cache"

    def counted(self) -> str:
        """A build where every cacheable task was a hit says nothing about a language whose files Xcode does not count."""
        usual = self.warm_build.tasks - self.warm_build.hits
        found = []
        for language, files in SOURCES.items():
            if self.checks[f"hits {language}"]["status"] != "passed":
                continue
            file = self.source / "App" / files[0]
            before = file.read_bytes()
            replace(file, (f"{language} text, version 1", f"{language} text, version 1 with a change"))
            try:
                build = self.xcodebuild(f"only {language} edited", self.source, f"edited {language}", prefix=self.lean())
            finally:
                file.write_bytes(before)
            more = build.tasks - build.hits - usual
            if more < 1:
                raise Failed(f"{language}: {build.cache()} after an edit, so its hits are not proven")
            found.append(f"{language}: {more} more misses after an edit")
        if not found:
            raise NotRun("no language came from the cache")
        return "; ".join(found)

    def same_path(self) -> str:
        shutil.rmtree(self.tmp / "derived/cold")
        return expect_hits(self.xcodebuild("same DerivedData path, emptied", self.source, "cold", prefix=self.lean()))

    def breakpoints(self) -> str:
        """Asks LLDB with full paths, as Xcode does. Nothing is started."""
        # Xcode drops /private from /private/tmp and /private/var in debug info, and LLDB compares paths as text.
        source = Path(re.sub(r"^/private(?=/(tmp|var)/)", "", str(self.source)))
        places = {}
        for file, text in ("SwiftText.swift", "return ["), ("ObjCText.m", "return @"), ("CText.c", "return "):
            path = source / "App" / file
            line = next(n for n, line in enumerate(path.read_text().splitlines(), 1) if text in line)
            places[f"{file}:{line}"] = f"breakpoint set --file {shlex.quote(str(path))} --line {line}"

        def resolved(app: Path) -> list[str]:
            # Xcode puts the code of a debug build into this library.
            library = app / "Sample.debug.dylib"
            commands = [part for command in places.values() for part in ("-o", command)] + ["-o", "breakpoint list"]
            output = self.output("xcrun", "lldb", "--batch", "--no-lldbinit", *commands, str(library if library.exists() else app / "Sample"))
            return sorted(place for place in places if re.search(rf"where = .* at (?:.*/)?{re.escape(place)}\b", output))

        plain, lean = resolved(self.plain_build.app), resolved(self.warm_build.app)
        if plain != sorted(places):
            raise NotRun(f"LLDB resolves only {plain} in the plain build, so there is nothing to compare")
        if lean != plain:
            raise Failed(f"LLDB resolves only {lean} of {plain}")
        return ", ".join(lean) + ". Variables and expressions were not checked"

    def same_app(self) -> str:
        def describe(app: Path) -> dict[str, Any]:
            files = app_files(app)
            archs = {name: sorted(self.output("xcrun", "lipo", "-archs", str(app / name)).split())
                     for name, data in files.items() if data[:4] in MACH_O}
            return dict(files=sorted(files), archs=archs, plist=plistlib.loads(files["Info.plist"]))

        plain = describe(self.plain_build.app)
        if plain["plist"].get("CFBundleIdentifier") != BUNDLE_ID or not plain["archs"]:
            raise Failed("the plain app has no executable or an unexpected bundle ID, so there is nothing to compare")
        for name, build in {"empty cache": self.cold_build, "from the cache": self.warm_build}.items():
            other = describe(build.app)
            different = [f"{key}: {plain[key]} and {other[key]}" for key in plain if plain[key] != other[key]]
            if different:
                raise Failed(f"{name}: {'; '.join(different)}")
        return f"{', '.join(sorted({a for archs in plain['archs'].values() for a in archs}))}; {BUNDLE_ID}"

    def unit_tests(self) -> str:
        deadline = time.monotonic() + self.args.pressure_wait
        while (level := int(self.output("sysctl", "-n", "kern.memorystatus_vm_pressure_level"))) != 1:
            if time.monotonic() > deadline:
                raise NotRun(f"memory pressure is above normal (level {level})")
            time.sleep(5)
        sdk = version(self.output("xcrun", "--sdk", "iphonesimulator", "--show-sdk-version"))
        runtimes = [r for r in json.loads(self.output("xcrun", "simctl", "list", "-j", "runtimes"))["runtimes"]
                    if r["isAvailable"] and r["name"].startswith("iOS ") and (18, 0) <= version(r["version"]) <= sdk]
        phones = [(version(r["version"]), r["identifier"], d["identifier"]) for r in runtimes
                  for d in r["supportedDeviceTypes"] if d["productFamily"] == "iPhone"]
        if not phones:
            raise NotRun("no installed iOS simulator runtime fits this Xcode")
        newest = max(v for v, _, _ in phones)
        _, runtime, device = next(p for p in phones if p[0] == newest)
        try:
            with signals_held():
                udid = self.output("xcrun", "simctl", "create", self.simulator, device, runtime)
            return self.unit_tests_on(udid)
        finally:
            with signals_held():
                self.delete_simulator()

    def delete_simulator(self) -> None:
        """Finds it by its unique name, because a `create` that timed out gave no UDID."""
        devices = json.loads(self.output("xcrun", "simctl", "list", "-j", "devices"))["devices"]
        for udid in [d["udid"] for group in devices.values() for d in group if d["name"] == self.simulator]:
            self.run(["xcrun", "simctl", "shutdown", udid], "simctl shutdown")
            self.output("xcrun", "simctl", "delete", udid)

    def unit_tests_on(self, udid: str) -> str:
        prefix, where = self.lean("--test-build"), f"id={udid}"
        for name, folder in ("test build", "test-1"), ("test build, new DerivedData", "test-2"):
            build = self.xcodebuild(name, self.source, folder, "build-for-testing", prefix=prefix, destination=where)
        archs = self.output("xcrun", "lipo", "-archs", str(build.app / "Sample"))
        if len(archs.split()) != 1:
            raise Failed(f"--test-build built {archs}, not one architecture")
        self.output("xcrun", "simctl", "bootstatus", udid, "-b")
        result = self.tmp / "tests.xcresult"
        test = self.xcodebuild("unit tests", self.source, folder, "test-without-building", "-parallel-testing-enabled", "NO",
                               "-resultBundlePath", str(result), destination=where, check=False)
        summary = json.loads(self.output("xcrun", "xcresulttool", "get", "test-results", "summary", "--path", str(result)))
        passed, failed = summary["passedTests"], summary["failedTests"]
        if test.exit or failed or passed != UNIT_TESTS:
            raise Failed(f"xcodebuild exited with {test.exit}: {passed} of {UNIT_TESTS} tests passed, {failed} failed")
        return f"{passed} tests passed on {archs}. The tested app was built with {build.cache()}"

    def edit(self, name: str, old: list[str], new: list[str], *args: str) -> str:
        """The new build must hold the new texts only: in a new folder, and in one that has the old build."""
        expect_texts(self.cold_build, old, new)
        self.edited_builds(name, self.source, "cold", self.lean(), old, new, *args)
        return f"in new and in existing DerivedData, for {len(SOURCES)} languages"

    def edited_builds(self, name: str, source: Path, existing: str, prefix: list[str], old: list[str], new: list[str], *args: str) -> None:
        for folder, about in (name, "new DerivedData"), (existing, "existing DerivedData"):
            build = self.xcodebuild(f"{name}, {about}", source, folder, "build", *args, prefix=prefix)
            expect_texts(build, new, old)

    def edit_sources(self, source: Path) -> tuple[list[str], list[str]]:
        old = {language: f"{language} text, version 1" for language in SOURCES}
        new = {language: f"{language} text, version 2" for language in SOURCES}
        for language, files in SOURCES.items():
            replace(source / "App" / files[0], (old[language], new[language]))
        return list(old.values()), list(new.values())

    def source_edit(self) -> str:
        return self.edit("source edit", *self.edit_sources(self.source))

    def header_edit(self) -> str:
        old, new = "Header text, version 1", "Header text, version 2"
        replace(self.source / "App/Texts.h", (old, new))
        return self.edit("header edit", [old], [new])

    def flag_edit(self) -> str:
        return self.edit("flag edit", FLAG_OFF, FLAG_ON, *FLAG)

    def worktrees(self) -> str:
        if version(self.xcode) < PREFIX_MAPPING_XCODE:
            status, stdout, everything = self.run(
                [str(self.args.leansim), "build", "--cache-dir", str(self.cache), "--worktrees", "--", "echo", "started"], "worktrees refused")
            if not status or "started" in stdout or "27.2" not in everything:
                raise Failed(f"{self.xcode} is too old for --worktrees, but leansim did not refuse it")
            raise NotRun(f"needs Xcode 27.2 or later, this is {self.xcode}. leansim refused the option, as it should")
        self.trees = first, second = self.tmp / "tree-a/Sample", self.tmp / "other/tree-b/Sample"
        for folder in first, second:
            shutil.copytree(SAMPLE, folder)
        prefix = self.worktree_prefix()
        a = self.xcodebuild("--worktrees, first folder", first, "tree-a", prefix=prefix)
        b = self.xcodebuild("--worktrees, second folder", second, "tree-b", prefix=prefix)
        detail = expect_hits(b)
        if b.hits <= a.hits:
            raise Failed(f"{b.cache()}, after {a.cache()} in the first folder")
        expect_texts(b, FLAG_OFF, FLAG_ON)
        return f"{detail}. First folder: {a.cache()}"

    def worktree_prefix(self) -> list[str]:
        return self.lean("--worktrees", cache=self.tmp / "worktree-cache")

    def worktree_edit(self) -> str:
        first, second = self.trees
        prefix = self.worktree_prefix()
        # One at a time: a new header would hide that the cache ignores an edited source.
        old, new = self.edit_sources(second)
        self.edited_builds("source edit in second folder", second, "tree-b", prefix, old, new)
        header = "Header text, version 1", "Header text, version 2"
        replace(second / "App/Texts.h", header)
        old, new = [*old, header[0]], [*new, header[1]]
        self.edited_builds("header edit in second folder", second, "tree-b", prefix, old, new)
        # The cache now holds both versions. The untouched folder must still get the old one.
        self.edited_builds("untouched first folder", first, "tree-a", prefix, new, old)
        return "sources and a header, in new and in existing DerivedData of both folders"

    def device_settings(self) -> str:
        flags = ["--test-build"] + (["--worktrees"] if version(self.xcode) >= PREFIX_MAPPING_XCODE else [])
        prefix = self.lean(*flags)
        # Without this, a leansim that does nothing would pass.
        self.expect_cache_settings(self.show_settings("iphonesimulator", prefix=prefix))
        plain, lean = self.show_settings("iphoneos"), self.show_settings("iphoneos", prefix=prefix)
        path = "XCODE_XCCONFIG_FILE"  # the variable itself, should Xcode list it
        different = sorted({f"{target}: {name}" for target in {*plain, *lean}
                            for name in {*plain.get(target, {}), *lean.get(target, {})} - {path}
                            if plain.get(target, {}).get(name) != lean.get(target, {}).get(name)})
        if different or not plain.get("Sample"):
            raise Failed(f"different settings: {different}")
        return f"{len(plain['Sample'])} settings with leansim build {' '.join(flags)}"

    def expect_cache_settings(self, targets: dict[str, Any]) -> dict[str, Any]:
        app = targets.get("Sample", {})
        if app.get("COMPILATION_CACHE_ENABLE_CACHING") != "YES" or app.get("COMPILATION_CACHE_CAS_PATH") != str(self.cache):
            raise Failed("the simulator settings do not have the cache turned on in the folder from --cache-dir")
        return app

    def archive(self) -> str:
        path = self.tmp / "Sample.xcarchive"
        command = [*self.lean(), "xcodebuild", *PROJECT, "-destination", "generic/platform=iOS",
                   "-derivedDataPath", str(self.tmp / "derived/archive"), "-archivePath", str(path), "archive"]
        status, stdout, everything = self.run(command, "archive", self.source)
        if not status or "not for release archives" not in everything or stdout.strip() or path.exists():
            raise Failed(f"leansim did not refuse it (exit {status})")
        return f"exit {status}, xcodebuild did not start"

    def own_xcconfig(self) -> str:
        own = self.tmp / "own settings.xcconfig"
        own.write_text("SAMPLE_OWN_SETTING = kept\n" + "".join(f"{f.replace('=', ' = ', 1)}\n" for f in FLAG))
        before = hashlib.sha256(own.read_bytes()).digest(), own.stat().st_mtime_ns, own.stat().st_ino
        env = {**self.env, "XCODE_XCCONFIG_FILE": str(own)}
        prefix = self.lean(env=env)
        app = self.expect_cache_settings(self.show_settings("iphonesimulator", prefix=prefix, env=env))
        if app.get("SAMPLE_OWN_SETTING") != "kept":
            raise Failed("a setting from the file is missing")
        build = self.xcodebuild("own xcconfig", self.source, "own", prefix=prefix, env=env)
        expect_texts(build, FLAG_ON, FLAG_OFF)
        if before != (hashlib.sha256(own.read_bytes()).digest(), own.stat().st_mtime_ns, own.stat().st_ino):
            raise Failed("the file was changed")
        return "its settings are in the build settings and in the app"

    def exit_code(self) -> str:
        status, _, _ = self.run([*self.lean(), "sh", "-c", "exit 37"], "exit 37")
        if status != 37:
            raise Failed(f"a command that exits with 37 gave {status}")
        return "37 stays 37"

    def signals(self) -> str:
        prefix = self.lean()
        status, _, _ = self.run([*prefix, "sh", "-c", "kill -TERM $$"], "killed command")
        if status != -signal.SIGTERM:
            raise Failed(f"a command that died from SIGTERM gave {status}")
        script = "trap 'exit 41' TERM; echo ready; while :; do sleep 0.1; done"
        with subprocess.Popen([*prefix, "sh", "-c", script], env=self.env, stdout=subprocess.PIPE, start_new_session=True) as child:
            self.child = child
            try:
                if child.stdout.readline() != b"ready\n":
                    raise Failed("the command did not start")
                child.send_signal(signal.SIGTERM)
                status = child.wait(timeout=10)
            except subprocess.TimeoutExpired:
                raise Failed("SIGTERM did not reach the command") from None
            finally:
                self.stop_child()
        if status != 41:
            raise Failed(f"the command should have handled SIGTERM and exited with 41, but gave {status}")
        return "SIGTERM sent to leansim is handled by the command"

    def failing_compile(self) -> str:
        with (self.source / "App/CText.c").open("a") as file:
            file.write("#error This must not compile\n")
        plain = self.xcodebuild("compile error, plain", self.source, "plain", check=False)
        lean = self.xcodebuild("compile error", self.source, "error", prefix=self.lean(), check=False)
        if not lean.exit or lean.exit != plain.exit or "This must not compile" not in lean.log:
            raise Failed(f"exit {lean.exit} with leansim and {plain.exit} without it")
        return f"exit {lean.exit} with and without leansim"

    # Results

    def results(self) -> dict[str, Any]:
        statuses = {c["status"] for c in self.checks.values()}
        verdict = "failed" if "failed" in statuses else "incomplete" if "not run" in statuses else "passed"
        return dict(verdict=verdict, **self.about, checks=[dict(id=k, **c) for k, c in self.checks.items()], builds=self.builds)

    def cleanup(self) -> None:
        self.stop_child()
        for path in self.settings:
            if self.made_for_this_run(path):
                path.unlink()

    def made_for_this_run(self, path: Path) -> bool:
        """Whether the cache folder in it is in our temporary folder, which no other build uses."""
        if path.is_symlink() or not path.is_file():
            return False
        found = re.findall(r"^COMPILATION_CACHE_CAS_PATH\S* = (.*)$", path.read_text(errors="replace"), re.M)
        return bool(found) and all(Path(value).is_relative_to(self.tmp) for value in found)


def table(results: dict[str, Any]) -> str:
    counts = {s: sum(c["status"] == s for c in results["checks"]) for s in ("passed", "failed", "not run")}
    cell = lambda text: str(text).replace("|", "\\|").replace("\n", " ")
    lines = [f"### leansim build: {results['verdict']}", "",
             ", ".join(f"{n} {s}" for s, n in counts.items()) + f". {results['xcode']}, macOS {results['macos']}.", "",
             "| Check | Result | Detail |", "| --- | --- | --- |"]
    lines += [f"| {cell(c['check'])} | {'**' + c['status'] + '**' if c['status'] != 'passed' else 'passed'} | {cell(c['detail'])} |"
              for c in results["checks"]]
    lines += ["", "Times are only for finding slow steps. This project is too small to show a speed gain.", "",
              "| Build | Seconds | Hits | Cacheable tasks |", "| --- | --- | --- | --- |"]
    lines += [f"| {cell(b['build'])} | {b['seconds']} | {b['hits']} | {b['tasks']} |" for b in results["builds"]]
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--leansim", type=Path, required=True, help="the leansim binary to test")
    parser.add_argument("--out", type=Path, required=True, help="where to write the results as JSON")
    parser.add_argument("--logs", type=Path, help="keep the output of every command in this folder")
    parser.add_argument("--timeout", type=float, default=600, help="seconds for one command")
    parser.add_argument("--pressure-wait", type=float, default=60, help="seconds to wait for normal memory pressure")
    args = parser.parse_args()
    args.leansim = args.leansim.resolve()
    args.out.parent.mkdir(parents=True, exist_ok=True)

    def stop(number: int, _: Any) -> None:
        raise SystemExit(128 + number)

    for number in STOP_SIGNALS:
        signal.signal(number, stop)
    tmp = Path(tempfile.mkdtemp(prefix="leansim-build-accept-")).resolve()
    try:
        acceptance = Acceptance(args, tmp)
        try:
            acceptance.all()
        finally:
            with signals_held():
                acceptance.cleanup()
                results = acceptance.results()
                args.out.write_text(json.dumps(results, indent=2) + "\n")
                print("\n" + table(results))
                if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
                    with open(summary, "a") as file:
                        file.write(table(results))
    finally:
        with signals_held():
            shutil.rmtree(tmp, ignore_errors=True)
    return int(results["verdict"] == "failed")


if __name__ == "__main__":
    sys.exit(main())
