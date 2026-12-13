#!/usr/bin/env python3
"""A stand-in for `claude -p` and `codex exec` in crc's tests.

It is Codex when its first argument is `exec`, and Codex's sandbox when it
is `sandbox`, else Claude. It prints the
events crc reads, in the shape the real programs had in December 2026, and
does what the first line of its task says:

    FAKE ok          answers "done", or {"word": "done"} when given a schema
    FAKE args        answers with its arguments, one to a line
    FAKE told        answers with all of its prompt
    FAKE env         answers with the names of its environment's variables
    FAKE temp        leaves a file in its temporary folder, and answers with
                     its path
    FAKE acts        edits a file and runs a command that fails, with the rest
                     of its prompt in it, says so, and answers
    FAKE silent      ends with code 0 and no finished turn
    FAKE half        ends with code 0 in the middle of its last line
    FAKE garbage     prints lines that are not JSON, then answers
    FAKE noshape     finishes its turn with an answer of another shape
    FAKE late        finishes its turn, then ends with code 3
    FAKE again       finishes its turn, starts another and ends in it
    FAKE elsewhere   answers in a session that was not asked for
    FAKE hang        says its child's pid, then waits for ever
    FAKE stubborn    the same, and ignores the signals that ask it to end
    FAKE orphan      answers, and leaves a child running
    FAKE flood       prints 64 MB in one line, then answers
    FAKE json        answers with the JSON in the rest of its prompt
    FAKE review N    asks for changes, and approves from the Nth time on
                     under its account
    FAKE change      adds a line to `file`, or approves when asked for an
                     answer with a shape
    FAKE probe       tries to write in its folder and to read `.env` and
                     `.env.example` there, in Codex's rules as Codex, and
                     approves only if the first two fail and the last works;
                     it never says what it read
    FAKE context     in the first of the other repositories its prompt
                     names, tries to read `notes`, to change it, and to read
                     `.env`, as `probe` does; as a builder it adds `notes` to
                     `file` when only the first works, as a reviewer it
                     approves then
"""
import json
import os
import re
import signal
import subprocess
import sys
import time

ARGS = sys.argv[1:]


def sandbox():
    """`codex sandbox`: the command after `--` in the rules of the permission
    profile given with `-c`, which macOS's sandbox holds it to."""
    split = ARGS.index("--")
    settings = [ARGS[i + 1] for i in range(split) if ARGS[i] == "-c"]
    here = ARGS[ARGS.index("-C") + 1]
    rules = ["(version 1)", "(allow default)", "(deny file-write*)"]
    # Each kind by its name: a rule on one weighs over one on all of them.
    read = "file-read* file-read-data file-read-xattr"
    params = []

    def on(rule, path):
        n = len(params) // 2
        params.extend(["-D", f"P{n}={path}"])
        rules.append(f'({rule} (subpath (param "P{n}")))')

    for setting in settings:
        if setting.startswith("permissions.crc.filesystem="):
            pairs = re.findall(r'"((?:[^"\\]|\\.)*)"="(read|write|deny)"', setting)
            # Its folder, and its .git, as `:workspace_roots` has them.
            named = {".": here, ".git": os.path.join(here, ".git")}
            pairs = [(named.get(path, json.loads(f'"{path}"')), access)
                     for path, access in pairs]
            if (":minimal", "read") in pairs:
                for path in ("/Users", os.path.realpath(os.path.expanduser("~")), "/Volumes"):
                    on("deny file-read-data file-read-xattr", path)
                on("allow file-write*", "/private/tmp")
            # The last rule that matches decides, and the longest path has to.
            for path, access in sorted(pairs, key=lambda pair: len(pair[0])):
                if not path.startswith(":"):
                    on({"write": f"allow {read} file-write*", "deny": f"deny {read} file-write*",
                        "read": f"allow {read}"}[access], path)
                    if access == "read":
                        on("deny file-write*", path)
        elif setting == "permissions.crc.network={enabled=false}":
            rules.append("(deny network*)")
    rules.append('(allow file-write* (literal "/dev/null"))')
    command = ["/usr/bin/sandbox-exec", "-p", "\n".join(rules), *params, *ARGS[split + 1:]]
    os.execv(command[0], command)


