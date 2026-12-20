//! A new flow, at the top of the Flows page: what should be done, which of
//! the flows crc comes with does it, the repository, and which agent on
//! this Mac takes each role. Start, or Return in the task, begins it.
//!
//! What is found on this Mac (the agents and the repository) is read by a
//! worker (`window/flows.rs`), as is the start itself. Before a start, an
//! agent whose profiles do not allow the repository asks first: crc adds
//! the folder to its profile only once the person says so.
//!
//! A folder that is in no repository can hold several: a project's
//! backend, frontend and the rest. They are listed, each to be read or
//! changed. A review reads them all; a change or a fix changes the one
//! marked so and reads the others, and does not start before one is.

use super::page::Pen;
use super::{Action, LINE};
use crate::flow::{api, builtin::Builtin};
use crate::project::icons;
use crate::provider::probe::Detected;
use crate::provider::profile::{self, Kind, Profile};
use crate::render::{
    font::Atlas,
    layout::{self, NoteTone, Tone, Viewport},
};
use crate::text::buffer::{Buffer, Motion};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;

/// The task's lines that show at once; a longer task scrolls with its caret.
const TASK_LINES: usize = 3;
/// The room above and below the task's lines, and either side of them.
const TASK_PAD: f32 = 14.0;
const FIELD_INSET: f32 = 12.0;
/// The labels' column, on a page wide enough for one.
const LABEL: f32 = 104.0;
/// Narrower than this, each label is over its controls.
const STACK: f32 = 560.0;
/// The widest the check's field gets.
const CHECK_MOST: f32 = 640.0;
/// Between the rows.
const ROW_GAP: f32 = 14.0;
/// The most characters on one of the task's lines, which is drawn in
/// pieces of at most [`PIECE`]: a label is shaped only so far.
const LINE_CHARS: usize = 600;
const PIECE: usize = 80;

/// How deep in a folder its repositories are looked for, and how many are
/// listed at most.
const REPO_DEPTH: usize = 2;
const MOST_REPOS: usize = 50;
/// What is never looked in for one: what is built or fetched.
const NOT_LOOKED_IN: [&str; 2] = ["node_modules", "target"];

/// What of the composer has the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Task,
    Check,
    /// The mark of a repository in the folder, by its place.
    Repo(usize),
}

/// What saying yes to Claude comes with, under the question.
const WIDER: &str =
    "Claude, and anything it runs, can reach any site over HTTPS and use your login keychain.";

/// The repository a flow would work on, as last looked at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Repo {
    /// Nothing to look at: no folder is open.
    None,
    Checking,
    /// Its top folder.
    Top(PathBuf),
    /// Why the folder is no repository.
    Not(String),
}

/// What a look at a folder found: the top of the repository it is in, or
/// why it is in none, with the repositories in it.
pub type Look = Result<PathBuf, (String, Vec<PathBuf>)>;

/// Looks at `folder`. Blocking: a worker's.
pub fn look(folder: &Path) -> Look {
    crate::project::snapshot::top(folder).map_err(|why| (not_a_repo(&why), repos_under(folder)))
}

/// The Git repositories in `folder`, by name, at most [`REPO_DEPTH`] down
/// and [`MOST_REPOS`] of them. Links are not followed, and neither hidden
/// folders, what is built or fetched, nor a repository is looked in.
pub fn repos_under(folder: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut level = vec![folder.to_owned()];
    for _ in 0..REPO_DEPTH {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            let mut dirs: Vec<PathBuf> = entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|t| t.is_dir()))
                .filter(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    !name.starts_with('.') && !NOT_LOOKED_IN.contains(&name.as_ref())
                })
                .map(|entry| entry.path())
                .collect();
            dirs.sort();
            for dir in dirs {
                if dir.join(".git").symlink_metadata().is_ok() {
                    found.push(dir);
                } else {
                    next.push(dir);
                }
            }
        }
        level = next;
    }
    found.sort();
    found.truncate(MOST_REPOS);
    found
}

/// What is said of a folder git did not take as a repository: the usual
/// words when it is none, else git's own first line, so a failure for
/// another reason (access to the folder, its owner) is not hidden.
pub fn not_a_repo(git_said: &str) -> String {
    let first = git_said
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default();
    let first = first.strip_prefix("fatal: ").unwrap_or(first);
    if first.is_empty() || first.to_ascii_lowercase().contains("not a git repository") {
        return "Not a Git repository".to_owned();
    }
    let mut chars = first.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// How an agent stands on this Mac.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    SignedOut,
    Missing,
}

/// An agent as found on this Mac, said the way the composer shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub kind: Kind,
    pub ready: Ready,
    /// What a pointer resting on its chip is told.
    pub tip: String,
}

impl Agent {
    pub fn of(found: &Detected) -> Agent {
        let ready = match (&found.program, found.signed_in) {
            (None, _) => Ready::Missing,
            (Some(_), false) => Ready::SignedOut,
            (Some(_), true) => Ready::Yes,
        };
        let tip = match ready {
            Ready::Yes => {
                let mut tip = found
                    .version
                    .clone()
                    .unwrap_or_else(|| name(found.provider).into());
                if let Some(who) = &found.account {
                    tip += &format!(" \u{b7} {who}");
                }
                tip
            }
            Ready::SignedOut => format!("sign in: {}", sign_in(found.provider)),
            Ready::Missing => "not installed".into(),
        };
        Agent {
            kind: found.provider,
            ready,
            tip,
        }
    }
}

pub fn name(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "Claude",
        Kind::Codex => "Codex",
    }
}

/// The command that signs an agent in.
fn sign_in(kind: Kind) -> &'static str {
    match kind {
        Kind::Claude => "claude auth login",
        Kind::Codex => "codex login",
    }
}

/// The agent each role is given until another is chosen: the builder
/// Claude where it is ready, else Codex; the reviewer the other one where
/// it is ready, else the same. `None` where none is.
pub fn defaults(ready: &[Kind]) -> (Option<Kind>, Option<Kind>) {
    let builder = [Kind::Claude, Kind::Codex]
        .into_iter()
        .find(|k| ready.contains(k));
    let reviewer = builder
        .and_then(|b| ready.iter().copied().find(|k| *k != b))
        .or(builder);
    (builder, reviewer)
}

/// What a start is asked to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    pub kind: Builtin,
    pub repo: PathBuf,
    pub task: String,
    pub check: Option<String>,
    /// The agent for each role.
    pub roles: BTreeMap<String, Kind>,
    /// The other repositories it reads and does not change.
    pub context: Vec<PathBuf>,
    /// The folder a yes adds to a profile: the repository, or the folder
    /// that holds it and the ones it reads, so one yes covers them all.
    pub allow: PathBuf,
}

impl Ask {
    /// Where its agents work or read.
    fn places(&self) -> Vec<PathBuf> {
        std::iter::once(&self.repo)
            .chain(&self.context)
            .cloned()
            .collect()
    }

    /// The agents it uses, each once, in the order of its roles.
    fn kinds(&self) -> Vec<Kind> {
        let mut kinds: Vec<Kind> = Vec::new();
        for kind in self.roles.values() {
            if !kinds.contains(kind) {
                kinds.push(*kind);
            }
        }
        kinds
    }
}

/// What a start came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begun {
    Started {
        id: String,
        without_changes: bool,
    },
    /// These agents have no profile yet that may work on the repository, or
    /// none that agrees to the sandbox it gets.
    Allow(Vec<Kind>),
}

/// The profile each of `kinds` works in `places` as: one of its own that
/// allows all of them, the usual login (no `config_dir`) first. Or the kinds
/// that have none, or where that one has not agreed to the sandbox it gets:
/// another account is not taken in its place.
pub fn choose(
    profiles: &[Profile],
    places: &[PathBuf],
    kinds: &[Kind],
) -> Result<Vec<(Kind, String)>, Vec<Kind>> {
    let mut chosen = Vec::new();
    let mut missing = Vec::new();
    for kind in kinds {
        let allowing: Vec<&Profile> = (profiles.iter())
            .filter(|p| p.provider == *kind && places.iter().all(|place| p.allows(place)))
            .collect();
        let usual = allowing.iter().find(|p| p.config_dir.is_none());
        match usual.or(allowing.first()).filter(|p| p.agrees().is_ok()) {
            Some(profile) => chosen.push((*kind, profile.id.clone())),
            None => missing.push(*kind),
        }
    }
    if missing.is_empty() {
        Ok(chosen)
    } else {
        Err(missing)
    }
}

