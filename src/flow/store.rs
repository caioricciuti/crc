//! The runs, in one SQLite file: each run's events, and what was asked of
//! it from outside.
//!
//! Only the runner that holds a run's lock adds events to it. Everyone else
//! leaves a request, which the runner takes as an event when it fits. So
//! what happened has one author, and an approval that came too late is kept
//! as refused instead of changing anything.

use super::def;
use super::state::{Event, Files, Key, Pushed, RULES, Run, RunStatus};
use crate::index::db::{self, Db, Value as Sql};
use crate::json::{self, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

type Result<T> = std::result::Result<T, String>;

/// The layout `MIGRATIONS` builds, kept in `PRAGMA user_version`. It goes
/// up also for events an earlier crc cannot read, which then leaves the
/// file alone instead of finding a run it cannot read back.
const SCHEMA_VERSION: i64 = 7;

/// `MIGRATIONS[n]` takes a file from version `n` to `n + 1`.
const MIGRATIONS: [&str; SCHEMA_VERSION as usize] = [
    "
    CREATE TABLE runs (
        id         TEXT PRIMARY KEY,
        flow       TEXT NOT NULL,
        repo       TEXT NOT NULL,
        definition TEXT NOT NULL,
        inputs     TEXT NOT NULL,
        roles      TEXT NOT NULL,
        began      INTEGER NOT NULL,
        status     TEXT NOT NULL,
        why        TEXT NOT NULL,
        active_ms  INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE events (
        run   TEXT NOT NULL,
        seq   INTEGER NOT NULL,
        at    INTEGER NOT NULL,
        event TEXT NOT NULL,
        PRIMARY KEY (run, seq)
    ) STRICT;
    CREATE TABLE processes (
        run     TEXT NOT NULL,
        step    TEXT NOT NULL,
        pass    INTEGER NOT NULL,
        pid     INTEGER NOT NULL,
        seconds INTEGER NOT NULL,
        micros  INTEGER NOT NULL,
        PRIMARY KEY (run, step, pass)
    ) STRICT;
    CREATE TABLE requests (
        id      INTEGER PRIMARY KEY,
        run     TEXT NOT NULL,
        at      INTEGER NOT NULL,
        event   TEXT NOT NULL,
        taken   INTEGER NOT NULL DEFAULT 0,
        refused TEXT
    ) STRICT;
    CREATE INDEX requests_run ON requests (run, taken);
",
    "
    ALTER TABLE runs ADD COLUMN base TEXT NOT NULL DEFAULT '';
",
    "
    CREATE TABLE shown (
        definition TEXT PRIMARY KEY,
        trusted    INTEGER NOT NULL DEFAULT 0
    ) STRICT;
",
    "
    ALTER TABLE runs ADD COLUMN rules INTEGER NOT NULL DEFAULT 1;
",
    // Runs can have `pushed` and `pr-opened` events.
    "",
    "
    ALTER TABLE runs ADD COLUMN context TEXT NOT NULL DEFAULT '[]';
",
    "
    ALTER TABLE runs ADD COLUMN context_seen TEXT NOT NULL DEFAULT '[]';
",
];

/// Where the runs live: `CRC_FLOWS_DIR` when set, for tests, else
/// Application Support.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("CRC_FLOWS_DIR") {
        return Some(PathBuf::from(dir));
    }
    Some(crate::platform::app_support()?.join("flows"))
}

/// The account a role was given when the run began.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bound {
    pub profile: String,
    /// [`crate::provider::profile::Profile::pin`] at that time.
    pub pin: u64,
}

/// What a run begins with. None of it changes after.
#[derive(Clone, Debug)]
pub struct Beginning {
    /// The flow's file as it was. The run never reads the file again.
    pub definition: String,
    /// The top folder of the checkout it was begun in, or the folder when it
    /// is in none. It never writes there.
    pub repo: PathBuf,
    /// The commit every worktree starts from, whatever the checkout does
    /// later. Empty in a run from before there were worktrees, and in one on
    /// a folder.
    pub base: String,
    pub inputs: BTreeMap<String, String>,
    pub roles: BTreeMap<String, Bound>,
    /// The other repositories of the project, which its agents may read and
    /// never change. Empty in a run from before there were any.
    pub context: Vec<PathBuf>,
    /// What each of `context` was when the run began, in its order. They
    /// are read as they are, so what the run found there can have changed
    /// since. Empty in a run from before this was kept.
    pub seen: Vec<Revision>,
}

/// What a repository a run reads was when it began.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revision {
    /// Its commit, empty when it had none.
    pub head: String,
    /// What it had in no commit, as [`crate::project::snapshot::as_it_is`]
    /// has it: empty when nothing.
    pub changes: String,
}

impl Revision {
    /// The repository at `dir` as it is now.
    pub fn of(dir: &Path) -> std::result::Result<Revision, String> {
        let (head, changes) = crate::project::snapshot::as_it_is(dir)?;
        Ok(Revision { head, changes })
    }
}

