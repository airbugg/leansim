#!/usr/bin/env python3
"""Checks the guard hook and configure_claude.py in temporary folders."""
import json, os, shlex, stat, subprocess, tempfile, unittest

HERE = os.path.dirname(os.path.abspath(__file__))
PY = ["/usr/bin/python3", "-I"]
HOOK = os.path.join(HERE, "claude", "leansim-guard.py")
U = "11111111-2222-3333-4444-555555555555"

BLOCK = ["simslim list", "cd x && simslim on y", "(simslim list)", "x=$(simslim list)", "if true; then simslim list; fi",
         "env A=1 simslim list", "ls # it's fine\nsimslim list", 'bash -lc "simslim list"', "/opt/bin/simslim list",
         "command simslim list", "simslim list 2>&1 | head", "xcrun simctl boot ABC", "xcrun simctl --set testing boot ABC",
         "xcrun --sdk iphonesimulator simctl boot ABC", "timeout 60 xcrun simctl boot ABC", "xcrun simctl \\\n  boot ABC",
         "cat <<E\nhi\nE\nsimslim list", "~/Library/Android/sdk/emulator/emulator -avd x", "emulator @x &", "emulator -avd x -gpu", "emulator -avd x -gpu -no-window", 'case $t in a) v=x ;; esac; emulator -avd "$v"']
ALLOW = ["leansim boot ABC", "xcrun simctl list", "xcrun simctl bootstatus ABC -b", "xcrun simctl shutdown ABC",
         "emulator @x -gpu host", "emulator -no-window -gpu swiftshader_indirect -avd x", "emulator -list-avds", "emulator -avd P -snapshot-list", "which simslim",
         "command -v simslim", "command -V simslim", "command -pv simslim", "case a in x) case b in y) : ;; esac ;; simslim) : ;; esac", 'case "$t" in a) echo ;; simslim) echo ;; esac', "brew list | grep simslim", 'git commit -m "docs; simslim is gone"',
         "ls # old; simslim list", "cat > n.md <<'END-DOC'\nsimslim list\nEND-DOC", "cat <<E\nE\nls", "cat <<-E\n\tsimslim x\n\tE\nls",
         "printf '%s\\n' ';' simslim", "tools=(simslim leansim)", "cases=('(cd ios); simslim list # legacy')", "a=(x y); echo ${a[@]}", "echo 'xcrun simctl boot ABC'", 'echo "unbalanced; simslim', "cat <<< simslim", "", "echo \\"]


def guard(event, **env):
    data = event if isinstance(event, str) else json.dumps(event)
    r = subprocess.run([HOOK], input=data, capture_output=True, text=True, env={**os.environ, "LEANSIM_GUARD": "on", **env})
    assert r.returncode == 0 and not r.stderr, (event, r)
    return json.loads(r.stdout)["hookSpecificOutput"]["permissionDecisionReason"] if r.stdout else None


def bash(command, **env):
    return guard({"tool_input": {"command": command}}, **env)


class Guard(unittest.TestCase):
    def test_commands(self):
        for c in BLOCK:
            with self.subTest(c): self.assertTrue(bash(c))
        for c in ALLOW:
            with self.subTest(c): self.assertIsNone(bash(c))

    def test_off_and_odd_events(self):
        self.assertIsNone(bash("simslim list", LEANSIM_GUARD="off"))
        for e in ("", "[]", "null", {"tool_input": "simslim"}, {"tool_input": {"command": 3}}):
            self.assertIsNone(guard(e))

    def test_advice_keeps_the_set_and_wants_an_exact_udid(self):
        self.assertIn(f"leansim boot {U} --only-set '/tmp/My Set'", bash(f'xcrun simctl --set "/tmp/My Set" boot {U}'))
        for s in ('"$SET"', "~/x"):
            self.assertIn("--only-set <the same set>", bash(f"xcrun simctl --set {s} boot {U}"))
        self.assertIn("created in this session", bash(f"xcrun simctl boot {U}"))
        self.assertTrue(bash("a=(x) simslim list"))
        self.assertIn("leansim boot <udid>", bash('xcrun simctl boot "iPhone 17"'))