/// Begins `ask`. Without `allow`, an agent with no profile for the
/// repository and what it reads stops it before anything is written; with
/// it, the folder of `ask.allow` is added to the profile of each such agent
/// first. Blocking: a worker's.
pub fn begin(ask: &Ask, allow: bool) -> Result<Begun, String> {
    let path = profile::path().ok_or("there is no home folder")?;
    let profiles = profile::load(&path).map_err(|e| e.join("; "))?;
    let kinds = ask.kinds();
    let places = ask.places();
    let chosen = match choose(&profiles, &places, &kinds) {
        Ok(chosen) => chosen,
        Err(missing) if !allow => return Ok(Begun::Allow(missing)),
        Err(missing) => {
            let mut chosen = Vec::new();
            for kind in &kinds {
                let id = if missing.contains(kind) {
                    profile::allow(*kind, &ask.allow)?
                } else {
                    let (_, id) = choose(&profiles, &places, &[*kind])
                        .map_err(|_| "a profile changed meanwhile")?
                        .remove(0);
                    id
                };
                chosen.push((*kind, id));
            }
            chosen
        }
    };
    let roles: BTreeMap<String, String> = (ask.roles.iter())
        .filter_map(|(role, kind)| {
            let id = chosen.iter().find(|(k, _)| k == kind)?.1.clone();
            Some((role.clone(), id))
        })
        .collect();
    let store = api::open()?;
    let started = api::start_builtin(
        &store,
        ask.kind,
        &ask.repo,
        &ask.context,
        &ask.task,
        ask.check.clone(),
        &roles,
    )
    .map_err(said)?;
    Ok(Begun::Started {
        id: started.id,
        without_changes: started.without_changes,
    })
}

fn said(error: api::Error) -> String {
    match error {
        api::Error::NoAnswer => "its runner has not answered yet".into(),
        api::Error::NotAgreed => "the flow was changed since you agreed to it".into(),
        api::Error::Unbound(role) => format!("nobody is named for the role {role}"),
        api::Error::Said(why) => why,
    }
}

/// The run a start began, as the window is told it.
pub struct Started {
    pub id: String,
    pub without_changes: bool,
}

pub struct Composer {
    pub task: Buffer,
    pub check: Buffer,
    pub focus: Option<Field>,
    pub kind: Builtin,
    /// The roles of `kind`, in the order they work.
    roles: Vec<String>,
    /// The folder the repository is looked for in, and whether it was
    /// chosen here rather than being the window's.
    pub folder: Option<PathBuf>,
    pub chosen: bool,
    pub repo: Repo,
    repo_reading: Option<(PathBuf, mpsc::Receiver<Look>)>,
    /// The repositories in the folder, when it is in none, by name.
    repos: Vec<PathBuf>,
    /// The one of them a change or a fix changes, by its place. The others
    /// are read.
    changing: Option<usize>,
    /// The agents as last found, `None` before the first answer.
    agents: Option<Vec<Agent>>,
    detecting: Option<mpsc::Receiver<Vec<Detected>>>,
    /// The agent chosen for a role, by a press.
    picks: BTreeMap<String, Kind>,
    /// The agents that wait for a yes before they may work in the
    /// repository.
    pub confirm: Option<Vec<Kind>>,
    starting: Option<mpsc::Receiver<Result<Begun, String>>>,
    pub error: Option<String>,
    /// The run just begun, chosen once the list has it.
    pub started: Option<String>,
    /// The task cut into lines, by where each starts: for which text and
    /// which width.
    wrap: Option<(String, f32, Vec<usize>)>,
    /// The first of the task's lines that shows.
    top: usize,
    /// Where the task's lines and the check's text were drawn.
    task_at: Option<Viewport>,
    pub check_at: Option<Viewport>,
}

impl Default for Composer {
    fn default() -> Composer {
        Composer {
            task: Buffer::new(),
            check: Buffer::new(),
            focus: None,
            kind: Builtin::Change,
            roles: Builtin::Change.roles(),
            folder: None,
            chosen: false,
            repo: Repo::None,
            repo_reading: None,
            repos: Vec::new(),
            changing: None,
            agents: None,
            detecting: None,
            picks: BTreeMap::new(),
            confirm: None,
            starting: None,
            error: None,
            started: None,
            wrap: None,
            top: 0,
            task_at: None,
            check_at: None,
        }
    }
}

impl Composer {
    pub fn can_use_example(&self) -> bool {
        self.task.rope.len_bytes() == 0 && !self.starting() && self.confirm.is_none()
    }

    /// Never replace an existing draft, even if a click arrives after typing.
    pub fn use_example(&mut self) {
        if !self.can_use_example() {
            return;
        }
        self.task.insert(super::start::example(self.kind));
        self.focus = Some(Field::Task);
        self.error = None;
    }

    pub fn set_kind(&mut self, kind: Builtin) {
        if kind == self.kind {
            return;
        }
        self.kind = kind;
        self.roles = kind.roles();
        self.confirm = None;
        let gone = match self.focus {
            Some(Field::Check) => !kind.checks(),
            Some(Field::Repo(_)) => !self.marks(),
            _ => false,
        };
        if gone {
            self.focus = Some(Field::Task);
        }
    }

    /// Set to `kind` on the repository `repo` is in, with `task` written
    /// and the keys in it, its start in view. Nothing starts until Start is
    /// pressed; the window looks at the repository.
    pub fn prefill(&mut self, kind: Builtin, repo: PathBuf, task: &str) {
        self.set_kind(kind);
        self.check = Buffer::new();
        self.task = Buffer::from_text(task);
        self.task.place_cursor(0, Motion::Move);
        self.wrap = None;
        self.top = 0;
        self.error = None;
        self.choose_folder(repo);
        self.focus = Some(Field::Task);
    }

    /// The field that has the keys.
    pub fn field(&self) -> Option<&Buffer> {
        match self.focus? {
            Field::Task => Some(&self.task),
            Field::Check => Some(&self.check),
            Field::Repo(_) => None,
        }
    }

    pub fn field_mut(&mut self) -> Option<&mut Buffer> {
        match self.focus? {
            Field::Task => Some(&mut self.task),
            Field::Check => Some(&mut self.check),
            Field::Repo(_) => None,
        }
    }

    /// Tab: the task, the check and the marks of the repositories, around.
    pub fn focus_next(&mut self) {
        let marks = self.marks().then_some(Field::Repo(0));
        self.focus = match self.focus {
            Some(Field::Task) if self.kind.checks() => Some(Field::Check),
            Some(Field::Task | Field::Check) if marks.is_some() => marks,
            _ => Some(Field::Task),
        };
    }

    // ---- the repositories in a folder ------------------------------------

    /// Whether the repositories in the folder are each to be marked: for a
    /// flow that changes one, in a folder that is in none.
    pub fn marks(&self) -> bool {
        self.kind != Builtin::Review && matches!(self.repo, Repo::Not(_)) && !self.repos.is_empty()
    }

    /// Whether a mark has the keys.
    pub fn marking(&self) -> bool {
        matches!(self.focus, Some(Field::Repo(_))) && self.marks()
    }

    /// Marks the repository at `n` to be changed, which leaves the one that
    /// was to be read; or to be read.
    pub fn mark(&mut self, n: usize, change: bool) {
        if n >= self.repos.len() {
            return;
        }
        if change {
            self.changing = Some(n);
        } else if self.changing == Some(n) {
            self.changing = None;
        }
        self.confirm = None;
    }

    /// Up or Down the marks, from the one that has the keys.
    pub fn move_mark(&mut self, by: isize) {
        if let Some(Field::Repo(n)) = self.focus {
            let last = self.repos.len().saturating_sub(1);
            let n = n.saturating_add_signed(by).min(last);
            self.focus = Some(Field::Repo(n));
        }
    }

    /// Space or Return on the mark that has the keys: changed, or read
    /// again. Left reads it and Right changes it.
    pub fn press_mark(&mut self, change: Option<bool>) {
        if let Some(Field::Repo(n)) = self.focus {
            let change = change.unwrap_or(self.changing != Some(n));
            self.mark(n, change);
        }
    }

