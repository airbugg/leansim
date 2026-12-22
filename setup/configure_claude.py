#!/usr/bin/python3 -I
"""Install the leansim skill, CLAUDE.md block and guard hook into a Claude Code config folder.

  configure_claude.py <config-dir> [--no-hooks] [--check]

Everything is read and validated before anything is written. Each changed file is first copied to
<file>.bak-leansim-<time>-<random>, then exchanged atomically with its permissions, access lists and extended
attributes kept. Files are changed one at a time; an interrupted run leaves each one either unchanged or
changed with a backup, and a rerun finishes the job. --check writes nothing.
"""
import ctypes, json, os, secrets, shlex, signal, stat, subprocess, sys, tempfile, time

HERE = os.path.join(os.path.dirname(os.path.abspath(__file__)), "claude")
BEGIN, END = "<!-- leansim:begin", "<!-- leansim:end -->"


def read(path):
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


def fail(message):
    sys.exit(f"leansim setup: {message}. Nothing in the Claude folder was changed.")


def unique(pairs):
    if len({k for k, _ in pairs}) != len(pairs):
        raise ValueError("a key appears twice in the same object")
    return dict(pairs)


def with_block(text, snippet, path):
    begins, ends = text.count(BEGIN), text.count(END)
    if begins == ends == 0:
        return text.rstrip("\n") + ("\n\n" if text.strip() else "") + snippet
    start, end = text.find(BEGIN), text.find(END)
    if (begins, ends) != (1, 1) or end < start:
        fail(f"{path} has unmatched or repeated leansim:begin/end markers; fix or remove them")
    return text[:start] + snippet.rstrip("\n") + text[end + len(END):]


def valid_entry(entry):
    return (isinstance(entry, dict) and isinstance(entry.get("matcher", ""), str)
            and isinstance(entry.get("hooks"), list)
            and all(isinstance(h, dict) and isinstance(h.get("type"), str)
                    and (h["type"] != "command" or isinstance(h.get("command"), str)) for h in entry["hooks"]))


def with_hook(text, hook, path, given):
    # Only the exact paths this setup has written: the hook's absolute path now and in the first version
    # (leansim-guard.sh), plus the relative form the first version wrote when the folder was given as one.
    # Never match by file name alone: a company hook may share it.
    names = [os.path.basename(hook), "leansim-guard.sh"]
    paths = {os.path.join(os.path.dirname(hook), n) for n in names}
    written = {os.path.join(given, "hooks", n) for n in names}  # the folder exactly as it was given, maybe relative
    ours = paths | written | {shlex.quote(p) for p in paths | written}

    def is_ours(handler):
        command = handler.get("command", "") if handler["type"] == "command" else ""
        return command in ours or (not os.path.isabs(command) and os.path.abspath(command) in paths)

    try:
        settings = json.loads(text, object_pairs_hook=unique) if text.strip() else {}
    except ValueError as e:
        fail(f"{path} is not valid JSON ({e})")
    if not isinstance(settings, dict):
        fail(f"{path} must contain an object")
    hooks = settings.setdefault("hooks", {})
    if not isinstance(hooks, dict):
        fail(f"hooks in {path} must be an object")
    entries = hooks.setdefault("PreToolUse", [])
    if not isinstance(entries, list) or not all(map(valid_entry, entries)):
        fail(f"hooks.PreToolUse in {path} has an entry that Claude Code would not accept")
    wanted = {"matcher": "Bash", "hooks": [{"type": "command", "command": shlex.quote(hook)}]}
    if wanted in entries and sum(is_ours(h) for e in entries for h in e["hooks"]) == 1:
        return text
    kept = []
    for e in entries:
        rest = [h for h in e["hooks"] if not is_ours(h)]
        if rest or not e["hooks"]:
            kept.append({**e, "hooks": rest})
    hooks["PreToolUse"] = kept + [wanted]
    return json.dumps(settings, indent=2, ensure_ascii=False) + "\n"


def prepare(path, text, mode, exists, name):
    """Write the new text to a hidden file beside the target, then give it the name `name`.

    It is complete before it gets that name, so an interruption leaves at most a hidden .leansim- file.
    """
    fd, tmp = tempfile.mkstemp(prefix=".leansim-", dir=os.path.dirname(path))
    os.close(fd)
    try:
        if exists:
            subprocess.run(["/bin/cp", "-p", path, tmp], check=True)  # keep the file's protections
        with open(tmp, "w", encoding="utf-8", newline="") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, mode)
        if name is None:
            return tmp  # stays hidden
        os.link(tmp, name)  # never replaces an existing file
        os.unlink(tmp)
    except BaseException:
        if os.path.exists(tmp):
            os.unlink(tmp)
        raise
    return name


LIBC = ctypes.CDLL(None, use_errno=True)


def swap(a, b):
    """Exchange two files atomically (macOS renamex_np with RENAME_SWAP), so neither version is ever lost."""
    if LIBC.renamex_np(os.fsencode(a), os.fsencode(b), 0x2) != 0:
        e = ctypes.get_errno()
        raise OSError(e, os.strerror(e), b)