class Configure(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(); self.addCleanup(tmp.cleanup)
        self.top = os.path.realpath(tmp.name); self.dir = os.path.join(self.top, "it's my cfg"); os.mkdir(self.dir)

    def path(self, *p): return os.path.join(self.dir, *p)

    def put(self, name, text, mode=0o644):
        with open(self.path(name), "w", encoding="utf-8") as f: f.write(text)
        os.chmod(self.path(name), mode)

    def get(self, *p):
        with open(self.path(*p), encoding="utf-8") as f: return f.read()

    def tree(self):
        return {os.path.join(d, f): open(os.path.join(d, f), "rb").read() for d, _, fs in os.walk(self.top) for f in fs}

    def run_it(self, *flags, cwd=None, target=None):
        return subprocess.run([*PY, os.path.join(HERE, "configure_claude.py"), target or self.dir, *flags],
                              capture_output=True, text=True, cwd=cwd)

    def ok(self, *flags, **k):
        r = self.run_it(*flags, **k); self.assertEqual((r.returncode, r.stderr), (0, "")); return r

    def commands(self):
        return [(e.get("matcher"), h["command"]) for e in json.loads(self.get("settings.json"))["hooks"]["PreToolUse"] for h in e["hooks"]]

    def test_new_folder_then_rerun(self):
        self.ok("--check"); self.assertEqual(self.tree(), {})
        self.ok(); before = self.tree(); self.assertEqual(len(before), 4)
        self.assertIn("already up to date", self.ok().stdout); self.assertEqual(self.tree(), before)
        r = subprocess.run(self.commands()[0][1], shell=True, env={**os.environ, "LEANSIM_GUARD": "on"}, input='{"tool_input":{"command":"simslim list"}}', capture_output=True, text=True)
        self.assertIn("deny", r.stdout)

    def test_no_hooks(self):
        self.ok("--no-hooks"); self.assertEqual(sorted(os.listdir(self.dir)), ["CLAUDE.md", "skills"])

    def test_keeps_user_content_links_and_permissions(self):
        self.put("CLAUDE.md", "# Mine\nkéep\n")
        dot = os.path.join(self.top, "dot.json")
        text = '{"note":"é","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/own.sh"}]}]}}'
        with open(dot, "w", encoding="utf-8") as f: f.write(text)
        os.chmod(dot, 0o600); os.symlink(dot, self.path("settings.json"))
        self.ok()
        self.assertTrue(self.get("CLAUDE.md").startswith("# Mine\nkéep\n\n<!-- leansim:begin"))
        self.assertTrue(os.path.islink(self.path("settings.json")))
        self.assertEqual(json.loads(self.get("settings.json"))["note"], "é")
        self.assertEqual(self.commands()[0], ("Bash", "/own.sh")); self.assertEqual(len(self.commands()), 2)
        backup = [p for p in os.listdir(self.top) if p.startswith("dot.json.bak-leansim-")]
        self.assertEqual(open(os.path.join(self.top, backup[0]), encoding="utf-8").read(), text)
        for p in (dot, os.path.join(self.top, backup[0])): self.assertEqual(stat.S_IMODE(os.stat(p).st_mode), 0o600)

    def test_replaces_only_its_own_block(self):
        self.put("CLAUDE.md", "a\n<!-- leansim:begin old -->\nold\n<!-- leansim:end -->\nb\n"); self.ok()
        t = self.get("CLAUDE.md"); self.assertTrue(t.startswith("a\n<!--") and t.endswith("-->\nb\n") and "old" not in t)

    def test_bad_input_changes_nothing(self):
        for name, texts in {"CLAUDE.md": ["<!-- leansim:begin -->\nmine", "<!-- leansim:end -->\n<!-- leansim:begin -->", "<!-- leansim:begin --><!-- leansim:end -->" * 2],
                            "settings.json": ["{", "[]", '{"hooks":null}', '{"hooks":{"PreToolUse":{}}}', '{"hooks":{"PreToolUse":[{}]}}', '{"a":1,"a":2}', '{"hooks":{"PreToolUse":[{"hooks":[{}]}]}}',
                                              '{"hooks":{"PreToolUse":[{"matcher":42,"hooks":[]}]}}', '{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":[]}]}]}}']}.items():
            for text in texts:
                with self.subTest(text):
                    self.put(name, text); before = self.tree(); r = self.run_it()
                    self.assertEqual(r.returncode, 1); self.assertIn("Nothing", r.stderr); self.assertNotIn("Traceback", r.stderr)
                    self.assertEqual(self.tree(), before); os.unlink(self.path(name))

    def test_linked_hook_or_skill_is_refused(self):
        other = os.path.join(self.top, "other"); open(other, "w").write("keep"); os.mkdir(self.path("hooks"))
        os.symlink(other, self.path("hooks", "leansim-guard.py"))
        self.assertEqual(self.run_it().returncode, 1); self.assertEqual(open(other).read(), "keep")

    def test_old_or_misplaced_hook_entries_are_moved(self):
        old, new = self.path("hooks", "leansim-guard.sh"), self.path("hooks", "leansim-guard.py")
        self.put("settings.json", json.dumps({"hooks": {"PreToolUse": [{"matcher": m, "hooks": [{"type": "command", "command": c}]} for m, c in (("Bash", old), ("Edit", new), ("Bash", shlex.quote(old)))]}}))
        self.ok(); self.assertEqual([m for m, _ in self.commands()], ["Bash"])

    def test_other_hooks_with_the_same_name_stay(self):
        theirs = ["/opt/audit && /p/leansim-guard.sh", "/opt/company/hooks/leansim-guard.py",
                  '"$HOME/company/hooks/leansim-guard.sh"', "company/hooks/leansim-guard.sh"]
        self.put("settings.json", json.dumps({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": c} for c in theirs]}]}}))
        self.ok(); self.assertEqual([c for _, c in self.commands()][:4], theirs); self.assertEqual(len(self.commands()), 5)

    def test_relative_entry_from_an_earlier_run_is_moved(self):
        # The first version wrote "<folder as given>/hooks/leansim-guard.sh", so a relative folder gave a relative command.
        name = "rel"; os.mkdir(os.path.join(self.top, name)); f = os.path.join(self.top, name, "settings.json")
        for target in (name, os.path.join(self.top, name)):  # rerun with the same relative folder, or its absolute path
            with self.subTest(target):
                with open(f, "w") as out: json.dump({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "rel/hooks/leansim-guard.sh"}]}]}}, out)
                self.ok(cwd=self.top, target=target)
                cmds = [h["command"] for e in json.load(open(f))["hooks"]["PreToolUse"] for h in e["hooks"]]
                self.assertEqual(len(cmds), 1); self.assertTrue(os.path.isabs(shlex.split(cmds[0])[0]))

    def test_relative_folder_gives_an_absolute_hook(self):
        self.ok(cwd=self.top, target="rel")
        cmd = json.load(open(os.path.join(self.top, "rel", "settings.json")))["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
        self.assertTrue(os.path.isabs(shlex.split(cmd)[0]))

    def test_protected_places_are_refused_before_any_change(self):
        def check():
            before = self.tree(); r = self.run_it("--check"); self.assertEqual(r.returncode, 1, r); self.assertNotIn("Traceback", r.stderr)
            self.assertEqual(self.run_it().returncode, 1); self.assertEqual(self.tree(), before)
        self.put("settings.json", "{}", 0o444); check(); os.unlink(self.path("settings.json"))
        for right in ("write", "delete"):
            self.put("settings.json", "{}"); subprocess.run(["chmod", "+a", f"everyone deny {right}", self.path("settings.json")], check=True); check()
            subprocess.run(["chmod", "-N", self.path("settings.json")], check=True)
        self.put("hooks", "a file"); check(); os.unlink(self.path("hooks"))
        os.mkdir(self.path("hooks"), 0o555); check()

    def test_folder_that_forbids_renames_is_refused_before_any_change(self):
        os.mkdir(self.path("hooks")); subprocess.run(["chmod", "+a", "everyone deny delete_child", self.path("hooks")], check=True)
        try:
            before = self.tree(); self.assertEqual(self.run_it("--check").returncode, 1)
            self.assertEqual(self.run_it().returncode, 1); self.assertEqual(self.tree(), before)
        finally: subprocess.run(["chmod", "-N", self.path("hooks")], check=True)

    def test_linked_folder_that_forbids_renames_is_refused(self):
        real = os.path.join(self.top, "real-hooks"); os.mkdir(real); os.symlink(real, self.path("hooks"))
        subprocess.run(["chmod", "+a", "everyone deny delete_child", real], check=True)
        try:
            before = self.tree(); self.assertEqual(self.run_it().returncode, 1); self.assertEqual(self.tree(), before)
        finally: subprocess.run(["chmod", "-N", real], check=True)

    def test_quoted_relative_entry_from_the_first_version_is_moved(self):
        name = "my cfg"; os.mkdir(os.path.join(self.top, name)); f = os.path.join(self.top, name, "settings.json")
        with open(f, "w") as out:
            json.dump({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": [{"type": "command", "command": "'my cfg/hooks/leansim-guard.sh'"}]}]}}, out)
        self.ok(cwd=self.top, target=name)
        self.assertEqual(len([h for e in json.load(open(f))["hooks"]["PreToolUse"] for h in e["hooks"]]), 1)

    def test_a_save_made_during_setup_is_kept(self):
        self.put("settings.json", '{"permissions":{"deny":["x"]}}')
        script = os.path.join(HERE, "configure_claude.py"); code = open(script).read()
        # Save the file at the last moment: just before setup swaps its new version in.
        hooked = code.replace("def swap(a, b):\n", "def swap(a, b):\n    _race(b)\n", 1) \
            .replace("def denied(", "def _race(path):\n    if path.endswith('settings.json') and not os.environ.get('RACED'):\n"
                     "        os.environ['RACED'] = '1'; open(path, 'w').write('{\"permissions\":{\"deny\":[\"x\",\"y\"]}}')\n\n\ndef denied(", 1)
        hooked = hooked.replace("os.path.dirname(os.path.abspath(__file__))", repr(HERE), 1)
        copy = os.path.join(self.top, "configure.py")
        with open(copy, "w") as f: f.write(hooked)
        r = subprocess.run([*PY, copy, self.dir], capture_output=True, text=True, env={**os.environ, "RACED": ""})
        self.assertEqual(r.returncode, 1, r); self.assertIn("saved by something else", r.stderr)
        self.assertEqual(json.loads(self.get("settings.json"))["permissions"]["deny"], ["x", "y"])
        self.assertEqual(len([p for p in os.listdir(self.dir) if p.startswith("settings.json.bak-leansim-")]), 1)  # kept, not deleted
        self.ok(); self.assertEqual(json.loads(self.get("settings.json"))["permissions"]["deny"], ["x", "y"])  # a rerun finishes

    def patched(self, old, new):
        code = open(os.path.join(HERE, "configure_claude.py")).read().replace("os.path.dirname(os.path.abspath(__file__))", repr(HERE), 1)
        assert code.count(old) == 1, old
        path = os.path.join(self.top, "configure.py")
        with open(path, "w") as f: f.write(code.replace(old, new))
        return subprocess.run([*PY, path, self.dir], capture_output=True, text=True)

    def test_a_kill_at_any_point_loses_nothing(self):
        points = ["            swap(backup, path)  # the backup now", "        prepare(path, new, mode, True, backup)\n", "            f.write(text)\n",
                  "            print(f\"    updated"]
        for point in points:
            with self.subTest(point):
                for f in os.listdir(self.dir): os.unlink(self.path(f)) if os.path.isfile(self.path(f)) else None
                self.put("CLAUDE.md", "mine\n"); self.put("settings.json", '{"mine":1}')
                indent = point[:len(point) - len(point.lstrip())]
                r = self.patched(point, indent + "os.kill(os.getpid(), 9)\n" + point)
                self.assertEqual(r.returncode, -9)
                texts = {f: open(self.path(f)).read() for f in os.listdir(self.dir) if os.path.isfile(self.path(f))}
                self.assertTrue(any(t == "mine\n" for t in texts.values()), texts)  # the original is still somewhere plain
                # Plain names only (a hidden .leansim- file holds setup's own text at most), and every original is visible.
                self.assertTrue(all(f in ("CLAUDE.md", "settings.json") or ".bak-leansim-" in f
                                    or f.startswith(".leansim-") and "mine" not in t for f, t in texts.items()), texts)
                self.assertTrue(any(t == '{"mine":1}' for f, t in texts.items() if not f.startswith(".")), texts)
                self.ok(); self.assertTrue(self.get("CLAUDE.md").startswith("mine\n"))

    def test_a_failed_swap_leaves_the_file_and_no_staged_copy(self):
        self.put("settings.json", '{"mine":1}')
        r = self.patched("def swap(a, b):\n", "def swap(a, b):\n    if b.endswith('settings.json'): raise PermissionError(1, 'denied')\n")
        self.assertEqual(r.returncode, 1, r); self.assertNotIn("Traceback", r.stderr)
        self.assertEqual(self.get("settings.json"), '{"mine":1}')
        self.assertFalse([p for p in os.listdir(self.dir) if p.startswith("settings.json.")])

    def test_a_file_created_during_setup_is_kept(self):
        r = self.patched("                os.link(staged, path)", "                open(path, 'w').write('theirs')\n                os.link(staged, path)")
        self.assertEqual(r.returncode, 1, r); self.assertEqual(self.get("skills", "leansim-simulators", "SKILL.md"), "theirs")
        self.assertEqual(os.listdir(self.path("skills", "leansim-simulators")), ["SKILL.md"])

    def test_folder_that_only_protects_itself_is_fine(self):
        self.put("settings.json", "{}"); subprocess.run(["chmod", "+a", "everyone deny delete", self.dir], check=True)
        try: self.ok()
        finally: subprocess.run(["chmod", "-N", self.dir], check=True)

    def test_attributes_acls_and_every_backup_survive(self):
        f = self.path("settings.json"); self.put("settings.json", "{}")
        subprocess.run(["xattr", "-w", "me.test", "v", f], check=True); subprocess.run(["chmod", "+a", "everyone allow read", f], check=True)
        acl = lambda p: subprocess.run(["ls", "-le", p], capture_output=True, text=True).stdout.splitlines()[1:]
        before = acl(f); self.assertTrue(before)
        self.ok(); self.put("settings.json", '{"b":1}'); self.ok()
        backups = [self.path(p) for p in os.listdir(self.dir) if p.startswith("settings.json.bak-leansim-")]
        self.assertEqual(sorted(open(b).read() for b in backups), ['{"b":1}', "{}"])
        for p in (f, *backups):
            self.assertIn("me.test", subprocess.run(["xattr", p], capture_output=True, text=True).stdout)
            self.assertEqual(acl(p), before)
        self.assertFalse([p for p in os.listdir(self.dir) if p.startswith(".leansim-")])



def fake_rust(folder):
    """A Rust that passes the version check. A build would leave ~/built."""
    for tool, extra in ("rustc", ""), ("cargo", '; [ "$1" = --version ] || touch "$HOME/built"'):
        with open(os.path.join(folder, tool), "w") as f: f.write(f"#!/bin/sh\necho '{tool} 1.999.0 (test)'{extra}\n")
        os.chmod(os.path.join(folder, tool), 0o755)


class Install(unittest.TestCase):
    def test_unwritable_binary_folder_stops_before_anything_changes(self):
        with tempfile.TemporaryDirectory() as top:
            home, fake = os.path.join(top, "home"), os.path.join(top, "fake")
            os.makedirs(os.path.join(home, ".local", "bin")); os.mkdir(fake)
            fake_rust(fake); os.chmod(os.path.join(home, ".local", "bin"), 0o555)
            try:
                r = subprocess.run(["sh", os.path.join(HERE, "install.sh")], capture_output=True, text=True,
                                   env={"HOME": home, "PATH": f"{fake}:/usr/bin:/bin:/usr/sbin:/sbin"})
            finally:
                os.chmod(os.path.join(home, ".local", "bin"), 0o755)
            self.assertEqual(r.returncode, 1, r); self.assertIn("cannot install into", r.stderr)
            self.assertEqual(sorted(os.listdir(home)), [".local"])  # no build, no ~/.claude

    def test_binary_folder_that_forbids_renames_stops_too(self):
        with tempfile.TemporaryDirectory() as top:
            home = os.path.join(top, "home"); bindir = os.path.join(home, ".local", "bin"); os.makedirs(bindir)
            fake = os.path.join(top, "fake"); os.mkdir(fake); fake_rust(fake)
            subprocess.run(["chmod", "+a", "everyone deny delete_child", bindir], check=True)
            try:
                r = subprocess.run(["sh", os.path.join(HERE, "install.sh")], capture_output=True, text=True,
                                   env={"HOME": home, "PATH": f"{fake}:/usr/bin:/bin:/usr/sbin:/sbin"})
            finally:
                subprocess.run(["chmod", "-N", bindir], check=True)
            self.assertEqual(r.returncode, 1, r); self.assertIn("cannot install into", r.stderr); self.assertEqual(os.listdir(bindir), [])

class OneLiner(unittest.TestCase):
    """install.sh piped into sh, with stand-ins for Rust and Xcode and a local repository to fetch from."""
    def setUp(self):
        tmp = tempfile.TemporaryDirectory(); self.addCleanup(tmp.cleanup)
        self.top = os.path.realpath(tmp.name)
        self.home, self.repo, self.fake = (os.path.join(self.top, n) for n in ("my home", "repo", "fake"))
        for d in (self.home, self.fake): os.mkdir(d)
        with open(os.path.join(HERE, "..", "install.sh")) as f: self.unstamped = f.read()
        self.tool("curl", "exit 1")  # only the old one-liner should need a download
        self.tool("getconf", f'[ "$1" = DARWIN_USER_TEMP_DIR ] && echo {shlex.quote(self.top)}/')
        self.made = os.path.join(self.top, "made")  # every temporary folder the installer creates
        self.tool("mktemp", f"/usr/bin/mktemp \"$@\" | tee -a '{self.made}'")
        self.tool("uname", "echo Darwin"); self.tool("xcrun", "exit 0"); self.rust("1.95.0")
        os.mkdir(self.repo)
        subprocess.run(["cp", "-R", os.path.join(HERE, "..", "Cargo.toml"), HERE, self.repo], check=True)
        self.git("init", "-q", "-b", "main"); self.commit("one")
        self.script = self.stamp()

    def tool(self, name, body, folder=None):
        # A new file each time: macOS sometimes kills a program that was overwritten in place after it had run.
        path = os.path.join(folder or self.fake, name)
        with open(path + ".new", "w") as f: f.write("#!/bin/sh\n" + body + "\n")
        os.chmod(path + ".new", 0o755); os.replace(path + ".new", path)

    def rust(self, version, cargo=None):
        self.tool("rustc", f"echo 'rustc {version} (test)'")
        # Installs a leansim that prints the revision of the source it was given, by renaming like the real cargo.
        self.tool("cargo", f"""[ "$1" != --version ] || {{ echo 'cargo {cargo or version} (test)'; exit 0; }}
mkdir -p "$HOME/.local/bin"
printf '#!/bin/sh\\necho %s\\n' "$(cat revision)" > "$HOME/.local/bin/leansim.new"
chmod +x "$HOME/.local/bin/leansim.new"
mv -f "$HOME/.local/bin/leansim.new" "$HOME/.local/bin/leansim\"""")

    def git(self, *args):
        return subprocess.run(["git", "-C", self.repo, "-c", "user.name=t", "-c", "user.email=t@t", *args],
                              capture_output=True, text=True, check=True).stdout.strip()

    def commit(self, name):
        with open(os.path.join(self.repo, "revision"), "w") as f: f.write(name)
        self.git("add", "-A"); self.git("commit", "-qm", name)

    def stamp(self):
        return subprocess.run(["sh", "tools/stamp_install.sh", self.git("rev-parse", "HEAD")],
                              cwd=os.path.join(HERE, ".."), capture_output=True, text=True, check=True).stdout

    def download(self, body, status=0):
        # Serve the file only once so following an unstamped download cannot loop forever.
        asset = os.path.join(self.top, "asset")
        with open(asset, "w") as f: f.write(body)
        self.tool("curl", f"""set -e
case " $* " in *" --proto =https "*) ;; *) exit 2 ;; esac
case " $* " in *" --proto-redir =https "*) ;; *) exit 2 ;; esac
case " $* " in *" https://github.com/airbugg/leansim/releases/latest/download/install.sh "*) ;; *) exit 2 ;; esac
cat {shlex.quote(asset)}
rm {shlex.quote(asset)}
exit {status}""")

    def run_it(self, *args, script=None, path="", repo=None, **env):
        # Git swaps the address in install.sh for the local repository.
        r = subprocess.run(["sh", "-s", "--", *args], input=self.script if script is None else script, capture_output=True, text=True,
                           start_new_session=True, env={"HOME": self.home, "PATH": f"{path}{self.fake}:/usr/bin:/bin:/usr/sbin:/sbin",
                                "GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": f"url.file://{repo or self.repo}.insteadOf",
                                "GIT_CONFIG_VALUE_0": "https://github.com/airbugg/leansim", **env})
        if os.path.exists(self.made):
            with open(self.made) as f:
                for d in f.read().splitlines():
                    self.assertEqual(os.path.dirname(d), self.top)
                    self.assertFalse(os.path.exists(d), r)
        return r

    def ok(self, *args, **kw):
        r = self.run_it(*args, **kw); self.assertEqual(r.returncode, 0, r); return r

    def refused(self, message, **kw):
        r = self.run_it(**kw); self.assertNotEqual(r.returncode, 0, r); self.assertIn(message, r.stderr)
        self.assertEqual(os.listdir(self.home), [])

    def installed(self):
        return subprocess.run([os.path.join(self.home, ".local/bin/leansim")], capture_output=True, text=True).stdout.strip()

    def test_install_and_update(self):
        self.ok(); self.assertEqual(self.installed(), "one"); self.assertEqual(os.listdir(self.home), [".local"])  # no Claude Code here
        self.commit("two"); self.ok(script=self.stamp()); self.assertEqual(self.installed(), "two")

    def test_release_installs_its_commit_after_main_moves(self):
        self.commit("two")
        self.git("checkout", "-qb", "other"); self.commit("other")
        self.ok(); self.assertEqual(self.installed(), "one")

    def test_fetch_of_a_different_commit_stops_before_setup(self):
        self.commit("two")
        self.tool("git", '''if [ "$3" = fetch ]; then
  exec /usr/bin/git -C "$2" fetch -q --depth 1 -- "$GIT_CONFIG_VALUE_0" refs/heads/main
fi
exec /usr/bin/git "$@"''')
        self.refused("does not match the release commit")

    def test_old_one_liner_follows_latest_release_and_passes_flags(self):
        claude = os.path.join(self.home, ".claude"); os.mkdir(claude)
        self.commit("two")
        self.download(self.script)
        self.ok("--no-claude", script=self.unstamped)
        self.assertEqual(self.installed(), "one"); self.assertEqual(os.listdir(claude), [])
        self.download(self.stamp())
        self.ok("--no-hooks", script=self.unstamped)
        self.assertEqual(self.installed(), "two"); self.assertEqual(sorted(os.listdir(claude)), ["CLAUDE.md", "skills"])

    def test_failed_download_never_runs_even_a_valid_script(self):
        self.download(self.script, status=22)
        self.refused("Could not download", script=self.unstamped)

    def test_invalid_download_never_runs_or_falls_back_to_main(self):
        for body in ("<html>not found</html>", self.unstamped, "commit=" + "a" * 39, "commit=" + "a" * 41,
                     "commit=" + "A" * 40, "commit=" + "g" * 40, self.unstamped + "commit=" + "a" * 40):
            with self.subTest(body=body[:50]):
                self.download(body)
                self.refused("missing a valid release commit", script=self.unstamped)

    def test_only_a_full_hash_is_stamped(self):
        for commit in ("", "main", "a" * 39, "A" * 40, "é" * 40, "a" * 40 + "\n"):
            r = subprocess.run(["sh", "tools/stamp_install.sh", commit], cwd=os.path.join(HERE, ".."), capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0, commit); self.assertEqual(r.stdout, "")

    def test_a_bad_commit_stops_before_anything_is_installed(self):
        self.tool("cargo", "exit 1"); self.tool("brew", f"touch '{self.top}/brewed'")
        self.refused("no valid release commit", script=self.unstamped.replace("  commit=\n", "  commit=main\n"))
        self.assertFalse(os.path.exists(os.path.join(self.top, "brewed")))

    def test_interrupted_install_cleans_up(self):
        for sig, code in ("TERM", 143), ("INT", 130), ("HUP", 143):
            with self.subTest(sig):
                self.rust("1.95.0")
                with open(os.path.join(self.fake, "cargo"), "a") as f: f.write(f"kill -{sig} 0; sleep 5\n")  # the whole group, like Ctrl-C
                if os.path.exists(self.made): os.remove(self.made)
                if sig == "HUP":
                    self.download(self.script)
                    self.assertEqual(self.run_it(script=self.unstamped).returncode, code)
                    with open(self.made) as f: self.assertEqual(len(f.readlines()), 2)
                else:
                    self.assertEqual(self.run_it().returncode, code); self.assertTrue(os.path.getsize(self.made))

    def test_claude_code_part_and_both_ways_to_skip_it(self):
        claude = os.path.join(self.home, ".claude"); os.mkdir(claude)
        self.ok("--no-claude"); self.assertEqual(os.listdir(claude), [])
        self.ok("--no-hooks"); self.assertEqual(sorted(os.listdir(claude)), ["CLAUDE.md", "skills"])
        self.ok(); self.assertTrue(os.access(os.path.join(claude, "hooks", "leansim-guard.py"), os.X_OK))

    def test_refusals_leave_nothing_behind(self):
        self.refused("HOME", HOME=""); self.refused("HOME", HOME="relative")
        self.refused("does not appear to be a git repository", repo="/no/such/repo")
        self.rust("1.94.0"); self.refused("needs Rust 1.95")
        self.rust("1.95.0", cargo="1.94.0"); self.refused("cargo is 1.94")
        self.rust("1.94.0", cargo="1.95.0"); self.refused("rustc is 1.94")
        self.rust("1.95.0"); self.tool("rustc", "exit 1"); self.refused("rustc is not working")
        self.tool("cargo", "exit 1"); self.tool("rustc", "exit 1"); self.refused("not working")
        self.tool("xcrun", "exit 1"); self.refused("Xcode")

    def test_a_download_cut_short_runs_nothing(self):
        end = self.script.rindex("}")  # the last character that matters
        for n in sorted({*range(0, end, 97), *range(self.script.rindex("{"), end + 1)}):
            with self.subTest(n):
                self.run_it("--no-claude", script=self.script[:n]); self.assertEqual(os.listdir(self.home), [])

    def test_warns_when_another_leansim_comes_first(self):
        old = os.path.join(self.top, "old"); os.mkdir(old); self.tool("leansim", "echo old", old)
        self.assertIn(f"comes first on your PATH: {old}/leansim", self.ok(path=old + ":").stdout)
        alias = os.path.join(self.top, "alias"); os.symlink(os.path.join(self.home, ".local/bin"), alias)
        for same in (os.path.join(self.home, ".local/bin"), alias):
            self.assertNotIn("comes first", self.ok(path=same + ":").stdout)

    def test_children_cannot_read_the_script(self):
        self.tool("xcrun", 'cat > "$HOME/stdin"'); self.ok(script=self.script + "\n# a tail that a child could swallow\n")
        self.assertEqual(os.path.getsize(os.path.join(self.home, "stdin")), 0)


if __name__ == "__main__":
    unittest.main(warnings="ignore")
