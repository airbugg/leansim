#!/usr/bin/env python3
"""Runs this repository's checks on this machine, and only those whose inputs changed since they last passed.

  tools/check.py              every check, as needed before a merge
  tools/check.py --quick      the checks that a branch push needs: those whose files differ from main
  tools/check.py --no-simulators   every check that boots no simulator. On a shared Mac, run this first with
                              `leansim queue run --sims 0`. Then the full run has only the simulator checks left.
  tools/check.py --hooks      set up git: a commit needs the instant checks, a push the quick ones, main and tags all
  tools/check.py --list       what has passed for the current commit
  tools/check.py --merge 29   merge that pull request by pushing its exact commit to main, if it has passed everything.
                              GitHub's own merge would add a commit with the account's private address.

A push or merge to the public repository that tools/checks.py names is refused if a commit in it carries a personal
address: anyone could read it there, also in a branch.

tools/checks.py lists the checks. A pass is stored in the git folder under a hash of the check's commands, its tools
and its committed inputs. So only committed work counts, and going back to an older version needs no new run.
A check that this machine can't run is a failure, except for a push, which says what it left out.

Claude Code calls --edited after each edit, to format the file, and --stop before it finishes, to lint (see
.claude/settings.json).
"""
import argparse, concurrent.futures, fcntl, functools, hashlib, json, os, re, shutil, subprocess, sys, tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
MARK = "# tools/check.py"
# What --hooks added to a hook, now or in an earlier version.
ADDED = re.compile(r"\n# (?:tools/check\.py|leansim checks)\n(?:check=.*\n)?.*--pre-(?:commit|push).*")
NO_PERSON = re.compile(r"noreply@.+|.+@users\.noreply\.github\.com")
STAGES = ["commit", "push", "merge"]
sys.path.insert(0, str(ROOT / "tools"))
sys.dont_write_bytecode = True
import checks
from checks import CHECKS, FORMATTERS, LINT, TOOLS


def git(*args):
    return subprocess.run(["git", "-C", str(ROOT), *args], check=True, capture_output=True, text=True).stdout.strip()


@functools.lru_cache(None)
def environment():
    env = dict(os.environ, CARGO_TERM_COLOR="never", NO_COLOR="1")
    # Hooks and login-less shells often lack these.
    env["PATH"] += "".join(":" + str(p) for p in [Path.home() / ".cargo/bin", Path.home() / ".bun/bin",
                                                  "/opt/homebrew/opt/rustup/bin", "/opt/homebrew/bin"])
    # git sets these for hooks, where they would redirect the checks' own repositories.
    return {k: v for k, v in env.items() if not k.startswith("GIT_")}


@functools.lru_cache(None)
def version(tool):
    """So that an update of a tool runs its checks again."""
    try:
        return subprocess.run(TOOLS[tool], cwd=ROOT, env=environment(), capture_output=True, text=True).stdout
    except OSError:
        return None


def key(check, commit):
    listing = git("ls-tree", "-r", commit, "--", *check["inputs"])
    text = json.dumps([check["name"], sys.platform, check["run"], listing, [version(t) for t in check.get("tools", [])]])
    return hashlib.sha256(text.encode()).hexdigest()


def lacking(check):
    """What this machine is missing to run it, or None."""
    if check.get("only", sys.platform) != sys.platform:
        return "a Mac" if check["only"] == "darwin" else "Linux"
    return next((n for n in check.get("needs", []) if not shutil.which(n, path=environment()["PATH"])), None)


def wanted(stage):
    return [c for c in CHECKS if STAGES.index(c.get("before", "push")) <= STAGES.index(stage)
            and (stage == "merge" or not lacking(c))]


def passes():
    folder = Path(git("rev-parse", "--path-format=absolute", "--git-common-dir")) / "checks"
    folder.mkdir(exist_ok=True)
    return folder