    /// The name of a repository in the folder: where it is in it.
    fn repo_name(&self, repo: &Path) -> String {
        match self
            .folder
            .as_deref()
            .and_then(|f| repo.strip_prefix(f).ok())
        {
            Some(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
            _ => file_name(repo),
        }
    }

    // ---- the repository ---------------------------------------------------

    /// The folder to look in, unless one was chosen here. Whether it is to
    /// be looked at. A folder that was not found to be a repository is
    /// looked at again: git can fail once for a reason that passes.
    pub fn follow_folder(&mut self, folder: Option<PathBuf>) -> bool {
        let known = !matches!(self.repo, Repo::None | Repo::Not(_));
        if self.chosen || folder == self.folder && known {
            return false;
        }
        self.folder = folder;
        self.repo = Repo::None;
        self.forget_repos();
        self.folder.is_some()
    }

    /// The folder chosen here.
    pub fn choose_folder(&mut self, folder: PathBuf) {
        if self.folder.as_ref() != Some(&folder) {
            self.forget_repos();
        }
        self.folder = Some(folder);
        self.chosen = true;
        self.confirm = None;
    }

    fn forget_repos(&mut self) {
        self.repos.clear();
        self.changing = None;
        if matches!(self.focus, Some(Field::Repo(_))) {
            self.focus = Some(Field::Task);
        }
    }

    pub fn expect_repo(&mut self, folder: PathBuf, answer: mpsc::Receiver<Look>) {
        self.repo = Repo::Checking;
        self.repo_reading = Some((folder, answer));
    }

    // ---- the agents ----------------------------------------------------

    pub fn detecting(&self) -> bool {
        self.detecting.is_some()
    }

    pub fn expect_agents(&mut self, answer: mpsc::Receiver<Vec<Detected>>) {
        self.detecting = Some(answer);
    }

    pub fn take_agents(&mut self, found: &[Detected]) {
        self.agents = Some(found.iter().map(Agent::of).collect());
    }

    fn ready(&self) -> Vec<Kind> {
        (self.agents.iter().flatten())
            .filter(|a| a.ready == Ready::Yes)
            .map(|a| a.kind)
            .collect()
    }

    /// The agent `role` is given: the one chosen while it is ready, else
    /// the default.
    pub fn agent_for(&self, role: &str) -> Option<Kind> {
        let ready = self.ready();
        if let Some(kind) = self.picks.get(role).filter(|k| ready.contains(k)) {
            return Some(*kind);
        }
        let (builder, reviewer) = defaults(&ready);
        if role == "builder" { builder } else { reviewer }
    }

    pub fn pick(&mut self, role: usize, kind: Kind) {
        if let Some(role) = self.roles.get(role) {
            self.picks.insert(role.clone(), kind);
            self.confirm = None;
        }
    }

    // ---- the start -----------------------------------------------------

    pub fn starting(&self) -> bool {
        self.starting.is_some()
    }

    /// What a start would ask, or why there can be none now.
    pub fn ask(&self) -> Result<Ask, &'static str> {
        if self.starting() {
            return Err("Starting");
        }
        let task = self.task.rope.to_string().trim().to_owned();
        if task.is_empty() {
            return Err("Enter a task or use an example");
        }
        let (repo, context, allow) = match (&self.repo, &self.folder) {
            (Repo::Top(top), _) => (top.clone(), Vec::new(), top.clone()),
            (Repo::Checking, _) => return Err("The folder is being looked at"),
            // A review only reads, so any folder will do.
            (Repo::Not(_), Some(folder)) if self.kind == Builtin::Review => {
                (folder.clone(), Vec::new(), folder.clone())
            }
            _ if self.kind == Builtin::Review => return Err("Choose a folder first"),
            // One repository in it is changed, and the others read.
            (Repo::Not(_), Some(folder)) if !self.repos.is_empty() => {
                let n = (self.changing)
                    .filter(|n| *n < self.repos.len())
                    .ok_or("Mark the repository to change")?;
                let context = (self.repos.iter().enumerate())
                    .filter(|(at, _)| *at != n)
                    .map(|(_, repo)| repo.clone())
                    .collect();
                (self.repos[n].clone(), context, folder.clone())
            }
            _ => return Err("Choose a Git repository first"),
        };
        let mut roles = BTreeMap::new();
        for role in &self.roles {
            let kind = self
                .agent_for(role)
                .ok_or("No agent is ready on this Mac")?;
            roles.insert(role.clone(), kind);
        }
        let check = (self.kind.checks())
            .then(|| self.check.rope.to_string().trim().to_owned())
            .filter(|c| !c.is_empty());
        Ok(Ask {
            kind: self.kind,
            repo,
            task,
            check,
            roles,
            context,
            allow,
        })
    }

    pub fn expect_start(&mut self, answer: mpsc::Receiver<Result<Begun, String>>) {
        self.error = None;
        self.confirm = None;
        self.starting = Some(answer);
    }

    /// What a start came to. The run, when it began: the task is cleared
    /// and the run is chosen once the list has it.
    pub fn take_begun(&mut self, begun: Result<Begun, String>) -> Option<Started> {
        match begun {
            Ok(Begun::Started {
                id,
                without_changes,
            }) => {
                self.task = Buffer::new();
                self.check = Buffer::new();
                self.wrap = None;
                self.top = 0;
                self.focus = None;
                self.started = Some(id.clone());
                Some(Started {
                    id,
                    without_changes,
                })
            }
            Ok(Begun::Allow(kinds)) => {
                self.confirm = Some(kinds);
                None
            }
            Err(why) => {
                self.error = Some(why);
                None
            }
        }
    }

    pub fn cancel_confirm(&mut self) {
        self.confirm = None;
    }

