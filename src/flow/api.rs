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
use super::store::{self, Beginning, Bound, Store};
use super::{redact, runner};
use crate::json::Value;
use crate::project::snapshot::{self, Repo};
use crate::project::worktree;
use crate::provider::profile::{self, Profile};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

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
