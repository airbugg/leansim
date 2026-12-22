#!/usr/bin/python3 -I
"""Claude Code PreToolUse hook for Bash: steers simulator work through leansim.

Blocks, naming the command to use instead:
  simslim ...                    -> leansim ...
  xcrun simctl boot ...          -> leansim boot ...
  emulator -avd ... without -gpu -> flags from `leansim android profiles`
It reads the command from stdin and stores or sends nothing. It is a reminder, not a security boundary:
anything it cannot parse is allowed. LEANSIM_GUARD=off turns it off for one session.
"""
import json, os, re, shlex, sys

SEPARATORS = ";&|()`\n"
KEYWORDS = {"if", "then", "else", "elif", "do", "while", "until", "!", "{"}
WRAPPERS = {"sudo", "env", "exec", "time", "command", "nohup", "timeout", "gtimeout", "nice", "caffeinate"}
EMULATOR_QUERIES = {"-list-avds", "-snapshot-list", "-version", "-accel-check", "-webcam-list"}


def commands(text):
    """Split into simple commands, each a list of words. Quotes, comments and heredoc bodies are data."""
    found, words, word, heredocs, i = [], [], None, [], 0
    while i < len(text):
        c = text[i]
        if c == "\\":
            if text[i + 1:i + 2] != "\n":
                word = (word or "") + text[i + 1:i + 2]
            i += 2
        elif c in "'\"":
            word, i = word or "", i + 1
            while text[i] != c:  # IndexError when unbalanced: main() allows the command
                if c == '"' and text[i] == "\\" and text[i + 1] in '"\\$`\n':
                    i += 1
                    word += "" if text[i] == "\n" else text[i]
                else:
                    word += text[i]
                i += 1
            i += 1
        elif c == "#" and word is None:
            while i < len(text) and text[i] != "\n":
                i += 1
        elif text.startswith("<<", i) and not text.startswith("<<<", i) and text[i - 1:i] != "<":
            m = re.compile(r"<<(-?)[ \t]*(?:'([^'\n]+)'|\"([^\"\n]+)\"|\\?([^\s;&|()<>'\"]+))").match(text, i)
            if not m:
                raise ValueError("heredoc")
            heredocs.append((m[1], m[2] or m[3] or m[4]))
            i = m.end()
        elif c == "(" and word is not None and word.endswith("="):  # an array assignment is data
            start, quote = i, None
            while text[i] != ")" or quote:  # IndexError when unbalanced: main() allows the command
                if text[i] == "\\" and quote != "'":
                    i += 1
                elif text[i] in "'\"" and quote in (None, text[i]):
                    quote = None if quote else text[i]
                i += 1
            word, i = word + text[start:i + 1], i + 1
        elif c in SEPARATORS or c in " \t\r":
            if word is not None:
                words.append(word)
                word = None
            if c in SEPARATORS and words:
                found.append(words)
                words = []
            i += 1
            while c == "\n" and heredocs:
                dash, end = heredocs[0]
                line, _, _ = text[i:].partition("\n")
                i += len(line) + 1
                if (line.lstrip("\t") if dash else line) == end:
                    heredocs.pop(0)
                elif i > len(text):
                    break
        else:
            word, i = (word or "") + c, i + 1
    if word is not None:
        words.append(word)
    return found + ([words] if words else [])


def program(words):
    """Drop assignments, shell keywords and wrappers such as `env A=1` or `timeout 60`."""
    wrapped = False
    while words:
        first = words[0]
        if first == "command" and len(words) > 1 and re.match(r"-[pvV]*[vV]", words[1]):
            return []
        if first in WRAPPERS:
            wrapped = True
        elif not (first in KEYWORDS or re.match(r"\w+=", first)
                  or wrapped and re.match(r"-|\d+(\.\d+)?[smhd]?$", first)):
            break
        words = words[1:]
    return words


def advice(text, depth=0):
    """The reason to block this command, or None."""
    cases = 0
    for words in map(program, commands(text)):
        if not words:
            continue
        cases += (words[0] == "case") - (words[0] == "esac")
        if cases > 0:  # its patterns look like commands
            continue
        prog, args = words[0].rsplit("/", 1)[-1], words[1:]
        reason = None
        if prog in ("sh", "bash", "zsh") and depth < 3:
            script = next((args[i + 1] for i, a in enumerate(args[:-1]) if re.match(r"-[a-z]*c$", a)), "")
            reason = advice(script, depth + 1)
        elif prog == "simslim":
            reason = ("Use leansim instead of simslim: same commands and flags, except auto. "
                      "Example: leansim list, leansim on <udid>, leansim off <udid>.")
        elif prog == "xcrun" and "simctl" in args:
            reason = simctl(args[args.index("simctl") + 1:])
        elif prog == "simctl":
            reason = simctl(args)
        elif re.match(r"emulator(64-\w+)?$", prog) and any(a == "-avd" or a.startswith("@") for a in args):
            gpu = any(a == "-gpu" and v and not v.startswith("-") for a, v in zip(args, args[1:] + [""]))
            if not gpu and not any(a in EMULATOR_QUERIES or a.startswith("-help") for a in args):
                reason = ("Launch Android emulators with an explicit -gpu mode. Find the AVD's API level with "
                          "`leansim android list`, then use the flags that `leansim android profiles --api <level>` "
                          "prints for ci (tests) or dev (interactive).")
        if reason:
            return reason


def simctl(args):
    scope = ""
    while args and args[0].startswith("--"):
        name, eq, value = args[0].partition("=")
        if not eq:
            value, args = (args[1] if len(args) > 1 else ""), args[1:]
        if name == "--set":
            unresolved = re.search(r"[$`]|^~", value)  # the shell would expand it, quoting would not
            scope = f" --only-set {'<the same set>' if unresolved else shlex.quote(value)}"
        args = args[1:]
    if args[:1] != ["boot"]:
        return None
    exact = len(args) > 1 and re.fullmatch(r"[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}", args[1])
    udid = args[1] if exact else "<udid>"
    find = "" if exact else f" Find the exact UDID with: leansim list{scope}."
    return (f"Boot only simulators you created in this session; for any other, ask the user first. "
            f"Boot with leansim: leansim boot {udid}{scope}.{find} If you created it and it is not slim yet, "
            f"run leansim on {udid}{scope} instead, which slims it and leaves it booted.")


def main():
    if os.environ.get("LEANSIM_GUARD") == "off":
        return
    try:
        reason = advice(json.load(sys.stdin)["tool_input"]["command"])
    except Exception:  # a reminder must never get in the way of other commands
        return
    if reason:
        print(json.dumps({"hookSpecificOutput": {
            "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": reason}}))


main()