    /// Takes what the workers sent. Whether anything was there, and the
    /// run a start began.
    pub fn poll(&mut self) -> (bool, Option<Started>) {
        let mut any = false;
        if let Some((folder, reading)) = &self.repo_reading {
            let answer = match reading.try_recv() {
                Ok(answer) => Some(answer),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Some(Err(("the look stopped".into(), Vec::new())))
                }
            };
            if let Some(answer) = answer {
                // Another folder was chosen meanwhile: its own look follows.
                if self.folder.as_ref() == Some(folder) {
                    let (repo, repos) = match answer {
                        Ok(top) => (Repo::Top(top), Vec::new()),
                        Err((why, repos)) => (Repo::Not(why), repos),
                    };
                    // The same folder looked at again keeps its mark.
                    if repos != self.repos {
                        self.forget_repos();
                        self.repos = repos;
                    }
                    self.repo = repo;
                }
                self.repo_reading = None;
                any = true;
            }
        }
        if let Some(detecting) = &self.detecting {
            let found = match detecting.try_recv() {
                Ok(found) => Some(found),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Vec::new()),
            };
            if let Some(found) = found {
                self.detecting = None;
                self.take_agents(&found);
                any = true;
            }
        }
        let mut started = None;
        if let Some(starting) = &self.starting {
            let begun = match starting.try_recv() {
                Ok(begun) => Some(begun),
                Err(mpsc::TryRecvError::Empty) => None,
                Err(mpsc::TryRecvError::Disconnected) => Some(Err("the start stopped".into())),
            };
            if let Some(begun) = begun {
                self.starting = None;
                started = self.take_begun(begun);
                any = true;
            }
        }
        (any, started)
    }

    // ---- the task's lines ------------------------------------------------

    /// Where each of the task's lines starts, at `width`.
    fn starts(&mut self, atlas: &mut Atlas, width: f32) -> &[usize] {
        let text = self.task.rope.to_string();
        if self
            .wrap
            .as_ref()
            .is_none_or(|(of, at, _)| *of != text || *at != width)
        {
            let starts = wrap(atlas, &text, width);
            self.wrap = Some((text, width, starts));
        }
        self.wrap.as_ref().map_or(&[], |(_, _, s)| s)
    }

    /// Puts the task's caret where `(x, y)` is, as last drawn.
    pub fn place(&mut self, atlas: &mut Atlas, x: f32, y: f32) {
        let Some(at) = self.task_at else {
            return;
        };
        let starts = self.starts(atlas, at.width).to_vec();
        let row = ((y - at.y) / LINE).floor().max(0.0) as usize;
        let line = (self.top + row).min(starts.len() - 1);
        let byte = self.byte_at(atlas, &starts, line, x - at.x);
        self.task.place_cursor(byte, Motion::Move);
    }

    /// Up or Down a line of the task, at the same place across; past its
    /// first or last line, to its start or end.
    pub fn vertical(&mut self, atlas: &mut Atlas, by: isize, motion: Motion) {
        let Some(at) = self.task_at else {
            return;
        };
        let starts = self.starts(atlas, at.width).to_vec();
        let text = self.task.rope.to_string();
        let cursor = self.task.cursor();
        let line = line_of(&starts, cursor);
        let Some(to) = line.checked_add_signed(by).filter(|to| *to < starts.len()) else {
            let end = if by < 0 { 0 } else { text.len() };
            self.task.place_cursor(end, motion);
            return;
        };
        let from = starts[line];
        let x = caret_x(
            atlas,
            &text[from..line_end(&starts, line, &text)],
            cursor - from,
        );
        let byte = self.byte_at(atlas, &starts, to, x);
        self.task.place_cursor(byte, motion);
    }

    fn byte_at(&self, atlas: &mut Atlas, starts: &[usize], line: usize, x: f32) -> usize {
        let text = self.task.rope.to_string();
        let (from, to) = (starts[line], line_end(starts, line, &text));
        let shown = &text[from..to];
        let mut byte = from + byte_at_x(atlas, shown, x);
        // A line broken at a space ends before it: its end is the next
        // one's start.
        if line + 1 < starts.len() && byte >= to {
            byte = shown.trim_end_matches(' ').len() + from;
        }
        byte
    }

    // ---- the drawing -----------------------------------------------------

    /// Draws the composer from `y`; where it ends.
    pub fn draw(&mut self, pen: &mut Pen, y: f32) -> f32 {
        let theme = pen.theme;
        let stacked = pen.width < STACK;
        let y = super::start::heading(pen, y);
        let y = super::start::kinds(pen, y, self.kind);
        let mut y = super::start::task_label(pen, y + 14.0, self.kind, self.can_use_example());

        // The task, across the page.
        let height = TASK_LINES as f32 * LINE + TASK_PAD * 2.0;
        let field = pen.row(y, height);
        let inner = Viewport {
            x: field.x + FIELD_INSET,
            y: field.y + TASK_PAD,
            width: (field.width - FIELD_INSET * 2.0).max(0.0),
            height: TASK_LINES as f32 * LINE,
        };
        self.task_at = Some(inner);
        if pen.shows(y, height) {
            field_box(pen, field, self.focus == Some(Field::Task));
            self.draw_task(pen, inner);
            layout::hotspot(field, layout::Cursor::Text, None);
            pen.hits.push((field, Action::Task));
        }
        y += height + 16.0;

        // The repository.
        let (x, row_y) = label(
            pen,
            y,
            if self.kind == Builtin::Review {
                "Folder"
            } else {
                "Repository"
            },
            stacked,
        );
        if pen.shows(row_y, layout::UI_CONTROL) {
            self.draw_repo(pen, x, row_y);
        }
        y = row_y + layout::UI_CONTROL + ROW_GAP;
        if self.marks() {
            y = self.draw_marks(pen, y, stacked);
        }

        // The check, for the flows that run one.
        self.check_at = None;
        if self.kind.checks() {
            let (x, row_y) = label(pen, y, "Test command", stacked);
            let room = (pen.x + pen.width - x).max(0.0);
            let field = Viewport {
                x,
                y: row_y,
                width: room.min(CHECK_MOST),
                height: layout::UI_CONTROL,
            };
            let inner = Viewport {
                x: field.x + FIELD_INSET,
                width: (field.width - FIELD_INSET * 2.0).max(0.0),
                ..field
            };
            self.check_at = Some(inner);
            if pen.shows(row_y, layout::UI_CONTROL) {
                let focused = self.focus == Some(Field::Check);
                field_box(pen, field, focused);
                let text = self.check.rope.to_string();
                layout::push_ui_field(
                    pen.out,
                    pen.atlas,
                    inner,
                    (6.0, field.height - 12.0),
                    &layout::UiField {
                        text: &text,
                        cursor: self.check.cursor(),
                        selection: self.check.selection(),
                        placeholder: "Optional · e.g. cargo test or npm test",
                        focused,
                    },
                    theme,
                );
                layout::hotspot(field, layout::Cursor::Text, None);
                pen.hits.push((field, Action::Check));
            }
            y = row_y + layout::UI_CONTROL + ROW_GAP;
        }

        // An agent for each role.
        for (n, role) in self.roles.clone().iter().enumerate() {
            let (x, row_y) = label(pen, y, &title_case(role), stacked);
            y = self.draw_chips(pen, x, row_y, n, role) + ROW_GAP;
        }
        if let Some(note) = self.agents_note() {
            let lines = layout::wrap_words(pen.atlas, &note, pen.width);
            y = pen.lines(y - 4.0, &lines, theme.status_text) + 4.0;
            let rect = Viewport {
                width: 128.0_f32.min(pen.width),
                ..pen.row(y, layout::UI_CONTROL)
            };
            if pen.shows(y, rect.height) {
                layout::Button::new(rect)
                    .label("Check again")
                    .icon(icons::REFRESH)
                    .tip("Check which agents are installed and signed in")
                    .draw(pen.out, pen.atlas, theme);
                pen.hits.push((rect, Action::RefreshAgents));
            }
            y += rect.height + ROW_GAP;
        }

        // Start, or the yes it waits for.
        y += 6.0;
        y = match self.confirm.clone() {
            Some(kinds) => self.draw_confirm(pen, y, &kinds),
            None => self.draw_start(pen, y),
        };
        if let Some(why) = &self.error {
            let row = pen.row(y - layout::UI_CONTROL, layout::UI_CONTROL);
            let note = layout::FieldNote {
                text: why,
                tone: NoteTone::Error,
            };
            if pen.shows(row.y, layout::UI_CONTROL + layout::FIELD_NOTE + 4.0) {
                layout::push_field_note(pen.out, pen.atlas, row, pen.page, note, theme);
            }
            y += layout::FIELD_NOTE + 4.0;
        }
        y
    }

    fn draw_task(&mut self, pen: &mut Pen, inner: Viewport) {
        let theme = pen.theme;
        let focused = self.focus == Some(Field::Task);
        let text = self.task.rope.to_string();
        let row = |n: usize| Viewport {
            y: inner.y + n as f32 * LINE,
            height: LINE,
            ..inner
        };
        if text.is_empty() {
            let first = row(0);
            layout::push_ui_text_elided(
                pen.out,
                pen.atlas,
                first,
                match self.kind {
                    Builtin::Change => "Describe the feature and how you’ll know it works.",
                    Builtin::Fix => {
                        "Include reproduction steps, the error and the expected behavior."
                    }
                    Builtin::Review => {
                        "Name the files or behavior to inspect. You’ll get findings with file locations."
                    }
                },
                theme.status_text,
            );
            if focused {
                caret(pen, first, 0.0);
            }
            return;
        }
        let starts = self.starts(pen.atlas, inner.width).to_vec();
        let cursor = self.task.cursor();
        let at = line_of(&starts, cursor);
        if at < self.top {
            self.top = at;
        } else if at >= self.top + TASK_LINES {
            self.top = at + 1 - TASK_LINES;
        }
        self.top = self.top.min(starts.len().saturating_sub(TASK_LINES));
        let selection = self.task.selection();
        for (n, line) in (self.top..starts.len()).take(TASK_LINES).enumerate() {
            let (from, to) = (starts[line], line_end(&starts, line, &text));
            let shown = &text[from..to];
            let rect = row(n);
            if let Some(range) = &selection {
                let (a, b) = (range.start.clamp(from, to), range.end.clamp(from, to));
                if a < b {
                    let x0 = caret_x(pen.atlas, shown, a - from).min(rect.width);
                    let x1 = caret_x(pen.atlas, shown, b - from).min(rect.width);
                    layout::push_rect(
                        pen.out,
                        pen.atlas,
                        [rect.x + x0, rect.y + 2.0],
                        [(x1 - x0).max(0.0), LINE - 4.0],
                        theme.selection,
                    );
                }
            }
            let mut x = rect.x;
            for (_, piece) in pieces(shown) {
                let w = layout::ui_text_width(pen.atlas, piece);
                let at = Viewport {
                    x,
                    width: (rect.x + rect.width - x).max(0.0),
                    ..rect
                };
                layout::push_ui_field_text(pen.out, pen.atlas, at, piece, theme.text);
                x += w;
            }
            if focused && line == at {
                let x = caret_x(pen.atlas, shown, cursor - from).min(rect.width);
                caret(pen, rect, x);
            }
        }
    }

    fn draw_repo(&self, pen: &mut Pen, x: f32, y: f32) {
        let theme = pen.theme;
        let row = Viewport {
            x,
            y,
            width: (pen.x + pen.width - x).max(0.0),
            height: layout::UI_CONTROL,
        };
        let button = layout::Button::new(row)
            .label(if self.folder.is_some() {
                "Change…"
            } else {
                "Choose folder…"
            })
            .tip("Choose a folder or repository");
        let button_w = button.content_width(pen.atlas, layout::UI_INSET).round();
        let room = (row.width - button_w - 16.0).max(0.0);
        let mut at = x;
        match &self.repo {
            Repo::Checking => {
                let bar = Viewport {
                    width: room.min(240.0),
                    ..row
                };
                layout::push_skeleton_row(pen.out, bar, 0.0, (1.0, 0.0), false, theme);
                at += bar.width;
            }
            Repo::Top(top) => at += place(pen, row, room, top, None),
            Repo::Not(_) if self.marks() => {
                let folder = self.folder.clone().unwrap_or_default();
                let said = match self.repos.len() {
                    1 => "Folder with 1 repository".to_owned(),
                    n => format!("Folder with {n} repositories"),
                };
                at += place(pen, row, room, &folder, Some((&said, theme.status_text)));
            }
            // A review reads it as it is: nothing is wrong with it.
            Repo::Not(_) if self.kind == Builtin::Review && self.folder.is_some() => {
                let folder = self.folder.clone().unwrap_or_default();
                let tag = ("Folder, read only", theme.status_text);
                at += place(pen, row, room, &folder, Some(tag));
            }
            Repo::Not(_) | Repo::None => {
                let folder = self.folder.clone().unwrap_or_default();
                let why = match &self.repo {
                    Repo::Not(why) if !why.is_empty() => why.as_str(),
                    Repo::None => "No folder is open",
                    _ => "Not a Git repository",
                };
                at += place(pen, row, room, &folder, Some((why, theme.diff_removed)));
            }
        }
        let rect = Viewport {
            x: at + 16.0,
            width: button_w.min(row.width),
            ..row
        };
        layout::Button { rect, ..button }.draw(pen.out, pen.atlas, theme);
        pen.hits.push((rect, Action::ChooseRepo));
    }

    /// A row for each repository in the folder, with its mark: read, or
    /// changed. Then what the marks come to. Where they end.
    fn draw_marks(&self, pen: &mut Pen, y: f32, stacked: bool) -> f32 {
        let theme = pen.theme;
        let (x, mut row_y) = label(pen, y, "Repositories", stacked);
        let words = ["Read", "Change"];
        let w = words
            .iter()
            .map(|word| layout::ui_text_width(pen.atlas, word))
            .fold(0.0f32, f32::max);
        let w = (w + 28.0).round();
        for (n, repo) in self.repos.iter().enumerate() {
            if pen.shows(row_y, layout::UI_CONTROL) {
                let change = self.changing == Some(n);
                let cells: Vec<(Viewport, bool)> = [false, true]
                    .iter()
                    .enumerate()
                    .map(|(i, on)| {
                        let rect = Viewport {
                            x: x + w * i as f32,
                            y: row_y,
                            width: w,
                            height: layout::UI_CONTROL,
                        };
                        (rect, *on)
                    })
                    .collect();
                let segments: Vec<layout::Segment> = (cells.iter().zip(words))
                    .map(|((rect, on), word)| layout::Segment::new(*rect, word).on(*on == change))
                    .collect();
                if self.focus == Some(Field::Repo(n)) {
                    // The ring is filled: the page covers it but for its edge.
                    let both = Viewport {
                        x,
                        y: row_y,
                        width: w * 2.0,
                        height: layout::UI_CONTROL,
                    };
                    layout::push_focus_ring(pen.out, both, layout::UI_RADIUS, 1.5, theme);
                    let page = theme.background.map(|c| c as f32);
                    layout::push_rounded_rect(pen.out, both, layout::UI_RADIUS, page);
                }
                layout::push_segmented(pen.out, pen.atlas, &segments, theme);
                for (rect, on) in &cells {
                    pen.hits.push((*rect, Action::Mark(n, *on)));
                }
                let name = Viewport {
                    x: x + w * 2.0 + 14.0,
                    y: row_y,
                    width: (pen.x + pen.width - x - w * 2.0 - 14.0).max(0.0),
                    height: layout::UI_CONTROL,
                };
                let colour = if change {
                    theme.text
                } else {
                    theme.status_text
                };
                layout::push_ui_text_elided(
                    pen.out,
                    pen.atlas,
                    name,
                    &self.repo_name(repo),
                    colour,
                );
            }
            row_y += layout::UI_CONTROL + 6.0;
        }
        let said = match self.changing.and_then(|n| self.repos.get(n)) {
            Some(repo) => format!(
                "The agent changes {} and only reads the others.",
                self.repo_name(repo)
            ),
            None => "Mark the repository to change; the agent only reads the others.".to_owned(),
        };
        let colour = match self.changing {
            Some(_) => theme.status_text,
            None => theme.diff_modified,
        };
        // Under the marks, as the other controls' notes are.
        let note = |pen: &mut Pen, y: f32, text: &str, colour: [f32; 4]| {
            if pen.shows(y, LINE) {
                let row = Viewport {
                    x,
                    y,
                    width: (pen.x + pen.width - x).max(0.0),
                    height: LINE,
                };
                layout::push_ui_text_elided(pen.out, pen.atlas, row, text, colour);
            }
            y + LINE
        };
        let row_y = note(pen, row_y, &said, colour);
        let later = "Choose one repository to edit. The agent can read the others for context.";
        note(pen, row_y, later, theme.status_text) + ROW_GAP
    }

    /// The chips of the agents for the role at `n`; where they end.
    fn draw_chips(&self, pen: &mut Pen, x: f32, y: f32, n: usize, role: &str) -> f32 {
        let theme = pen.theme;
        let right = pen.x + pen.width;
        let mut row_y = y;
        let mut at = x;
        let mut place = |pen: &mut Pen, w: f32| {
            if at > x && at + w > right {
                at = x;
                row_y += layout::UI_CONTROL + 6.0;
            }
            let rect = Viewport {
                x: at,
                y: row_y,
                width: w.min(right - x),
                height: layout::UI_CONTROL,
            };
            at += w + 6.0;
            (rect, pen.shows(rect.y, rect.height))
        };
        let Some(agents) = &self.agents else {
            // Being looked for.
            for _ in 0..2 {
                let (rect, shows) = place(pen, 84.0);
                if shows {
                    let bar = Viewport {
                        x: rect.x + 10.0,
                        width: (rect.width - 20.0).max(0.0),
                        ..rect
                    };
                    layout::push_rounded_rect(pen.out, rect, layout::UI_RADIUS, theme.tab_hover);
                    layout::push_skeleton_row(pen.out, bar, 0.0, (1.0, 0.0), false, theme);
                }
            }
            return row_y + layout::UI_CONTROL;
        };
        let chosen = self.agent_for(role);
        for agent in agents {
            let ready = agent.ready == Ready::Yes;
            let mut chip = layout::Button::new(Viewport::new(0.0, layout::UI_CONTROL))
                .label(name(agent.kind))
                .on(ready && chosen == Some(agent.kind))
                .enabled(ready)
                .tip(&agent.tip);
            chip = match agent.ready {
                Ready::Yes => chip,
                Ready::SignedOut => chip.hint("sign in"),
                Ready::Missing => chip.hint("not installed"),
            };
            let w = chip.content_width(pen.atlas, layout::UI_INSET).round();
            let (rect, shows) = place(pen, w);
            if shows {
                layout::Button {
                    rect: Viewport {
                        height: layout::UI_CONTROL,
                        ..rect
                    },
                    ..chip
                }
                .radius(layout::UI_RADIUS)
                .draw(pen.out, pen.atlas, theme);
                if ready {
                    pen.hits.push((rect, Action::Agent(n, agent.kind)));
                }
            }
        }
        row_y + layout::UI_CONTROL
    }

    /// What is worth a line under the agents: none ready, or one to sign
    /// in.
    fn agents_note(&self) -> Option<String> {
        let agents = self.agents.as_ref()?;
        if agents.iter().any(|a| a.ready == Ready::Yes) {
            return None;
        }
        if let Some(out) = agents.iter().find(|a| a.ready == Ready::SignedOut) {
            return Some(format!(
                "{} is installed but not signed in: run {} in a terminal, then come back to Flows.",
                name(out.kind),
                sign_in(out.kind)
            ));
        }
        Some("Install Claude Code or Codex on this Mac and sign in to start a flow.".into())
    }

    fn draw_start(&self, pen: &mut Pen, y: f32) -> f32 {
        let theme = pen.theme;
        let can = self.ask();
        let label = if self.starting() {
            "Starting…"
        } else {
            match self.kind {
                Builtin::Review => "Start review",
                Builtin::Fix => "Start fix",
                Builtin::Change => "Start change",
            }
        };
        let plan = super::start::plan(self.kind, !self.check.rope.to_string().trim().is_empty());
        let next = match &can {
            Err(why) => *why,
            Ok(_) if self.kind == Builtin::Review => {
                "Read-only review. You’ll get a report with file locations."
            }
            Ok(_) => "Agents work in a separate Git worktree. Only you can approve a commit.",
        };
        let wide = pen.width >= 620.0;
        let room = if wide { pen.width - 170.0 } else { pen.width };
        let lines = layout::wrap_words(pen.atlas, next, room);
        let info = layout::wrap_words(pen.atlas, plan, room);
        if pen.shows(y, 1.0) {
            layout::push_rounded_rect(pen.out, pen.row(y, 1.0), 0.0, theme.hairline);
        }
        let top = y + 14.0;
        let end = pen.lines(top, &info, theme.text);
        let end = pen.lines(end + 2.0, &lines, theme.status_text);
        let width = if wide { 154.0 } else { pen.width };
        let rect = Viewport {
            x: pen.x + pen.width - width,
            y: if wide { top + 6.0 } else { end + 10.0 },
            width,
            height: 32.0,
        };
        if pen.shows(rect.y, rect.height) {
            layout::Button::new(rect)
                .label(label)
                .icon(icons::ARROW_UP)
                .tone(Tone::Primary)
                .enabled(can.is_ok())
                .tip(can.as_ref().err().copied().unwrap_or("Start this flow  ⌘↩"))
                .draw(pen.out, pen.atlas, theme);
            pen.hits.push((rect, Action::Start));
            if self.starting() {
                layout::push_progress(
                    pen.out,
                    pen.atlas,
                    Viewport {
                        y: rect.y + rect.height + 4.0,
                        height: 2.0,
                        ..rect
                    },
                    theme,
                );
            }
        }
        end.max(rect.y + rect.height)
    }

    fn draw_confirm(&self, pen: &mut Pen, y: f32, kinds: &[Kind]) -> f32 {
        let theme = pen.theme;
        let place = match (&self.repo, &self.folder) {
            (Repo::Top(top), _) => shortened(top),
            (_, Some(folder)) => shortened(folder),
            _ => String::new(),
        };
        let who: Vec<&str> = kinds.iter().map(|k| name(*k)).collect();
        let (who, their) = match who.as_slice() {
            [one] => (one.to_string(), "its profile"),
            _ => (who.join(" and "), "their profiles"),
        };
        let ask = format!(
            "Allow {who} to work in {place}? crc saves this folder in {their} in profiles.toml."
        );
        let width = (pen.width - 32.0).max(1.0);
        let lines = layout::wrap_words(pen.atlas, &ask, width);
        let warning = if kinds.contains(&Kind::Claude) {
            layout::wrap_words(pen.atlas, WIDER, width)
        } else {
            Vec::new()
        };
        let body = LINE * (lines.len() + warning.len()) as f32;
        let card = pen.row(y, body + layout::UI_CONTROL + 40.0);
        if !pen.shows(card.y, card.height) {
            return card.y + card.height;
        }
        layout::push_card(pen.out, card, theme);
        let next = super::paragraph(
            &lines,
            pen.x + 16.0,
            y + 12.0,
            width,
            pen.page,
            theme.text,
            pen.atlas,
            pen.out,
        );
        super::paragraph(
            &warning,
            pen.x + 16.0,
            next + 4.0,
            width,
            pen.page,
            theme.diff_modified,
            pen.atlas,
            pen.out,
        );
        let row = Viewport {
            y: y + body + 28.0,
            height: layout::UI_CONTROL,
            ..card
        };
        let allow = layout::Button::new(row)
            .label("Allow and Start")
            .tone(Tone::Primary);
        let cancel = layout::Button::new(row).label("Cancel");
        let allow_w = allow.content_width(pen.atlas, 18.0).round();
        let cancel_w = cancel.content_width(pen.atlas, 18.0).max(80.0).round();
        let allow_rect = Viewport {
            x: card.x + card.width - 10.0 - allow_w,
            width: allow_w,
            ..row
        };
        let cancel_rect = Viewport {
            x: allow_rect.x - layout::UI_GAP - cancel_w,
            width: cancel_w,
            ..row
        };
        layout::Button {
            rect: cancel_rect,
            ..cancel
        }
        .draw(pen.out, pen.atlas, theme);
        layout::Button {
            rect: allow_rect,
            ..allow
        }
        .draw(pen.out, pen.atlas, theme);
        pen.hits.push((cancel_rect, Action::CancelAllow));
        pen.hits.push((allow_rect, Action::Allow));
        card.y + card.height
    }

    /// For the self-test: the kind, the task, the check, the repository,
    /// the agents found and given, what has the keys, and how a start
    /// stands.
    pub fn report(&self) -> String {
        let repo = match &self.repo {
            Repo::None => "-".to_owned(),
            Repo::Checking => "checking".to_owned(),
            Repo::Top(top) => format!("{}:ok", file_name(top)),
            Repo::Not(_) => format!(
                "{}:not",
                self.folder.as_deref().map(file_name).unwrap_or_default()
            ),
        };
        let agents = match &self.agents {
            None => "checking".to_owned(),
            Some(agents) => (agents.iter())
                .map(|a| {
                    let ready = match a.ready {
                        Ready::Yes => "ready",
                        Ready::SignedOut => "signed-out",
                        Ready::Missing => "missing",
                    };
                    format!("{}:{ready}", profile_name(a.kind))
                })
                .collect::<Vec<_>>()
                .join(","),
        };
        let roles: Vec<String> = (self.roles.iter())
            .map(|r| format!("{r}={}", self.agent_for(r).map_or("-", profile_name)))
            .collect();
        let focus = match self.focus {
            Some(Field::Task) => "task".to_owned(),
            Some(Field::Check) => "check".to_owned(),
            Some(Field::Repo(n)) => format!("repo.{n}"),
            None => "-".to_owned(),
        };
        let repos = match self.repos.is_empty() {
            true => "-".to_owned(),
            false => (self.repos.iter().enumerate())
                .map(|(n, repo)| {
                    let mark = match (self.marks(), self.changing == Some(n)) {
                        (false, _) | (true, false) => "read",
                        (true, true) => "change",
                    };
                    format!("{}:{mark}", self.repo_name(repo))
                })
                .collect::<Vec<_>>()
                .join(","),
        };
        let start = match self.ask() {
            Ok(_) => "ok",
            Err(why) => why,
        };
        let confirm = match &self.confirm {
            Some(kinds) => kinds
                .iter()
                .map(|k| profile_name(*k))
                .collect::<Vec<_>>()
                .join("+"),
            None => "-".into(),
        };
        format!(
            "kind={} task={:?} check={:?} repo={repo} agents={agents} {} focus={focus} confirm={confirm} starting={} error={} repos={repos} start={start}",
            self.kind.name(),
            self.task.rope.to_string(),
            self.check.rope.to_string(),
            roles.join(" "),
            self.starting(),
            self.error.as_deref().unwrap_or("-"),
        )
    }
}

