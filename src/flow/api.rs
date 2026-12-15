//! What can be done with flows, for whoever asks: the command line, and the
//! window.
//!
//! Nothing here prints, and nothing here changes a run: that is asked of its
//! runner. What a person decides is for a person's own hand to call. An agent
//! is never given a way to it.

use super::acts::{self, Act};
use super::builtin::Builtin;
use super::deed::Deed;
use super::def::{self, Agent, Flow, Step, Work};
use super::remove::{self, Kept};
use super::state::{Event, Key, Pushed, Run, RunStatus, Status};
use super::store::{self, Beginning, Bound, Revision, Store, Summary};
use super::{redact, runner, sandbox};
use crate::json::Value;
use crate::project::snapshot::{self, Repo};
use crate::project::worktree;
use crate::provider::Access;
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
/// begun is this, whatever becomes of the file. It is only made by
/// [`read`] and [`Definition::builtin`], and never changed after, so what
/// it says of whose it is holds for its text.
pub struct Definition {
    text: String,
    flow: Flow,
    /// Whether the person wrote it for themselves, or it came with crc, so
    /// there is nothing to show them. Any other came with a repository or
    /// from elsewhere.
    own: bool,
}

impl Definition {
    /// A flow crc comes with, which is the person's own.
    pub fn builtin(builtin: Builtin, check: bool) -> Definition {
        Definition {
            text: builtin.text(check),
            flow: builtin.flow(check),
            own: true,
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn flow(&self) -> &Flow {
        &self.flow
    }

    pub fn is_own(&self) -> bool {
        self.own
    }
}

/// The roles of `definition` a person names an account for, each once, in
/// the order of the file.
pub fn roles_of(definition: &Definition) -> Vec<String> {
    let mut roles: Vec<String> = Vec::new();
    for step in definition.flow.nodes.iter().flat_map(|n| n.steps()) {
        if let Work::Agent(agent) = &step.work
            && !roles.contains(&agent.role)
        {
            roles.push(agent.role.clone());
        }
    }
    roles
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

/// Begins a run and starts its runner. Its id. Its agents may read the
/// folders of `context` too, the other repositories of a project, and
/// change none of them.
pub fn start(
    store: &Store,
    definition: &Definition,
    repo: &Path,
    context: &[PathBuf],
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
    // A flow that only reads works on any folder, as it is, Git or not.
    let (repo, folder) = match snapshot::top(&repo) {
        Ok(top) => (top, false),
        Err(why) if Repo::at(&repo).is_ok() => return Err(Error::Said(why)),
        Err(_) => (repo, true),
    };
    if !folder {
        no_credentials(&repo)?;
    }
    let context = context_of(&repo, folder, context)?;
    let roles = bind(&definition.flow, roles, &repo, &context)?;
    if folder && needs_repo(&definition.flow) {
        return Err(Error::Said(format!(
            "{} needs a Git repository",
            definition.flow.name
        )));
    }
    if folder && !repo.is_dir() {
        return Err(Error::Said(format!("{} is not a folder", repo.display())));
    }
    let seen = context
        .iter()
        .map(|folder| Revision::of(folder))
        .collect::<Result<Vec<_>, _>>()?;
    let (base, without_changes) = if folder {
        (String::new(), false)
    } else {
        let base = Repo::at(&repo)?.commit_at(&repo, "HEAD")?;
        (base, worktree::is_dirty(&repo)?)
    };
    let id = store.begin(&Beginning {
        definition: definition.text.clone(),
        repo,
        base,
        inputs,
        roles,
        context,
        seen,
    })?;
    runner::launch(store, &id)?;
    Ok(Started {
        id,
        without_changes,
    })
}

/// Begins a run of a flow crc comes with: `task` is what to do, `check` a
/// command line that has to pass on the files before they are committed.
/// Without one the commit has nothing to verify it.
pub fn start_builtin(
    store: &Store,
    builtin: Builtin,
    repo: &Path,
    context: &[PathBuf],
    task: &str,
    check: Option<String>,
    roles: &BTreeMap<String, String>,
) -> Result<Started, Error> {
    let task = task.trim();
    if task.is_empty() {
        return Err(Error::Said("say what it is to do".into()));
    }
    let check = check.filter(|c| !c.trim().is_empty());
    if check.is_some() && !builtin.checks() {
        return Err(Error::Said(format!(
            "{} runs no check; leave it out",
            builtin.name()
        )));
    }
    let definition = builtin.definition(check.is_some());
    let mut inputs = BTreeMap::from([("task".to_owned(), task.to_owned())]);
    if let Some(check) = check {
        inputs.insert("check".to_owned(), check);
    }
    start(store, &definition, repo, context, inputs, roles)
}

/// That the Git settings of the repository at `top` hold no credential: an
/// agent reads them, as Git in its worktree does, and has HTTPS.
fn no_credentials(top: &Path) -> Result<(), Error> {
    match sandbox::git_credentials(top) {
        Some(file) => Err(Error::Said(format!(
            "{} holds a credential, which an agent working with {} could read; \
             keep it in a credential helper instead",
            file.display(),
            top.display()
        ))),
        None => Ok(()),
    }
}

/// The real paths of the folders a run on `repo` reads besides, each once:
/// the top folders of Git repositories that are neither `repo`, nor in it,
/// nor around it. A run on a `folder` that is no repository reads all of it
/// already. Only repositories: an account allowed a folder of many would
/// otherwise read any folder in it, private papers too, by name.
fn context_of(repo: &Path, folder: bool, given: &[PathBuf]) -> Result<Vec<PathBuf>, Error> {
    if folder && !given.is_empty() {
        return Err(Error::Said(format!(
            "a run on {} reads all of it already; name no other folder",
            repo.display()
        )));
    }
    let mut context: Vec<PathBuf> = Vec::new();
    for path in given {
        let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !real.is_dir() {
            return Err(Error::Said(format!("{} is not a folder", path.display())));
        }
        if !runner::is_repo_top(&real) {
            return Err(Error::Said(format!(
                "{} is not the top folder of a Git repository",
                path.display()
            )));
        }
        no_credentials(&real)?;
        if real.starts_with(repo) || repo.starts_with(&real) {
            return Err(Error::Said(format!(
                "{} is in or around {}, which the run changes",
                path.display(),
                repo.display()
            )));
        }
        if !context.contains(&real) {
            context.push(real);
        }
    }
    Ok(context)
}

/// Whether `flow` has to work on a Git repository: a step in a worktree,
/// one that changes files or runs a command, or Git's own. Any other only
/// reads, and can be given any folder.
pub fn needs_repo(flow: &Flow) -> bool {
    let mut steps = flow.nodes.iter().flat_map(|n| n.steps());
    steps.any(|step| {
        step.tree().is_some()
            || match &step.work {
                Work::Agent(agent) => agent.access == Access::Write,
                Work::Shell(_) | Work::Git(_) => true,
                Work::Human { .. } => false,
            }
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
    context: &[PathBuf],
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
        profile.agrees().map_err(Error::Said)?;
        if !profile.allows(repo) {
            return Err(Error::Said(format!(
                "the profile {} may not work on {}",
                profile.id,
                repo.display()
            )));
        }
        if let Some(folder) = context.iter().find(|f| !profile.allows(f)) {
            return Err(Error::Said(format!(
                "the profile {} may not read {}",
                profile.id,
                folder.display()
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

/// Stops what runners that were killed left running in the runs in `dir`,
/// for a launch: a run is left alone while its runner is there. It changes
/// no run, so a step stopped here is still cut off when a person looks.
pub fn stop_strays(dir: &Path) -> Result<(), String> {
    let Some(store) = Store::look(dir)? else {
        return Ok(());
    };
    let mut failed = Ok(());
    for run in store.list()? {
        if run.status == "running" && !runner::is_active(&store, &run.id) {
            // One that cannot be read keeps none of the others going.
            if let Err(why) = runner::stop_strays(&store, &run.id) {
                failed = Err(why);
            }
        }
    }
    failed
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
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Review {
    pub verdict: Option<String>,
    pub summary: String,
    pub findings: Vec<Found>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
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

/// The most of a prompt or an answer a page is given.
const MOST_TEXT: usize = 32 * 1024;
/// The end of what a command printed that a page is given.
const MOST_PRINTED: usize = 64 * 1024;
const MOST_PRINTED_LINES: usize = 400;
/// The last acts of an agent a page is given.
const MOST_ACTS: usize = 300;
/// How much of a step's diff is read, and how much of it a page is given.
const MOST_PATCH: usize = 1024 * 1024;
const MOST_DIFF_LINES: usize = 2000;
const MOST_FILES: usize = 100;
/// How much of what a gate would let in is read: all of it, unless it is
/// more than a page could ever hold.
const MOST_GATE_PATCH: usize = 64 * 1024 * 1024;

/// One run as its page shows it.
#[derive(Clone, Debug)]
pub struct Page {
    pub id: String,
    pub standing: Standing,
    /// Why it failed, when it did.
    pub why: String,
    /// Every step so far in the order of the flow, a loop's by pass.
    pub steps: Vec<StepLine>,
    /// What a person can do about it now.
    pub next: Vec<Next>,
    /// The step that was asked for, else the one most worth a look.
    pub chosen: Option<Detail>,
    /// What the run waits for a person to decide, while it does.
    pub gate: Option<Gate>,
    /// When a commit being signed stops waiting for the touch of a key, in
    /// milliseconds since 1970.
    pub signing: Option<i64>,
    /// What became of what it committed, once it succeeded.
    pub published: Option<Published>,
    /// The other repositories its agents could read.
    pub reads: Vec<PathBuf>,
    /// What each of `reads` was when the run began, empty in a run from
    /// before this was kept.
    pub reads_seen: Vec<Revision>,
    /// Those of `reads` that are not now what they were when the run
    /// began: what it found there, and what its review says of them, is of
    /// then.
    pub reads_changed: Vec<PathBuf>,
}

/// Those of the repositories a run read that are not as they were when it
/// began, or cannot be looked at now.
pub fn changed_since(beginning: &Beginning) -> Vec<PathBuf> {
    let pairs = beginning.context.iter().zip(&beginning.seen);
    pairs
        .filter(|(folder, was)| Revision::of(folder).ok().as_ref() != Some(*was))
        .map(|(folder, _)| folder.clone())
        .collect()
}

/// What a run that succeeded committed, and what was done with it since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub commit: String,
    pub branch: String,
    pub pushed: Option<Pushed>,
    pub pull_request: Option<String>,
    /// Whether the repository has the remote it would be pushed to, and
    /// whether that is on GitHub, where a pull request can be opened.
    pub remote: bool,
    pub github: bool,
}

/// Where what a run committed is pushed.
pub const REMOTE: &str = "origin";

/// What a person can have done with what a run committed, once it
/// succeeded: never without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    Push,
    OpenPr,
}

/// What a yes to [`What`] does, worked out to the last detail.
#[derive(Clone, Debug, PartialEq)]
pub enum Plan {
    Deed(Deed),
    /// GitHub's page that opens a pull request, as gh cannot here.
    Compare(String),
}

impl Plan {
    /// All of it, as a person is asked.
    pub fn says(&self) -> String {
        match self {
            Plan::Deed(deed) => deed.says(),
            Plan::Compare(url) => format!(
                "Open GitHub's page for a pull request in your browser:\n  {url}\n\
                 crc cannot open one itself here: gh is not installed, or nothing \
                 says what the main branch is."
            ),
        }
    }
}

/// What came of a yes to [`What`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Done {
    Pushed(Pushed),
    /// Where the pull request is.
    Opened(String),
    /// The page to open it on, as [`Plan::Compare`]: nothing is done yet.
    Compare(String),
}

/// What a person decides on a run that waits for them, and all they need to
/// see for it.
#[derive(Clone, Debug)]
pub struct Gate {
    pub asks: Asks,
    /// What happens on a yes, as the step says it.
    pub says: Option<Cut>,
    /// Whether a yes has crc do something itself, said in `says`.
    pub deed: bool,
    /// Whether a yes makes a commit, and whether that is signed: a key may
    /// have to be touched.
    pub commits: bool,
    pub signs: bool,
    /// Everything a yes lets in, not cut to a page's share.
    pub changes: Option<Result<Changes, String>>,
    /// The checks of those files, and how each stands on them.
    pub checks: Vec<Check>,
    /// What the last review of each step found, by the step.
    pub findings: Vec<(Key, Found)>,
    /// The worktree where what a finding names is opened.
    pub tree: Option<PathBuf>,
    /// Why a yes would be turned down now.
    pub refused: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asks {
    /// A step that waits for a yes or a no.
    Step(Key),
    /// A loop out of passes: one more, take what is there, or end.
    Loop { id: String, passes: u32 },
}

/// A step that `verifies` something of the files, as it stands now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub clean: bool,
    pub key: Key,
    pub verifies: String,
    /// The gate requires it to hold on these very files.
    pub required: bool,
    pub stands: Stands,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stands {
    /// Passed on exactly the files there are now.
    Here,
    /// Passed, on files that were changed since.
    Stale,
    /// Passed, but changed files itself, so it shows nothing of them.
    Changed,
    Failed,
    NotRun,
}

impl Stands {
    pub fn word(self) -> &'static str {
        match self {
            Stands::Here => "passed on these files",
            Stands::Stale => "stale: ran on other files",
            Stands::Changed => "changed the files it checked",
            Stands::Failed => "failed",
            Stands::NotRun => "not run",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StepLine {
    pub key: Key,
    /// The loop it is in, and how that loop stands, for its first step in a
    /// pass.
    pub round: Option<Round>,
    pub status: Status,
    /// Who does it: the role and its account, a command, you, or crc.
    pub who: String,
    pub attempts: u32,
    /// When its last attempt began and ended, in milliseconds since 1970.
    pub began: Option<i64>,
    pub ended: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Round {
    pub id: String,
    /// The passes it may take now.
    pub passes: u32,
    /// How it stands, in a few words; empty while a pass is under way.
    pub word: String,
}

/// Something a person can do, and the command that does it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Next {
    pub say: String,
    pub command: String,
    /// What it does, for [`act`].
    pub act: RunAct,
}

/// What can be done to a run from its page, as [`next`] offers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunAct {
    Cancel,
    Resume,
    Retry(Key),
    /// Only when no work would be gone with it.
    Remove,
    /// With the work in no commit it has, which is gone then: offered only
    /// once a [`RunAct::Remove`] said what would be.
    Discard,
}

/// Why something was not done, and what would do it all the same, when a
/// person says so with a press of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub why: String,
    pub instead: Option<Next>,
}

impl From<String> for Refused {
    fn from(why: String) -> Refused {
        Refused { why, instead: None }
    }
}

/// Does `act` to run `id`, and says how that went, in a few words.
pub fn act(store: &Store, id: &str, act: &RunAct) -> Result<String, Refused> {
    let asked = match act {
        RunAct::Cancel => cancel(store, id).map(|()| "Asked to stop".to_owned()),
        RunAct::Resume => resume(store, id).map(|()| "Going on where it stopped".to_owned()),
        RunAct::Retry(key) => retry(store, id, key.clone()).map(|()| format!("Trying {key} again")),
        RunAct::Remove | RunAct::Discard => {
            let discard = *act == RunAct::Discard;
            let instead = Some(Next {
                say: "Throw Away Its Work and Remove It".into(),
                command: format!("crc --flow remove {id} --discard"),
                act: RunAct::Discard,
            });
            return match remove(store, id, discard) {
                Ok(left) if left.is_empty() => Ok("Removed, with its worktrees".into()),
                Ok(left) => Ok(format!(
                    "Removed; {} left, as Git knows no worktree there",
                    (left.iter().map(|f| f.display().to_string()))
                        .collect::<Vec<_>>()
                        .join(", ")
                )),
                Err(Kept::NotOver) => Err("it is not over; stop it first".to_owned().into()),
                Err(Kept::OnlyHere(only)) => Err(Refused {
                    why: match only.len() {
                        1 => "its worktree has work in no commit, which would be gone".into(),
                        n => format!(
                            "{n} of its worktrees have work in no commit, which would be gone"
                        ),
                    },
                    instead,
                }),
                Err(Kept::Unknown(why)) => Err(Refused { why, instead }),
                Err(Kept::Said(why)) => Err(why.into()),
            };
        }
    };
    asked.map_err(|why| {
        Refused::from(match why {
            Error::NoAnswer => "its runner has not answered yet, and it may still happen".into(),
            Error::NotAgreed => "the flow was changed since you agreed to it".into(),
            Error::Unbound(role) => format!("nobody is named for the role {role}"),
            Error::Said(why) => why,
        })
    })
}

/// What one step was asked, said, printed, did and changed.
#[derive(Clone, Debug, Default)]
pub struct Detail {
    pub key: Option<Key>,
    pub asked: Option<Cut>,
    pub review: Option<Review>,
    /// Any other answer, as text.
    pub answer: Option<Cut>,
    /// What a command printed at its last attempt that is kept.
    pub printed: Option<Cut>,
    /// What an agent said it did at its last attempt that is kept, the
    /// newest last.
    pub acts: Option<Vec<Act>>,
    /// Which attempt those two are of.
    pub attempt: u32,
    pub changes: Option<Result<Changes, String>>,
    /// The step's worktree, where what a finding names is opened.
    pub tree: Option<PathBuf>,
}

/// A text, and how much of it was left out: lines from its start for what
/// a command printed, bytes from its end for anything else.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cut {
    pub text: String,
    pub left_out: usize,
}

#[derive(Clone, Debug, Default)]
pub struct Changes {
    pub files: Vec<Changed>,
    /// Files not given, and lines of those given that are not.
    pub more_files: usize,
    pub more_lines: usize,
}

#[derive(Clone, Debug)]
pub struct Changed {
    pub path: String,
    /// As Git says it: `A`, `M`, `D`, `T`.
    pub kind: char,
    pub lines: Vec<crate::project::git::DiffLine>,
    pub added: usize,
    pub removed: usize,
}

/// Run `id` in `dir`, with the step `chosen` or the one most worth a look.
/// Like [`rows`] it makes and changes nothing.
pub fn page(dir: &Path, id: &str, chosen: Option<&Key>) -> Result<Page, String> {
    let store = Store::look(dir)?.ok_or_else(|| format!("there is no run {id}"))?;
    let summary = store.summary(id)?;
    let seen = load(&store, id)?;
    let times = times(&seen.run, &store.events(id)?);
    // One just begun has no runner for a moment, as in the list.
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64);
    let active = seen.active || now - summary.began < GONE.as_millis() as i64;
    let standing = row(summary, active)?.standing;
    let Seen { run, beginning, .. } = &seen;
    let why = match run.status() {
        RunStatus::Failed(why) => why,
        _ => String::new(),
    };
    let steps = lines(run, beginning, &times);
    let chosen = chosen
        .filter(|key| run.places().contains_key(key))
        .cloned()
        .or_else(|| worth_a_look(&steps));
    let chosen = chosen.map(|key| detail(&store, id, &seen, &times, key));
    Ok(Page {
        id: id.to_owned(),
        standing,
        why,
        next: next(id, &seen),
        steps,
        chosen,
        gate: gate(&store, id, &seen),
        signing: signing(&seen, &times),
        published: published(&seen),
        reads: beginning.context.clone(),
        reads_seen: beginning.seen.clone(),
        reads_changed: changed_since(beginning),
    })
}

/// What became of what the run committed, once it succeeded. `None` for one
/// whose flow pushes it itself.
fn published(seen: &Seen) -> Option<Published> {
    let run = &seen.run;
    if run.status() != RunStatus::Succeeded {
        return None;
    }
    let pushes = run.places().iter().any(|(key, place)| {
        let work = run.step(key).map(|s| &s.work);
        matches!(work, Some(Work::Git(def::Git::Push { .. }))) && place.output.is_some()
    });
    if pushes {
        return None;
    }
    let (commit, branch) = run.committed()?;
    let named = Repo::at(&seen.beginning.repo)
        .and_then(|repo| repo.remote_name(REMOTE))
        .ok();
    Some(Published {
        commit,
        branch,
        pushed: run.pushed().cloned(),
        pull_request: run.pull_request().map(str::to_owned),
        remote: named.is_some(),
        github: named.as_deref().and_then(worktree::github_repo).is_some(),
    })
}

/// What a yes to `what` would do with what run `id` committed, for a person
/// to see first. It does nothing.
pub fn publishing(store: &Store, id: &str, what: What) -> Result<Plan, String> {
    let (run, beginning, _) = store.load(id)?;
    work_out(&run, &beginning, what)
}

fn work_out(run: &Run, beginning: &Beginning, what: What) -> Result<Plan, String> {
    if run.status() != RunStatus::Succeeded {
        return Err("only what a run that succeeded committed is pushed".into());
    }
    let (commit, branch) = run
        .committed()
        .ok_or("the run made no commit, or more than one")?;
    let checkout = &beginning.repo;
    let pushed = match (what, run.pushed()) {
        (What::Push, _) => {
            return Deed::push(checkout, commit, branch, REMOTE.into()).map(Plan::Deed);
        }
        (What::OpenPr, None) => return Err("it is not pushed yet".into()),
        (What::OpenPr, Some(pushed)) => pushed,
    };
    if let Some(url) = run.pull_request() {
        return Err(format!("its pull request is open already: {url}"));
    }
    let at = Repo::at(checkout)?;
    let Some(repo) = worktree::github_repo(&at.remote_name(&pushed.remote)?) else {
        return Err(format!(
            "{} is not a repository on github.com, so crc opens no pull request there; \
             the branch {} is pushed to it",
            pushed.remote, pushed.remote_branch
        ));
    };
    let base = at.default_branch(&pushed.remote);
    let branch = &pushed.remote_branch;
    if crate::provider::installed("gh").is_err() || base.is_none() {
        let url = match &base {
            Some(base) => format!("https://github.com/{repo}/compare/{base}...{branch}?expand=1"),
            None => format!("https://github.com/{repo}/compare/{branch}?expand=1"),
        };
        return Ok(Plan::Compare(url));
    }
    // What the commit says, as the person approved it.
    let message = run
        .places()
        .values()
        .find_map(|place| match Deed::read(place.deed.as_ref()?)? {
            Deed::Commit { message, .. } => Some(message),
            _ => None,
        });
    let message = message.ok_or("what the commit says cannot be read")?;
    let (title, body) = message
        .split_once('\n')
        .map_or((message.as_str(), ""), |(title, body)| (title, body.trim()));
    Deed::open_pr(
        checkout,
        pushed.commit.clone(),
        branch.clone(),
        pushed.remote.clone(),
        base.as_deref(),
        title,
        body,
    )
    .map(Plan::Deed)
}

/// Does what `plan` says, when a yes to `what` would still do just that,
/// and writes down what came of it. What was done already is not done
/// again. A push can wait for the touch of a key, through `agent`.
pub fn publish(
    store: &Store,
    id: &str,
    what: What,
    plan: &Plan,
    agent: Option<&Path>,
) -> Result<Done, String> {
    // Before its id is part of a path.
    store.summary(id)?;
    let _run = runner::hold(store, id)?;
    let (mut run, beginning, seq) = store.load(id)?;
    match (what, run.pushed(), run.pull_request()) {
        (What::Push, Some(pushed), _) => return Ok(Done::Pushed(pushed.clone())),
        (What::OpenPr, _, Some(url)) => return Ok(Done::Opened(url.to_owned())),
        _ => {}
    }
    if work_out(&run, &beginning, what)? != *plan {
        return Err("it is not what was shown any more; look at it again".into());
    }
    let deed = match plan {
        Plan::Compare(url) => return Ok(Done::Compare(url.clone())),
        Plan::Deed(deed) => deed,
    };
    let output = deed
        .carry_out(&beginning.repo, agent)
        .map_err(|why| redact::clean(&why, &[]))?;
    let (event, done) = match deed {
        Deed::Push {
            commit,
            branch,
            remote,
            ..
        } => {
            let named = Repo::at(&beginning.repo).and_then(|repo| repo.remote_name(remote));
            let repo = named.ok().and_then(|named| worktree::github_repo(&named));
            let pushed = Pushed {
                commit: commit.clone(),
                local_branch: branch.clone(),
                remote: remote.clone(),
                remote_branch: branch.clone(),
                url: repo.map(|repo| format!("https://github.com/{repo}/tree/{branch}")),
            };
            (Event::Pushed(pushed.clone()), Done::Pushed(pushed))
        }
        Deed::OpenPr { .. } => {
            let url = output.get("url").and_then(Value::as_str);
            let url = url.ok_or("gh did not say where the pull request is")?;
            (
                Event::PrOpened(url.to_owned()),
                Done::Opened(url.to_owned()),
            )
        }
        Deed::Commit { .. } => return Err("a commit is a step of a run".into()),
    };
    run.apply(&event)?;
    store.append(id, seq, &event, &run.status())?;
    Ok(done)
}

/// What the run waits for a person to decide: the first step waiting, else
/// the first loop out of passes. `None` while it waits for nobody.
fn gate(store: &Store, id: &str, seen: &Seen) -> Option<Gate> {
    let Seen { run, beginning, .. } = seen;
    if run.status() != RunStatus::Waiting {
        return None;
    }
    let repo = Repo::at(&beginning.repo).ok();
    let base = beginning.base.as_str();
    // The files of a worktree as they stand.
    let now = |name: &str| run.tree(name).files.map(|f| f.tree);
    let waiting = run
        .places()
        .iter()
        .find(|(_, p)| p.status == Status::Waiting);
    let (asks, says, deed, tree, required, refused) = match waiting {
        Some((key, place)) => {
            let step = run.step(key)?;
            let deed = place.deed.as_ref().and_then(super::deed::Deed::read);
            let says = match &deed {
                Some(deed) => Some(deed.says()),
                None => run.prompt(key).ok(),
            };
            let required = step.requires_fresh().to_vec();
            let tree = match &step.work {
                Work::Git(def::Git::Commit { tree, .. }) => Some(tree.clone()),
                _ => required
                    .iter()
                    .find_map(|id| run.step(&Key::new(id, 0))?.tree())
                    .map(|(name, _)| name.to_owned()),
            };
            let refused = run.may_approve(key).err();
            (Asks::Step(key.clone()), says, deed, tree, required, refused)
        }
        None => {
            let (l, passes) = run.asking().into_iter().next()?;
            let tree = l
                .steps
                .iter()
                .find_map(|s| s.tree().filter(|(_, writes)| *writes))
                .map(|(name, _)| name.to_owned());
            let says = format!(
                "{} took all {passes} of its passes and its end was not reached. \
                 One more round runs its steps again; taking it as it is goes on \
                 with what is there; ending it ends the run.",
                l.id
            );
            let asks = Asks::Loop {
                id: l.id.clone(),
                passes,
            };
            (asks, Some(says), None, tree, Vec::new(), None)
        }
    };
    let commits = matches!(deed, Some(super::deed::Deed::Commit { .. }));
    // What a yes lets in: the commit it makes, the one it sends on, or the
    // files of the worktree the decision is about.
    let between = match &deed {
        Some(super::deed::Deed::Commit { base, tree, .. }) => Some((base.clone(), tree.clone())),
        Some(super::deed::Deed::Push { commit, .. } | super::deed::Deed::OpenPr { commit, .. }) => {
            Some((format!("{commit}^"), commit.clone()))
        }
        None => tree
            .as_deref()
            .and_then(now)
            .map(|files| (base.to_owned(), files)),
    };
    let changes = between.map(|(from, to)| match &repo {
        Some(repo) => changes(repo, &from, &to, Most::All),
        None => Err(format!(
            "{} is not there any more",
            beginning.repo.display()
        )),
    });
    let checks = checks(run, tree.as_deref(), &required);
    let mut findings = Vec::new();
    let mut seen_steps = Vec::new();
    // The last review of each step: what an earlier pass found was fixed or
    // found again.
    for (key, place) in run.places().iter().rev() {
        if seen_steps.contains(&key.step) {
            continue;
        }
        let Some(review) = place.output.as_ref().and_then(review) else {
            continue;
        };
        seen_steps.push(key.step.clone());
        findings.extend(review.findings.into_iter().map(|f| (key.clone(), f)));
    }
    findings.reverse();
    let folder = repo.as_ref().and_then(|repo| {
        let name = tree.as_deref().unwrap_or("_base");
        runner::folder(store, id, run, repo, name).ok().flatten()
    });
    Some(Gate {
        asks,
        says: says.map(|text| cut_end(&text, MOST_TEXT)),
        deed: deed.is_some(),
        commits,
        signs: commits && repo.as_ref().is_some_and(Repo::signs),
        changes,
        checks,
        findings,
        tree: folder.map(|tree| tree.path().to_owned()),
        refused,
    })
}

/// The steps that check the files of the worktree `tree`, and those
/// `required`, each as its last running stands on what is there now.
fn checks(run: &Run, tree: Option<&str>, required: &[String]) -> Vec<Check> {
    let mut checks = Vec::new();
    for node in in_order(&run.flow().nodes) {
        for step in node.steps() {
            let Work::Shell(shell) = &step.work else {
                continue;
            };
            let Some(verifies) = &shell.verifies else {
                continue;
            };
            let is_required = required.contains(&step.id);
            let name = shell.tree.as_deref();
            if !is_required && (name.is_none() || name != tree) {
                continue;
            }
            // Its last running that began, else the one still to come.
            let mut mine = run.places().iter().filter(|(k, _)| k.step == step.id);
            let last = mine
                .clone()
                .rfind(|(_, p)| p.status != Status::Pending)
                .or_else(|| mine.next_back());
            let Some((key, place)) = last else {
                continue;
            };
            let now = name.and_then(|n| run.tree(n).files).map(|f| f.tree);
            let stands = match (&place.status, &place.files) {
                (Status::Succeeded, Some(files)) if files.changed => Stands::Changed,
                (Status::Succeeded, Some(files)) if Some(&files.tree) == now.as_ref() => {
                    Stands::Here
                }
                (Status::Succeeded, _) => Stands::Stale,
                (Status::Failed(_), _) => Stands::Failed,
                _ => Stands::NotRun,
            };
            checks.push(Check {
                clean: shell.clean,
                key: key.clone(),
                verifies: verifies.clone(),
                required: is_required,
                stands,
            });
        }
    }
    checks
}

/// When a commit under way stops waiting for a key to be touched: only for
/// a repository that signs.
fn signing(seen: &Seen, times: &Times) -> Option<i64> {
    let run = &seen.run;
    let key = run.running().into_iter().find(|key| {
        let place = run.places().get(key);
        place.is_some_and(|p| p.deed.is_some())
            && run
                .step(key)
                .is_some_and(|s| matches!(s.work, Work::Git(def::Git::Commit { .. })))
    })?;
    let started = *times.started.get(&key)?;
    let signs = Repo::at(&seen.beginning.repo).is_ok_and(|repo| repo.signs());
    signs.then(|| started + crate::project::git::WAIT.as_millis() as i64)
}

/// What the events say of each step and loop, in time.
#[derive(Default)]
struct Times {
    began: BTreeMap<Key, i64>,
    ended: BTreeMap<Key, i64>,
    /// The files of its worktree when its last attempt began.
    before: BTreeMap<Key, Option<super::state::Files>>,
    rounds: BTreeMap<String, String>,
    /// When its process, or what crc does for it, last started.
    started: BTreeMap<Key, i64>,
}

fn times(run: &Run, events: &[(i64, Event)]) -> Times {
    let mut times = Times::default();
    // What each worktree holds, as the run folds it.
    let mut trees: BTreeMap<String, super::state::Files> = BTreeMap::new();
    let written = |key: &Key| match run.step(key).and_then(Step::tree) {
        Some((name, true)) => Some(name.to_owned()),
        _ => None,
    };
    for (at, event) in events {
        let begins = |times: &mut Times, key: &Key| {
            // An attempt waited for a person, then ran: it began when it
            // was asked.
            if times.ended.remove(key).is_some() || !times.began.contains_key(key) {
                times.began.insert(key.clone(), *at);
            }
        };
        match event {
            Event::Asked(key) | Event::Proposed(key, _) => begins(&mut times, key),
            Event::Started(key) => {
                begins(&mut times, key);
                times.started.insert(key.clone(), *at);
                let tree = written(key).and_then(|name| trees.get(&name).cloned());
                times.before.insert(key.clone(), tree);
            }
            Event::Succeeded(key, _, files) => {
                times.ended.insert(key.clone(), *at);
                if let (Some(files), Some(name)) = (files, written(key)) {
                    trees.insert(name, files.clone());
                }
            }
            Event::Failed { key, .. }
            | Event::Refused(key, _)
            | Event::Interrupted(key)
            | Event::Cancelled(key)
            | Event::Skipped(key)
            | Event::Rejected(key, _) => {
                times.ended.insert(key.clone(), *at);
            }
            Event::Pass(id, _) => {
                times.rounds.remove(id);
            }
            Event::LoopSkipped(id) => _ = times.rounds.insert(id.clone(), "skipped".into()),
            Event::LoopDone(id) => _ = times.rounds.insert(id.clone(), "done".into()),
            Event::LoopFailed(id, _) => _ = times.rounds.insert(id.clone(), "failed".into()),
            Event::LoopAsked(id) => _ = times.rounds.insert(id.clone(), "out of passes".into()),
            Event::LoopMore(id) => _ = times.rounds.insert(id.clone(), "one more".into()),
            Event::LoopTaken(id) => _ = times.rounds.insert(id.clone(), "taken".into()),
            Event::LoopRefused(id, _) => _ = times.rounds.insert(id.clone(), "ended".into()),
            _ => {}
        }
    }
    times
}

/// The steps in the order of the flow, each loop's pass by pass.
fn lines(run: &Run, beginning: &Beginning, times: &Times) -> Vec<StepLine> {
    let mut lines = Vec::new();
    let mut push = |key: Key, round: Option<Round>| {
        let Some(place) = run.places().get(&key) else {
            return false;
        };
        let who = run
            .step(&key)
            .map(|s| who(&s.work, beginning))
            .unwrap_or_default();
        lines.push(StepLine {
            round,
            status: place.status.clone(),
            who,
            attempts: place.attempts,
            began: times.began.get(&key).copied(),
            ended: times.ended.get(&key).copied(),
            key,
        });
        true
    };
    for node in in_order(&run.flow().nodes) {
        match node {
            def::Node::Step(step) => _ = push(Key::new(&step.id, 0), None),
            def::Node::Loop(l) => {
                for pass in 1.. {
                    let mut any = false;
                    for (n, step) in l.steps.iter().enumerate() {
                        let round = (n == 0).then(|| Round {
                            id: l.id.clone(),
                            passes: run.passes(l),
                            word: times.rounds.get(&l.id).cloned().unwrap_or_default(),
                        });
                        any |= push(Key::new(&step.id, pass), round);
                    }
                    if !any {
                        break;
                    }
                }
            }
        }
    }
    lines
}

/// The steps and loops after all they need, else as the file has them.
fn in_order(nodes: &[def::Node]) -> Vec<&def::Node> {
    let line = |node: &def::Node| match node {
        def::Node::Step(s) => s.line,
        def::Node::Loop(l) => l.line,
    };
    let mut left: Vec<&def::Node> = nodes.iter().collect();
    left.sort_by_key(|n| line(n));
    let mut done: Vec<&def::Node> = Vec::new();
    while !left.is_empty() {
        let ready = |n: &&def::Node| n.needs().iter().all(|id| done.iter().any(|d| d.id() == id));
        // A flow that parsed has no circle; the first is taken if it had.
        let at = left.iter().position(ready).unwrap_or(0);
        done.push(left.remove(at));
    }
    done
}

fn who(work: &Work, beginning: &Beginning) -> String {
    match work {
        Work::Agent(agent) => match beginning.roles.get(&agent.role) {
            Some(bound) => format!("{} \u{b7} {}", agent.role, bound.profile),
            None => agent.role.clone(),
        },
        Work::Shell(_) => "command".into(),
        Work::Human { .. } => "you".into(),
        Work::Git(_) => "crc".into(),
    }
}

/// The step that failed, else the one waiting, running or cut off, else the
/// last one that began.
fn worth_a_look(steps: &[StepLine]) -> Option<Key> {
    let first = |wanted: &dyn Fn(&Status) -> bool| {
        steps
            .iter()
            .find(|s| wanted(&s.status))
            .map(|s| s.key.clone())
    };
    first(&|s| matches!(s, Status::Failed(_)))
        .or_else(|| first(&|s| *s == Status::Waiting))
        .or_else(|| first(&|s| *s == Status::Running))
        .or_else(|| first(&|s| *s == Status::Interrupted))
        .or_else(|| {
            let began = steps.iter().filter(|s| s.began.is_some());
            began.max_by_key(|s| s.began).map(|s| s.key.clone())
        })
}

/// What can be done now, as `crc --flow show` says it.
fn next(id: &str, seen: &Seen) -> Vec<Next> {
    let run = &seen.run;
    let status = run.status();
    let mut next = Vec::new();
    let mut say = |say: String, command: String, act: RunAct| next.push(Next { say, command, act });
    let command = |what: &str| format!("crc --flow {what} {id}");
    if seen.active && status == RunStatus::Running {
        say("Stop it".into(), command("cancel"), RunAct::Cancel);
        return next;
    }
    // What waits for a person is decided on the page's gate.
    if seen.is_cut_off() || status == RunStatus::Paused {
        say(
            "Go on where it stopped".into(),
            command("resume"),
            RunAct::Resume,
        );
    }
    if let RunStatus::Failed(_) = status {
        for (key, place) in run.places() {
            let again = Event::Retried(key.clone());
            if matches!(place.status, Status::Failed(_)) && run.clone().apply(&again).is_ok() {
                say(
                    format!("Try {key} again"),
                    command("resume") + &format!(" {key}"),
                    RunAct::Retry(key.clone()),
                );
            }
        }
    }
    if matches!(
        status,
        RunStatus::Failed(_) | RunStatus::Succeeded | RunStatus::Cancelled
    ) {
        say(
            "Remove it and its worktrees".into(),
            command("remove"),
            RunAct::Remove,
        );
    }
    next
}

fn detail(store: &Store, id: &str, seen: &Seen, times: &Times, key: Key) -> Detail {
    let Seen { run, beginning, .. } = seen;
    let mut detail = Detail::default();
    let (Some(place), Some(step)) = (run.places().get(&key), run.step(&key)) else {
        return detail;
    };
    detail.asked = match (&step.work, &place.deed) {
        (_, Some(deed)) => super::deed::Deed::read(deed).map(|d| d.says()),
        (Work::Shell(shell), _) => {
            // Quoted only where a shell would read it otherwise.
            let plain = |a: &String| {
                !a.is_empty()
                    && a.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_./=:@%+,".contains(c))
            };
            let args = shell.run.iter().map(|a| match plain(a) {
                true => a.clone(),
                false => crate::platform::remote::quote(a),
            });
            Some(args.collect::<Vec<_>>().join(" "))
        }
        // Only once what it is filled with is there.
        (Work::Agent(_) | Work::Human { .. }, _)
            if place.attempts > 0 || place.status == Status::Waiting =>
        {
            run.prompt(&key).ok()
        }
        _ => None,
    }
    .map(|text| cut_end(&text, MOST_TEXT));
    if let Some(output) = &place.output {
        detail.review = review(output);
        if let (Work::Git(_), Some(said)) = (&step.work, done(output)) {
            detail.answer = Some(cut_end(&said, MOST_TEXT));
        } else if detail.review.is_none() {
            let text = output
                .as_text()
                .unwrap_or_else(|| crate::json::pretty(output));
            detail.answer = Some(cut_end(&text, MOST_TEXT));
        }
    }
    // The last attempt that kept something.
    for n in (1..=place.attempts).rev() {
        let printed = std::fs::read(runner::log_path(store, id, &key, n)).ok();
        let did = acts::read(&runner::acts_path(store, id, &key, n));
        if printed.is_none() && did.is_none() {
            continue;
        }
        detail.attempt = n;
        detail.printed = printed.map(|bytes| tail(&String::from_utf8_lossy(&bytes)));
        detail.acts = did.map(|mut acts| {
            let over = acts.len().saturating_sub(MOST_ACTS);
            acts.drain(..over);
            acts
        });
        break;
    }
    let tree = step.tree().map_or("_base", |(name, _)| name);
    let repo = Repo::at(&beginning.repo).ok();
    if let Some(repo) = &repo {
        detail.tree = runner::folder(store, id, run, repo, tree)
            .ok()
            .flatten()
            .map(|tree| tree.path().to_owned());
    }
    if let Some(files) = place.files.as_ref().filter(|f| f.changed) {
        let before = times.before.get(&key).cloned().flatten();
        let from = before.map_or_else(|| beginning.base.clone(), |b| b.tree);
        detail.changes = Some(match &repo {
            Some(repo) => changes(repo, &from, &files.tree, Most::Page),
            None => Err(format!(
                "{} is not there any more",
                beginning.repo.display()
            )),
        });
    }
    detail.key = Some(key);
    detail
}

/// `text`, at most `most` bytes of it from its start.
fn cut_end(text: &str, most: usize) -> Cut {
    let end = text.floor_char_boundary(most.min(text.len()));
    Cut {
        text: text[..end].to_owned(),
        left_out: text.len() - end,
    }
}

/// The end of what a command printed: the lines that matter are last.
fn tail(text: &str) -> Cut {
    let text = text.trim_end();
    let mut from = text.len().saturating_sub(MOST_PRINTED);
    from = text.ceil_char_boundary(from);
    // From a line's start.
    if from > 0 {
        from = text[from..].find('\n').map_or(text.len(), |n| from + n + 1);
    }
    let mut kept: Vec<&str> = text[from..].lines().collect();
    let mut left_out = text[..from].lines().count();
    let over = kept.len().saturating_sub(MOST_PRINTED_LINES);
    left_out += over;
    kept.drain(..over);
    Cut {
        text: kept.join("\n"),
        left_out,
    }
}

/// What a git step did, as a person says it.
fn done(output: &Value) -> Option<String> {
    let text = |name: &str| output.get(name)?.as_str().map(str::to_owned);
    let short = |commit: String| commit.chars().take(12).collect::<String>();
    if let Some(url) = text("url") {
        return Some(format!("Opened {url}"));
    }
    let (commit, branch) = (short(text("commit")?), text("branch")?);
    Some(match text("remote") {
        Some(remote) => format!("Pushed {commit} to {remote} as the branch {branch}"),
        None => format!("Committed {commit} on the new branch {branch}"),
    })
}

/// How much of a diff is given.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Most {
    /// A step's share of its page.
    Page,
    /// All of it: what a gate lets in is seen to its end.
    All,
}

/// The files that differ between two trees, each with its lines, as much
/// as `most` says.
fn changes(repo: &Repo, from: &str, to: &str, most: Most) -> Result<Changes, String> {
    let named = repo.changed(from, to)?;
    let (bytes, most_lines, most_files) = match most {
        Most::Page => (MOST_PATCH, MOST_DIFF_LINES, MOST_FILES),
        Most::All => (MOST_GATE_PATCH, usize::MAX, usize::MAX),
    };
    let (patch, cut) = repo.patch(from, to, bytes)?;
    let mut parts: Vec<&str> = Vec::new();
    let mut start = None;
    for (at, _) in patch.match_indices("diff --git ") {
        // Only at a line's start: the text of a file can say it too.
        if at == 0 || patch.as_bytes()[at - 1] == b'\n' {
            if let Some(start) = start {
                parts.push(&patch[start..at]);
            }
            start = Some(at);
        }
    }
    if let Some(start) = start {
        parts.push(&patch[start..]);
    }
    let mut changes = Changes::default();
    let mut left = most_lines;
    for (n, file) in named.iter().enumerate() {
        if n >= most_files {
            changes.more_files = named.len() - n;
            break;
        }
        let diff = parts
            .get(n)
            .map(|part| crate::project::git::Diff::parse(part))
            .unwrap_or_default();
        let mut lines = diff.lines;
        if lines.is_empty() && cut {
            lines.push(note("Not read: the diff is too long"));
        } else if lines.is_empty() {
            lines.push(note("No lines to show"));
        }
        let over = lines.len().saturating_sub(left);
        changes.more_lines += over;
        lines.truncate(left);
        left -= lines.len();
        changes.files.push(Changed {
            path: file.path.to_string_lossy().into_owned(),
            kind: file.kind,
            lines,
            added: diff.added,
            removed: diff.removed,
        });
    }
    Ok(changes)
}

fn note(text: &str) -> crate::project::git::DiffLine {
    crate::project::git::DiffLine {
        kind: crate::project::git::DiffKind::Note,
        old: None,
        new: None,
        text: text.to_owned(),
        hunk: None,
    }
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

    #[test]
    fn only_a_flow_that_reads_does_without_a_repository() {
        for check in [false, true] {
            for builtin in [Builtin::Change, Builtin::Fix] {
                assert!(needs_repo(&builtin.flow(check)), "{builtin:?}");
            }
        }
        assert!(!needs_repo(&Builtin::Review.flow(false)));
        let flow = |step: &str| {
            let text = format!("version = 1\nname = \"a\"\n[[step]]\nid = \"a\"\n{step}\n");
            def::parse(&text).unwrap()
        };
        let reads = "kind = \"agent\"\nrole = \"r\"\naccess = \"read\"\nprompt = \"p\"";
        assert!(!needs_repo(&flow(reads)));
        assert!(needs_repo(&flow(&format!("{reads}\nworktree = \"w\""))));
        assert!(needs_repo(&flow("kind = \"shell\"\nrun = [\"true\"]")));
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
                context: Vec::new(),
                seen: Vec::new(),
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

    const STORY: &str = r#"version = 1
name = "fix"
[inputs.task]
required = true
[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "write"
worktree = "work"
prompt = "Do {{inputs.task}}"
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
prompt = "Look."
[[loop.step]]
id = "fix"
kind = "agent"
role = "builder"
needs = ["review"]
when = "steps.review.output.verdict != 'approve'"
access = "write"
worktree = "work"
prompt = "Fix."
[[step]]
id = "check"
kind = "shell"
needs = ["rounds"]
worktree = "work"
run = ["make", "check"]
attempts = 2
"#;

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// A commit with `text` in `a.txt`, and its tree.
    fn commit(dir: &Path, text: &str) -> (String, String) {
        std::fs::write(dir.join("a.txt"), text).unwrap();
        git(dir, &["commit", "-qam", text]);
        (
            git(dir, &["rev-parse", "HEAD"]),
            git(dir, &["rev-parse", "HEAD^{tree}"]),
        )
    }

    /// A run that built, went round its loop twice and failed its check
    /// twice, as a runner would have left it. Its id.
    fn story(dir: &Path) -> String {
        let repo = dir.join("garden");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            git(&repo, &["config", key, value]);
        }
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "--detach"]);
        let built = commit(&repo, "two\n");
        let fixed = commit(&repo, "three\n");
        git(&repo, &["checkout", "-q", "main"]);

        let store = Store::open(dir).unwrap();
        let bound = |profile: &str| Bound {
            profile: profile.into(),
            pin: 1,
        };
        let id = store
            .begin(&Beginning {
                definition: STORY.into(),
                repo: repo.clone(),
                base: base.clone(),
                inputs: [("task".to_owned(), "the beds".to_owned())].into(),
                roles: [
                    ("builder".to_owned(), bound("personal")),
                    ("reviewer".to_owned(), bound("other")),
                ]
                .into(),
                context: Vec::new(),
                seen: Vec::new(),
            })
            .unwrap();
        let tree = Repo::at(&repo)
            .unwrap()
            .add(&dir.join("work"), &base, &fixed.0)
            .unwrap();
        let trees = store.run_dir(&id).join("trees");
        std::fs::create_dir_all(&trees).unwrap();
        std::fs::write(
            trees.join("work-0"),
            tree.path().as_os_str().as_encoded_bytes(),
        )
        .unwrap();

        let key = |text: &str| text.parse::<Key>().unwrap();
        let files = |(commit, tree): &(String, String), changed| {
            Some(super::super::state::Files {
                commit: commit.clone(),
                tree: tree.clone(),
                changed,
            })
        };
        let review = |verdict: &str, findings: &str| {
            crate::json::parse(&format!(
                r#"{{"verdict":"{verdict}","summary":"s","findings":[{findings}]}}"#
            ))
            .unwrap()
        };
        let found = r#"{"severity":"high","file":"a.txt","line":1,"problem":"p"}"#;
        let failed = |at| Event::Failed {
            key: key("check"),
            why: "exit code 2".into(),
            again: at < 2,
            spoiled: false,
        };
        let events = [
            Event::Started(key("build")),
            Event::Succeeded(key("build"), None, files(&built, true)),
            Event::Pass("rounds".into(), 1),
            Event::Started(key("review#1")),
            Event::Succeeded(
                key("review#1"),
                Some(review("change", found)),
                files(&built, false),
            ),
            Event::Started(key("fix#1")),
            Event::Succeeded(key("fix#1"), None, files(&fixed, true)),
            Event::Pass("rounds".into(), 2),
            Event::Started(key("review#2")),
            Event::Succeeded(
                key("review#2"),
                Some(review("approve", "")),
                files(&fixed, false),
            ),
            Event::Skipped(key("fix#2")),
            Event::LoopDone("rounds".into()),
            Event::Started(key("check")),
            failed(1),
            Event::Started(key("check")),
            failed(2),
        ];
        let (mut run, _, _) = store.load(&id).unwrap();
        for (seq, event) in events.iter().enumerate() {
            run.apply(event).unwrap();
            store.append(&id, seq as i64, event, &run.status()).unwrap();
        }
        // A second apart each, from when it began.
        let db = crate::index::db::Db::open(&dir.join("flows.db")).unwrap();
        db.execute("UPDATE events SET at = 1000000 + seq * 1000")
            .unwrap();
        let logs = store.run_dir(&id).join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let printed: String = (0..500).map(|n| format!("line {n}\n")).collect();
        std::fs::write(logs.join("check-0-2.log"), printed + "Error 2\n").unwrap();
        std::fs::write(
            logs.join("build-0-1.acts"),
            "{\"tool\":\"Edit\",\"about\":\"a.txt\"}\n{\"ended\":0,\"failed\":false}\n",
        )
        .unwrap();
        id
    }

    #[test]
    fn a_runs_page_has_its_steps_in_order_and_what_each_did() {
        let dir = scratch();
        let id = story(&dir.0);
        let page = page(&dir.0, &id, None).unwrap();
        let keys: Vec<String> = page.steps.iter().map(|s| s.key.to_string()).collect();
        assert_eq!(
            keys,
            ["build", "review#1", "fix#1", "review#2", "fix#2", "check"]
        );
        let rounds: Vec<Option<String>> = (page.steps.iter())
            .map(|s| {
                s.round
                    .as_ref()
                    .map(|r| format!("{} {} {}", r.id, r.passes, r.word))
            })
            .collect();
        let done = Some("rounds 2 done".to_owned());
        assert_eq!(rounds, [None, done.clone(), None, done, None, None]);
        assert_eq!(page.steps[0].who, "builder \u{b7} personal");
        assert_eq!(page.steps[1].who, "reviewer \u{b7} other");
        assert_eq!(page.steps[5].who, "command");
        // Its last attempt, and the times of the events.
        let check = &page.steps[5];
        assert_eq!(
            (check.attempts, check.began, check.ended),
            (2, Some(1_014_000), Some(1_015_000))
        );
        assert_eq!(page.steps[4].status, Status::Skipped);
        assert_eq!(page.standing, Standing::Failed);
        assert!(page.why.contains("exit code 2"), "{}", page.why);
        let commands: Vec<&str> = page.next.iter().map(|n| n.command.as_str()).collect();
        assert_eq!(
            commands,
            [
                format!("crc --flow resume {id} check"),
                format!("crc --flow remove {id}")
            ]
        );

        // The step that failed is the one shown, with the end of what it
        // printed.
        let check = page.chosen.unwrap();
        assert_eq!(check.key, Some(key("check")));
        assert_eq!(check.asked.unwrap().text, "make check");
        let printed = check.printed.unwrap();
        assert_eq!(printed.left_out, 101);
        assert!(printed.text.starts_with("line 101\n") && printed.text.ends_with("Error 2"));
        assert_eq!(check.attempt, 2);
        assert!(check.changes.is_none());

        // What a step changed is from the files it began with.
        let diff = |step: &str| {
            let detail = super::page(&dir.0, &id, Some(&key(step)))
                .unwrap()
                .chosen
                .unwrap();
            let changes = detail.changes.unwrap().unwrap();
            let file = &changes.files[0];
            let lines = file.lines.iter().map(|l| (l.kind, l.text.clone()));
            (file.path.clone(), lines.collect::<Vec<_>>(), detail.acts)
        };
        use crate::project::git::DiffKind::{Added, Hunk, Removed};
        let (path, lines, acts) = diff("build");
        assert_eq!(path, "a.txt");
        assert_eq!(
            lines,
            [
                (Hunk, String::new()),
                (Removed, "one".into()),
                (Added, "two".into())
            ]
        );
        assert_eq!(acts.unwrap()[0].about.as_deref(), Some("a.txt"));
        let (_, lines, acts) = diff("fix#1");
        assert_eq!(
            lines[1..],
            [(Removed, "two".into()), (Added, "three".into())]
        );
        assert_eq!(acts, None);

        let review = super::page(&dir.0, &id, Some(&key("review#1")))
            .unwrap()
            .chosen
            .unwrap();
        assert_eq!(review.review.unwrap().findings[0].file, "a.txt");
        assert_eq!(review.asked.unwrap().text, "Look.");
        assert!(review.changes.is_none());
        let tree = std::fs::canonicalize(dir.0.join("work")).unwrap();
        assert_eq!(review.tree, Some(tree));
        // A step that is not there is the one most worth a look.
        let other = super::page(&dir.0, &id, Some(&key("nothing"))).unwrap();
        assert_eq!(other.chosen.unwrap().key, Some(key("check")));
    }

    fn key(text: &str) -> Key {
        text.parse().unwrap()
    }

    #[test]
    fn a_page_is_read_without_making_anything() {
        let dir = scratch();
        assert!(page(&dir.0, "nobody", None).is_err());
        assert!(!dir.0.exists());
        seed(&dir.0, Some("x"), "waiting", 10);
        assert!(page(&dir.0, "nobody", None).unwrap_err().contains("nobody"));
    }

    const GATED: &str = r#"version = 1
name = "keep"
[[step]]
id = "make"
kind = "shell"
worktree = "w"
run = ["make"]
[[step]]
id = "lint"
kind = "shell"
needs = ["make"]
worktree = "w"
verifies = "style"
run = ["make", "lint"]
[[step]]
id = "fix"
kind = "shell"
needs = ["lint"]
worktree = "w"
run = ["make", "fix"]
[[step]]
id = "check"
kind = "shell"
needs = ["fix"]
worktree = "w"
verifies = "tests"
run = ["make", "check"]
[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["check"]
worktree = "w"
message = "Keep it"
requires_fresh = ["check"]
"#;

    /// A run whose commit waits for a yes, the check passed on the files
    /// there are, `lint` on files changed since. `lines` lines in the file
    /// it would commit. Its id.
    fn gated(dir: &Path, lines: usize) -> String {
        let repo = dir.join("garden");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        for (key, value) in [
            ("user.name", "t"),
            ("user.email", "t@t"),
            ("commit.gpgsign", "false"),
        ] {
            git(&repo, &["config", key, value]);
        }
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "-q", "--detach"]);
        let early = commit(&repo, "early\n");
        let long: String = (0..lines).map(|n| format!("line {n}\n")).collect();
        let made = commit(&repo, &long);
        git(&repo, &["checkout", "-q", "main"]);
        let store = Store::open(dir).unwrap();
        let id = store
            .begin(&Beginning {
                definition: GATED.into(),
                repo: repo.clone(),
                base: base.clone(),
                inputs: BTreeMap::new(),
                roles: BTreeMap::new(),
                context: Vec::new(),
                seen: Vec::new(),
            })
            .unwrap();
        let files = |(commit, tree): &(String, String), changed| {
            Some(super::super::state::Files {
                commit: commit.clone(),
                tree: tree.clone(),
                changed,
            })
        };
        let deed = super::super::deed::Deed::commit(
            &repo,
            &base,
            &made.1,
            format!("flow/{id}/w"),
            "Keep it",
            &[],
        )
        .unwrap();
        let events = [
            Event::Started(key("make")),
            Event::Succeeded(key("make"), None, files(&early, true)),
            Event::Started(key("lint")),
            Event::Succeeded(key("lint"), None, files(&early, false)),
            Event::Started(key("fix")),
            Event::Succeeded(key("fix"), None, files(&made, true)),
            Event::Started(key("check")),
            Event::Succeeded(key("check"), None, files(&made, false)),
            Event::Proposed(key("commit"), deed.write()),
        ];
        let (mut run, _, _) = store.load(&id).unwrap();
        for (seq, event) in events.iter().enumerate() {
            run.apply(event).unwrap();
            store.append(&id, seq as i64, event, &run.status()).unwrap();
        }
        id
    }

    #[test]
    fn a_gate_shows_all_it_lets_in_and_which_checks_hold_on_it() {
        let dir = scratch();
        let id = gated(&dir.0, 5000);
        let page = page(&dir.0, &id, None).unwrap();
        assert_eq!(page.standing, Standing::Waiting);
        // The gate decides it: nothing to copy for it.
        assert!(page.next.is_empty(), "{:?}", page.next);
        let gate = page.gate.expect("a gate");
        assert_eq!(gate.asks, Asks::Step(key("commit")));
        assert!(gate.commits && !gate.signs);
        let says = gate.says.unwrap().text;
        assert!(
            says.starts_with("Commit 1 file(s) on the new branch"),
            "{says}"
        );
        assert!(says.contains("Keep it"), "{says}");
        // Every line, past the page's share.
        let changes = gate.changes.unwrap().unwrap();
        assert_eq!((changes.more_files, changes.more_lines), (0, 0));
        let added: usize = changes.files.iter().map(|f| f.added).sum();
        assert_eq!(added, 5000);
        let last = changes.files[0].lines.last().unwrap();
        assert_eq!(last.text, "line 4999");
        let checks: Vec<(String, bool, Stands)> = (gate.checks.iter())
            .map(|c| (c.key.to_string(), c.required, c.stands))
            .collect();
        assert_eq!(
            checks,
            [
                ("lint".to_owned(), false, Stands::Stale),
                ("check".to_owned(), true, Stands::Here),
            ]
        );
        assert_eq!(gate.refused, None);
        assert!(gate.findings.is_empty());
    }

    /// What `PRAGMA user_version` says of the file in `dir`.
    fn file_version(dir: &Path) -> i64 {
        let db = crate::index::db::Db::open(&dir.join("flows.db")).unwrap();
        let mut statement = db.prepare("PRAGMA user_version").unwrap();
        statement.bind(&[]).unwrap();
        assert!(statement.step().unwrap());
        statement.int(0)
    }

    #[test]
    fn a_gate_is_read_from_the_file_of_an_earlier_crc_without_changing_it() {
        let dir = scratch();
        let id = gated(&dir.0, 3);
        // As version 3 left it: no rules column yet.
        let db = crate::index::db::Db::open(&dir.0.join("flows.db")).unwrap();
        db.execute("ALTER TABLE runs DROP COLUMN rules; PRAGMA user_version = 3")
            .unwrap();
        drop(db);
        assert_eq!(file_version(&dir.0), 3);
        let page = page(&dir.0, &id, None).unwrap();
        assert_eq!(page.standing, Standing::Waiting);
        let gate = page.gate.expect("a gate");
        assert_eq!(gate.asks, Asks::Step(key("commit")));
        assert_eq!(gate.refused, None);
        let changes = gate.changes.unwrap().unwrap();
        assert_eq!(changes.files[0].added, 3);
        assert_eq!(page.chosen.unwrap().key, Some(key("commit")));
        assert_eq!(file_version(&dir.0), 3, "looking changed the file");
        assert!(rows(&dir.0).unwrap().iter().any(|r| r.id == id));
        assert_eq!(file_version(&dir.0), 3);
    }

    #[test]
    fn only_the_end_of_what_was_printed_is_kept() {
        let long: String = (0..MOST_PRINTED_LINES + 5)
            .map(|n| format!("{n}\n"))
            .collect();
        let cut = tail(&long);
        assert_eq!(cut.left_out, 5);
        assert!(cut.text.starts_with("5\n"));
        // One huge line, cut where a line begins: nothing of it is left.
        let wide = format!("{}\nlast", "x".repeat(MOST_PRINTED * 2));
        assert_eq!(
            tail(&wide),
            Cut {
                text: "last".into(),
                left_out: 1
            }
        );
        assert_eq!(
            tail("a\n\n"),
            Cut {
                text: "a".into(),
                left_out: 0
            }
        );
        let cut = cut_end(&"\u{e9}".repeat(MOST_TEXT), MOST_TEXT);
        assert_eq!(cut.text.len() + cut.left_out, MOST_TEXT * 2);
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
