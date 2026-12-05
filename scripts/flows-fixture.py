"""Runs for the self-test and the UI tour, written straight into a flows
database, as crc leaves it, so nothing has to run to look at the list.

  flows-fixture.py <dir> mixed          a few of every kind, named
  flows-fixture.py <dir> many           forty that ended
  flows-fixture.py <dir> add <id> <status> <task>
  flows-fixture.py <dir> set <id> <status>
  flows-fixture.py <dir> hold <id>      be its runner until stopped

`<dir>` is a test's own folder, never the real one.
"""

import fcntl
import json
import os
import signal
import sqlite3
import sys
import time

# The layout of version 4 in src/flow/store.rs: what a list needs of it.
SCHEMA = """
CREATE TABLE runs (
    id TEXT PRIMARY KEY, flow TEXT NOT NULL, repo TEXT NOT NULL,
    definition TEXT NOT NULL, inputs TEXT NOT NULL, roles TEXT NOT NULL,
    began INTEGER NOT NULL, status TEXT NOT NULL, why TEXT NOT NULL,
    active_ms INTEGER NOT NULL, base TEXT NOT NULL DEFAULT '',
    rules INTEGER NOT NULL DEFAULT 1
) STRICT;
PRAGMA user_version = 4;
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


def connect(folder):
    os.makedirs(folder, mode=0o700, exist_ok=True)
    path = os.path.join(folder, "flows.db")
    new = not os.path.exists(path)
    db = sqlite3.connect(path)
    db.execute("PRAGMA journal_mode = WAL")
    if new:
        db.executescript(SCHEMA)
    return db


def add(db, folder, run, status, age, repo, flow, task, why):
    os.makedirs(os.path.join(folder, "runs", run), mode=0o700, exist_ok=True)
    inputs = {} if task is None else {"task": task}
    db.execute(
        "INSERT INTO runs VALUES (?, ?, ?, '', ?, '{}', ?, ?, ?, 0, '', 1)",
        (run, flow, f"/somewhere/{repo}", json.dumps(inputs),
         int((time.time() - age) * 1000), status, why),
    )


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
