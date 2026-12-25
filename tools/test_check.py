#!/usr/bin/env python3
"""Tests tools/check.py in throwaway repositories, with stand-ins for the checks and for GitHub."""
import json, os, re, shutil, subprocess, sys, tempfile, unittest
from pathlib import Path

SOURCE = Path(__file__).resolve().with_name("check.py")
CHECKS = """
import sys
def has_good(name, file, **more):
    return {"name": name, "inputs": [file], "run": [["grep", "-q", "good", file]], **more}
TOOLS, LINT, PUBLIC = {}, "quick one", "owner/repo"
FORMATTERS = {".txt": ["sh", "-c", "printf formatted > $0"]}
CHECKS = [has_good("instant one", "i.txt", before="commit"), has_good("quick one", "q.txt"),
          has_good("slow one", "s.txt", before="merge")]
"""


class CheckTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp)
        self.env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        self.env.update(HOME=str(self.tmp), TMPDIR=str(self.tmp), GIT_CONFIG_NOSYSTEM="1",
                        PATH=f"{self.tmp}/bin:{os.environ['PATH']}")
        self.repo, self.remote = self.tmp / "work", self.tmp / "owner/repo"
        self.sh("git", "init", "-q", "--bare", "-b", "main", self.remote, cwd=self.tmp)
        self.sh("git", "init", "-q", "-b", "main", self.repo, cwd=self.tmp)
        for name, value in (("user.name", "t"), ("user.email", "noreply@example.com")):
            self.sh("git", "config", name, value)
        self.sh("git", "remote", "add", "origin", self.remote)
        (self.repo / "tools").mkdir()
        shutil.copy(SOURCE, self.repo / "tools/check.py")
        self.write("tools/checks.py", CHECKS)
        for name in "iqs":
            self.write(f"{name}.txt", "good")
        # Answers with pr.json, and changes nothing.
        (self.tmp / "bin").mkdir()
        gh = self.tmp / "bin/gh"
        gh.write_text(f'#!/bin/sh\ncase "$*" in *"-X "*) exit 1;; *) cat {self.tmp}/pr.json;; esac\n')
        gh.chmod(0o755)
        self.commit()

    def sh(self, *command, cwd=None, ok=True, stdin=None):
        done = subprocess.run([str(c) for c in command], cwd=cwd or self.repo, env=self.env, input=stdin,
                              capture_output=True, text=True)
        if ok:
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        return done

    def check(self, *args, **options):
        return self.sh(sys.executable, "tools/check.py", *args, **options)

    def write(self, name, text):
        (self.repo / name).write_text(text)

    def commit(self):
        self.sh("git", "add", "-A")
        self.sh("git", "commit", "-qm", "x")
        return self.sh("git", "rev-parse", "HEAD").stdout.strip()

    def push(self, ref):
        return self.sh("git", "push", "origin", f"HEAD:{ref}", ok=False)

    def test_should_run_again_only_what_changed(self):
        self.assertEqual(self.check().stdout.count("passed  "), 3)
        self.assertNotIn("passed  ", self.check().stdout)
        self.write("s.txt", "good too")
        self.commit()
        out = self.check().stdout
        self.assertIn("passed  slow one", out)
        self.assertNotIn("quick one", out)

    def test_should_leave_the_simulators_for_a_second_run(self):
        self.write("tools/checks.py", CHECKS + 'CHECKS.append(has_good("boots", "s.txt", lane="alone", before="merge"))\n')
        self.commit()
        out = self.check("--no-simulators").stdout
        self.assertEqual(out.count("passed  "), 3)
        self.assertIn("Still to run, on simulators: boots", out)
        self.assertNotIn("Everything has passed", out)
        out = self.check().stdout
        self.assertEqual(out.count("passed  "), 1)
        self.assertIn("passed  boots", out)
        self.assertIn("Everything has passed", out)

    def test_should_not_remember_a_failure(self):
        self.write("q.txt", "bad")
        self.commit()
        for _ in range(2):
            done = self.check(ok=False)
            self.assertEqual(done.returncode, 1)
            self.assertIn("FAILED  quick one", done.stdout)

    def test_should_refuse_uncommitted_files(self):
        self.write("new.txt", "")
        self.assertIn("Commit or stash", self.check(ok=False).stderr)

    def test_should_fail_a_merge_but_not_a_push_over_what_another_machine_has_to_run(self):
        other = "linux" if sys.platform == "darwin" else "darwin"
        self.write("tools/checks.py", CHECKS + f'CHECKS.append(has_good("elsewhere", "q.txt", only="{other}"))\n'
                   'CHECKS.append(has_good("tool-less", "q.txt", needs=["sh", "no-such-tool"]))\n')
        self.commit()
        self.assertIn("Not run on this machine: elsewhere, tool-less", re.sub(r" \(needs .*?\)", "", self.check("--quick").stdout))
        out = self.check(ok=False).stdout
        self.assertIn("FAILED  elsewhere", out)
        self.assertIn("needs no-such-tool", out)

    def test_should_hold_up_a_commit_that_fails_the_instant_checks(self):
        self.check("--hooks")
        self.write("i.txt", "bad")
        self.sh("git", "add", "i.txt")
        self.assertIn("Not committed, instant one", self.sh("git", "commit", "-m", "x", ok=False).stderr)
        self.write("i.txt", "good again")
        self.write("q.txt", "bad")
        self.commit()

    def test_should_run_what_a_push_needs(self):
        self.check("--hooks")
        self.write("q.txt", "bad")
        self.commit()
        self.assertNotEqual(self.push("refs/heads/topic").returncode, 0)
        self.write("q.txt", "good")
        self.write("s.txt", "bad")
        self.commit()
        self.assertEqual(self.push("refs/heads/topic").returncode, 0)
        self.assertNotEqual(self.push("refs/heads/main").returncode, 0)
        self.assertNotEqual(self.push("refs/tags/v1").returncode, 0)
        self.write("s.txt", "good")
        self.commit()
        self.assertEqual(self.push("refs/heads/main").returncode, 0)
        self.assertEqual(self.sh("git", "push", "origin", ":refs/heads/topic").returncode, 0)

    def test_should_leave_out_of_a_push_what_the_branch_does_not_change(self):
        self.write("q.txt", "bad")
        self.commit()
        self.sh("git", "push", "-q", "origin", "HEAD:main")
        self.check("--hooks")
        self.write("s.txt", "good and new")
        self.commit()
        self.assertEqual(self.push("refs/heads/topic").returncode, 0)
        self.assertIn("FAILED  quick one", self.check(ok=False).stdout)
        self.write("q.txt", "still bad")
        self.commit()
        self.assertNotEqual(self.push("refs/heads/topic").returncode, 0)

    def test_should_not_push_an_unchecked_commit_that_is_not_checked_out(self):
        self.check("--hooks")
        self.assertIn("Check it out", self.sh("git", "push", "origin", self.other_commit() + ":refs/heads/x", ok=False).stderr)

    def other_commit(self):
        self.write("q.txt", "bad")
        other = self.commit()
        self.sh("git", "reset", "-q", "--hard", "HEAD^")
        return other

    def test_should_keep_hooks_that_are_already_there(self):
        hook = self.repo / ".git/hooks/pre-push"
        hook.parent.mkdir(exist_ok=True)
        hook.write_text("#!/bin/sh\n[ \"$1\" != origin ] || { echo not there >&2; exit 1; }\n")
        self.check("--hooks")
        self.check("--hooks")
        self.assertIn("not there", self.push("refs/heads/main").stderr)
        self.assertEqual(hook.read_text().count("--pre-push"), 1)

    def test_should_leave_hooks_alone_that_other_repositories_share(self):
        shared = self.tmp / "shared"
        shared.mkdir()
        (shared / "pre-push").write_text("#!/bin/sh\n")
        self.sh("git", "config", "core.hooksPath", str(shared))
        self.assertIn("No git hooks added", self.check("--hooks").stdout)
        self.assertEqual([p.name for p in shared.iterdir()], ["pre-push"])
        self.assertEqual((shared / "pre-push").read_text(), "#!/bin/sh\n")

    def test_should_merge_only_the_commit_that_passed(self):
        self.sh("git", "push", "-q", "origin", "HEAD:main")
        self.sh("git", "checkout", "-qb", "topic")
        self.write("s.txt", "good and new")
        self.pull_request(self.commit())
        self.assertIn("slow one", self.check("--merge", "7", ok=False).stderr)
        self.check()
        # main moves on.
        self.sh("git", "checkout", "-q", "main")
        self.write("c.txt", "")
        self.commit()
        self.sh("git", "push", "-q", "origin", "HEAD:main")
        self.sh("git", "checkout", "-q", "topic")
        self.assertIn("Merge main into", self.check("--merge", "7", ok=False).stderr)
        self.sh("git", "merge", "-q", "--no-edit", "main")
        self.assertIn("Check out", self.check("--merge", "7", ok=False).stderr)
        self.assertNotEqual(self.main(), self.sh("git", "rev-parse", "HEAD").stdout.strip())
        head = self.sh("git", "rev-parse", "HEAD").stdout.strip()
        self.pull_request(head)
        self.check()
        self.check("--merge", "7")
        self.assertEqual(self.main(), head)

    def ready_to_merge(self, *commit):
        """A topic branch with one commit, made with these arguments to git, that has passed everything."""
        self.sh("git", "push", "-q", "origin", "main")
        self.sh("git", "checkout", "-qB", "topic", "main")
        self.sh("git", *commit, "--allow-empty", "-m", "x")
        self.pull_request(self.sh("git", "rev-parse", "HEAD").stdout.strip())
        self.check()

    def main(self):
        return self.sh("git", "rev-parse", "main", cwd=self.remote).stdout.strip()

    def test_should_not_merge_a_personal_address(self):
        for commit in (["commit", "--author=P <person@mail.example>"],
                       ["-c", "user.email=person@mail.example", "commit", "--author=t <1+t@users.noreply.github.com>"]):
            with self.subTest(commit):
                self.ready_to_merge(*commit)
                before = self.main()
                self.assertIn("person@mail.example", self.check("--merge", "7", ok=False).stderr)
                self.assertEqual(self.main(), before)

    def test_should_not_push_a_personal_address_where_anyone_can_read_it(self):
        self.sh("git", "push", "-q", "origin", "HEAD:main")
        self.sh("git", "clone", "-q", "--bare", self.remote, self.tmp / "owner/private")
        self.sh("git", "remote", "add", "private", self.tmp / "owner/private")
        # Hooks of earlier versions, which --hooks brings up to date.
        self.check("--hooks")
        hook = self.repo / ".git/hooks/pre-push"
        now = hook.read_text()
        for before in (now.replace('exec env PUSH_URL="$2" python3', "exec python3"),
                       "#!/bin/sh\n# leansim checks\n"
                       'exec python3 "$(git rev-parse --show-toplevel)/tools/check.py" --pre-push\n'):
            self.assertNotEqual(before, now)
            hook.write_text(before)
            self.check("--hooks")
            self.assertEqual(hook.read_text(), now)
        person = ["-c", "user.email=person@mail.example"]
        self.sh("git", *person, "tag", "-am", "x", "v1")
        self.assertIn("person@mail.example", self.sh("git", "push", "origin", "v1", ok=False).stderr)
        self.sh("git", "tag", "-am", "x", "v2", "v1")
        self.assertIn("person@mail.example", self.sh("git", "push", "origin", "v2", ok=False).stderr)
        self.sh("git", "commit", "-qm", "x\n\nCo-authored-by: P <person@mail.example>", "--allow-empty")
        self.assertIn("person@mail.example", self.push("refs/heads/topic").stderr)
        self.sh("git", *person, "commit", "-q", "--amend", "-m", "x", "--allow-empty")
        self.sh("git", *person, "commit", "-q", "--amend", "--reset-author", "-m", "x", "--allow-empty")
        self.assertIn("person@mail.example", self.push("refs/heads/topic").stderr)
        self.assertIn("person@mail.example", self.sh("git", "push", f"{self.remote}/", "HEAD:topic", ok=False).stderr)
        # A clone from before the public history was replaced believes that this commit is public.
        self.sh("git", "update-ref", "refs/remotes/origin/old", "HEAD")
        self.assertIn("person@mail.example", self.push("refs/heads/topic").stderr)
        self.sh("git", "push", "private", "HEAD:topic")
        self.sh("git", "commit", "-q", "--amend", "--reset-author", "-m", "x", "--allow-empty")
        self.assertEqual(self.push("refs/heads/topic").returncode, 0)

    def test_should_not_merge_a_draft_or_a_closed_one_or_push_a_tag_along(self):
        self.ready_to_merge("commit")
        head, before = self.sh("git", "rev-parse", "HEAD").stdout.strip(), self.main()
        for more, says in (({"draft": True}, "is a draft"), ({"state": "closed"}, "is closed")):
            self.pull_request(head, **more)
            self.assertIn(says, self.check("--merge", "7", ok=False).stderr)
        self.assertEqual(self.main(), before)
        self.pull_request(head)
        self.sh("git", "config", "push.followTags", "true")
        self.sh("git", "tag", "-am", "x", "v1")
        self.check("--merge", "7")
        self.assertEqual((self.main(), self.sh("git", "tag", cwd=self.remote).stdout), (head, ""))

    def test_should_not_merge_when_main_moves_at_the_last_moment(self):
        self.ready_to_merge("commit")
        other = self.sh("git", "commit-tree", "-p", "main", "-m", "other", "main^{tree}").stdout.strip()
        self.sh("git", "push", "-q", "origin", f"{other}:refs/heads/other")
        # A git that moves main just before it pushes.
        real, git = shutil.which("git"), self.tmp / "bin/git"
        git.write_text(f'#!/bin/sh\ncase "$*" in *" push "*) {real} -C {self.remote} update-ref refs/heads/main {other};; esac\nexec {real} "$@"\n')
        git.chmod(0o755)
        self.assertNotEqual(self.check("--merge", "7", ok=False).returncode, 0)
        self.assertEqual(self.main(), other)

    def pull_request(self, head, **more):
        (self.tmp / "pr.json").write_text(json.dumps({"head": {"sha": head}, "base": {"ref": "main"}, "state": "open", "draft": False, **more}))

    def test_should_format_the_file_that_claude_edited(self):
        event = lambda path: json.dumps({"tool_input": {"file_path": str(path)}})
        outside = self.tmp / "outside.txt"
        outside.write_text("as it was")
        for path in (self.repo / "q.txt", outside, self.repo / "gone.txt"):
            self.check("--edited", stdin=event(path))
        self.assertEqual((self.repo / "q.txt").read_text(), "formatted")
        self.assertEqual(outside.read_text(), "as it was")
        self.assertFalse((self.repo / "gone.txt").exists())

    def test_should_not_let_claude_finish_with_lint_errors(self):
        stop = lambda again=False: self.check("--stop", stdin=json.dumps({"stop_hook_active": again}), ok=False)
        self.assertEqual(stop().returncode, 0)
        self.write("q.txt", "bad")
        self.assertEqual(stop().returncode, 2)
        self.assertIn("quick one fails", stop().stderr)
        # It got its chance to fix them.
        self.assertEqual(stop(again=True).returncode, 0)
        self.write("q.txt", "good now")
        self.assertEqual(stop().returncode, 0)
        # The same edit, on a commit that it doesn't work with.
        self.write("tools/checks.py", CHECKS + 'next(c for c in CHECKS if c["name"] == LINT)["run"] = [["false"]]\n')
        self.sh("git", "commit", "-qm", "stricter", "tools/checks.py")
        self.assertEqual(stop().returncode, 2)


if __name__ == "__main__":
    unittest.main()