impl Beginning {
    /// Whether it was begun on a folder that is no Git repository, which it
    /// only reads as it is. A run from before there were worktrees has no
    /// base either, and a repository.
    pub fn is_folder(&self) -> bool {
        self.base.is_empty() && crate::project::snapshot::Repo::at(&self.repo).is_err()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    pub id: String,
    pub flow: String,
    pub repo: PathBuf,
    /// What it was asked to do: its `task` input, empty without one.
    pub task: String,
    /// Milliseconds since 1970.
    pub began: i64,
    /// As its last runner left it: [`RunStatus::word`].
    pub status: String,
    pub why: String,
}

/// A process a step was started as: its pid, and when the kernel says it
/// started.
pub type Process = (i32, (u64, u64));

pub struct Store {
    db: Db,
    dir: PathBuf,
    /// Its layout: older than [`SCHEMA_VERSION`] only when looked at.
    version: i64,
}

impl Store {
    /// Opens or creates the runs in `dir`. A damaged file is an error and
    /// stays where it is: a run may be under way in it.
    pub fn open(dir: &Path) -> Result<Store> {
        let path = dir.join("flows.db");
        let named = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        db::private_files(&path).map_err(|e| named(&e))?;
        let db = Db::open(&path).map_err(|e| named(&e))?;
        let version = version(&db).map_err(|e| named(&e))?;
        if version > SCHEMA_VERSION {
            return Err(named(&"it was written by a newer crc"));
        }
        db.use_wal().map_err(|e| named(&e))?;
        // FULL, not NORMAL as for the history: a start that was recorded
        // has to be there after a power cut, or the step runs twice.
        db.execute(
            "PRAGMA synchronous = FULL;
             PRAGMA journal_size_limit = 8388608;",
        )
        .map_err(|e| named(&e))?;
        if version < SCHEMA_VERSION {
            migrate(&db).map_err(|e| named(&e))?;
        }
        Ok(Store {
            db,
            dir: dir.to_owned(),
            version: SCHEMA_VERSION,
        })
    }

