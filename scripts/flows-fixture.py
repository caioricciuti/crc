"""Runs for the self-test and the UI tour, written straight into a flows
database, as crc leaves it, so nothing has to run to look at them.

  flows-fixture.py <dir> mixed          a few of every kind, named
  flows-fixture.py <dir> many           forty that ended
  flows-fixture.py <dir> story          one that went through a loop and
                                        failed, with all a run's page shows
  flows-fixture.py <dir> gate           one whose commit waits for a yes,
                                        with checks, a finding and a long diff
  flows-fixture.py <dir> wide           one that ended well, three of its
                                        steps run at once
  flows-fixture.py <dir> add <id> <status> <task>
  flows-fixture.py <dir> set <id> <status>
  flows-fixture.py <dir> hold <id>      be its runner until stopped

`<dir>` is a test's own folder, never the real one. The story's repository
and worktree are made beside it, in `<dir>-garden`; the gate's in
`<dir>-gate`.
"""

import fcntl
import json
import os
import signal
import sqlite3
import subprocess
import sys
import time

# The layout of version 4 in src/flow/store.rs.
SCHEMA = """
CREATE TABLE runs (
    id TEXT PRIMARY KEY, flow TEXT NOT NULL, repo TEXT NOT NULL,
    definition TEXT NOT NULL, inputs TEXT NOT NULL, roles TEXT NOT NULL,
    began INTEGER NOT NULL, status TEXT NOT NULL, why TEXT NOT NULL,
    active_ms INTEGER NOT NULL, base TEXT NOT NULL DEFAULT '',
    rules INTEGER NOT NULL DEFAULT 1
) STRICT;
CREATE TABLE events (
    run TEXT NOT NULL, seq INTEGER NOT NULL, at INTEGER NOT NULL,
    event TEXT NOT NULL, PRIMARY KEY (run, seq)
) STRICT;
CREATE TABLE processes (
    run TEXT NOT NULL, step TEXT NOT NULL, pass INTEGER NOT NULL,
    pid INTEGER NOT NULL, seconds INTEGER NOT NULL, micros INTEGER NOT NULL,
    PRIMARY KEY (run, step, pass)
) STRICT;
CREATE TABLE requests (
    id INTEGER PRIMARY KEY, run TEXT NOT NULL, at INTEGER NOT NULL,
    event TEXT NOT NULL, taken INTEGER NOT NULL DEFAULT 0, refused TEXT
) STRICT;
CREATE INDEX requests_run ON requests (run, taken);
CREATE TABLE shown (
    definition TEXT PRIMARY KEY, trusted INTEGER NOT NULL DEFAULT 0
) STRICT;
PRAGMA user_version = 4;
"""

# What a run of the list is begun with: one step, nothing done yet.
PLAIN = """version = 1
name = "review-and-fix"

[inputs.task]
default = ""

[[step]]
id = "build"
kind = "shell"
run = ["make"]
"""

MINUTE, HOUR, DAY = 60, 3600, 86400

LONG = (
    "Move the watering plan off the kitchen table and into the planner, with "
    "the beds, the rain of the last week and who is away taken into account\n"
    "\n"
    "The plan is made by hand every Sunday. It should come from the beds we "
    "have, what grows in each, and how much it rained.\n"
    "\n"
    "Keep the old sheet readable: the neighbours still use it, and it is at "
    "a-very-long-address-without-a-single-space-in-it/" + "shed/" * 30 + "plan.csv\n"
)

# id, status, age in seconds, repository, flow, task, why
MIXED = [
    ("run-gate", "waiting", 4 * MINUTE, "garden", "review-and-fix", LONG, ""),
    ("run-cut", "running", 2 * HOUR, "orchard", "review-and-fix",
     "Colher as maçãs maduras \U0001f34e e avisar a vizinhança", ""),
    ("run-live", "running", 30, "garden", "review-and-fix",
     "Sort the seed packets by month", ""),
    ("run-done", "succeeded", 3 * HOUR, "garden", "nightly-tidy", None, ""),
    ("run-paused", "paused", 5 * HOUR, "orchard", "review-and-fix",
     "果樹園の地図を描き直す", ""),
    ("run-failed", "failed", 2 * DAY, "greenhouse-with-quite-a-long-name",
     "review-and-fix", "Label the pots",
     "check: exit code 1, and the limit of 3 attempts is reached"),
    ("run-stopped", "cancelled", 9 * DAY, "garden", "review-and-fix",
     "Paint the shed", ""),
]

