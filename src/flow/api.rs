//! What can be done with flows, for whoever asks: the command line, and the
//! window.
//!
//! Nothing here prints, and nothing here changes a run: that is asked of its
//! runner. What a person decides is for a person's own hand to call. An agent
//! is never given a way to it.

use super::acts::{self, Act};
use super::def::{self, Agent, Flow, Step, Work};
use super::remove::{self, Kept};
use super::state::{Event, Key, Run, RunStatus, Status};
use super::store::{self, Beginning, Bound, Store, Summary};
use super::{redact, runner};
use crate::json::Value;
use crate::project::snapshot::{self, Repo};
use crate::project::worktree;
use crate::provider::profile::{self, Profile};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long a runner has to answer a request.
const ANSWER: Duration = Duration::from_secs(15);

/// After how long without a runner there will be no answer.
const GONE: Duration = Duration::from_secs(3);

/// Why something was not done. What can be done about it is said by whoever
/// asked, in their own terms.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// The person has not agreed to this flow as it is now.
    NotAgreed,
    /// Nobody was named for this role.
    Unbound(String),
    /// It was asked for, and may still happen.
    NoAnswer,
    Said(String),
}

impl From<String> for Error {
    fn from(why: String) -> Error {
        Error::Said(why)
    }
}

impl From<&str> for Error {
    fn from(why: &str) -> Error {
        Error::Said(why.to_owned())
    }
}

pub fn open() -> Result<Store, String> {
    Store::open(&store::default_dir().ok_or("there is no home folder")?)
}

/// A flow as its file had it when it was read. What is shown, agreed to and
/// begun is this, whatever becomes of the file.
pub struct Definition {
    pub text: String,
    pub flow: Flow,
    /// Whether the person wrote it for themselves, so there is nothing to
    /// show them. Any other came with a repository or from elsewhere.
    pub own: bool,
}

/// The flow in `file`, or everything wrong with it.
pub fn read(file: &Path) -> Result<Definition, String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    match def::parse(&text) {
        Ok(flow) => Ok(Definition {
            text,
            flow,
            own: is_own(file),
        }),
        Err(errors) => {
            let lines: Vec<String> = errors
                .iter()
                .map(|e| format!("{}:{}: {}", file.display(), e.line, e.message))
                .collect();
            Err(lines.join("\n"))
        }
    }
}

fn is_own(file: &Path) -> bool {
    let own = profile::path().and_then(|p| Some(p.parent()?.join("flows")));
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    match (real(file), own.and_then(|own| real(&own))) {
        (Some(file), Some(own)) => file.starts_with(own),
        _ => false,
    }
}

/// Whether the flow may run: the person's own, or one they agreed to.
pub fn is_agreed(store: &Store, definition: &Definition) -> Result<bool, String> {
    Ok(definition.own || store.is_trusted(&definition.text)?)
}