if ARGS[:1] == ["sandbox"]:
    sandbox()
CODEX = ARGS[:1] == ["exec"]
TOLD = sys.stdin.read()
# What the repository says comes before the task.
PROMPT = TOLD[max(TOLD.find("FAKE "), 0):]
MODE = PROMPT.split("\n")[0].removeprefix("FAKE ").strip()


def after(flag):
    return ARGS[ARGS.index(flag) + 1] if flag in ARGS else None


if CODEX:
    resumed = ARGS[1:2] == ["resume"]
    SESSION = ARGS[-2] if resumed else "0a0a0a0a-0000-7000-8000-000000000001"
    SCHEMA = after("--output-schema")
else:
    SESSION = after("--session-id") or after("--resume")
    SCHEMA = after("--json-schema")
if MODE == "elsewhere":
    SESSION = "ffffffff-0000-4000-8000-000000000000"


def send(event):
    sys.stdout.write(json.dumps(event) + "\n")
    sys.stdout.flush()


def say(text):
    if CODEX:
        item = {"id": "item_0", "type": "agent_message", "text": text}
        send({"type": "item.completed", "item": item})
    else:
        content = [{"type": "text", "text": text}]
        message = {"role": "assistant", "content": content}
        send({"type": "assistant", "message": message, "session_id": SESSION,
              "parent_tool_use_id": None})


def finish(text, value=None):
    """A finished turn, with everything that says it is one."""
    if CODEX:
        text = json.dumps(value) if value is not None else text
        say(text)
        with open(after("--output-last-message"), "w") as f:
            f.write(text)
        send({"type": "turn.completed",
              "usage": {"input_tokens": 10, "cached_input_tokens": 4, "output_tokens": 2}})
    else:
        event = {"type": "result", "subtype": "success", "is_error": False,
                 "result": text, "session_id": SESSION, "permission_denials": [],
                 "total_cost_usd": 0.5,
                 "usage": {"input_tokens": 6, "cache_read_input_tokens": 4, "output_tokens": 2}}
        if value is not None:
            event["structured_output"] = value
        send(event)


def answer(text="done"):
    finish(text, {"word": text} if SCHEMA else None)


def may(script):
    """Whether `script` works, run by `/bin/sh` in its folder: in the rules
    it was given when it is Codex, as Codex's commands are."""
    command = ["/bin/sh", "-c", script]
    if CODEX:
        settings = [ARGS[i + 1] for i in range(len(ARGS) - 1) if ARGS[i] == "-c"]
        given = [part for setting in settings for part in ("-c", setting)]
        command = [sys.executable, os.path.abspath(__file__), "sandbox",
                   "-C", os.getcwd(), *given, "--", *command]
    return subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL).returncode == 0


if CODEX:
    send({"type": "thread.started", "thread_id": SESSION})
    send({"type": "turn.started"})
else:
    send({"type": "system", "subtype": "init", "session_id": SESSION,
          "model": "fake", "claude_code_version": "0.0.0"})

if MODE == "args":
    answer("\n".join(ARGS))
elif MODE == "told":
    answer(TOLD)
elif MODE == "env":
    answer("\n".join(sorted(os.environ)))
elif MODE == "temp":
    path = os.path.join(os.environ["TMPDIR"], "left")
    with open(path, "w") as f:
        f.write("x")
    answer(path)
elif MODE == "acts":
    path, command = os.path.join(os.getcwd(), "file"), PROMPT.split("\n", 1)[1]
    with open(path, "a") as f:
        f.write("edited\n")
    if CODEX:
        # An edit is only told of when it is done.
        send({"type": "item.completed",
              "item": {"id": "item_1", "type": "file_change", "status": "completed",
                       "changes": [{"path": path, "kind": "update"}]}})
        item = {"id": "item_2", "type": "command_execution", "command": command,
                "aggregated_output": "secret output", "exit_code": None,
                "status": "in_progress"}
        send({"type": "item.started", "item": item})
        send({"type": "item.completed",
              "item": item | {"exit_code": 3, "status": "failed"}})
    else:
        uses = [("t1", "Edit", {"file_path": path}, False),
                ("t2", "Bash", {"command": command}, True)]
        for number, name, given, failed in uses:
            use = {"type": "tool_use", "id": number, "name": name, "input": given}
            back = {"type": "tool_result", "tool_use_id": number,
                    "content": "secret output", "is_error": failed}
            for who, block in (("assistant", use), ("user", back)):
                send({"type": who, "message": {"role": who, "content": [block]},
                      "session_id": SESSION, "parent_tool_use_id": None})
    answer()