STORY = """version = 1
name = "review-and-fix"

[inputs.task]
required = true

[limits]
agent_runs = 9

[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "write"
worktree = "work"
prompt = "Do this, and keep it small.\\n{{inputs.task}}"

[[loop]]
id = "rounds"
needs = ["build"]
max = 2
until = "steps.review.output.verdict == 'approve'"

[[loop.step]]
id = "review"
kind = "agent"
role = "reviewer"
access = "read"
worktree = "work"
output = "review"
prompt = "Review what was built for this task.\\n{{inputs.task}}"

[[loop.step]]
id = "fix"
kind = "agent"
role = "builder"
needs = ["review"]
when = "steps.review.output.verdict != 'approve'"
access = "write"
worktree = "work"
prompt = "Fix these.\\n{{steps.review.output.summary}}"

[[step]]
id = "check"
kind = "shell"
needs = ["rounds"]
worktree = "work"
run = ["make", "check"]
attempts = 2
"""

PLANNER = [
    "def plan(beds):\n    return [bed for bed in beds]\n",
    "def plan(beds, rain):\n    wet = rain > 10\n    return [bed for bed in beds if not wet]\n",
    "def plan(beds, rain, away=()):\n    wet = rain > 10\n"
    "    return [bed for bed in beds if not wet and bed not in away]\n",
]

FIRST_REVIEW = {
    "verdict": "change",
    "summary": "The rain is read, but who is away is not, and the test only "
               "covers a dry week.",
    "findings": [
        {"severity": "high", "file": "planner.py", "line": 3,
         "problem": "Beds of someone who is away are still planned."},
        {"severity": "low", "file": "tests/test_planner.py", "line": 2,
         "problem": "Only a dry week is tested; a wet one is not, so the branch "
                    "that skips every bed after more than ten millimetres of rain "
                    "has never run, and a slip there would water the whole garden "
                    "in a storm without anyone noticing until the beds flood."},
    ],
}

SECOND_REVIEW = {
    "verdict": "approve",
    "summary": "Both are handled now.",
    "findings": [],
}


def connect(folder):
    os.makedirs(folder, mode=0o700, exist_ok=True)
    path = os.path.join(folder, "flows.db")
    new = not os.path.exists(path)
    db = sqlite3.connect(path)
    db.execute("PRAGMA journal_mode = WAL")
    if new:
        db.executescript(SCHEMA)
    return db


def add(db, folder, run, status, age, repo, flow, task, why,
        definition=PLAIN, roles="{}", base="", rules=1):
    os.makedirs(os.path.join(folder, "runs", run), mode=0o700, exist_ok=True)
    inputs = {} if task is None else {"task": task}
    db.execute(
        "INSERT INTO runs VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, ?, ?)",
        (run, flow, repo if repo.startswith("/") else f"/somewhere/{repo}",
         definition, json.dumps(inputs), roles,
         int((time.time() - age) * 1000), status, why, base, rules),
    )


def git(repo, *args):
    env = dict(os.environ, GIT_CONFIG_GLOBAL="/dev/null", GIT_CONFIG_NOSYSTEM="1",
               GIT_AUTHOR_NAME="t", GIT_AUTHOR_EMAIL="t@t",
               GIT_COMMITTER_NAME="t", GIT_COMMITTER_EMAIL="t@t")
    out = subprocess.run(["git", "-C", repo, "-c", "commit.gpgsign=false", *args],
                         env=env, check=True, capture_output=True, text=True)
    return out.stdout.strip()


def commit(repo, files, message):
    for name, text in files.items():
        path = os.path.join(repo, name)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w") as f:
            f.write(text)
    git(repo, "add", "-A")
    git(repo, "commit", "-qm", message)
    return git(repo, "rev-parse", "HEAD"), git(repo, "rev-parse", "HEAD^{tree}")