def touched(check, commit):
    """Whether this branch changes what the check reads. Without a main to compare with, everything counts."""
    try:
        base = git("merge-base", commit, "origin/main")
        return bool(git("diff", "--name-only", base, commit, "--", "tools/checks.py", *check["inputs"]))
    except subprocess.CalledProcessError:
        return True


def missing(commit, stage):
    done = passes()
    return [c for c in wanted(stage) if not (done / key(c, commit)).exists() and (stage != "push" or touched(c, commit))]


def run_one(check, log):
    """Returns why it failed, or None."""
    for command in check["run"]:
        log.write(f"$ {' '.join(command)}\n".encode())
        log.flush()
        try:
            code = subprocess.run(command, cwd=ROOT, env=environment(), stdin=subprocess.DEVNULL,
                                  stdout=log, stderr=log).returncode
        except OSError as e:
            return str(e)
        if code:
            return f"exit {code}"


def tail(log, lines=40):
    return "\n".join(log.read_text(errors="replace").splitlines()[-lines:])


def run(stage, simulators_too=True):
    """Runs what hasn't passed for HEAD, one check at a time in each lane. Returns whether all have passed."""
    if git("status", "--porcelain"):
        sys.exit("Commit or stash first: a pass is stored for committed files only.")
    # One run at a time per user, whatever the clone: they would compete for the same processor and memory.
    lock = open(Path(tempfile.gettempdir()) / f"checks-{os.getuid()}.lock", "w")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print("Waiting for another run of checks on this machine.", flush=True)
        fcntl.flock(lock, fcntl.LOCK_EX)
    commit, done, failed = git("rev-parse", "HEAD"), passes(), []

    def lane(checks):
        for check in checks:
            log = done / (re.sub(r"\W+", "-", check["name"]) + ".log")
            start = time.monotonic()
            if lacking(check):
                log.write_text("")
                error = f"needs {lacking(check)}"
            else:
                with log.open("wb") as out:
                    error = run_one(check, out)
            took = f"{time.monotonic() - start:.0f} s"
            if not error and (git("rev-parse", "HEAD") != commit or git("status", "--porcelain")):
                error = "the files changed while it ran"
            if error:
                failed.append(check)
                print(f"FAILED  {check['name']} ({took}): {error}\n{tail(log)}", flush=True)
            else:
                (done / key(check, commit)).write_text(f"{check['name']}, {commit}, {time.strftime('%F %T')}, {took}\n")
                print(f"passed  {check['name']} ({took})", flush=True)

    lanes = {}
    for check in missing(commit, stage):
        lanes.setdefault(check.get("lane", check["name"]), []).append(check)
    alone = lanes.pop("alone", [])
    later = [] if simulators_too else [c["name"] for c in alone]
    with concurrent.futures.ThreadPoolExecutor(max(len(lanes), 1)) as pool:
        list(pool.map(lane, lanes.values()))
    # Last, because the others would disturb what these measure.
    if not later:
        lane(alone)
    left_out = [f"{c['name']} (needs {lacking(c)})" for c in CHECKS if lacking(c)]
    if stage != "merge" and left_out:
        print(f"Not run on this machine: {', '.join(left_out)}.")
    if later:
        print(f"Still to run, on simulators: {', '.join(later)}.")
    elif not failed:
        print("Everything has passed." if stage == "merge" else "Everything that this push needs has passed.")
    return not failed


def repository(url=None):
    return "/".join(re.split(r"[/:]", (url or git("remote", "get-url", "origin")).rstrip("/").removesuffix(".git"))[-2:])


def gh(*args):
    return subprocess.run(["gh", "api", *args], capture_output=True, text=True, env=environment())