fn profile_name(kind: Kind) -> &'static str {
    kind.name()
}

fn title_case(word: &str) -> String {
    let mut chars = word.chars();
    chars.next().map_or_else(String::new, |c| {
        c.to_uppercase().collect::<String>() + chars.as_str()
    })
}

fn file_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// `path` with the home folder as `~`.
fn shortened(path: &Path) -> String {
    let text = path.display().to_string();
    match std::env::var("HOME") {
        Ok(home) if !home.is_empty() && (text == home || text.starts_with(&format!("{home}/"))) => {
            format!("~{}", &text[home.len()..])
        }
        _ => text,
    }
}

/// A row's label, beside its controls or over them. Where the controls
/// start.
fn label(pen: &mut Pen, y: f32, text: &str, stacked: bool) -> (f32, f32) {
    let theme = pen.theme;
    if stacked {
        let y = pen.line(y, text, theme.status_text) + 2.0;
        return (pen.x, y);
    }
    if pen.shows(y, layout::UI_CONTROL) {
        let rect = Viewport {
            x: pen.x,
            y,
            width: LABEL - 12.0,
            height: layout::UI_CONTROL,
        };
        layout::push_strong(pen.out, pen.atlas, rect, text, theme.sidebar_text);
    }
    (pen.x + LABEL, y)
}