def story(db, folder):
    """A run that built, went round its loop twice and failed its check."""
    run = "run-story"
    place = os.path.realpath(folder) + "-garden"
    repo = os.path.join(place, "garden")
    os.makedirs(repo, exist_ok=True)
    git(repo, "init", "-q", "-b", "main")
    base, _ = commit(repo, {"planner.py": PLANNER[0], "notes.txt": "beds\n"}, "base")
    git(repo, "checkout", "-q", "--detach")
    built, built_tree = commit(repo, {
        "planner.py": PLANNER[1],
        "tests/test_planner.py": "def test_dry_week():\n    assert plan(['a'], 0) == ['a']\n",
    }, "build")
    fixed, fixed_tree = commit(repo, {"planner.py": PLANNER[2]}, "fix")
    git(repo, "checkout", "-q", "main")
    git(repo, "update-ref", f"refs/crc/flows/{run}/build-0", built)
    git(repo, "update-ref", f"refs/crc/flows/{run}/fix-1", fixed)
    tree = os.path.join(place, "trees", "work")
    git(repo, "worktree", "add", "-q", "--detach", tree, fixed)
    runs = os.path.join(folder, "runs", run)
    os.makedirs(os.path.join(runs, "trees"), mode=0o700, exist_ok=True)
    with open(os.path.join(runs, "trees", "work-0"), "w") as f:
        f.write(tree)

    roles = json.dumps({"builder": {"profile": "personal", "pin": 1},
                        "reviewer": {"profile": "second-opinion", "pin": 2}})
    began = 40 * MINUTE
    add(db, folder, run, "failed", began, repo, "review-and-fix",
        "Plan the watering by the rain and who is away",
        "check: exit code 2, and the limit of 2 attempts is reached",
        definition=STORY, roles=roles, base=base, rules=2)

    def step(word, name, n=0, **more):
        return dict({"is": word, "step": name, "pass": n}, **more)

    def files(c, t, changed):
        return {"commit": c, "tree": t, "changed": changed}

    events = [
        (0, step("started", "build")),
        (184, step("succeeded", "build",
                   output="Moved the plan into planner.py and added a test.",
                   files=files(built, built_tree, True))),
        (184, {"is": "loop-pass", "loop": "rounds", "pass": 1}),
        (185, step("started", "review", 1)),
        (262, step("succeeded", "review", 1, output=FIRST_REVIEW,
                   files=files(built, built_tree, False))),
        (263, step("started", "fix", 1)),
        (391, step("succeeded", "fix", 1, output="Both are fixed.",
                   files=files(fixed, fixed_tree, True))),
        (391, {"is": "loop-pass", "loop": "rounds", "pass": 2}),
        (392, step("started", "review", 2)),
        (450, step("succeeded", "review", 2, output=SECOND_REVIEW,
                   files=files(fixed, fixed_tree, False))),
        (450, step("skipped", "fix", 2)),
        (450, {"is": "loop-done", "loop": "rounds"}),
        (451, step("started", "check")),
        (460, step("failed", "check", why="exit code 2", again=True, spoiled=False)),
        (461, step("started", "check")),
        (470, step("failed", "check", why="exit code 2", again=True, spoiled=False)),
    ]
    start = int((time.time() - began) * 1000)
    for seq, (at, event) in enumerate(events):
        db.execute("INSERT INTO events VALUES (?, ?, ?, ?)",
                   (run, seq, start + at * 1000, json.dumps(event)))

    logs = os.path.join(runs, "logs")
    os.makedirs(logs, mode=0o700, exist_ok=True)
    printed = "".join(f"tests/test_planner.py::test_case_{n} PASSED\n" for n in range(600))
    printed += "tests/test_planner.py::test_wet_week FAILED\nmake: *** [check] Error 2\n"
    for n in (1, 2):
        with open(os.path.join(logs, f"check-0-{n}.log"), "w") as f:
            f.write(printed)
    acts = {
        "build-0-1": [("Read", "planner.py", 0), ("Edit", "planner.py", 0),
                      ("Bash", "python -m pytest -q", 1), ("Write", "tests/test_planner.py", 0),
                      ("Bash", "python -m pytest -q", 0)],
        "review-1-1": [("Read", "planner.py", 0), ("Bash", "python -m pytest -q", 0)],
        "fix-1-1": [("Edit", "planner.py", 0)],
    }
    for name, did in acts.items():
        with open(os.path.join(logs, f"{name}.acts"), "w") as f:
            for n, (tool, about, code) in enumerate(did):
                f.write(json.dumps({"tool": tool, "about": about}) + "\n")
                end = {"ended": n, "failed": code != 0}
                if code:
                    end["code"] = code
                f.write(json.dumps(end) + "\n")