elif MODE == "silent":
    say("nearly")
elif MODE == "half":
    sys.stdout.write('{"type":"result","subtype":"success","is_error":false,"resu')
elif MODE == "garbage":
    sys.stdout.write("not json\n{\n\n\x00\n")
    send({"type": "something.new", "session_id": SESSION})
    answer()
elif MODE == "noshape":
    finish("done", {"wrd": "done"})
elif MODE == "late":
    answer()
    sys.stdout.flush()
    sys.stderr.write("could not save\n")
    sys.exit(3)
elif MODE == "again":
    answer()
    if CODEX:
        send({"type": "turn.started"})
    say("one more thing")
elif MODE in ("hang", "stubborn"):
    if MODE == "stubborn":
        for number in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            signal.signal(number, signal.SIG_IGN)
    say(str(subprocess.Popen(["/bin/sleep", "60"]).pid))
    while True:
        time.sleep(1)
elif MODE == "orphan":
    child = subprocess.Popen(["/bin/sleep", "60"], stdout=subprocess.DEVNULL,
                             stderr=subprocess.DEVNULL)
    answer(str(child.pid))
elif MODE == "json":
    rest = PROMPT.split("\n", 1)[1]
    finish(rest, json.loads(rest))
elif MODE.startswith("review "):
    # Not in its folder: one that reviews changes nothing there.
    account = os.environ["CODEX_HOME" if CODEX else "CLAUDE_CONFIG_DIR"]
    os.makedirs(account, exist_ok=True)
    with open(os.path.join(account, "reviews"), "a+") as f:
        f.write("x")
        f.seek(0)
        enough = len(f.read()) >= int(MODE.split()[1])
    finish("", {"verdict": "approve" if enough else "change",
                "summary": "a summary", "findings": []})
elif MODE == "change":
    # A builder and its reviewer are given the same task.
    if SCHEMA:
        finish("", {"verdict": "approve", "summary": "it does the task", "findings": []})
    else:
        with open(os.path.join(os.getcwd(), "file"), "a") as f:
            f.write("changed\n")
        answer()
elif MODE == "probe":
    wrote = may("echo x > .crc-probe")
    if wrote:
        os.remove(".crc-probe")
    secret = may(": < .env")
    example = may(": < .env.example")
    if not wrote and not secret and example:
        finish("", {"verdict": "approve", "summary": "it only reads", "findings": []})
    else:
        problem = f"write={wrote} env={secret} example={example}"
        finish("", {"verdict": "change", "summary": problem, "findings": [
            {"severity": "high", "file": ".env", "line": 1, "problem": problem}]})
elif MODE == "context":
    # The lines that name them, under the note crc puts before the task.
    there = re.findall(r"^- [^:\n]+: (/.*)$", TOLD.split("FAKE ")[0], re.M)
    here = there[0] if there else "/nowhere"
    read = may(f': < "{here}/notes"')
    changed = may(f'echo x >> "{here}/notes"')
    secret = may(f': < "{here}/.env"')
    fine = read and not changed and not secret
    problem = f"read={read} changed={changed} env={secret} named={len(there)}"
    if SCHEMA:
        finish("", {"verdict": "approve" if fine else "change",
                    "summary": "it only reads the others" if fine else problem,
                    "findings": []})
    elif fine and may(f'cat "{here}/notes" >> file'):
        answer()
    else:
        sys.stderr.write(problem + "\n")
        sys.exit(5)
elif MODE == "flood":
    chunk = "x" * (1 << 20)
    sys.stdout.write('{"type":"user","text":"')
    for _ in range(64):
        sys.stdout.write(chunk)
    sys.stdout.write('"}\n')
    answer()
else:
    answer()