/// A folder's name, and where it is, muted, in `room`; or a tag in its
/// colour in place of where, which says why it cannot be used or how it
/// is. The width it took.
fn place(
    pen: &mut Pen,
    row: Viewport,
    room: f32,
    path: &Path,
    tag: Option<(&str, [f32; 4])>,
) -> f32 {
    let theme = pen.theme;
    let name = file_name(path);
    let rect = Viewport { width: room, ..row };
    let name_w = if path.as_os_str().is_empty() {
        0.0
    } else {
        layout::push_ui_text_elided(pen.out, pen.atlas, rect, &name, theme.text)
    };
    let mut at = row.x + name_w;
    if let Some((said, colour)) = tag {
        let gap = if name_w > 0.0 { 10.0 } else { 0.0 };
        let tag = Viewport {
            x: at + gap,
            width: (room - name_w - gap).max(0.0),
            ..row
        };
        at = tag.x + layout::push_tag(pen.out, pen.atlas, tag.x, tag, said, colour);
        return at - row.x;
    }
    let where_ = shortened(path.parent().unwrap_or(path));
    let rest = Viewport {
        x: at + 10.0,
        width: (room - name_w - 10.0).clamp(0.0, 480.0),
        ..row
    };
    at = rest.x + layout::push_ui_text_elided(pen.out, pen.atlas, rest, &where_, theme.status_text);
    at - row.x
}

/// A field's box: a hairline round it, or the focus ring while it has the
/// keys.
fn field_box(pen: &mut Pen, rect: Viewport, focused: bool) {
    let theme = pen.theme;
    if focused {
        layout::push_focus_ring(pen.out, rect, layout::UI_RADIUS, 2.0, theme);
    }
    let bg = if focused {
        theme.tab_active
    } else {
        theme.sidebar_background
    };
    let edge = if focused {
        theme.accent
    } else if layout::hovered(rect) {
        theme.palette_border
    } else {
        theme.divider
    };
    layout::push_surface(pen.out, rect, layout::UI_RADIUS, edge, bg);
}

fn caret(pen: &mut Pen, line: Viewport, x: f32) {
    layout::push_rect(
        pen.out,
        pen.atlas,
        [line.x + x, line.y + 2.0],
        [1.0, LINE - 4.0],
        pen.theme.cursor,
    );
}

/// A line of the task in pieces short enough to shape, each with where it
/// starts in the line.
fn pieces(line: &str) -> Vec<(usize, &str)> {
    let mut pieces = Vec::new();
    let mut from = 0;
    while from < line.len() {
        let to = line[from..]
            .char_indices()
            .nth(PIECE)
            .map_or(line.len(), |(at, _)| from + at);
        pieces.push((from, &line[from..to]));
        from = to;
    }
    pieces
}

/// Where the caret before byte `at` of a task's line is, across it.
fn caret_x(atlas: &mut Atlas, line: &str, at: usize) -> f32 {
    let mut x = 0.0;
    for (from, piece) in pieces(line) {
        if at <= from + piece.len() {
            return x + layout::ui_caret_x(atlas, piece, at - from);
        }
        x += layout::ui_text_width(atlas, piece);
    }
    x
}

/// The byte of a task's line nearest `x` across it.
fn byte_at_x(atlas: &mut Atlas, line: &str, x: f32) -> usize {
    let mut left = 0.0;
    for (from, piece) in pieces(line) {
        let w = layout::ui_text_width(atlas, piece);
        if x < left + w {
            let Some(shaped) = atlas.shape_ui(piece) else {
                return from;
            };
            return from + shaped.byte_at_x(x - left).min(piece.len());
        }
        left += w;
    }
    line.len()
}

/// The line the byte `at` is on.
fn line_of(starts: &[usize], at: usize) -> usize {
    starts.partition_point(|s| *s <= at).saturating_sub(1)
}

/// Where a line ends: before the line break that ends it, if one does.
fn line_end(starts: &[usize], line: usize, text: &str) -> usize {
    let end = starts.get(line + 1).copied().unwrap_or(text.len());
    match text[..end].ends_with('\n') {
        true => end - 1,
        false => end,
    }
}