GATED = """version = 1
name = "plant-and-keep"

[inputs.task]
required = true

[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "write"
worktree = "work"
prompt = "Do this, and keep it small.\\n{{inputs.task}}"

[[step]]
id = "review"
kind = "agent"
role = "reviewer"
needs = ["build"]
access = "read"
worktree = "work"
output = "review"
prompt = "Review what was built for this task.\\n{{inputs.task}}"

[[step]]
id = "lint"
kind = "shell"
needs = ["review"]
worktree = "work"
verifies = "style"
run = ["make", "lint"]

[[step]]
id = "fix"
kind = "agent"
role = "builder"
needs = ["lint"]
access = "write"
worktree = "work"
prompt = "Fix these.\\n{{steps.review.output.summary}}"

[[step]]
id = "check"
kind = "shell"
needs = ["fix"]
worktree = "work"
verifies = "tests"
run = ["make", "check"]

[[step]]
id = "keep"
kind = "git"
do = "commit"
needs = ["check"]
worktree = "work"
message = "Plan the watering by the rain and who is away"
requires_fresh = ["check"]
"""

GATE_REVIEW = {
    "verdict": "change",
    "summary": "Who is away is still not read.",
    "findings": [
        {"severity": "medium", "file": "planner.py", "line": 3,
         "problem": "Beds of someone who is away are still planned."},
    ],
}


def gate(db, folder):
    """A run whose commit waits for a yes: its check passed on the files there
    are, its lint on files changed since, a finding left open, and more lines
    than a page holds."""
    run = "run-commit"
    place = os.path.realpath(folder) + "-gate"
    repo = os.path.join(place, "garden")
    os.makedirs(repo, exist_ok=True)
    git(repo, "init", "-q", "-b", "main")
    base, _ = commit(repo, {"planner.py": PLANNER[0], "notes.txt": "beds\n"}, "base")
    git(repo, "checkout", "-q", "--detach")
    built, built_tree = commit(repo, {"planner.py": PLANNER[1]}, "build")
    beds = "bed,plant,litres\n" + "".join(
        f"bed-{n},{['beans', 'kale', 'leeks', 'chard'][n % 4]},{(n * 7) % 13}\n"
        for n in range(1200))
    fixed, fixed_tree = commit(repo, {"planner.py": PLANNER[2], "beds.csv": beds}, "fix")
    git(repo, "checkout", "-q", "main")
    tree = os.path.join(place, "trees", "work")
    git(repo, "worktree", "add", "-q", "--detach", tree, fixed)
    runs = os.path.join(folder, "runs", run)
    os.makedirs(os.path.join(runs, "trees"), mode=0o700, exist_ok=True)
    with open(os.path.join(runs, "trees", "work-0"), "w") as f:
        f.write(tree)

    roles = json.dumps({"builder": {"profile": "personal", "pin": 1},
                        "reviewer": {"profile": "second-opinion", "pin": 2}})
    began = 12 * MINUTE
    add(db, folder, run, "waiting", began, repo, "plant-and-keep",
        "Keep the watering plan", "", definition=GATED, roles=roles, base=base,
        rules=2)

    def step(word, name, n=0, **more):
        return dict({"is": word, "step": name, "pass": n}, **more)

    def files(c, t, changed):
        return {"commit": c, "tree": t, "changed": changed}

    deed = {"do": "commit", "tree": fixed_tree, "base": base,
            "branch": "flow/plan-the-watering-by-the-rain-and-who-4e1d07",
            "message": "Plan the watering by the rain and who is away",
            "files": ["A beds.csv", "M planner.py"], "total": 2, "warnings": []}
    events = [
        (0, step("started", "build")),
        (120, step("succeeded", "build", output="Moved the plan into planner.py.",
                   files=files(built, built_tree, True))),
        (121, step("started", "review")),
        (200, step("succeeded", "review", output=GATE_REVIEW,
                   files=files(built, built_tree, False))),
        (201, step("started", "lint")),
        (209, step("succeeded", "lint", files=files(built, built_tree, False))),
        (210, step("started", "fix")),
        (330, step("succeeded", "fix", output="Read who is away.",
                   files=files(fixed, fixed_tree, True))),
        (331, step("started", "check")),
        (352, step("succeeded", "check", files=files(fixed, fixed_tree, False))),
        (353, step("proposed", "keep", deed=deed)),
    ]
    start = int((time.time() - began) * 1000)
    for seq, (at, event) in enumerate(events):
        db.execute("INSERT INTO events VALUES (?, ?, ?, ?)",
                   (run, seq, start + at * 1000, json.dumps(event)))


