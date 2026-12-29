#!/usr/bin/env python3
"""Agent pre-tool hook: deny history rewrites and hook bypasses, ask before publishing."""

import json
import re
import shlex
import sys

SEPARATORS = {";", "&", "&&", "|", "||", "(", ")", "\n"}
SHELLS = {"bash", "sh", "zsh"}
WRAPPERS = {"sudo", "env", "command", "nohup", "time", "exec"}
GIT_OPTIONS_WITH_VALUE = {"-C", "-c", "--git-dir", "--work-tree", "--namespace"}
PUBLISH = {("cargo", "publish"), ("npm", "publish"), ("bun", "publish"), ("uv", "publish"), ("twine", "upload")}


def segments(command):
    lexer = shlex.shlex(command.replace("\\\n", " ").replace("\n", " ; "), posix=True, punctuation_chars=True)
    lexer.whitespace_split = True
    current = []
    for token in lexer:
        if token in SEPARATORS:
            if current:
                yield current
            current = []
        else:
            current.append(token)
    if current:
        yield current


def strip_prefix(words):
    while words and (words[0] in WRAPPERS or re.match(r"^[A-Za-z_]\w*=", words[0])):
        words = words[1:]
    return words


def short_flag(args, letter):
    return any(re.match(r"^-[A-Za-z]+$", a) and letter in a for a in args)


def check_git(args):
    while args and args[0].startswith("-"):
        option = args[0]
        if option == "-c" and len(args) > 1 and args[1].lower().startswith("core.hookspath"):
            return "deny", "Overriding core.hooksPath bypasses the repository hooks."
        args = args[2:] if option in GIT_OPTIONS_WITH_VALUE else args[1:]
    if not args:
        return None
    sub, rest = args[0], args[1:]
    if "--no-verify" in rest or (sub == "commit" and short_flag(rest, "n")):
        return "deny", "Bypassing git hooks is not allowed. Fix the failing check instead."
    if sub == "push":
        if "--force" in rest or short_flag(rest, "f") or any(a.startswith("+") for a in rest) or "--mirror" in rest:
            return "deny", "Force push is not allowed. Use --force-with-lease on your own branch."
    if sub == "reset" and "--hard" in rest:
        return "ask", "git reset --hard discards uncommitted work."
    if sub == "clean" and (short_flag(rest, "f") or "--force" in rest):
        return "ask", "git clean deletes untracked files."
    if sub == "stash" and rest[:1] in (["drop"], ["clear"]):
        return "ask", "This permanently deletes stashed work."
    return None


def check(command, depth=0):
    worst = None
    try:
        parts = list(segments(command))
    except ValueError:
        return None
    for words in parts:
        words = strip_prefix(words)
        if not words:
            continue
        program, args = words[0].rsplit("/", 1)[-1], words[1:]
        verdict = None
        if program in SHELLS and depth < 3:
            for index, arg in enumerate(args[:-1]):
                if re.match(r"^-[a-z]*c$", arg):
                    verdict = check(args[index + 1], depth + 1)
                    break
        elif program == "git":
            verdict = check_git(args)
        elif program == "gh" and args[:2] in (["pr", "merge"], ["release", "create"], ["release", "delete"], ["repo", "delete"]):
            verdict = "ask", f"gh {args[0]} {args[1]} needs explicit approval."
        elif args and (program, args[0]) in PUBLISH:
            verdict = "ask", "Publishing a package needs explicit approval."
        if verdict and verdict[0] == "deny":
            return verdict
        worst = worst or verdict
    return worst


def command_from(event):
    arguments = event.get("toolArgs", event.get("tool_input", {}))
    if isinstance(arguments, str):
        arguments = json.loads(arguments)
    return arguments.get("command", "") if isinstance(arguments, dict) else ""


def main():
    event = json.load(sys.stdin)
    verdict = check(command_from(event))
    if not verdict:
        return
    decision, reason = verdict
    response = {"permissionDecision": decision, "permissionDecisionReason": reason}
    if "tool_input" in event:
        response = {"hookSpecificOutput": {"hookEventName": "PreToolUse", **response}}
    print(json.dumps(response))


if __name__ == "__main__":
    main()