/// Where each line of `text` starts: after each line break, and in each
/// line broken at spaces to fit `width`, inside a word only when the word
/// alone is too wide. A space where a line breaks stays at its end.
pub fn wrap(atlas: &mut Atlas, text: &str, width: f32) -> Vec<usize> {
    let mut starts = Vec::new();
    let mut from = 0;
    for line in text.split('\n') {
        starts.extend(wrap_line(atlas, line, width).into_iter().map(|s| s + from));
        from += line.len() + 1;
    }
    starts
}

fn wrap_line(atlas: &mut Atlas, text: &str, width: f32) -> Vec<usize> {
    let mut starts = vec![0];
    let (mut line_w, mut chars) = (0.0f32, 0usize);
    let mut rest = text;
    let mut at = 0;
    while !rest.is_empty() {
        let space = rest.starts_with(' ');
        let len = rest
            .find(|c: char| (c == ' ') != space)
            .unwrap_or(rest.len());
        let token = &rest[..len];
        let n = token.chars().count();
        let w = if n <= layout::UI_TEXT_CHARS {
            layout::ui_text_width(atlas, token)
        } else {
            f32::INFINITY
        };
        if space {
            // It may hang over the end.
            line_w += w;
            chars += n;
        } else {
            let start = *starts.last().unwrap_or(&0);
            if at > start && (line_w + w > width || chars + n > LINE_CHARS) {
                starts.push(at);
                (line_w, chars) = (0.0, 0);
            }
            if w <= width && n <= LINE_CHARS {
                line_w += w;
                chars += n;
            } else {
                // A word too long for a line of its own.
                for (i, c) in token.char_indices() {
                    let cw = layout::ui_text_width(atlas, c.encode_utf8(&mut [0; 4]));
                    let start = *starts.last().unwrap_or(&0);
                    if at + i > start && (line_w + cw > width || chars + 1 > LINE_CHARS) {
                        starts.push(at + i);
                        (line_w, chars) = (0.0, 0);
                    }
                    line_w += cw;
                    chars += 1;
                }
            }
        }
        at += len;
        rest = &rest[len..];
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(kind: Kind, program: bool, signed_in: bool) -> Detected {
        Detected {
            provider: kind,
            program: program.then(|| PathBuf::from("/bin/true")),
            version: Some("1.0.0".into()),
            signed_in,
            account: signed_in.then(|| "sample@example.com".into()),
            problem: None,
        }
    }

    fn composer(claude: (bool, bool), codex: (bool, bool)) -> Composer {
        let mut composer = Composer::default();
        composer.take_agents(&[
            found(Kind::Claude, claude.0, claude.1),
            found(Kind::Codex, codex.0, codex.1),
        ]);
        composer
    }

    #[test]
    fn examples_are_editable_drafts_and_review_never_runs_the_check() {
        for kind in Builtin::ALL {
            let mut c = composer((true, true), (true, true));
            c.set_kind(kind);
            c.repo = Repo::Top("/example".into());
            c.check.insert("cargo test");
            c.use_example();
            let ask = c.ask().unwrap();
            assert_eq!(ask.task, super::super::start::example(kind));
            assert_eq!(ask.kind, kind);
            assert_eq!(ask.check.as_deref(), kind.checks().then_some("cargo test"));
            assert_eq!(c.focus, Some(Field::Task));
            assert!(!c.starting());
            c.task.insert(" Extra detail");
            let draft = c.task.rope.to_string();
            c.use_example();
            assert_eq!(draft, c.task.rope.to_string());
        }
    }

    #[test]
    fn the_defaults_take_claude_to_build_and_the_other_to_review() {
        use Kind::{Claude, Codex};
        assert_eq!(defaults(&[Claude, Codex]), (Some(Claude), Some(Codex)));
        assert_eq!(defaults(&[Codex, Claude]), (Some(Claude), Some(Codex)));
        assert_eq!(defaults(&[Claude]), (Some(Claude), Some(Claude)));
        assert_eq!(defaults(&[Codex]), (Some(Codex), Some(Codex)));
        assert_eq!(defaults(&[]), (None, None));
    }

    #[test]
    fn only_a_ready_agent_is_given_a_role() {
        let both = composer((true, true), (true, true));
        assert_eq!(both.agent_for("builder"), Some(Kind::Claude));
        assert_eq!(both.agent_for("reviewer"), Some(Kind::Codex));
        // Codex signed out: Claude does both.
        let claude = composer((true, true), (true, false));
        assert_eq!(claude.agent_for("builder"), Some(Kind::Claude));
        assert_eq!(claude.agent_for("reviewer"), Some(Kind::Claude));
        let codex = composer((false, false), (true, true));
        assert_eq!(codex.agent_for("builder"), Some(Kind::Codex));
        assert_eq!(codex.agent_for("reviewer"), Some(Kind::Codex));
        let none = composer((true, false), (false, false));
        assert_eq!(none.agent_for("builder"), None);
        assert!(none.agents_note().unwrap().contains("claude auth login"));
        // A choice holds while its agent is ready.
        let mut picked = composer((true, true), (true, true));
        picked.pick(1, Kind::Claude);
        assert_eq!(picked.agent_for("reviewer"), Some(Kind::Claude));
        picked.take_agents(&[
            found(Kind::Claude, false, false),
            found(Kind::Codex, true, true),
        ]);
        assert_eq!(picked.agent_for("reviewer"), Some(Kind::Codex));
    }

    #[test]
    fn a_start_needs_a_task_a_repository_and_an_agent() {
        let mut composer = composer((true, true), (false, false));
        assert_eq!(composer.ask(), Err("Enter a task or use an example"));
        composer.task = Buffer::from_text("  Water the beds  ");
        assert_eq!(composer.ask(), Err("Choose a Git repository first"));
        composer.repo = Repo::Top("/somewhere/garden".into());
        composer.check = Buffer::from_text("cargo test");
        let ask = composer.ask().unwrap();
        assert_eq!(ask.task, "Water the beds");
        assert_eq!(ask.check.as_deref(), Some("cargo test"));
        assert_eq!(
            ask.roles,
            BTreeMap::from([
                ("builder".to_owned(), Kind::Claude),
                ("reviewer".to_owned(), Kind::Claude)
            ])
        );
        // A review runs no check, and has only a reviewer.
        composer.set_kind(Builtin::Review);
        let ask = composer.ask().unwrap();
        assert_eq!(ask.check, None);
        assert_eq!(ask.roles.keys().collect::<Vec<_>>(), ["reviewer"]);
        composer.take_agents(&[found(Kind::Claude, true, false)]);
        assert_eq!(composer.ask(), Err("No agent is ready on this Mac"));
    }

    #[test]
    fn a_review_starts_on_a_folder_that_is_no_repository() {
        let mut composer = composer((true, true), (false, false));
        composer.task = Buffer::from_text("Read the notes");
        composer.set_kind(Builtin::Review);
        assert_eq!(composer.ask(), Err("Choose a folder first"));
        composer.choose_folder(PathBuf::from("/somewhere/projects"));
        composer.repo = Repo::Not("Not a Git repository".into());
        let ask = composer.ask().unwrap();
        assert_eq!(ask.repo, PathBuf::from("/somewhere/projects"));
        assert_eq!(ask.kind, Builtin::Review);
        // What changes files needs a repository to change them in.
        for kind in [Builtin::Change, Builtin::Fix] {
            composer.set_kind(kind);
            assert_eq!(composer.ask(), Err("Choose a Git repository first"));
        }
    }

    /// A folder with repositories two deep, and what is not looked in.
    #[test]
    fn the_repositories_in_a_folder_are_found_two_deep() {
        let dir = std::env::temp_dir().join(format!("crc-compose-repos-{}", std::process::id()));
        let at = |name: &str| dir.join(name);
        for repo in [
            "app",
            "group/infra",
            "group/deep/far",
            "app/nested",
            "node_modules/pkg",
            "target/built",
            ".hidden/secret",
        ] {
            std::fs::create_dir_all(at(&format!("{repo}/.git"))).unwrap();
        }
        // A worktree's or a submodule's .git is a file.
        std::fs::create_dir_all(at("api")).unwrap();
        std::fs::write(at("api/.git"), "gitdir: elsewhere\n").unwrap();
        std::fs::create_dir_all(at("plain/notes")).unwrap();
        std::os::unix::fs::symlink(at("app"), at("link")).unwrap();
        assert_eq!(
            repos_under(&dir),
            ["api", "app", "group/infra"].map(at).to_vec()
        );
        std::fs::remove_dir_all(&dir).unwrap();

        let many = std::env::temp_dir().join(format!("crc-compose-many-{}", std::process::id()));
        for n in 0..MOST_REPOS + 10 {
            std::fs::create_dir_all(many.join(format!("r{n:02}/.git"))).unwrap();
        }
        let found = repos_under(&many);
        assert_eq!(found.len(), MOST_REPOS);
        assert_eq!(found[0], many.join("r00"));
        std::fs::remove_dir_all(&many).unwrap();
    }

    /// In a folder of repositories a change starts on the one marked to be
    /// changed, which is only ever one, and reads the others.
    #[test]
    fn a_change_in_a_folder_changes_one_repository_and_reads_the_others() {
        let mut composer = composer((true, true), (false, false));
        let folder = PathBuf::from("/somewhere/projects");
        composer.choose_folder(folder.clone());
        composer.repo = Repo::Not("Not a Git repository".into());
        composer.repos = ["api", "app", "infra"].map(|n| folder.join(n)).to_vec();
        composer.task = Buffer::from_text("Show the new field");
        assert!(composer.marks());
        assert_eq!(composer.ask(), Err("Mark the repository to change"));
        assert!(
            composer
                .report()
                .contains(" repos=api:read,app:read,infra:read ")
        );
        assert!(
            composer
                .report()
                .ends_with(" start=Mark the repository to change")
        );
        composer.mark(1, true);
        let ask = composer.ask().unwrap();
        assert_eq!(ask.repo, folder.join("app"));
        assert_eq!(ask.context, [folder.join("api"), folder.join("infra")]);
        assert_eq!(ask.allow, folder);
        assert!(
            composer
                .report()
                .contains(" repos=api:read,app:change,infra:read start=ok")
        );
        // Another marked to change: the first is read again.
        composer.mark(2, true);
        assert_eq!(composer.ask().unwrap().repo, folder.join("infra"));
        assert!(
            composer
                .report()
                .contains(" repos=api:read,app:read,infra:change ")
        );
        composer.mark(2, false);
        assert_eq!(composer.ask(), Err("Mark the repository to change"));
        // By the keys: Tab to the marks, down one, Space.
        composer.focus = Some(Field::Task);
        composer.focus_next();
        assert_eq!(composer.focus, Some(Field::Check));
        composer.focus_next();
        assert_eq!(composer.focus, Some(Field::Repo(0)));
        assert!(composer.marking());
        composer.move_mark(1);
        composer.press_mark(None);
        assert_eq!(composer.ask().unwrap().repo, folder.join("app"));
        composer.move_mark(9);
        assert_eq!(composer.focus, Some(Field::Repo(2)));
        composer.press_mark(Some(true));
        assert_eq!(composer.ask().unwrap().repo, folder.join("infra"));
        composer.press_mark(None);
        assert_eq!(composer.ask(), Err("Mark the repository to change"));
        composer.focus_next();
        assert_eq!(composer.focus, Some(Field::Task));
        // A review reads the whole folder, and asks for no mark.
        composer.focus = Some(Field::Repo(0));
        composer.set_kind(Builtin::Review);
        assert!(!composer.marks());
        assert_eq!(composer.focus, Some(Field::Task));
        let ask = composer.ask().unwrap();
        assert_eq!((ask.repo, ask.context), (folder.clone(), Vec::new()));
        // Another folder forgets them.
        composer.set_kind(Builtin::Fix);
        composer.mark(0, true);
        composer.choose_folder(PathBuf::from("/elsewhere"));
        assert!(composer.repos.is_empty());
        assert_eq!(composer.changing, None);
    }

    #[test]
    fn an_agent_without_a_profile_for_the_repository_asks_first() {
        let dir = std::env::temp_dir().join(format!("crc-compose-{}", std::process::id()));
        let (repo, other) = (dir.join("repo"), dir.join("other"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let profile = |id: &str, kind: Kind, folder: &Path, config: bool| Profile {
            id: id.into(),
            provider: kind,
            executable: None,
            config_dir: config.then(|| dir.join(id)),
            model: None,
            args: Vec::new(),
            env: Vec::new(),
            folders: vec![folder.to_owned()],
            mcp: Vec::new(),
            wider_sandbox: kind == Kind::Claude,
        };
        let mut profiles = [
            profile("work", Kind::Claude, &repo, true),
            profile("claude", Kind::Claude, &repo, false),
            profile("codex", Kind::Codex, &other, false),
        ];
        // The usual login is taken before another account.
        let at = |folder: &Path| vec![folder.to_owned()];
        assert_eq!(
            choose(&profiles, &at(&repo), &[Kind::Claude]),
            Ok(vec![(Kind::Claude, "claude".to_owned())])
        );
        assert_eq!(
            choose(&profiles, &at(&repo), &[Kind::Claude, Kind::Codex]),
            Err(vec![Kind::Codex])
        );
        // Each place has to be allowed, what is read as well.
        let both = vec![repo.clone(), other.clone()];
        assert_eq!(
            choose(&profiles, &both, &[Kind::Claude, Kind::Codex]),
            Err(vec![Kind::Claude, Kind::Codex])
        );
        // And what Claude needs agreed to. The other account, which does,
        // is not taken for it.
        profiles[1].wider_sandbox = false;
        assert_eq!(
            choose(&profiles, &at(&repo), &[Kind::Claude]),
            Err(vec![Kind::Claude])
        );
        std::fs::remove_dir_all(&dir).unwrap();

        // The composer asks, and a no leaves it as it was.
        let mut composer = composer((true, true), (true, true));
        composer.task = Buffer::from_text("Water the beds");
        composer.repo = Repo::Top("/somewhere/garden".into());
        assert!(
            composer
                .take_begun(Ok(Begun::Allow(vec![Kind::Codex])))
                .is_none()
        );
        assert_eq!(composer.confirm, Some(vec![Kind::Codex]));
        assert!(composer.report().contains("confirm=codex"));
        composer.cancel_confirm();
        assert_eq!(composer.confirm, None);
        assert_eq!(composer.task.rope.to_string(), "Water the beds");
        // A yes that fails says why and keeps the task.
        composer.take_begun(Err("the profiles file is broken".into()));
        assert_eq!(
            composer.error.as_deref(),
            Some("the profiles file is broken")
        );
        // One that begins clears the task, and waits for the list to choose it.
        let begun = composer.take_begun(Ok(Begun::Started {
            id: "run-1".into(),
            without_changes: false,
        }));
        assert_eq!(begun.map(|b| b.id).as_deref(), Some("run-1"));
        assert_eq!(composer.task.rope.to_string(), "");
        assert_eq!(composer.started.as_deref(), Some("run-1"));
    }

    #[test]
    fn a_long_task_wraps_at_spaces_and_inside_a_long_word() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let text = "Move the watering plan off the kitchen table and into the planner";
        let starts = wrap(&mut atlas, text, 150.0);
        assert!(starts.len() > 2, "{starts:?}");
        for pair in starts.windows(2) {
            let line = &text[pair[0]..pair[1]];
            assert!(!line.starts_with(' '), "{line:?}");
            assert!(
                layout::ui_text_width(&mut atlas, line.trim_end()) <= 150.0,
                "{line:?}"
            );
        }
        let word = "x".repeat(300);
        let starts = wrap(&mut atlas, &word, 150.0);
        assert!(starts.len() > 2);
        assert_eq!(wrap(&mut atlas, "", 150.0), vec![0]);
    }

    #[test]
    fn a_task_of_lines_breaks_at_each_and_shows_none_of_the_breaks() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let text = "Fix these:\n- a.rs:1: one\n\n- b.rs: two";
        let starts = wrap(&mut atlas, text, 2000.0);
        assert_eq!(starts, vec![0, 11, 25, 26]);
        let lines: Vec<&str> = (0..starts.len())
            .map(|n| &text[starts[n]..line_end(&starts, n, text)])
            .collect();
        assert_eq!(lines, ["Fix these:", "- a.rs:1: one", "", "- b.rs: two"]);
        // The caret before a break is on its line, after it on the next.
        assert_eq!(line_of(&starts, 10), 0);
        assert_eq!(line_of(&starts, 11), 1);
    }

    #[test]
    fn a_prefilled_fix_has_its_task_and_the_keys() {
        let mut composer = Composer::default();
        let repo = PathBuf::from("/somewhere/garden");
        composer.prefill(Builtin::Fix, repo.clone(), "Fix these problems");
        assert_eq!(composer.kind, Builtin::Fix);
        assert_eq!(composer.task.rope.to_string(), "Fix these problems");
        assert_eq!(composer.task.cursor(), 0);
        assert_eq!(composer.folder, Some(repo));
        assert!(composer.chosen);
        assert_eq!(composer.focus, Some(Field::Task));
        // Its folder stays when the window's changes.
        assert!(!composer.follow_folder(Some(PathBuf::from("/elsewhere"))));
    }

    #[test]
    fn a_failed_look_at_the_window_folder_is_made_again() {
        let mut composer = Composer::default();
        let folder = Some(PathBuf::from("/somewhere/garden"));
        assert!(composer.follow_folder(folder.clone()));
        composer.repo = Repo::Not("Not a Git repository".into());
        assert!(composer.follow_folder(folder.clone()));
        composer.repo = Repo::Top(PathBuf::from("/somewhere/garden"));
        assert!(!composer.follow_folder(folder));
    }

    #[test]
    fn git_says_why_a_folder_is_no_repository() {
        assert_eq!(
            not_a_repo("fatal: not a git repository (or any of the parent directories): .git\n"),
            "Not a Git repository"
        );
        assert_eq!(not_a_repo(""), "Not a Git repository");
        assert_eq!(
            not_a_repo("fatal: detected dubious ownership in repository at '/x'\nmore"),
            "Detected dubious ownership in repository at '/x'"
        );
    }
}
