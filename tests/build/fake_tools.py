"""Stands in for leansim, xcodebuild and other tools in test_accept.py. $FAULT breaks one thing."""
import hashlib, json, os, plistlib, re, signal, sys, time
from pathlib import Path

NAME, ARGS, FAULT, XCODE = Path(sys.argv[0]).name, sys.argv[1:], os.environ.get("FAULT"), os.environ.get("FAKE_XCODE", "27.2")
STATE = Path(__file__).parent
FILES = ["CText.c", "ObjCText.m", "SwiftText.swift"]


def leansim():
    if ARGS == ["version"]:
        return print("leansim 0.18.0")
    own, command = (ARGS[:ARGS.index("--")], ARGS[ARGS.index("--") + 1:]) if "--" in ARGS else (ARGS, [])
    if "archive" in command and FAULT != "archive runs":
        sys.exit("leansim: leansim build is not for release archives. Run this command without it")
    if "--worktrees" in own and XCODE < "27.2" and FAULT != "worktrees on old Xcode":
        sys.exit("leansim: --worktrees needs Xcode 27.2 or later")
    if FAULT == "foreign settings file" and "--print-env" in own:
        return print(f"export XCODE_XCCONFIG_FILE='{STATE / 'foreign/build/own.xcconfig'}'")
    lines = [f"COMPILATION_CACHE_CAS_PATH = {own[own.index('--cache-dir') + 1]}"]
    if FAULT != "cache off":
        lines.append("COMPILATION_CACHE_ENABLE_CACHING = YES")
    if FAULT == "device settings":
        lines.append("DEVICE = leak")
    lines += [f"{flag} = YES" for flag in ("--worktrees", "--test-build") if flag in own]
    old = os.environ.get("XCODE_XCCONFIG_FILE")
    if old and FAULT != "own xcconfig ignored":
        lines.insert(0, Path(old).read_text())
    if old and FAULT == "own xcconfig changed":
        Path(old).write_text(Path(old).read_text() + "\n")
    text = "\n".join(lines)
    file = STATE / "build" / (hashlib.sha256(text.encode()).hexdigest() + ".xcconfig")
    file.parent.mkdir(exist_ok=True)
    file.write_text(text)
    if "--print-env" in own:
        return print(f"export XCODE_XCCONFIG_FILE='{file}'")
    os.environ["XCODE_XCCONFIG_FILE"] = str(file)
    if FAULT == "exit code lost" and command[-1] == "exit 37":
        sys.exit(1)
    if FAULT == "signal lost" and "trap" in command[-1]:
        signal.signal(signal.SIGTERM, signal.SIG_IGN)
    os.execvp(command[0], command)