/// Begins a run and starts its runner. Its id.
pub fn start(
    store: &Store,
    definition: &Definition,
    repo: &Path,
    inputs: BTreeMap<String, String>,
    roles: &BTreeMap<String, String>,
) -> Result<Started, Error> {
    if !is_agreed(store, definition)? {
        return Err(Error::NotAgreed);
    }
    // What a run is given is kept with it, and goes into prompts.
    for (name, value) in &inputs {
        if redact::has_credential(value) {
            return Err(Error::Said(format!(
                "{name} seems to hold a credential, and a run is kept on disk; leave it out"
            )));
        }
    }
    let repo = std::fs::canonicalize(repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let repo = snapshot::top(&repo).unwrap_or(repo);
    let roles = bind(&definition.flow, roles, &repo)?;
    let base = Repo::at(&repo)?.commit_at(&repo, "HEAD")?;
    let without_changes = worktree::is_dirty(&repo)?;
    let id = store.begin(&Beginning {
        definition: definition.text.clone(),
        repo,
        base,
        inputs,
        roles,
    })?;
    runner::launch(store, &id)?;
    Ok(Started {
        id,
        without_changes,
    })
}

pub struct Started {
    pub id: String,
    /// Whether the checkout has changes the run goes without, as they are in
    /// no commit yet.
    pub without_changes: bool,
}

/// The account for each role of `flow`, which the person named one by one:
/// there is no usual one to fall back on.
fn bind(
    flow: &Flow,
    given: &BTreeMap<String, String>,
    repo: &Path,
) -> Result<BTreeMap<String, Bound>, Error> {
    let agents: Vec<(&Step, &Agent)> = flow
        .nodes
        .iter()
        .flat_map(|n| n.steps())
        .filter_map(|step| match &step.work {
            Work::Agent(agent) => Some((step, agent)),
            _ => None,
        })
        .collect();
    if let Some(role) = given
        .keys()
        .find(|role| !agents.iter().any(|(_, a)| a.role == **role))
    {
        return Err(Error::Said(format!(
            "{} has no role called {role}",
            flow.name
        )));
    }
    if agents.is_empty() {
        return Ok(BTreeMap::new());
    }
    let path = profile::path().ok_or("there is no home folder")?;
    let profiles = profile::load(&path).map_err(|e| e.join("\n"))?;
    let of = |role: &str| -> Result<&Profile, Error> {
        let id = given
            .get(role)
            .ok_or_else(|| Error::Unbound(role.to_owned()))?;
        profiles
            .iter()
            .find(|p| p.id == *id)
            .ok_or_else(|| Error::Said(format!("{} has no profile {id}", path.display())))
    };
    let mut bound = BTreeMap::new();
    for (step, agent) in &agents {
        let profile = of(&agent.role)?;
        if !profile.allows(repo) {
            return Err(Error::Said(format!(
                "the profile {} may not work on {}",
                profile.id,
                repo.display()
            )));
        }
        if let Some(other) = &agent.different_provider_from
            && let Some((_, theirs)) = agents.iter().find(|(s, _)| s.id == *other)
            && of(&theirs.role)?.provider == profile.provider
        {
            return Err(Error::Said(format!(
                "{} and {other} are to have different providers, and both have {}",
                step.id,
                profile.provider.name()
            )));
        }
        bound.insert(
            agent.role.clone(),
            Bound {
                profile: profile.id.clone(),
                pin: profile.pin(),
            },
        );
    }
    Ok(bound)
}

/// A run as it stands now.
pub struct Seen {
    pub run: Run,
    pub beginning: Beginning,
    /// Whether a runner works on it.
    pub active: bool,
}

impl Seen {
    /// Whether it was under way and its runner is gone.
    pub fn is_cut_off(&self) -> bool {
        !self.active && self.run.status() == RunStatus::Running
    }
}

/// Where a run is in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    /// Only a person moves it on.
    Yours,
    Running,
    Ended,
}

/// How a run stands, to whoever looks at the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Waiting,
    /// It was cut off in a step, and its next runner left it to a person.
    Paused,
    /// It was under way and its runner is gone.
    CutOff,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

impl Standing {
    pub fn word(self) -> &'static str {
        match self {
            Standing::Waiting => "waiting",
            Standing::Paused => "paused",
            Standing::CutOff => "cut off",
            Standing::Running => "running",
            Standing::Succeeded => "succeeded",
            Standing::Failed => "failed",
            Standing::Cancelled => "cancelled",
        }
    }

    pub fn group(self) -> Group {
        match self {
            Standing::Waiting | Standing::Paused | Standing::CutOff => Group::Yours,
            Standing::Running => Group::Running,
            Standing::Succeeded | Standing::Failed | Standing::Cancelled => Group::Ended,
        }
    }
}

/// A run in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: String,
    /// What it was asked to do, whole. Empty when it has no task.
    pub task: String,
    /// What it goes by in one line: the task's first, else the flow's name.
    pub title: String,
    pub flow: String,
    pub repo: PathBuf,
    /// The repository's name.
    pub place: String,
    pub standing: Standing,
    /// Why it failed, when it did.
    pub why: String,
    /// Milliseconds since 1970.
    pub began: i64,
}