def denied(item, right):
    """Whether an access list denies this right, which os.access does not report."""
    r = subprocess.run(["/bin/ls", "-led", os.path.realpath(item)], capture_output=True, text=True, check=True)
    return any(right in line.split(" deny ")[1].split(",") for line in r.stdout.splitlines() if " deny " in line)


def unchanged(path, exists, old):
    """Whether the file is still as it was read, so a save made meanwhile is not overwritten."""
    if not exists:
        return not os.path.lexists(path)
    try:
        return read(path) == old
    except OSError:
        return False


def main():
    flags = {a for a in sys.argv[1:] if a.startswith("--")}
    dirs = [a for a in sys.argv[1:] if not a.startswith("--")]
    if len(dirs) != 1 or flags - {"--no-hooks", "--check"}:
        sys.exit(__doc__)
    root = os.path.abspath(dirs[0])
    skill = os.path.join(root, "skills", "leansim-simulators", "SKILL.md")
    hook = os.path.join(root, "hooks", "leansim-guard.py")
    # The user's own files may be links into a dotfiles folder: change the file they point to.
    notes = os.path.realpath(os.path.join(root, "CLAUDE.md"))
    settings = os.path.realpath(os.path.join(root, "settings.json"))
    changes = []

    def plan(path, make, mode=0o644, executable=False):
        exists = os.path.lexists(path)
        try:
            if exists and not stat.S_ISREG(os.lstat(path).st_mode):
                fail(f"{path} is not a regular file; move it away first")
            old = read(path) if exists else ""
            mode = stat.S_IMODE(os.stat(path).st_mode) if exists else mode
        except (OSError, UnicodeError) as e:
            fail(f"cannot read {path} ({e})")
        new = make(old)
        if executable:
            mode |= 0o755
        if not exists or new != old or executable and not os.access(path, os.X_OK):
            parent = os.path.dirname(path)
            while not os.path.lexists(parent):
                parent = os.path.dirname(parent)
            # Writing goes through a temporary file renamed into place, which needs delete_child on the folder.
            if not os.path.isdir(parent) or not os.access(parent, os.W_OK | os.X_OK) or denied(parent, "delete_child"):
                fail(f"cannot create files in {parent}")
            if exists and (not os.access(path, os.W_OK) or denied(path, "delete")):
                fail(f"{path} is write-protected")
            changes.append((path, exists, old, new, mode))

    plan(skill, lambda _: read(os.path.join(HERE, "skills", "leansim-simulators", "SKILL.md")))
    plan(notes, lambda old: with_block(old, read(os.path.join(HERE, "CLAUDE.snippet.md")), notes))
    if "--no-hooks" not in flags:
        plan(hook, lambda _: read(os.path.join(HERE, "leansim-guard.py")), 0o755, True)
        plan(settings, lambda old: with_hook(old, hook, settings, dirs[0]), 0o600)
    if "--check" in flags:
        return
    if not all(unchanged(path, exists, old) for path, exists, old, _, _ in changes):
        fail("a file changed while setup was reading it, perhaps saved by a running Claude Code; run setup again")
    now = time.strftime("%Y%m%d-%H%M%S")
    # Each file stands alone and is valid on its own, so no rollback across files is needed:
    # a rerun picks up where an interrupted one stopped. Setup only ever deletes bytes it wrote itself.
    signal.signal(signal.SIGINT, signal.SIG_IGN)
    signal.signal(signal.SIGTERM, signal.SIG_IGN)
    for path, exists, old, new, mode in changes:
        os.makedirs(os.path.dirname(path), exist_ok=True)
        if not exists:  # a new file has no backup; stage it hidden
            staged = prepare(path, new, mode, False, None)
            try:
                os.link(staged, path)  # fails instead of replacing if something created the file meanwhile
            except FileExistsError:
                sys.exit(f"leansim setup: {path} appeared while setup ran, so it was left alone; run setup again.")
            finally:
                os.unlink(staged)
            print(f"    created {path}")
            continue
        # A unique name, created only once the text is complete, so no empty backup is ever visible.
        backup = os.path.join(os.path.dirname(path), f"{os.path.basename(path)}.bak-leansim-{now}-{secrets.token_hex(4)}")
        prepare(path, new, mode, True, backup)
        try:
            swap(backup, path)  # the backup now holds whatever was in place a moment ago
        except OSError as e:
            if read(backup) == new:
                os.unlink(backup)  # nothing was exchanged; drop setup's staged copy
            sys.exit(f"leansim setup: could not update {path} ({e}); it is unchanged. Run setup again.")
        if read(backup) == old:
            print(f"    updated {path} (backup: {os.path.basename(backup)})")
            continue
        # Something saved the file in the meantime: put that version back. The file that comes out is kept as
        # well, because a program that still has it open may write to it even after it was checked.
        swap(backup, path)
        sys.exit(f"leansim setup: {path} was saved by something else while setup ran, so that version was kept "
                 f"(the other version is in {os.path.basename(backup)}). Run setup again.")
    if not changes:
        print("    already up to date")


main()