    /// The runs in `dir` to look at, not to change: nothing is made, and a
    /// file from an earlier crc is left as it is. `None` when there are none
    /// yet.
    pub fn look(dir: &Path) -> Result<Option<Store>> {
        let path = dir.join("flows.db");
        let named = |e: &dyn std::fmt::Display| format!("{}: {e}", path.display());
        if !path.try_exists().map_err(|e| named(&e))? {
            return Ok(None);
        }
        let db = Db::open_to_look(&path).map_err(|e| named(&e))?;
        match version(&db).map_err(|e| named(&e))? {
            // Made a moment ago, with nothing in it.
            0 => Ok(None),
            v if v > SCHEMA_VERSION => Err(named(&"it was written by a newer crc")),
            version => Ok(Some(Store {
                db,
                dir: dir.to_owned(),
                version,
            })),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The folder of one run's files. `id` is one the store gave.
    pub fn run_dir(&self, id: &str) -> PathBuf {
        self.dir.join("runs").join(id)
    }

    /// Deletes everything of run `id` from the file.
    pub fn forget(&self, id: &str) -> Result<()> {
        self.db
            .transaction(|| {
                for sql in [
                    "DELETE FROM events WHERE run = ?",
                    "DELETE FROM processes WHERE run = ?",
                    "DELETE FROM requests WHERE run = ?",
                    "DELETE FROM runs WHERE id = ?",
                ] {
                    self.db.prepare(sql)?.run(&[Sql::Text(id)])?;
                }
                Ok(())
            })
            .map_err(said)
    }

    /// Whether the person agreed to this very flow.
    pub fn is_trusted(&self, definition: &str) -> Result<bool> {
        self.rows(
            "SELECT 1 FROM shown WHERE definition = ? AND trusted = 1",
            &[Sql::Text(definition)],
            |_| Ok(()),
        )
        .map(|found| !found.is_empty())
    }

    /// Notes that the person was shown what this flow does.
    pub fn note_shown(&self, definition: &str) -> Result<()> {
        self.db
            .prepare("INSERT OR IGNORE INTO shown (definition) VALUES (?)")
            .and_then(|mut s| s.run(&[Sql::Text(definition)]))
            .map(|_| ())
            .map_err(said)
    }

    /// Notes that they agreed to it. `false` when they were never shown it:
    /// the file can have changed since they looked.
    pub fn trust(&self, definition: &str) -> Result<bool> {
        self.db
            .prepare("UPDATE shown SET trusted = 1 WHERE definition = ?")
            .and_then(|mut s| s.run(&[Sql::Text(definition)]))
            .map_err(said)?;
        self.is_trusted(definition)
    }

    pub fn begin(&self, beginning: &Beginning) -> Result<String> {
        let (flow, run) = read(beginning, RULES)?;
        let id = crate::project::review::new_id();
        let repo = beginning.repo.to_str().ok_or("the path is not UTF-8")?;
        let inputs = beginning.inputs.iter();
        let inputs = Value::Object(inputs.map(|(k, v)| (k.clone(), json::string(v))).collect());
        let roles = beginning.roles.iter().map(|(role, bound)| {
            let bound = json::object([
                ("profile", json::string(&bound.profile)),
                ("pin", json::number(bound.pin)),
            ]);
            (role.clone(), bound)
        });
        let mut context = Vec::new();
        for path in &beginning.context {
            context.push(json::string(path.to_str().ok_or("the path is not UTF-8")?));
        }
        let seen = beginning.seen.iter().map(|r| {
            json::object([
                ("head", json::string(&r.head)),
                ("changes", json::string(&r.changes)),
            ])
        });
        let seen = Value::Array(seen.collect());
        use std::os::unix::fs::DirBuilderExt;
        let dir = self.run_dir(&id);
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        self.db
            .prepare("INSERT INTO runs VALUES (?, ?, ?, ?, ?, ?, ?, ?, '', 0, ?, ?, ?, ?)")
            .and_then(|mut s| {
                s.run(&[
                    Sql::Text(&id),
                    Sql::Text(&flow),
                    Sql::Text(repo),
                    Sql::Text(&beginning.definition),
                    Sql::Text(&json::compact(&inputs)),
                    Sql::Text(&json::compact(&Value::Object(roles.collect()))),
                    Sql::Int(now_ms()),
                    Sql::Text(run.status().word()),
                    Sql::Text(&beginning.base),
                    Sql::Int(RULES.into()),
                    Sql::Text(&json::compact(&Value::Array(context))),
                    Sql::Text(&json::compact(&seen)),
                ])
            })
            .map_err(said)?;
        Ok(id)
    }

    /// Newest first.
    pub fn list(&self) -> Result<Vec<Summary>> {
        self.summaries(
            "SELECT id, flow, repo, began, status, why, inputs FROM runs ORDER BY began DESC, id DESC",
            &[],
        )
    }

    pub fn summary(&self, id: &str) -> Result<Summary> {
        self.summaries(
            "SELECT id, flow, repo, began, status, why, inputs FROM runs WHERE id = ?",
            &[Sql::Text(id)],
        )?
        .pop()
        .ok_or_else(|| format!("there is no run {id}"))
    }

    fn summaries(&self, sql: &str, params: &[Sql]) -> Result<Vec<Summary>> {
        self.rows(sql, params, |row| {
            Ok(Summary {
                id: row.text(0),
                flow: row.text(1),
                repo: row.text(2).into(),
                began: row.int(3),
                status: row.text(4),
                why: row.text(5),
                task: texts(&row.text(6))
                    .and_then(|mut inputs| inputs.remove("task"))
                    .unwrap_or_default(),
            })
        })
    }

    fn rows<T>(
        &self,
        sql: &str,
        params: &[Sql],
        take: impl Fn(&db::Statement) -> Result<T>,
    ) -> Result<Vec<T>> {
        let mut statement = self.db.prepare(sql).map_err(said)?;
        statement.bind(params).map_err(said)?;
        let mut out = Vec::new();
        while statement.step().map_err(said)? {
            out.push(take(&statement)?);
        }
        Ok(out)
    }

    /// The run as its events left it, what it began with, and how many
    /// events there are. One event that cannot be read is an error: what
    /// follows it would be guessed.
    pub fn load(&self, id: &str) -> Result<(Run, Beginning, i64)> {
        // A file from an earlier crc that was only looked at has what the
        // columns added since would say of its runs.
        let base = if self.version >= 2 { "base" } else { "''" };
        let rules = if self.version >= 4 { "rules" } else { "1" };
        let context = if self.version >= 6 { "context" } else { "'[]'" };
        let seen = if self.version >= 7 {
            "context_seen"
        } else {
            "'[]'"
        };
        let sql = format!(
            "SELECT repo, definition, inputs, roles, {base}, {rules}, {context}, {seen} \
             FROM runs WHERE id = ?"
        );
        let (beginning, rules) = self
            .rows(&sql, &[Sql::Text(id)], |row| {
                let beginning = Beginning {
                    repo: row.text(0).into(),
                    definition: row.text(1),
                    inputs: texts(&row.text(2)).ok_or("its inputs cannot be read")?,
                    roles: roles(&row.text(3)).ok_or("its roles cannot be read")?,
                    base: row.text(4),
                    context: paths(&row.text(6)).ok_or("what it reads cannot be read")?,
                    seen: revisions(&row.text(7)).ok_or("what it read cannot be read")?,
                };
                Ok((beginning, u32::try_from(row.int(5)).unwrap_or(0)))
            })?
            .pop()
            .ok_or_else(|| format!("there is no run {id}"))?;
        let (_, mut run) = read(&beginning, rules)?;
        let events = self.events(id)?;
        for (n, (_, event)) in events.iter().enumerate() {
            run.apply(event)
                .map_err(|why| format!("run {id}, event {n}: {why}"))?;
        }
        Ok((run, beginning, events.len() as i64))
    }

    /// Every event of a run, each with its time.
    pub fn events(&self, id: &str) -> Result<Vec<(i64, Event)>> {
        let rows = self.rows(
            "SELECT seq, at, event FROM events WHERE run = ? ORDER BY seq",
            &[Sql::Text(id)],
            |row| {
                let event = decode(&row.text(2))
                    .ok_or_else(|| format!("run {id}, event {} cannot be read", row.int(0)))?;
                Ok((row.int(0), row.int(1), event))
            },
        )?;
        if rows.iter().enumerate().any(|(n, row)| row.0 != n as i64) {
            return Err(format!("run {id} has lost some of its events"));
        }
        Ok(rows.into_iter().map(|(_, at, event)| (at, event)).collect())
    }

    /// Adds `event` as number `seq`, with what the run is after it. A number
    /// that is taken is an error: someone else wrote to this run.
    pub fn append(&self, id: &str, seq: i64, event: &Event, after: &RunStatus) -> Result<()> {
        self.write(|| self.add(id, seq, event, after))
    }

    fn add(&self, id: &str, seq: i64, event: &Event, after: &RunStatus) -> db::Result<()> {
        self.db
            .prepare("INSERT INTO events VALUES (?, ?, ?, ?)")?
            .run(&[
                Sql::Text(id),
                Sql::Int(seq),
                Sql::Int(now_ms()),
                Sql::Text(&encode(event)),
            ])?;
        let why = match after {
            RunStatus::Failed(why) => why.as_str(),
            _ => "",
        };
        self.db
            .prepare("UPDATE runs SET status = ?, why = ? WHERE id = ?")?
            .run(&[Sql::Text(after.word()), Sql::Text(why), Sql::Text(id)])
    }

    fn write<T>(&self, body: impl FnOnce() -> db::Result<T>) -> Result<T> {
        self.db.transaction(body).map_err(said)
    }

    /// How long runners have worked on the run in all.
    pub fn active_ms(&self, id: &str) -> Result<i64> {
        let found = self.rows(
            "SELECT active_ms FROM runs WHERE id = ?",
            &[Sql::Text(id)],
            |row| Ok(row.int(0)),
        )?;
        found
            .first()
            .copied()
            .ok_or_else(|| format!("there is no run {id}"))
    }

    pub fn set_active_ms(&self, id: &str, ms: i64) -> Result<()> {
        self.db
            .prepare("UPDATE runs SET active_ms = ? WHERE id = ?")
            .and_then(|mut s| s.run(&[Sql::Int(ms), Sql::Text(id)]))
            .map_err(said)
    }

    /// Keeps what a step runs as, for a later runner to stop.
    pub fn started(&self, id: &str, key: &Key, (pid, at): Process) -> Result<()> {
        self.db
            .prepare("INSERT OR REPLACE INTO processes VALUES (?, ?, ?, ?, ?, ?)")
            .and_then(|mut s| {
                s.run(&[
                    Sql::Text(id),
                    Sql::Text(&key.step),
                    Sql::Int(key.pass.into()),
                    Sql::Int(pid.into()),
                    Sql::Int(at.0 as i64),
                    Sql::Int(at.1 as i64),
                ])
            })
            .map_err(said)
    }

    pub fn process(&self, id: &str, key: &Key) -> Result<Option<Process>> {
        let found = self.rows(
            "SELECT pid, seconds, micros FROM processes WHERE run = ? AND step = ? AND pass = ?",
            &[
                Sql::Text(id),
                Sql::Text(&key.step),
                Sql::Int(key.pass.into()),
            ],
            |row| Ok((row.int(0) as i32, (row.int(1) as u64, row.int(2) as u64))),
        )?;
        Ok(found.first().copied())
    }

    /// Asks for `event` to happen to the run. Its number, to ask after it.
    pub fn request(&self, id: &str, event: &Event) -> Result<i64> {
        self.summary(id)?;
        self.db
            .prepare("INSERT INTO requests (run, at, event) VALUES (?, ?, ?)")
            .and_then(|mut s| {
                s.run(&[Sql::Text(id), Sql::Int(now_ms()), Sql::Text(&encode(event))])
            })
            .map_err(said)?;
        Ok(self.db.last_insert_rowid())
    }

    /// What was asked of the run and not answered yet, in order. A request
    /// that cannot be read has no event.
    pub fn requests(&self, id: &str) -> Result<Vec<(i64, Option<Event>)>> {
        self.rows(
            "SELECT id, event FROM requests WHERE run = ? AND taken = 0 ORDER BY id",
            &[Sql::Text(id)],
            |row| Ok((row.int(0), decode(&row.text(1)))),
        )
    }

    /// Adds what request `number` asked for, and answers it, in one go.
    pub fn grant(
        &self,
        number: i64,
        id: &str,
        seq: i64,
        event: &Event,
        after: &RunStatus,
    ) -> Result<()> {
        self.write(|| {
            self.add(id, seq, event, after)?;
            self.answer(number, None)
        })
    }

    pub fn refuse(&self, number: i64, why: &str) -> Result<()> {
        self.answer(number, Some(why)).map_err(said)
    }

    fn answer(&self, number: i64, refused: Option<&str>) -> db::Result<()> {
        self.db
            .prepare("UPDATE requests SET taken = 1, refused = ? WHERE id = ?")?
            .run(&[refused.map_or(Sql::Null, Sql::Text), Sql::Int(number)])
    }

    /// What became of request `number`: `None` while nobody took it.
    pub fn answered(&self, number: i64) -> Result<Option<std::result::Result<(), String>>> {
        let found = self.rows(
            "SELECT taken, refused FROM requests WHERE id = ?",
            &[Sql::Int(number)],
            |row| {
                Ok((row.int(0) != 0).then(|| match row.is_null(1) {
                    true => Ok(()),
                    false => Err(row.text(1)),
                }))
            },
        )?;
        found
            .into_iter()
            .next()
            .ok_or_else(|| "there is no such request".into())
    }
}

/// The flow a run was begun with, and the run before its first event.
fn read(beginning: &Beginning, rules: u32) -> Result<(String, Run)> {
    let flow = def::parse(&beginning.definition).map_err(|errors| {
        let lines: Vec<String> = errors.iter().map(|e| e.to_string()).collect();
        lines.join("\n")
    })?;
    let name = flow.name.clone();
    Ok((name, Run::new(flow, &beginning.inputs, rules)?))
}

fn said(e: db::Error) -> String {
    format!("the flows database: {e}")
}

fn version(db: &Db) -> db::Result<i64> {
    let mut statement = db.prepare("PRAGMA user_version")?;
    statement.bind(&[])?;
    Ok(if statement.step()? {
        statement.int(0)
    } else {
        0
    })
}

fn migrate(db: &Db) -> db::Result<()> {
    db.transaction(|| {
        // Read again under the write lock: another crc may have done it.
        let from = version(db)?.clamp(0, SCHEMA_VERSION);
        for migration in &MIGRATIONS[from as usize..] {
            db.execute(migration)?;
        }
        db.execute(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn texts(text: &str) -> Option<BTreeMap<String, String>> {
    let Value::Object(members) = json::parse(text).ok()? else {
        return None;
    };
    members
        .into_iter()
        .map(|(k, v)| Some((k, v.as_str()?.to_owned())))
        .collect()
}

fn revisions(text: &str) -> Option<Vec<Revision>> {
    let Value::Array(items) = json::parse(text).ok()? else {
        return None;
    };
    items
        .into_iter()
        .map(|v| {
            Some(Revision {
                head: v.get("head")?.as_str()?.to_owned(),
                changes: v.get("changes")?.as_str()?.to_owned(),
            })
        })
        .collect()
}

fn paths(text: &str) -> Option<Vec<PathBuf>> {
    let Value::Array(items) = json::parse(text).ok()? else {
        return None;
    };
    items
        .into_iter()
        .map(|v| Some(PathBuf::from(v.as_str()?)))
        .collect()
}

fn roles(text: &str) -> Option<BTreeMap<String, Bound>> {
    let Value::Object(members) = json::parse(text).ok()? else {
        return None;
    };
    members
        .into_iter()
        .map(|(role, v)| {
            let bound = Bound {
                profile: v.get("profile")?.as_str()?.to_owned(),
                pin: v.get("pin")?.as_u64()?,
            };
            Some((role, bound))
        })
        .collect()
}

/// Never rename a word here: the files of earlier runs have it.
pub(super) fn encode(event: &Event) -> String {
    let step = |word: &str, key: &Key| {
        vec![
            ("is".to_owned(), json::string(word)),
            ("step".to_owned(), json::string(&key.step)),
            ("pass".to_owned(), json::number(key.pass)),
        ]
    };
    let the_loop = |word: &str, id: &str| {
        vec![
            ("is".to_owned(), json::string(word)),
            ("loop".to_owned(), json::string(id)),
        ]
    };
    let why = |why: &str| ("why".to_owned(), json::string(why));
    let mut members;
    match event {
        Event::Started(key) => members = step("started", key),
        Event::Succeeded(key, output, files) => {
            members = step("succeeded", key);
            if let Some(output) = output {
                members.push(("output".to_owned(), output.clone()));
            }
            if let Some(files) = files {
                let files = json::object([
                    ("commit", json::string(&files.commit)),
                    ("tree", json::string(&files.tree)),
                    ("changed", Value::Bool(files.changed)),
                ]);
                members.push(("files".to_owned(), files));
            }
        }
        Event::Failed {
            key,
            why: text,
            again,
            spoiled,
        } => {
            members = step("failed", key);
            members.push(why(text));
            members.push(("again".to_owned(), Value::Bool(*again)));
            members.push(("spoiled".to_owned(), Value::Bool(*spoiled)));
        }
        Event::Refused(key, text) => {
            members = step("refused", key);
            members.push(why(text));
        }
        Event::Interrupted(key) => members = step("interrupted", key),
        Event::Cancelled(key) => members = step("cancelled", key),
        Event::Skipped(key) => members = step("skipped", key),
        Event::Asked(key) => members = step("asked", key),
        Event::Proposed(key, deed) => {
            members = step("proposed", key);
            members.push(("deed".to_owned(), deed.clone()));
        }
        Event::Approved(key) => members = step("approved", key),
        Event::Rejected(key, text) => {
            members = step("rejected", key);
            members.push(why(text));
        }
        Event::Retried(key) => members = step("retried", key),
        Event::LoopSkipped(id) => members = the_loop("loop-skipped", id),
        Event::Pass(id, n) => {
            members = the_loop("loop-pass", id);
            members.push(("pass".to_owned(), json::number(n)));
        }
        Event::LoopDone(id) => members = the_loop("loop-done", id),
        Event::LoopFailed(id, text) => {
            members = the_loop("loop-failed", id);
            members.push(why(text));
        }
        Event::LoopAsked(id) => members = the_loop("loop-asked", id),
        Event::LoopMore(id) => members = the_loop("loop-more", id),
        Event::LoopTaken(id) => members = the_loop("loop-taken", id),
        Event::LoopRefused(id, text) => {
            members = the_loop("loop-refused", id);
            members.push(why(text));
        }
        Event::Halted(text) => {
            members = vec![("is".to_owned(), json::string("halted")), why(text)];
        }
        Event::CancelAsked => members = vec![("is".to_owned(), json::string("cancel-asked"))],
        Event::Pushed(pushed) => {
            members = vec![
                ("is".to_owned(), json::string("pushed")),
                ("commit".to_owned(), json::string(&pushed.commit)),
                (
                    "local_branch".to_owned(),
                    json::string(&pushed.local_branch),
                ),
                ("remote".to_owned(), json::string(&pushed.remote)),
                (
                    "remote_branch".to_owned(),
                    json::string(&pushed.remote_branch),
                ),
            ];
            if let Some(url) = &pushed.url {
                members.push(("url".to_owned(), json::string(url)));
            }
        }
        Event::PrOpened(url) => {
            members = vec![
                ("is".to_owned(), json::string("pr-opened")),
                ("url".to_owned(), json::string(url)),
            ];
        }
    }
    json::compact(&Value::Object(members))
}

pub(super) fn decode(text: &str) -> Option<Event> {
    let value = json::parse(text).ok()?;
    let word = |name: &str| Some(value.get(name)?.as_str()?.to_owned());
    let pass = || u32::try_from(value.get("pass")?.as_u64()?).ok();
    let key = || {
        Some(Key {
            step: word("step")?,
            pass: pass()?,
        })
    };
    Some(match value.get("is")?.as_str()? {
        "started" => Event::Started(key()?),
        "succeeded" => {
            let files = match value.get("files") {
                Some(files) => Some(Files {
                    commit: files.get("commit")?.as_str()?.to_owned(),
                    tree: files.get("tree")?.as_str()?.to_owned(),
                    changed: files.get("changed")?.as_bool()?,
                }),
                None => None,
            };
            Event::Succeeded(key()?, value.get("output").cloned(), files)
        }
        "failed" => Event::Failed {
            key: key()?,
            why: word("why")?,
            again: value.get("again")?.as_bool()?,
            // Not there in the first version.
            spoiled: value.get("spoiled").is_none_or(|v| *v == Value::Bool(true)),
        },
        "refused" => Event::Refused(key()?, word("why")?),
        "interrupted" => Event::Interrupted(key()?),
        "cancelled" => Event::Cancelled(key()?),
        "skipped" => Event::Skipped(key()?),
        "asked" => Event::Asked(key()?),
        "proposed" => Event::Proposed(key()?, value.get("deed")?.clone()),
        "approved" => Event::Approved(key()?),
        "rejected" => Event::Rejected(key()?, word("why")?),
        "retried" => Event::Retried(key()?),
        "loop-skipped" => Event::LoopSkipped(word("loop")?),
        "loop-pass" => Event::Pass(word("loop")?, pass()?),
        "loop-done" => Event::LoopDone(word("loop")?),
        "loop-failed" => Event::LoopFailed(word("loop")?, word("why")?),
        "loop-asked" => Event::LoopAsked(word("loop")?),
        "loop-more" => Event::LoopMore(word("loop")?),
        "loop-taken" => Event::LoopTaken(word("loop")?),
        "loop-refused" => Event::LoopRefused(word("loop")?, word("why")?),
        "halted" => Event::Halted(word("why")?),
        "cancel-asked" => Event::CancelAsked,
        "pushed" => Event::Pushed(Pushed {
            commit: word("commit")?,
            local_branch: word("local_branch")?,
            remote: word("remote")?,
            remote_branch: word("remote_branch")?,
            url: match value.get("url") {
                Some(url) => Some(url.as_str()?.to_owned()),
                None => None,
            },
        }),
        "pr-opened" => Event::PrOpened(word("url")?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLOW: &str = "version = 1\nname = \"x\"\n[inputs.task]\nrequired = true\n\
        [[step]]\nid = \"a\"\nkind = \"shell\"\nrun = [\"true\"]\n";

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        let id = crate::project::review::new_id();
        Scratch(std::env::temp_dir().join(format!("crc-flows-{id}")))
    }

    fn beginning() -> Beginning {
        Beginning {
            definition: FLOW.into(),
            repo: "/somewhere".into(),
            base: "abc".into(),
            inputs: [("task".to_owned(), "say \"hi\"\n".to_owned())].into(),
            roles: [(
                "reviewer".to_owned(),
                Bound {
                    profile: "personal".into(),
                    pin: u64::MAX,
                },
            )]
            .into(),
            context: Vec::new(),
            seen: Vec::new(),
        }
    }

    fn add(store: &Store, id: &str, run: &mut Run, seq: i64, event: Event) {
        run.apply(&event).unwrap();
        store.append(id, seq, &event, &run.status()).unwrap();
    }

    #[test]
    fn a_run_reads_back_as_it_was() {
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let id = store.begin(&beginning()).unwrap();
        let (mut run, began, seq) = store.load(&id).unwrap();
        assert_eq!((began.inputs, began.roles, began.base, seq), {
            let b = beginning();
            (b.inputs, b.roles, b.base, 0)
        });
        let key = Key::new("a", 0);
        add(&store, &id, &mut run, 0, Event::Started(key.clone()));
        let failed = Event::Failed {
            key: key.clone(),
            why: "exit code 1".into(),
            again: false,
            spoiled: false,
        };
        add(&store, &id, &mut run, 1, failed);
        drop(store);
        let store = Store::open(&dir.0).unwrap();
        let (again, _, seq) = store.load(&id).unwrap();
        assert_eq!(seq, 2);
        assert_eq!(again.places(), run.places());
        let summary = store.summary(&id).unwrap();
        assert_eq!(summary.status, "failed");
        assert_eq!(summary.why, "a: exit code 1");
        assert_eq!(summary.task, "say \"hi\"\n");
        assert_eq!(store.list().unwrap(), [summary]);
    }

    /// The other repositories a run reads are kept with it, and a run from
    /// before there were any reads none.
    #[test]
    fn what_a_run_reads_besides_is_read_back() {
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let context = vec![
            PathBuf::from("/projects/api"),
            PathBuf::from("/projects/infra"),
        ];
        let seen = vec![
            Revision {
                head: "a".repeat(40),
                changes: String::new(),
            },
            Revision {
                head: String::new(),
                changes: "00ff00ff00ff00ff".into(),
            },
        ];
        let id = store
            .begin(&Beginning {
                context: context.clone(),
                seen: seen.clone(),
                ..beginning()
            })
            .unwrap();
        let (_, read, _) = store.load(&id).unwrap();
        assert_eq!(read.context, context);
        assert_eq!(read.seen, seen);
        let none = store.begin(&beginning()).unwrap();
        assert!(store.load(&none).unwrap().1.context.is_empty());
        assert!(store.load(&none).unwrap().1.seen.is_empty());
        drop(store);

        let old = scratch();
        std::fs::create_dir_all(&old.0).unwrap();
        let path = old.0.join("flows.db");
        let db = Db::open(&path).unwrap();
        for migration in &MIGRATIONS[..5] {
            db.execute(migration).unwrap();
        }
        let flow = FLOW.replace('\'', "''");
        db.execute(&format!(
            "INSERT INTO runs VALUES ('old', 'x', '/somewhere', '{flow}', '{{\"task\":\"t\"}}', '{{}}', 1,
             'succeeded', '', 0, 'abc', 1);
             PRAGMA user_version = 5"
        ))
        .unwrap();
        drop(db);
        // Looked at as it is, then taken on.
        let looked = Store::look(&old.0).unwrap().unwrap();
        assert!(looked.load("old").unwrap().1.context.is_empty());
        drop(looked);
        assert_eq!(version(&Db::open(&path).unwrap()).unwrap(), 5);
        let store = Store::open(&old.0).unwrap();
        assert!(store.load("old").unwrap().1.context.is_empty());
        assert!(store.load("old").unwrap().1.seen.is_empty());
        let id = store
            .begin(&Beginning {
                context: context.clone(),
                seen: Vec::new(),
                ..beginning()
            })
            .unwrap();
        assert_eq!(store.load(&id).unwrap().1.context, context);
    }

    #[test]
    fn two_writers_cannot_both_add_an_event() {
        let dir = scratch();
        let one = Store::open(&dir.0).unwrap();
        let two = Store::open(&dir.0).unwrap();
        let id = one.begin(&beginning()).unwrap();
        let event = Event::Started(Key::new("a", 0));
        one.append(&id, 0, &event, &RunStatus::Running).unwrap();
        assert!(two.append(&id, 0, &event, &RunStatus::Running).is_err());
        assert_eq!(two.events(&id).unwrap().len(), 1);
    }

    #[test]
    fn a_lost_or_unknown_event_is_an_error() {
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let id = store.begin(&beginning()).unwrap();
        let event = Event::Started(Key::new("a", 0));
        store.append(&id, 1, &event, &RunStatus::Running).unwrap();
        assert!(store.load(&id).is_err_and(|e| e.contains("lost")));
        store
            .db
            .execute("UPDATE events SET seq = 0, event = '{\"is\":\"new\"}'")
            .unwrap();
        assert!(store.load(&id).is_err_and(|e| e.contains("cannot be read")));
    }

    #[test]
    fn a_request_is_answered_once() {
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let id = store.begin(&beginning()).unwrap();
        assert!(store.request("../x", &Event::CancelAsked).is_err());
        let yes = store.request(&id, &Event::CancelAsked).unwrap();
        let no = store
            .request(&id, &Event::Approved(Key::new("a", 0)))
            .unwrap();
        assert_eq!(store.requests(&id).unwrap().len(), 2);
        assert_eq!(store.answered(yes).unwrap(), None);
        store
            .grant(yes, &id, 0, &Event::CancelAsked, &RunStatus::Cancelled)
            .unwrap();
        store.refuse(no, "too late").unwrap();
        assert_eq!(store.answered(yes).unwrap(), Some(Ok(())));
        assert_eq!(store.answered(no).unwrap(), Some(Err("too late".into())));
        assert!(store.requests(&id).unwrap().is_empty());
        assert_eq!(store.events(&id).unwrap().len(), 1);
    }

    #[test]
    fn a_file_of_the_first_version_still_opens() {
        let dir = scratch();
        std::fs::create_dir_all(&dir.0).unwrap();
        let db = Db::open(&dir.0.join("flows.db")).unwrap();
        db.execute(MIGRATIONS[0]).unwrap();
        db.execute(
            "INSERT INTO runs VALUES ('old', 'x', '/somewhere', 'version = 1', '{}', '{}', 1,
             'succeeded', '', 0);
             PRAGMA user_version = 1",
        )
        .unwrap();
        drop(db);
        let store = Store::open(&dir.0).unwrap();
        assert_eq!(store.summary("old").unwrap().status, "succeeded");
        let id = store.begin(&beginning()).unwrap();
        assert_eq!(store.load(&id).unwrap().1.base, "abc");
        let rules = |id: &str| {
            let sql = "SELECT rules FROM runs WHERE id = ?";
            let found = store.rows(sql, &[Sql::Text(id)], |row| Ok(row.int(0)));
            found.unwrap()[0]
        };
        assert_eq!((rules("old"), rules(&id)), (1, RULES.into()));
    }

    #[test]
    fn a_file_of_an_earlier_crc_is_read_as_it_is() {
        let dir = scratch();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("flows.db");
        let db = Db::open(&path).unwrap();
        for migration in &MIGRATIONS[..3] {
            db.execute(migration).unwrap();
        }
        let flow = FLOW.replace('\'', "''");
        db.execute(&format!(
            "INSERT INTO runs VALUES ('old', 'x', '/somewhere', '{flow}', '{{\"task\":\"t\"}}', '{{}}', 1,
             'succeeded', '', 0, 'abc');
             PRAGMA user_version = 3"
        ))
        .unwrap();
        drop(db);
        let store = Store::look(&dir.0).unwrap().unwrap();
        let (_, beginning, events) = store.load("old").unwrap();
        assert_eq!((beginning.base.as_str(), events), ("abc", 0));
        drop(store);
        let db = Db::open(&path).unwrap();
        assert_eq!(version(&db).unwrap(), 3);
    }

    /// The last pass of a loop ran whole once, which no run does now.
    #[test]
    fn a_run_is_read_by_the_rules_it_was_begun_under() {
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let flow = "version = 1\nname = \"x\"\n[[loop]]\nid = \"l\"\nmax = 1\n\
                    until = \"steps.a.status == 'succeeded'\"\n\
                    [[loop.step]]\nid = \"a\"\nkind = \"shell\"\nrun = [\"false\"]\n\
                    on_failure = \"continue\"\n\
                    [[loop.step]]\nid = \"b\"\nkind = \"shell\"\nneeds = [\"a\"]\nrun = [\"true\"]\n";
        let beginning = Beginning {
            definition: flow.into(),
            inputs: BTreeMap::new(),
            ..beginning()
        };
        let id = store.begin(&beginning).unwrap();
        let (a, b) = (Key::new("a", 1), Key::new("b", 1));
        let events = [
            Event::Pass("l".into(), 1),
            Event::Started(a.clone()),
            Event::Failed {
                key: a,
                why: "exit code 1".into(),
                again: false,
                spoiled: false,
            },
            Event::Started(b.clone()),
            Event::Succeeded(b, None, None),
            Event::LoopFailed("l".into(), "exhausted".into()),
        ];
        for (seq, event) in events.iter().enumerate() {
            store
                .append(&id, seq as i64, event, &RunStatus::Running)
                .unwrap();
        }
        assert!(store.load(&id).is_err_and(|why| why.contains("event 3")));
        store.db.execute("UPDATE runs SET rules = 1").unwrap();
        let (run, ..) = store.load(&id).unwrap();
        assert!(matches!(run.status(), RunStatus::Failed(_)));
        store.db.execute("UPDATE runs SET rules = 99").unwrap();
        assert!(store.load(&id).is_err_and(|why| why.contains("rules")));
    }

    /// A file from before there were pushes is taken on as it is, and a push
    /// is read back with its run.
    #[test]
    fn a_push_is_read_back_from_a_file_of_the_version_before() {
        let dir = scratch();
        std::fs::create_dir_all(&dir.0).unwrap();
        let db = Db::open(&dir.0.join("flows.db")).unwrap();
        for migration in &MIGRATIONS[..4] {
            db.execute(migration).unwrap();
        }
        db.execute("PRAGMA user_version = 4").unwrap();
        drop(db);
        let store = Store::open(&dir.0).unwrap();
        assert_eq!(version(&store.db).unwrap(), SCHEMA_VERSION);
        let flow = "version = 1\nname = \"x\"\n\
                    [[step]]\nid = \"m\"\nkind = \"shell\"\nworktree = \"w\"\nrun = [\"true\"]\n\
                    [[step]]\nid = \"c\"\nkind = \"git\"\ndo = \"commit\"\nneeds = [\"m\"]\n\
                    worktree = \"w\"\nmessage = \"Plant the seeds\"\n";
        let id = store
            .begin(&Beginning {
                definition: flow.into(),
                inputs: BTreeMap::new(),
                ..beginning()
            })
            .unwrap();
        let (mut run, ..) = store.load(&id).unwrap();
        let (made, key) = (Key::new("m", 0), Key::new("c", 0));
        let files = Files {
            commit: "t".into(),
            tree: "t".into(),
            changed: true,
        };
        let deed = super::super::deed::Deed::Commit {
            tree: "t".into(),
            base: "abc".into(),
            branch: "flow/plant-the-seeds-0a1b2c".into(),
            message: "Plant the seeds".into(),
            files: vec!["M a".into()],
            total: 1,
            warnings: Vec::new(),
        };
        let output = json::object([
            ("commit", json::string("c1")),
            ("branch", json::string("flow/plant-the-seeds-0a1b2c")),
        ]);
        let pushed = Pushed {
            commit: "c1".into(),
            local_branch: "flow/plant-the-seeds-0a1b2c".into(),
            remote: "origin".into(),
            remote_branch: "flow/plant-the-seeds-0a1b2c".into(),
            url: None,
        };
        for (seq, event) in [
            Event::Started(made.clone()),
            Event::Succeeded(made, None, Some(files)),
            Event::Proposed(key.clone(), deed.write()),
            Event::Approved(key.clone()),
            Event::Started(key.clone()),
            Event::Succeeded(key, Some(output), None),
            Event::Pushed(pushed.clone()),
            Event::PrOpened("https://github.com/sample/garden/pull/1".into()),
        ]
        .into_iter()
        .enumerate()
        {
            add(&store, &id, &mut run, seq as i64, event);
        }
        drop(store);
        let (again, ..) = Store::open(&dir.0).unwrap().load(&id).unwrap();
        assert_eq!(again.pushed(), Some(&pushed));
        assert_eq!(
            again.pull_request(),
            Some("https://github.com/sample/garden/pull/1")
        );
    }

    #[test]
    fn a_newer_file_is_left_alone() {
        let dir = scratch();
        drop(Store::open(&dir.0).unwrap());
        let db = Db::open(&dir.0.join("flows.db")).unwrap();
        db.execute("PRAGMA user_version = 99").unwrap();
        assert!(Store::open(&dir.0).is_err_and(|e| e.contains("newer")));
    }

    #[test]
    fn only_the_user_can_read_it() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch();
        let store = Store::open(&dir.0).unwrap();
        let id = store.begin(&beginning()).unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&dir.0), 0o700);
        assert_eq!(mode(&dir.0.join("flows.db")), 0o600);
        assert_eq!(mode(&store.run_dir(&id)), 0o700);
    }

    #[test]
    fn every_event_is_written_and_read() {
        let key = || Key::new("a", 3);
        for event in [
            Event::Started(key()),
            Event::Succeeded(key(), None, None),
            Event::Succeeded(key(), Some(Value::Null), None),
            Event::Succeeded(
                key(),
                Some(json::parse("{\"a\":[1,\"\u{e9}\"]}").unwrap()),
                Some(Files {
                    commit: "c".into(),
                    tree: "t".into(),
                    changed: true,
                }),
            ),
            Event::Failed {
                key: key(),
                why: "no".into(),
                again: true,
                spoiled: true,
            },
            Event::Refused(key(), "no".into()),
            Event::Interrupted(key()),
            Event::Cancelled(key()),
            Event::Skipped(key()),
            Event::Asked(key()),
            Event::Proposed(key(), json::parse("{\"do\":\"push\"}").unwrap()),
            Event::Approved(key()),
            Event::Rejected(key(), "no".into()),
            Event::Retried(key()),
            Event::LoopSkipped("l".into()),
            Event::Pass("l".into(), 2),
            Event::LoopDone("l".into()),
            Event::LoopFailed("l".into(), "no".into()),
            Event::LoopAsked("l".into()),
            Event::LoopMore("l".into()),
            Event::LoopTaken("l".into()),
            Event::LoopRefused("l".into(), "no".into()),
            Event::Halted("no".into()),
            Event::CancelAsked,
            Event::Pushed(Pushed {
                commit: "c".into(),
                local_branch: "flow/plant-the-seeds-0a1b2c".into(),
                remote: "origin".into(),
                remote_branch: "flow/plant-the-seeds-0a1b2c".into(),
                url: None,
            }),
            Event::Pushed(Pushed {
                commit: "c".into(),
                local_branch: "flow/a-0a1b2c".into(),
                remote: "origin".into(),
                remote_branch: "flow/a-0a1b2c-2".into(),
                url: Some("https://github.com/sample/garden/tree/flow/a-0a1b2c-2".into()),
            }),
            Event::PrOpened("https://github.com/sample/garden/pull/1".into()),
        ] {
            assert_eq!(decode(&encode(&event)), Some(event));
        }
    }
}
