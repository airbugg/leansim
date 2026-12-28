"""The checks that tools/check.py runs. `before` says what a check holds up: a commit, a push (the default) or a merge."""
import re, sys
from pathlib import Path

RUST = ["Cargo.toml", "Cargo.lock", ".cargo", "rust-toolchain.toml", "clippy.toml", "rustfmt.toml", "NOTICE", "crates"]
OLDEST = re.search(r'^rust-version = "(.*)"$', (Path(__file__).parents[1] / "Cargo.toml").read_text(), re.M)[1]
# The Apple backend compiles only for a Mac, which clippy can check from anywhere.
MAC = "aarch64-apple-darwin"
FOR_MAC = [] if sys.platform == "darwin" else ["--target", MAC]

TOOLS = {"rust": ["cargo", "--version", "--verbose"], "python": [sys.executable, "--version"],
         "xcode": ["xcodebuild", "-version"]}
FORMATTERS = {".rs": ["rustfmt", "--edition", "2024"]}
LINT = "clippy"
PUBLIC = "airbugg/leansim"  # no commit pushed there may carry a personal address


def cargo(name, *run, **more):
    return {"name": name, "lane": "cargo", "inputs": RUST, "tools": ["rust"], "run": list(run), **more}


LEANSIM = "target/release/leansim"


def on_simulators(name, folder, *run):
    return {"name": name, "lane": "alone", "inputs": ["Cargo.toml", "Cargo.lock", folder, "crates"],
            "tools": ["rust", "xcode"], "only": "darwin", "before": "merge",
            "run": [["mkdir", "-p", "target"], ["cargo", "build", "--release", "--locked", "-p", "leansim-cli"], *run]}


CHECKS = [
    cargo("format", ["cargo", "fmt", "--check"], before="commit"),
    cargo("clippy", *([["rustup", "target", "add", MAC]] if FOR_MAC else []),
          ["cargo", "clippy", "--workspace", "--all-targets", "--locked", *FOR_MAC, "--", "-D", "warnings"]),
    cargo("tests", ["cargo", "test", "--workspace", "--locked"], only="darwin"),
    # What a push can test without a Mac.
    *([cargo("core tests", ["cargo", "test", "-p", "leansim-core", "--locked"])] if FOR_MAC else []),
    # The core has to work on Linux too, which nothing on a Mac would notice.
    cargo("core on Linux", ["rustup", "target", "add", "x86_64-unknown-linux-gnu"],
          ["cargo", "clippy", "-p", "leansim-core", "--all-targets", "--locked", "--target", "x86_64-unknown-linux-gnu",
           "--", "-D", "warnings"]),
    cargo("core tests on Linux", ["rustup", "target", "add", "aarch64-unknown-linux-gnu"],
          ["env", "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER=tools/run_on_linux.sh", "cargo-zigbuild", "test",
           "-p", "leansim-core", "--all-targets", "--locked", "--target", "aarch64-unknown-linux-gnu"],
          only="darwin", before="merge", needs=["cargo-zigbuild", "colima"], inputs=[*RUST, "tools/run_on_linux.sh"]),
    cargo(f"Rust {OLDEST}", ["rustup", "toolchain", "install", OLDEST, "--profile", "minimal", "--target", MAC],
          ["rustup", "run", OLDEST, "cargo", "check", "--locked", "--workspace", "--target", MAC,
           "--target-dir", "target/oldest"], before="merge"),
    cargo("installer", ["sh", "tools/check_install.sh"], only="darwin", before="merge",
          inputs=[*RUST, "setup", "install.sh", "tools/check_install.sh", "tools/stamp_install.sh"]),
    {"name": "setup", "inputs": ["setup", "install.sh", "tools/stamp_install.sh", "Cargo.toml"], "tools": ["python"],
     "run": [[sys.executable, "setup/test_setup.py"]], "only": "darwin"},
    {"name": "check script", "inputs": ["tools/check.py", "tools/test_check.py"], "tools": ["python"],
     "run": [[sys.executable, "tools/test_check.py"]]},
    {"name": "pool script", "inputs": ["tests/pool"], "tools": ["python"], "before": "merge",
     "run": [[sys.executable, "tests/pool/test_accept.py"]]},
    {"name": "build script", "inputs": ["tests/build"], "tools": ["python"], "before": "merge",
     "run": [[sys.executable, "tests/build/test_accept.py"]]},
    # Alone, because builds would raise the memory pressure that they check.
    on_simulators("pool on simulators", "tests/pool",
                  [sys.executable, "tests/pool/accept.py", LEANSIM, "--max", "2", "--keep-going", "--out", "target/pool.json"]),
    # It exits with 0 also when it had to leave something out.
    on_simulators("build with Xcode", "tests/build",
                  # Here and not in the installer's check, which can run as a user that has no simulators.
                  [LEANSIM, "list"],
                  [sys.executable, "tests/build/accept.py", "--leansim", LEANSIM, "--logs", "target/build-logs",
                   "--out", "target/build.json"],
                  [sys.executable, "-c", "import json, sys; verdict = json.load(open('target/build.json'))['verdict']; "
                   "sys.exit(verdict != 'passed' and f'verdict: {verdict}')"]),
]