WIDE = """version = 1
name = "check-all-at-once"

[inputs.task]
required = true

[limits]
parallel = 3

[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "read"
prompt = "Do this, and keep it small.\\n{{inputs.task}}"

[[step]]
id = "lint"
kind = "shell"
needs = ["build"]
run = ["make", "lint"]

[[step]]
id = "test"
kind = "shell"
needs = ["build"]
run = ["make", "test"]

[[step]]
id = "review"
kind = "agent"
role = "reviewer"
needs = ["build"]
access = "read"
prompt = "Review what was built for this task.\\n{{inputs.task}}"

[[step]]
id = "report"
kind = "shell"
needs = ["lint", "test", "review"]
run = ["make", "report"]
"""


def wide(db, folder):
    """A run that ended well, with three steps that ran at once."""
    run = "run-wide"
    roles = json.dumps({"builder": {"profile": "personal", "pin": 1},
                        "reviewer": {"profile": "second-opinion", "pin": 2}})
    began = 10 * DAY
    add(db, folder, run, "succeeded", began, "garden", "check-all-at-once",
        "Sort the seed tins by sowing month", "", definition=WIDE, roles=roles,
        rules=2)

    def step(word, name, **more):
        return dict({"is": word, "step": name, "pass": 0}, **more)

    events = [
        (0, step("started", "build")),
        (95, step("succeeded", "build", output="Sorted the tins in seeds.py.")),
        (96, step("started", "lint")),
        (96, step("started", "test")),
        (96, step("started", "review")),
        (104, step("succeeded", "lint")),
        (131, step("succeeded", "test")),
        (170, step("succeeded", "review", output="Fine as it is.")),
        (171, step("started", "report")),
        (173, step("succeeded", "report")),
    ]
    start = int((time.time() - began) * 1000)
    for seq, (at, event) in enumerate(events):
        db.execute("INSERT INTO events VALUES (?, ?, ?, ?)",
                   (run, seq, start + at * 1000, json.dumps(event)))


def hold(folder, run):
    """Its lock, as a runner has it, until this process is ended."""
    path = os.path.join(folder, "runs", run, "runner.lock")
    lock = open(path, "a")
    fcntl.flock(lock, fcntl.LOCK_EX)
    open(path + ".held", "w").close()
    signal.sigwait([signal.SIGTERM, signal.SIGINT])


def main():
    folder, what, *rest = sys.argv[1:]
    if what == "hold":
        signal.pthread_sigmask(signal.SIG_BLOCK, [signal.SIGTERM, signal.SIGINT])
        return hold(folder, *rest)
    db = connect(folder)
    with db:
        if what == "mixed":
            for run, status, age, repo, flow, task, why in MIXED:
                add(db, folder, run, status, age, repo, flow, task, why)
        elif what == "many":
            for n in range(40):
                add(db, folder, f"run-{n}", "succeeded", (n + 1) * HOUR,
                    "garden", "review-and-fix", f"Water bed {n}", "")
        elif what == "story":
            story(db, folder)
        elif what == "gate":
            gate(db, folder)
        elif what == "wide":
            wide(db, folder)
        elif what == "add":
            run, status, task = rest
            add(db, folder, run, status, 0, "garden", "review-and-fix", task, "")
        elif what == "set":
            run, status = rest
            db.execute("UPDATE runs SET status = ? WHERE id = ?", (status, run))
        else:
            sys.exit(__doc__)
    db.close()


main()
