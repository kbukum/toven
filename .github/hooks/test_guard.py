import json
import pathlib
import subprocess
import sys
import unittest

GUARD = pathlib.Path(__file__).with_name("guard.py")


def run(payload):
    result = subprocess.run([sys.executable, str(GUARD)], input=json.dumps(payload), capture_output=True, text=True, check=True)
    return json.loads(result.stdout) if result.stdout else None


def decision(command):
    response = run({"toolArgs": {"command": command}})
    return response and response["permissionDecision"]


class GuardTest(unittest.TestCase):
    def test_denies_bypasses(self):
        for command in (
            "git push --force",
            "git push -f origin main",
            "git push origin +main",
            "cd x && git -C y push --force",
            "git commit --no-verify -m x",
            "git commit -nm x",
            "git -c core.hooksPath=/dev/null commit -m x",
            "bash -lc 'git push --force'",
            "FOO=1 git push \\\n --force",
        ):
            self.assertEqual(decision(command), "deny", command)

    def test_asks_before_irreversible_actions(self):
        for command in ("gh pr merge 1", "cargo publish", "git reset --hard", "git stash drop", "echo a\nnpm publish"):
            self.assertEqual(decision(command), "ask", command)

    def test_allows_normal_work(self):
        for command in (
            "git push --force-with-lease",
            "git push -u origin kbukum/x",
            "git commit -m 'docs: explain --no-verify and git push --force'",
            "git log -n 3",
            "grep -n 'git push --force' README.md",
            "echo 'unterminated",
        ):
            self.assertIsNone(decision(command), command)

    def test_claude_event_shape_and_string_arguments(self):
        claude = run({"tool_input": {"command": "git push -f"}})
        self.assertEqual(claude["hookSpecificOutput"]["permissionDecision"], "deny")
        self.assertEqual(run({"toolArgs": json.dumps({"command": "git push -f"})})["permissionDecision"], "deny")


if __name__ == "__main__":
    unittest.main()