def xcodebuild():
    if ARGS == ["-version"]:
        return print(f"Xcode {XCODE}\nBuild version 1A1")
    settings = {}
    config = os.environ.get("XCODE_XCCONFIG_FILE")
    for line in [*(Path(config).read_text().splitlines() if config else []), *ARGS]:
        if match := re.match(r"([\w-]+) ?= ?(.*)", line):
            settings[match[1]] = match[2]
    value = lambda option: ARGS[ARGS.index(option) + 1]
    if "-showBuildSettings" in ARGS:
        if value("-sdk") == "iphoneos":
            settings = {k: v for k, v in settings.items() if k == "DEVICE"}
        return print(json.dumps([{"target": "Sample", "buildSettings": {"NAME": "Sample", **settings}}]))
    if "archive" in ARGS:
        return print("** ARCHIVE SUCCEEDED **")
    if "test-without-building" in ARGS:
        return
    folder = Path(value("-derivedDataPath"))
    header, flag = Path("App/Texts.h").read_text(), "SAMPLE_FLAG" in settings.get("GCC_PREPROCESSOR_DEFINITIONS", "")
    place = "" if "--worktrees" in settings else os.getcwd()
    if FAULT == "cache needs the same DerivedData":
        place += str(folder)
    archs = ["arm64"] if "--test-build" in settings else ["arm64", "x86_64"]
    objects, hits, tasks = [], 0, 0
    for file in FILES:
        source = Path("App", file).read_text()
        key = [file, place, source, header, flag]
        for part, fault in enumerate(["", "", "stale source", "stale header", "stale flag"]):
            if fault and FAULT == fault:
                key[part] = ""
        if file.endswith(".swift") and XCODE < "27.2":
            key.append(str(folder))
        if FAULT == "Swift never cached" and file.endswith(".swift"):
            key.append(time.time())
        if FAULT == "stale in second folder" and "tree-b" in os.getcwd() and "version 2" in source:
            key[2] = source.replace("version 2", "version 1")
        for arch in archs:
            print(f"{'SwiftCompile' if file.endswith('.swift') else 'CompileC'} {arch} {os.getcwd()}/App/{file} (in target 'Sample')\n    cd x\n")
            if "#error" in source:
                print(f"{file}: error: This must not compile")
                sys.exit(0 if FAULT == "failure hidden" and config else 65)
            built = re.sub(r"#(?:if|ifdef) SAMPLE_FLAG\n(.*?)#else\n(.*?)#endif", r"\1" if flag else r"\2", source, flags=re.S) + header
            if FAULT == "Swift not counted" and file.endswith(".swift"):
                objects.append(built)
                continue
            if settings.get("COMPILATION_CACHE_ENABLE_CACHING") == "YES":
                entry = Path(settings["COMPILATION_CACHE_CAS_PATH"], hashlib.sha256(repr([*key, arch]).encode()).hexdigest())
                hit = entry.exists()
                hits, tasks = hits + hit, tasks + 1
                print("Cache hit" if hit else "Cache miss")
                entry.parent.mkdir(exist_ok=True)
                built = entry.read_text() if hit else built
                entry.write_text(built)
            objects.append(built)
        print("PrecompileModule /x/UIKit.pcm\n\nCache hit")
    if tasks:
        print(f"note: {hits} hits / {tasks} cacheable tasks ({100 * hits // tasks}%)")
    app = folder / "Build/Products/Debug-iphonesimulator/Sample.app"
    app.mkdir(parents=True, exist_ok=True)
    if FAULT == "architecture lost" and hits:
        archs = archs[:1]
    (app / "Sample").write_bytes(b"\xcf\xfa\xed\xfe" + "\n".join([" ".join(archs), *objects]).encode())
    (app / "Info.plist").write_bytes(plistlib.dumps({"CFBundleIdentifier": "dev.leansim.sample", "Changed": FAULT == "plist" and bool(hits)}))


def xcrun():
    if ARGS[0] == "lipo":
        print(Path(ARGS[2]).read_bytes()[4:].split(b"\n")[0].decode())
    elif ARGS[0] == "xcresulttool":
        print(json.dumps({"passedTests": 0 if FAULT == "no tests ran" else 3, "failedTests": 0}))
    elif ARGS[0] == "lldb":
        for command in ARGS:
            if match := re.search(r"--file (\S*)/(\S+) --line (\d+)", command):
                # Debug info has no /private, and LLDB compares paths as text.
                lost = match[1].startswith("/private/") or FAULT == "breakpoints lost" and "derived/warm" in ARGS[-1]
                print("Breakpoint 1: " + ("no locations (pending).\nWARNING:  Unable to resolve breakpoint to any actual locations." if lost
                                          else f"where = Sample.debug.dylib`f + 4 at {match[2]}:{match[3]}:5, address = 0x0000000000001218"))
    elif "--show-sdk-version" in ARGS:
        print("27.2")
    elif ARGS[1] == "list" and "devices" in ARGS:
        calls = [line.split() for line in (STATE / "simctl.log").read_text().splitlines()]
        gone = {call[1] for call in calls if call[0] == "delete"}
        print(json.dumps({"devices": {"r27.2": [{"name": call[1], "udid": f"UDID-{call[1]}"} for call in calls
                                                if call[0] == "create" and f"UDID-{call[1]}" not in gone] + [{"name": "Mine", "udid": "MINE"}]}}))
    elif ARGS[1] == "list":
        print(json.dumps({"runtimes": [{"isAvailable": True, "name": f"iOS {v}", "version": v, "identifier": f"r{v}", "supportedDeviceTypes": [
            {"productFamily": "iPhone", "identifier": "phone"}]} for v in ("17.5", "26.4.1", "27.2", "27.3")]}))
    else:
        with (STATE / "simctl.log").open("a") as log:
            log.write(" ".join(ARGS[1:]) + "\n")
        if ARGS[1] == "create":
            if FAULT == "slow create":
                time.sleep(2)
            print(f"UDID-{ARGS[2]}")


if NAME == "sysctl":
    print(4 if FAULT == "memory pressure" else 1)
elif NAME == "sw_vers":
    print("27.0")
else:
    {"leansim": leansim, "xcodebuild": xcodebuild, "xcrun": xcrun}[NAME]()