def refuse_personal(url, pushed):
    """Stops when pushing this commit or tag there would publish a personal address."""
    if repository(url).lower() != getattr(checks, "PUBLIC", "").lower():
        return
    # What is public already is asked anew: this clone's own idea of it can be older than the repository.
    public = "refs/checks/public"
    known = subprocess.run(["git", "-C", str(ROOT), "fetch", "-q", "--no-tags", url, f"+refs/heads/main:{public}"],
                           capture_output=True)
    lines = git("log", "--format=%h <%ae> <%ce> %(trailers:only,unfold,separator=%x20)", pushed,
                *([] if known.returncode else [f"^{public}"])).splitlines()
    while git("cat-file", "-t", pushed) == "tag":
        tag = git("cat-file", "tag", pushed)
        lines.append(f"{pushed[:9]} " + re.search("^tagger .*", tag, re.M)[0])
        pushed = re.match("object (.*)", tag)[1]
    personal = [f"{line.split()[0]} {address}" for line in lines
                for address in dict.fromkeys(re.findall(r"<([^<>]*@[^<>]*)>", line)) if not NO_PERSON.fullmatch(address)]
    if personal:
        sys.exit("Refused: this would publish a personal address.\n" + "\n".join(personal))


def merge(number):
    commit, repo = git("rev-parse", "HEAD"), repository()
    answer = gh(f"repos/{repo}/pulls/{number}")
    if answer.returncode:
        sys.exit(f"GitHub didn't answer about PR {number}: {answer.stderr.strip()}")
    pr = json.loads(answer.stdout)
    if pr["head"]["sha"] != commit:
        sys.exit(f"Check out {pr['head']['sha'][:9]} first: that is what PR {number} would merge.")
    if pr["state"] != "open" or pr["draft"]:
        sys.exit(f"PR {number} is {'a draft' if pr['draft'] else pr['state']}.")
    git("fetch", "-q", "origin", f"refs/heads/{pr['base']['ref']}")
    # Then the merge has exactly the files that were checked.
    if git("merge-base", "HEAD", "FETCH_HEAD") != git("rev-parse", "FETCH_HEAD"):
        sys.exit(f"Merge {pr['base']['ref']} into the branch and run the checks again.")
    names = [c["name"] for c in missing(commit, "merge")]
    if names:
        sys.exit(f"Not passed: {', '.join(names)}. Run tools/check.py.")
    refuse_personal(git("remote", "get-url", "--push", "origin"), commit)
    # Without force, so git refuses it when the base has moved since. GitHub then marks the pull request as merged.
    done = subprocess.run(["git", "-C", str(ROOT), "push", "--no-follow-tags", "origin", f"{commit}:refs/heads/{pr['base']['ref']}"])
    sys.exit(done.returncode)


def install_hooks():
    # An earlier version kept its hooks in the repository.
    if subprocess.run(["git", "-C", str(ROOT), "config", "--local", "core.hooksPath"], capture_output=True,
                      text=True).stdout.strip() == ".githooks":
        git("config", "--local", "--unset", "core.hooksPath")
    folder = Path(git("rev-parse", "--path-format=absolute", "--git-path", "hooks"))
    # With a global core.hooksPath this folder serves every repository of this person.
    if Path(git("rev-parse", "--path-format=absolute", "--git-common-dir")).resolve() not in folder.resolve().parents:
        print(f"No git hooks added, because {folder} is not only this clone's. Run tools/check.py before you push.")
        return
    for name in ("pre-commit", "pre-push"):
        hook = folder / name
        text = hook.read_text() if hook.exists() else "#!/bin/sh\n"
        # Git gives this hook the address that it pushes to. In the environment, as older branches take no such argument.
        run = 'exec env PUSH_URL="$2" python3' if name == "pre-push" else "exec python3"
        text = ADDED.sub("", text)
        if not re.match(r"#!\s*\S*(/| )(ba|z)?sh\b", text):
            sys.exit(f"{hook} is not a shell script. Add this to it: tools/check.py --{name}")
        hook.parent.mkdir(exist_ok=True)
        # A checkout from before this file has nothing to run.
        hook.write_text(text.rstrip("\n") + f'\n{MARK}\ncheck="$(git rev-parse --show-toplevel)/tools/check.py"\n'
                        f'[ ! -f "$check" ] || {run} "$check" --{name}\n')
        hook.chmod(0o755)