/// The runs in `dir`, as the list has them: the ones waiting for a person,
/// the running ones, then the rest, the newest first in each. It makes and
/// changes nothing, so a folder that is not there has no runs.
pub fn rows(dir: &Path) -> Result<Vec<Row>, String> {
    let Some(store) = Store::look(dir)? else {
        return Ok(Vec::new());
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let mut rows = Vec::new();
    for mut run in store.list()? {
        let mut active = run.status == "running" && runner::is_active(&store, &run.id);
        if run.status == "running" && !active {
            // It can have ended since the list was read, and one just begun
            // has no runner for a moment.
            match store.summary(&run.id) {
                Ok(again) => run = again,
                // Removed since.
                Err(_) => continue,
            }
            active = now - run.began < GONE.as_millis() as i64;
        }
        rows.push(row(run, active)?);
    }
    // The order within each stays.
    rows.sort_by_key(|row| row.standing.group() as u8);
    Ok(rows)
}

fn row(run: Summary, active: bool) -> Result<Row, String> {
    let standing = match run.status.as_str() {
        "waiting" => Standing::Waiting,
        "paused" => Standing::Paused,
        "running" if active => Standing::Running,
        "running" => Standing::CutOff,
        "succeeded" => Standing::Succeeded,
        "failed" => Standing::Failed,
        "cancelled" => Standing::Cancelled,
        other => return Err(format!("the run {} is {other:?}, which is nothing", run.id)),
    };
    let first = run.task.lines().map(str::trim).find(|l| !l.is_empty());
    Ok(Row {
        title: first.unwrap_or(&run.flow).to_owned(),
        place: run.repo.file_name().map_or_else(
            || run.repo.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        ),
        id: run.id,
        task: run.task,
        flow: run.flow,
        repo: run.repo,
        standing,
        why: run.why,
        began: run.began,
    })
}

pub fn load(store: &Store, id: &str) -> Result<Seen, String> {
    let (run, beginning, _) = store.load(id)?;
    Ok(Seen {
        run,
        beginning,
        active: runner::is_active(store, id),
    })
}

/// What the command `key` printed at each attempt, `None` where it is not
/// kept.
pub fn printed(store: &Store, id: &str, key: &Key) -> Result<Vec<Option<String>>, String> {
    let kept = |n| std::fs::read_to_string(runner::log_path(store, id, key, n)).ok();
    Ok((1..=attempts(store, id, key)?).map(kept).collect())
}

/// What the agent `key` said it did at each attempt, `None` where it is not
/// kept. It grows while the agent works.
pub fn acts(store: &Store, id: &str, key: &Key) -> Result<Vec<Option<Vec<Act>>>, String> {
    let kept = |n| acts::read(&runner::acts_path(store, id, key, n));
    Ok((1..=attempts(store, id, key)?).map(kept).collect())
}

fn attempts(store: &Store, id: &str, key: &Key) -> Result<u32, String> {
    let (run, _, _) = store.load(id)?;
    let place = run.places().get(key);
    place
        .map(|place| place.attempts)
        .ok_or_else(|| format!("there is no step {key} in it"))
}

/// The parts of an answer that a person looks for first: what is said in
/// short, and what was found where.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Review {
    pub verdict: Option<String>,
    pub summary: String,
    pub findings: Vec<Found>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Found {
    pub severity: String,
    pub file: String,
    pub line: u64,
    pub problem: String,
}

/// `output` as the shapes `review` and `findings` have it. `None` for any
/// other answer.
pub fn review(output: &Value) -> Option<Review> {
    let text = |value: &Value, name: &str| Some(value.get(name)?.as_str()?.to_owned());
    let found = |value: &Value| {
        Some(Found {
            severity: text(value, "severity")?,
            file: text(value, "file")?,
            // A model can say any number.
            line: value.get("line")?.as_u64().unwrap_or(0),
            problem: text(value, "problem")?,
        })
    };
    let findings = output.get("findings")?.as_array()?;
    Some(Review {
        verdict: text(output, "verdict"),
        summary: text(output, "summary")?,
        findings: findings.iter().map(found).collect::<Option<_>>()?,
    })
}

pub fn approve(store: &Store, id: &str, key: Key) -> Result<(), Error> {
    ask(store, id, &[Event::Approved(key)])
}

pub fn reject(store: &Store, id: &str, key: Key, why: &str) -> Result<(), Error> {
    let why = redact::clean(why, &[]);
    ask(store, id, &[Event::Rejected(key, why)])
}

/// Allows the loop `id` of a run one more pass than it has had, and the agent
/// runs that takes.
pub fn one_more(store: &Store, run: &str, id: &str) -> Result<(), Error> {
    ask(store, run, &[Event::LoopMore(id.to_owned())])
}

/// Takes what the loop `id` came to as if its end had been reached. What
/// follows it still has to pass.
pub fn take(store: &Store, run: &str, id: &str) -> Result<(), Error> {
    ask(store, run, &[Event::LoopTaken(id.to_owned())])
}

/// Ends a run at the loop `id`, which is out of passes.
pub fn give_up(store: &Store, run: &str, id: &str, why: &str) -> Result<(), Error> {
    let why = redact::clean(why, &[]);
    ask(store, run, &[Event::LoopRefused(id.to_owned(), why)])
}

pub fn cancel(store: &Store, id: &str) -> Result<(), Error> {
    ask(store, id, &[Event::CancelAsked])
}

/// Has a step that failed or was cut off tried once more.
pub fn retry(store: &Store, id: &str, key: Key) -> Result<(), Error> {
    ask(store, id, &[Event::Retried(key)])
}

/// Goes on with a run that was cut off, and tries again what it was cut off
/// in. A step that failed is only tried again by name.
pub fn resume(store: &Store, id: &str) -> Result<(), Error> {
    let Seen { run, active, .. } = load(store, id)?;
    let cut: Vec<Event> = run
        .places()
        .iter()
        .filter(|(key, place)| match place.status {
            Status::Interrupted => true,
            // The next runner finds it interrupted.
            Status::Running => !active && !run.step(key).is_some_and(|s| s.retry_interrupted),
            _ => false,
        })
        .map(|(key, _)| Event::Retried(key.clone()))
        .collect();
    ask(store, id, &cut)
}

/// Removes a run that is over. The folders that were left, as Git knows no
/// worktree there.
pub fn remove(store: &Store, id: &str, discard: bool) -> Result<Vec<PathBuf>, Kept> {
    remove::remove(store, id, discard)
}

/// Has the run's runner do `events`, starting one if there is none, and
/// waits for what it says.
fn ask(store: &Store, id: &str, events: &[Event]) -> Result<(), Error> {
    store.summary(id)?;
    let mut numbers = Vec::new();
    for event in events {
        numbers.push(store.request(id, event)?);
    }
    runner::launch(store, id)?;
    let until = Instant::now() + ANSWER;
    let mut seen = Instant::now();
    for number in numbers {
        loop {
            if let Some(answer) = store.answered(number)? {
                answer?;
                break;
            }
            let now = Instant::now();
            if runner::is_active(store, id) {
                seen = now;
            }
            if now > until || now > seen + GONE {
                return Err(Error::NoAnswer);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch() -> Scratch {
        let id = crate::project::review::new_id();
        Scratch(std::env::temp_dir().join(format!("crc-flow-rows-{id}")))
    }

    /// A run with `task`, made to have begun `ago` seconds ago with `status`.
    fn seed(dir: &Path, task: Option<&str>, status: &str, ago: i64) -> String {
        let store = Store::open(dir).unwrap();
        let id = store
            .begin(&Beginning {
                definition: "version = 1\nname = \"tidy\"\n[inputs.task]\ndefault = \"\"\n\
                    [[step]]\nid = \"a\"\nkind = \"shell\"\nrun = [\"true\"]\n"
                    .into(),
                repo: "/somewhere/garden".into(),
                base: "abc".into(),
                inputs: task
                    .map(|t| ("task".to_owned(), t.to_owned()))
                    .into_iter()
                    .collect(),
                roles: BTreeMap::new(),
            })
            .unwrap();
        let db = crate::index::db::Db::open(&dir.join("flows.db")).unwrap();
        db.execute(&format!(
            "UPDATE runs SET status = '{status}', began = began - {} WHERE id = '{id}'",
            ago * 1000
        ))
        .unwrap();
        id
    }

    fn stand(dir: &Path) -> Vec<(String, Standing)> {
        let rows = rows(dir).unwrap();
        rows.into_iter().map(|r| (r.title, r.standing)).collect()
    }

    #[test]
    fn looking_where_there_are_no_runs_makes_nothing() {
        let dir = scratch();
        assert_eq!(rows(&dir.0), Ok(Vec::new()));
        assert!(!dir.0.exists());
        std::fs::create_dir(&dir.0).unwrap();
        assert_eq!(rows(&dir.0), Ok(Vec::new()));
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
        // A file made a moment ago, with no tables in it yet.
        std::fs::write(dir.0.join("flows.db"), "").unwrap();
        assert_eq!(rows(&dir.0), Ok(Vec::new()));
        assert_eq!(std::fs::read(dir.0.join("flows.db")).unwrap(), b"");
    }

    #[test]
    fn what_waits_for_a_person_is_first_and_the_newest_in_each_group() {
        let dir = scratch();
        for (task, status, ago) in [
            ("old failure", "failed", 500),
            ("waits", "waiting", 400),
            ("done", "succeeded", 300),
            ("stopped", "cancelled", 200),
            ("stuck", "paused", 100),
        ] {
            seed(&dir.0, Some(task), status, ago);
        }
        assert_eq!(
            stand(&dir.0),
            [
                ("stuck".into(), Standing::Paused),
                ("waits".into(), Standing::Waiting),
                ("stopped".into(), Standing::Cancelled),
                ("done".into(), Standing::Succeeded),
                ("old failure".into(), Standing::Failed),
            ]
        );
    }

    #[test]
    fn a_run_whose_runner_is_gone_is_cut_off() {
        let dir = scratch();
        let id = seed(&dir.0, Some("x"), "running", 60);
        assert_eq!(stand(&dir.0), [("x".into(), Standing::CutOff)]);
        let lock = dir.0.join("runs").join(&id).join("runner.lock");
        let held = crate::platform::lock(&lock).unwrap();
        assert_eq!(stand(&dir.0), [("x".into(), Standing::Running)]);
        drop(held);
        assert_eq!(stand(&dir.0), [("x".into(), Standing::CutOff)]);
    }

    #[test]
    fn runs_are_read_with_the_files_beside_the_database_gone() {
        let dir = scratch();
        seed(&dir.0, Some("x"), "waiting", 10);
        // As another SQLite leaves it when its last connection closes.
        let path = dir.0.join("flows.db");
        let db = crate::index::db::Db::open(&path).unwrap();
        db.execute("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        drop(db);
        for beside in ["flows.db-wal", "flows.db-shm"] {
            let _ = std::fs::remove_file(dir.0.join(beside));
        }
        assert_eq!(stand(&dir.0), [("x".into(), Standing::Waiting)]);
        assert!(Store::look(&dir.0).unwrap().unwrap().forget("x").is_err());
    }

    #[test]
    fn a_run_just_begun_is_given_a_moment_for_its_runner() {
        let dir = scratch();
        seed(&dir.0, Some("x"), "running", 0);
        assert_eq!(stand(&dir.0), [("x".into(), Standing::Running)]);
    }

    #[test]
    fn a_run_goes_by_the_first_line_of_its_task_or_by_its_flow() {
        let dir = scratch();
        seed(
            &dir.0,
            Some("\n  Regar as plantas \u{1f331}\nand more"),
            "waiting",
            10,
        );
        seed(&dir.0, Some(" \n"), "waiting", 20);
        seed(&dir.0, None, "waiting", 30);
        let rows = rows(&dir.0).unwrap();
        let titles: Vec<&str> = rows.iter().map(|r| r.title.as_str()).collect();
        assert_eq!(titles, ["Regar as plantas \u{1f331}", "tidy", "tidy"]);
        assert!(rows[0].task.ends_with("\nand more"));
        assert_eq!(rows[0].place, "garden");
    }

    #[test]
    fn a_file_that_cannot_be_read_says_why_and_stays() {
        let dir = scratch();
        std::fs::create_dir(&dir.0).unwrap();
        let path = dir.0.join("flows.db");
        std::fs::write(&path, "this is not a database, whatever its name").unwrap();
        let why = rows(&dir.0).unwrap_err();
        assert!(why.contains("not a database"), "{why}");
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("this"));
        std::fs::remove_file(&path).unwrap();
        seed(&dir.0, None, "waiting", 0);
        let db = crate::index::db::Db::open(&path).unwrap();
        db.execute("PRAGMA user_version = 99").unwrap();
        let why = rows(&dir.0).unwrap_err();
        assert!(why.contains("newer crc"), "{why}");
    }
}