def pre_commit():
    staged = git("diff", "--cached", "--name-only", "--diff-filter=d").splitlines()
    for check in wanted("commit"):
        if not any(f == i or f.startswith(i + "/") for f in staged for i in check["inputs"]):
            continue
        with tempfile.NamedTemporaryFile() as log:
            error = run_one(check, log)
            if error:
                sys.exit(f"Not committed, {check['name']}: {error}\n{tail(Path(log.name))}")


def pre_push():
    url = os.environ.get("PUSH_URL") or git("remote", "get-url", "--push", "origin")
    for line in sys.stdin:
        _, commit, ref, _ = line.split()
        if not commit.strip("0"):
            continue
        refuse_personal(url, commit)
        stage = "merge" if ref == "refs/heads/main" or ref.startswith("refs/tags/") else "push"
        if ref.startswith("refs/tags/"):
            commit = git("rev-parse", commit + "^{commit}")
        if missing(commit, stage):
            if commit != git("rev-parse", "HEAD"):
                sys.exit(f"Not pushed: {commit[:9]} hasn't passed the checks. Check it out and push again.")
            if not run(stage):
                sys.exit("Not pushed.")


def edited():
    path = Path(json.load(sys.stdin).get("tool_input", {}).get("file_path") or "/")
    command = FORMATTERS.get(path.suffix)
    if command and ROOT in path.resolve().parents and path.exists():
        # Half-finished code doesn't parse, and --stop reports that.
        subprocess.run([*command, str(path)], cwd=ROOT, env=environment(), capture_output=True)


def stop():
    if json.load(sys.stdin).get("stop_hook_active"):
        return
    check = next(c for c in CHECKS if c["name"] == LINT)
    files = [git(*command, "--", *check["inputs"]) for command in (
        ["diff", "HEAD", "--name-only"], ["ls-files", "--others", "--exclude-standard"])]
    paths = [ROOT / line for text in files for line in text.splitlines()]
    if not paths:
        return
    # With the commit, because the same edit can fail on top of another one.
    edits = [git("rev-parse", "HEAD"), *((p, p.is_file() and p.read_bytes()) for p in paths)]
    state = hashlib.sha256(repr(edits).encode()).hexdigest()
    seen = passes() / "linted"
    if seen.exists() and seen.read_text() == state:
        return
    log = passes() / "lint-before-finishing.log"
    with log.open("wb") as out:
        error = run_one(check, out)
    if error:
        print(f"{check['name']} fails on your uncommitted changes ({error}):\n{tail(log)}", file=sys.stderr)
        sys.exit(2)
    seen.write_text(state)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    mode = parser.add_mutually_exclusive_group()
    for flag in ("--quick", "--no-simulators", "--hooks", "--list"):
        mode.add_argument(flag, action="store_true")
    for flag in ("--pre-commit", "--pre-push", "--edited", "--stop"):
        mode.add_argument(flag, action="store_true", help=argparse.SUPPRESS)
    mode.add_argument("--merge", type=int, metavar="PR")
    args = parser.parse_args()
    if args.hooks:
        install_hooks()
    elif args.pre_commit:
        pre_commit()
    elif args.pre_push:
        pre_push()
    elif args.edited:
        edited()
    elif args.stop:
        stop()
    elif args.merge:
        merge(args.merge)
    elif args.list:
        waiting = [c["name"] for c in missing(git("rev-parse", "HEAD"), "merge")]
        for check in CHECKS:
            print(f"{'  -   ' if check['name'] in waiting else 'passed'}  {check['name']}")
    elif args.quick:
        sys.exit(not run("push"))
    else:
        sys.exit(not run("merge", not args.no_simulators))


if __name__ == "__main__":
    main()
