//! The process that carries a run out: `crc --flow runner <run>`, one for
//! each run that is under way, with no window and no terminal.
//!
//! It writes down what it is about to do, does it, and writes down what came
//! of it. Killed at any point, the next runner reads the events back, stops
//! what the last one left running, and never takes a step that was under way
//! for done. With nothing left but a person's decision it ends, so a gate
//! may wait for a week.

use super::acts;
use super::deed::{self, Deed};
use super::def::{Agent, Git, Shell, Step, Work};
use super::redact;
use super::rules;
use super::sandbox::{self, Sandbox, Temp};
use super::state::{Event, Files, Key, Run, RunStatus};
use super::store::{Beginning, Process, Store};
use crate::json::{self, Value};
use crate::platform::send_signal;
use crate::process::{self, Cancel, End, Limits, SIGKILL, Said};
use crate::project::snapshot::{Merged, Repo, Tree};
use crate::project::worktree;
use crate::provider::profile::{self, Kind, Profile};
use crate::provider::{self, Access, Happened, Request, Session, Why};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

/// How often a runner looks for requests while its steps work.
const LOOK: Duration = Duration::from_millis(250);

/// How long a runner waits for another crc to be done with the repository.
pub const BUSY: Duration = Duration::from_secs(60);

/// The most that is kept of what one attempt at a command printed: its end.
const LOG: usize = 1024 * 1024;

/// How long that is kept.
const LOG_DAYS: u64 = 7;

/// Starts a runner for run `id` that goes on after this process. With one
/// there already, the new one ends at once.
pub fn launch(store: &Store, id: &str) -> Result<(), String> {
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(program);
    command
        .args(["--flow", "runner", id])
        .env("CRC_FLOWS_DIR", store.dir())
        .current_dir("/");
    crate::platform::spawn_detached(&mut command).map_err(|e| format!("the runner: {e}"))
}

/// A concurrent fork can leave another copy of the descriptor open until
/// exec. Release the lock when the runner finishes, even in that interval.
pub struct RunnerLock(std::fs::File);

impl Drop for RunnerLock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

fn try_claim(path: &Path) -> Option<RunnerLock> {
    crate::platform::lock(path).map(RunnerLock)
}

/// Whether a runner works on run `id` now.
pub fn is_active(store: &Store, id: &str) -> bool {
    let path = lock_path(store, id);
    path.exists() && try_claim(&path).is_none()
}

/// Where what the command `key` printed at its `attempt` is kept.
pub fn log_path(store: &Store, id: &str, key: &Key, attempt: u32) -> PathBuf {
    let name = format!("{}-{}-{attempt}.log", key.step, key.pass);
    store.run_dir(id).join("logs").join(name)
}

/// Where the list of what the agent `key` did at its `attempt` is kept.
pub fn acts_path(store: &Store, id: &str, key: &Key, attempt: u32) -> PathBuf {
    log_path(store, id, key, attempt).with_extension("acts")
}

/// Deletes what commands of any run printed, and what its agents did, more
/// than a week ago.
fn forget_logs(store: &Store) {
    let old = Duration::from_secs(LOG_DAYS * 24 * 60 * 60);
    let runs = std::fs::read_dir(store.dir().join("runs"));
    let logs = (runs.into_iter().flatten().flatten())
        .filter_map(|run| std::fs::read_dir(run.path().join("logs")).ok())
        .flatten()
        .flatten();
    for log in logs {
        let written = log.metadata().and_then(|m| m.modified());
        if written.is_ok_and(|at| at.elapsed().is_ok_and(|age| age > old)) {
            let _ = std::fs::remove_file(log.path());
        }
    }
}

fn lock_path(store: &Store, id: &str) -> PathBuf {
    store.run_dir(id).join("runner.lock")
}

/// Carries run `id` as far as it goes without a person.
pub fn carry_out(store: &Store, id: &str) -> Result<(), String> {
    // Before its id is part of a path.
    store.summary(id)?;
    forget_logs(store);
    loop {
        let Some(lock) = claim(&lock_path(store, id)) else {
            return Ok(());
        };
        let mut runner = Runner::new(store, id)?;
        if let Err(why) = runner.work() {
            runner.abandon();
            return Err(why);
        }
        drop(lock);
        // A request made after the last look found this runner still there
        // and the one started for it gone again.
        if store.requests(id)?.is_empty() {
            return Ok(());
        }
    }
}

/// Keeps runners away from run `id` while the guard is held.
pub fn hold(store: &Store, id: &str) -> Result<RunnerLock, String> {
    let path = lock_path(store, id);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    claim(&path).ok_or_else(|| format!("{id} is under way"))
}

/// Where it is written down which folder the worktree `name` is now.
fn note(store: &Store, id: &str, run: &Run, name: &str) -> PathBuf {
    let generation = run.tree(name).generation;
    let dir = store.run_dir(id).join("trees");
    dir.join(format!("{name}-{generation}"))
}

/// The worktree `name` of run `id`, if it was made.
pub fn folder(
    store: &Store,
    id: &str,
    run: &Run,
    repo: &Repo,
    name: &str,
) -> Result<Option<Tree>, String> {
    let note = note(store, id, run, name);
    match std::fs::read(&note) {
        Ok(path) => repo.tree(&crate::platform::path_from_bytes(path)).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", note.display())),
    }
}

/// The lock at `path`, given a moment: [`is_active`] holds it just long
/// enough to see that it can.
fn claim(path: &Path) -> Option<RunnerLock> {
    (0..10).find_map(|n| {
        if n > 0 {
            std::thread::sleep(Duration::from_millis(50));
        }
        try_claim(path)
    })
}

/// What a step's thread has to say.
enum Message {
    Process(Key, Process),
    Done(Key, Outcome, Left),
}

/// How a step ended. Why it did not succeed, and whether trying again could
/// help.
type Outcome = Result<Option<Value>, Ended>;

/// What a step left in its worktree: the files to go on with, or whether
/// there are any that nobody should.
#[derive(Debug)]
enum Left {
    Files(Files),
    Spoiled(bool),
}

enum Ended {
    Cancelled,
    Failed { why: String, again: bool },
}

impl Ended {
    fn failed(why: impl Into<String>) -> Ended {
        Ended::Failed {
            why: why.into(),
            again: true,
        }
    }
}

struct Runner<'a> {
    store: &'a Store,
    id: &'a str,
    run: Run,
    beginning: Beginning,
    /// How many events there are.
    seq: i64,
    /// What calls off each step that works.
    working: BTreeMap<Key, Cancel>,
    tx: Sender<Message>,
    rx: Receiver<Message>,
    since: Instant,
    /// The time runners before this one spent.
    before: Duration,
    /// Whether the sandbox for commands holds, tried before the first one.
    sandbox: OnceCell<Result<(), String>>,
    /// Whether the sandbox Codex gives its commands holds, by its program,
    /// tried before the first step it runs.
    codex: RefCell<BTreeMap<PathBuf, Result<(), String>>>,
    /// Set for a test that kills runners.
    deaths: Deaths,
}

impl<'a> Runner<'a> {
    fn new(store: &'a Store, id: &'a str) -> Result<Runner<'a>, String> {
        let (run, beginning, seq) = store.load(id)?;
        let (tx, rx) = channel();
        Ok(Runner {
            store,
            id,
            run,
            beginning,
            seq,
            working: BTreeMap::new(),
            tx,
            rx,
            since: Instant::now(),
            before: Duration::from_millis(store.active_ms(id)?.max(0) as u64),
            sandbox: OnceCell::new(),
            codex: RefCell::default(),
            deaths: Deaths::new(),
        })
    }

    fn work(&mut self) -> Result<(), String> {
        self.pick_up()?;
        loop {
            self.take_requests()?;
            self.keep_time()?;
            loop {
                // One at a time: a step that may not start changes what
                // comes next.
                if let Some(event) = self.run.automatic() {
                    self.record(event)?;
                } else if let Some(key) = self.run.to_propose() {
                    let event = match self.propose(&key) {
                        Ok(deed) => Event::Proposed(key, deed.write()),
                        Err(why) => Event::Refused(key, redact::clean(&why, &[])),
                    };
                    self.record(event)?;
                } else if let Some(key) = self.run.ready().into_iter().next() {
                    self.start(key)?;
                } else {
                    break;
                }
            }
            if self.working.is_empty() && self.run.status() != RunStatus::Running {
                return self.note_time();
            }
            match self.rx.recv_timeout(LOOK) {
                Ok(Message::Process(key, process)) => self.store.started(self.id, &key, process)?,
                Ok(Message::Done(key, outcome, left)) => self.ended(key, outcome, left)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err("a step was lost".into()),
            }
        }
    }

    /// Stops every step, when what comes of them can no longer be written
    /// down. The next runner finds them interrupted.
    fn abandon(&mut self) {
        self.call_off();
        let until = Instant::now() + Duration::from_secs(20);
        while !self.working.is_empty() {
            match self
                .rx
                .recv_timeout(until.saturating_duration_since(Instant::now()))
            {
                Ok(Message::Done(key, ..)) => {
                    self.working.remove(&key);
                }
                Ok(Message::Process(..)) => {}
                Err(_) => return,
            }
        }
    }

    fn record(&mut self, event: Event) -> Result<(), String> {
        // On a copy, so the run here is never ahead of the one on disk.
        let mut after = self.run.clone();
        after.apply(&event)?;
        self.deaths.maybe();
        self.store
            .append(self.id, self.seq, &event, &after.status())?;
        self.deaths.maybe();
        self.run = after;
        self.seq += 1;
        Ok(())
    }

    /// Deals with the steps the last runner left under way: there is no
    /// saying how far they came.
    fn pick_up(&mut self) -> Result<(), String> {
        for key in self.run.running() {
            if let Some(process) = self.store.process(self.id, &key)? {
                stop_left(process);
            }
            // A cancelled run has no use for the question.
            self.record(if self.run.is_cancelled() {
                Event::Cancelled(key)
            } else {
                Event::Interrupted(key)
            })?;
        }
        Ok(())
    }

    fn take_requests(&mut self) -> Result<(), String> {
        for (number, event) in self.store.requests(self.id)? {
            let Some(event) = event else {
                self.store.refuse(number, "it cannot be read")?;
                continue;
            };
            let asks = matches!(
                event,
                Event::CancelAsked
                    | Event::Approved(_)
                    | Event::Rejected(..)
                    | Event::Retried(_)
                    | Event::LoopMore(_)
                    | Event::LoopTaken(_)
                    | Event::LoopRefused(..)
            );
            let mut after = self.run.clone();
            let fits = if asks {
                after.apply(&event).and_then(|()| match &event {
                    Event::Approved(key) => self.still_there(key),
                    _ => Ok(()),
                })
            } else {
                Err("that is not for a person to say".into())
            };
            if let Err(why) = fits {
                self.store.refuse(number, &why)?;
                continue;
            }
            self.deaths.maybe();
            self.store
                .grant(number, self.id, self.seq, &event, &after.status())?;
            self.deaths.maybe();
            self.run = after;
            self.seq += 1;
            match event {
                Event::CancelAsked => self.call_off(),
                // Going on after the time was up is being given it again.
                Event::Retried(_) | Event::LoopMore(_) => {
                    self.before = Duration::ZERO;
                    self.since = Instant::now();
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn call_off(&self) {
        for cancel in self.working.values() {
            cancel.cancel();
        }
    }

    fn keep_time(&mut self) -> Result<(), String> {
        let minutes = self.run.flow().limits.wall_minutes;
        let limit = Duration::from_secs(u64::from(minutes) * 60);
        let over = self.before + self.since.elapsed() >= limit;
        if over && !self.run.is_halted() && self.run.status() == RunStatus::Running {
            self.record(Event::Halted(format!("the limit of {minutes} minutes")))?;
            self.call_off();
        }
        Ok(())
    }

    fn note_time(&self) -> Result<(), String> {
        let spent = self.before + self.since.elapsed();
        self.store.set_active_ms(self.id, spent.as_millis() as i64)
    }

    /// What the git step `key` would do, for a person to say yes to.
    fn propose(&self, key: &Key) -> Result<Deed, String> {
        let Some(Work::Git(git)) = self.run.step(key).map(|s| &s.work) else {
            return Err("there is nothing to propose".into());
        };
        let checkout = &self.beginning.repo;
        // What an earlier git step did.
        let done = |id: &str, what: &str| {
            let place = self.run.places().get(&Key::new(id, 0));
            place
                .and_then(|p| p.output.as_ref()?.get(what)?.as_str())
                .map(str::to_owned)
                .ok_or_else(|| format!("{id} was not done"))
        };
        match git {
            Git::Integrate { .. } => Err("nobody is asked about it".into()),
            Git::Commit { tree, message, .. } => {
                let files = (self.run.tree(tree).files)
                    .ok_or_else(|| format!("nothing was done in the worktree {tree}"))?;
                let left_out = self.unchanged(tree, "the last step")?;
                let message = self.run.fill(key, message)?;
                let said = deed::commit_message(&redact::clean(&message, &[]));
                let mut branch = deed::branch_name(&said, self.id);
                // Each commit of a flow that makes several has a branch.
                let commits = (self.run.flow().nodes.iter())
                    .flat_map(|n| n.steps())
                    .filter(|s| matches!(s.work, Work::Git(Git::Commit { .. })));
                if commits.count() > 1 {
                    branch = format!("{branch}-{tree}");
                }
                let base = &self.beginning.base;
                Deed::commit(checkout, base, &files.tree, branch, &message, &left_out)
            }
            Git::Push { commit, remote } => Deed::push(
                checkout,
                done(commit, "commit")?,
                done(commit, "branch")?,
                remote.clone(),
            ),
            Git::OpenPr {
                push,
                base,
                title,
                body,
            } => Deed::open_pr(
                checkout,
                done(push, "commit")?,
                done(push, "branch")?,
                done(push, "remote")?,
                base.as_deref(),
                &self.run.fill(key, title)?,
                &self.run.fill(key, body)?,
            ),
        }
    }

    /// Does what a person said yes to. It can wait for a touch on a key.
    fn carry_out_deed(&mut self, key: Key) -> Result<(), String> {
        let place = self.run.places().get(&key);
        let Some(deed) = place.and_then(|p| Deed::read(p.deed.as_ref()?)) else {
            let why = "what was approved cannot be read".into();
            return self.record(Event::Refused(key, why));
        };
        self.record(Event::Started(key.clone()))?;
        self.working.insert(key.clone(), Cancel::default());
        let tx = self.tx.clone();
        let checkout = self.beginning.repo.clone();
        std::thread::spawn(move || {
            let agent = crate::platform::settings::Settings::load().ssh_auth_sock;
            let done = deed.carry_out(&checkout, agent.as_deref());
            let outcome = done.map(Some).map_err(|why| Ended::Failed {
                why: redact::clean(&why, &[]),
                again: false,
            });
            let _ = tx.send(Message::Done(key, outcome, Left::Spoiled(false)));
        });
        Ok(())
    }

    /// Puts what was done in `trees` together. The folder it goes in is made
    /// for the next step there.
    fn integrate(&mut self, key: Key, trees: Vec<String>) -> Result<(), String> {
        let whole = trees.iter().try_for_each(|name| {
            // Where every step was left out, nothing was done.
            match self.run.tree(name).files {
                Some(_) => self.unchanged(name, "the last step").map(|_| ()),
                None => Ok(()),
            }
        });
        if let Err(why) = whole {
            return self.record(Event::Refused(key, why));
        }
        let parts: Vec<(String, Files)> = trees
            .into_iter()
            .filter_map(|name| Some((self.run.tree(&name).files?, name)))
            .map(|(files, name)| (name, files))
            .collect();
        self.record(Event::Started(key.clone()))?;
        self.working.insert(key.clone(), Cancel::default());
        let tx = self.tx.clone();
        let checkout = self.beginning.repo.clone();
        let base = self.beginning.base.clone();
        let run = self.id.to_owned();
        std::thread::spawn(move || {
            let done = Repo::at(&checkout)
                .and_then(|repo| put_together(&repo, &run, &key.step, &base, &parts));
            let (outcome, left) = match done {
                Ok((files, output)) => (Ok(Some(output)), Left::Files(files)),
                Err(why) => (Err(Ended::failed(why)), Left::Spoiled(false)),
            };
            let _ = tx.send(Message::Done(key, outcome, left));
        });
        Ok(())
    }

    fn start(&mut self, key: Key) -> Result<(), String> {
        match self.run.step(&key).map(|s| &s.work) {
            Some(Work::Git(Git::Integrate { trees, .. })) => {
                return self.integrate(key, trees.clone());
            }
            Some(Work::Git(_)) => return self.carry_out_deed(key),
            _ => {}
        }
        let job = match self.prepare(&key) {
            Ok(job) => job,
            Err(why) => return self.record(Event::Refused(key, why)),
        };
        self.record(Event::Started(key.clone()))?;
        let cancel = Cancel::default();
        self.working.insert(key.clone(), cancel.clone());
        let tx = self.tx.clone();
        // Killed between the start and this process being noted, a step
        // goes on unseen until it ends by itself. The next runner still
        // counts it as interrupted.
        std::thread::spawn(move || {
            let mut process = |process| {
                let _ = tx.send(Message::Process(key.clone(), process));
            };
            let outcome = job.carry_out(&cancel, &mut process);
            let (outcome, left) = match &job.site {
                Some(site) => site.settle(outcome),
                // A folder is only read, and nothing of it is kept.
                None => (outcome, Left::Spoiled(false)),
            };
            let _ = tx.send(Message::Done(key.clone(), outcome, left));
        });
        Ok(())
    }

    fn ended(&mut self, key: Key, outcome: Outcome, left: Left) -> Result<(), String> {
        self.working.remove(&key);
        self.note_time()?;
        let (files, spoiled) = match left {
            Left::Files(files) => (Some(files), false),
            Left::Spoiled(spoiled) => (None, spoiled),
        };
        self.record(match outcome {
            Ok(output) => Event::Succeeded(key, output, files),
            Err(Ended::Cancelled) if self.run.is_cancelled() => Event::Cancelled(key),
            Err(Ended::Cancelled) => Event::Failed {
                key,
                why: "stopped with the run".into(),
                again: false,
                spoiled,
            },
            Err(Ended::Failed { why, again }) => Event::Failed {
                key,
                why,
                again,
                spoiled,
            },
        })
    }

    /// Everything a step needs to start, or why it may not.
    fn prepare(&self, key: &Key) -> Result<Job, String> {
        let step = self.run.step(key).ok_or("there is no such step")?;
        let (site, tree) = if self.beginning.is_folder() {
            // Begun only for a flow that reads, which it is by the file
            // that was agreed to; and not one step more.
            match &step.work {
                Work::Agent(agent) if agent.access == Access::Read => {}
                _ => return Err("a run on a folder only reads, and this step would not".into()),
            }
            (None, self.beginning.repo.clone())
        } else {
            let site = self.site(step, key)?;
            let tree = site.tree.path().to_owned();
            (Some(site), tree)
        };
        let scratch = self
            .store
            .run_dir(self.id)
            .join("steps")
            .join(format!("{}-{}", key.step, key.pass));
        if scratch.exists() {
            // Of a runner that was killed, before anything of it was cleaned.
            std::fs::remove_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        }
        std::fs::create_dir_all(&scratch).map_err(|e| format!("{}: {e}", scratch.display()))?;
        let attempt = self.run.places().get(key).map_or(0, |p| p.attempts) + 1;
        let what = match &step.work {
            Work::Agent(agent) => self.agent(key, agent, &tree, &scratch)?,
            Work::Shell(shell) => {
                let inputs = scratch.join("given");
                write_inputs(&inputs, &self.run)?;
                What::Shell {
                    shell: shell.clone(),
                    sandbox: self.sandbox(&tree, &inputs)?,
                    inputs,
                }
            }
            Work::Human { .. } | Work::Git(_) => return Err("it has no process".into()),
        };
        Ok(Job {
            what,
            site,
            tree,
            scratch,
            log: log_path(self.store, self.id, key, attempt),
            acts: acts_path(self.store, self.id, key, attempt),
            limits: limits(step),
        })
    }

    /// The worktree a step works in, with the files it is to find there.
    fn site(&self, step: &Step, key: &Key) -> Result<Site, String> {
        let attempts = self.run.places().get(key).map_or(0, |p| p.attempts);
        let (name, writes) = match (step.tree(), &step.work) {
            (Some((name, writes)), _) => (name.to_owned(), writes),
            // No flow can name one like these.
            (None, Work::Agent(_)) => ("_base".to_owned(), false),
            (None, _) => (format!("_{}-{}-{attempts}", key.step, key.pass), true),
        };
        let repo = Repo::at(&self.beginning.repo)?;
        let base = &self.beginning.base;
        if base.is_empty() {
            return Err("the run is from before runs had worktrees".into());
        }
        let before = match self.run.tree(&name).files {
            Some(files) => files,
            None => Files {
                commit: base.clone(),
                tree: repo.tree_of(base)?,
                changed: false,
            },
        };
        let tree = match folder(self.store, self.id, &self.run, &repo, &name)? {
            Some(tree) => tree,
            None => self.make(&repo, &name, &before)?,
        };
        if tree.state(base)?.tree != before.tree {
            return Err(format!(
                "someone else changed the files in {}; put them back to go on",
                tree.path().display()
            ));
        }
        // Never run a clean check in the builder's directory. Ignored
        // files there are outside the tree the person will approve. Make
        // a new copy even on retry. Run removal owns these folders too.
        let (tree, writes) = if matches!(&step.work, Work::Shell(shell) if shell.clean) {
            let copy = format!("_check-{}-{}-{attempts}", key.step, key.pass);
            let fresh = self.make(&repo, &copy, &before)?;
            if fresh.state(base)?.tree != before.tree {
                return Err("the clean checkout differs from the proposed files".into());
            }
            (fresh, false)
        } else {
            (tree, writes)
        };
        Ok(Site {
            snapshot: format!("{}-{}", key.step, key.pass),
            run: self.id.to_owned(),
            base: base.clone(),
            repo,
            tree,
            before,
            writes,
        })
    }

    fn make(&self, repo: &Repo, name: &str, files: &Files) -> Result<Tree, String> {
        let home = worktree::home(&self.beginning.repo).ok_or("there is no home folder")?;
        let note = note(self.store, self.id, &self.run, name);
        let generation = self.run.tree(name).generation;
        let _lock = repo.lock(BUSY)?;
        // One a runner was killed in the middle of making is not used: only
        // what is written down is whole.
        let path = (0..)
            .map(|n| {
                home.join(worktree::run_folder(
                    self.id,
                    &format!("{name}-{generation}-{n}"),
                ))
            })
            .find(|path| path.symlink_metadata().is_err())
            .ok_or("no name is left for a worktree")?;
        let tree = repo.add(&path, &self.beginning.base, &files.commit)?;
        let wrong = |e: std::io::Error| format!("{}: {e}", note.display());
        if let Some(dir) = note.parent() {
            std::fs::create_dir_all(dir).map_err(wrong)?;
        }
        let half = note.with_extension("half");
        std::fs::write(&half, path.as_os_str().as_encoded_bytes()).map_err(wrong)?;
        std::fs::rename(&half, &note).map_err(wrong)?;
        Ok(tree)
    }

    /// Whether what a gate requires was checked is still what is on disk. By
    /// the events it is, or they would not let it be approved.
    fn still_there(&self, key: &Key) -> Result<(), String> {
        let Some(step) = self.run.step(key) else {
            return Ok(());
        };
        for id in step.requires_fresh() {
            let check = self.run.step(&Key::new(id, 0));
            let (name, _) = check
                .and_then(Step::tree)
                .ok_or("a check has no worktree")?;
            self.unchanged(name, id)?;
        }
        if let Work::Git(Git::Commit { tree, .. }) = &step.work {
            self.unchanged(tree, "the last step")?;
        }
        Ok(())
    }

    /// Whether the worktree `name` is as the events have it, and which of
    /// its files no commit takes. `since` is what ran there.
    fn unchanged(&self, name: &str, since: &str) -> Result<Vec<PathBuf>, String> {
        let repo = Repo::at(&self.beginning.repo)?;
        let files = self.run.tree(name).files;
        let tree = folder(self.store, self.id, &self.run, &repo, name)?;
        let Some(files) = files else {
            return Err(format!("nothing was done in the worktree {name}"));
        };
        // Put together, and no step was there yet.
        let Some(tree) = tree else {
            return Ok(Vec::new());
        };
        let state = tree.state(&self.beginning.base)?;
        if state.tree != files.tree {
            return Err(format!(
                "the files in {} were changed since {since} ran",
                tree.path().display()
            ));
        }
        Ok(state.left_out)
    }

    /// The rules for a command in `tree`. There is no running it without.
    fn sandbox(&self, tree: &Path, inputs: &Path) -> Result<Sandbox, String> {
        let path = profile::path().ok_or("there is no home folder")?;
        let profiles = profile::load(&path).map_err(|e| e.join("\n"))?;
        Sandbox::new(tree, inputs, &self.hidden(&profiles)?)
    }

    /// What a sandbox hides, once it is known to hold.
    fn hidden(&self, profiles: &[Profile]) -> Result<Vec<PathBuf>, String> {
        self.sandbox.get_or_init(sandbox::probe).clone()?;
        let context = &self.beginning.context;
        context_holds(context, None)?;
        sandbox::hidden(self.store.dir(), profiles, &self.beginning.repo, context)
    }

    fn agent(&self, key: &Key, agent: &Agent, tree: &Path, scratch: &Path) -> Result<What, String> {
        let path = profile::path().ok_or("there is no home folder")?;
        let profiles = profile::load(&path).map_err(|e| e.join("\n"))?;
        let bound = self
            .beginning
            .roles
            .get(&agent.role)
            .ok_or_else(|| format!("nobody is bound to the role {}", agent.role))?;
        // Looked up again each time: the file may have changed under a run
        // that waited for days, and it goes on as the same account or not
        // at all.
        let profile = profiles
            .iter()
            .find(|p| p.id == bound.profile)
            .ok_or_else(|| format!("the profile {} is gone", bound.profile))?;
        if profile.pin() != bound.pin {
            return Err(format!(
                "the profile {} is not what it was when the run began",
                profile.id
            ));
        }
        profile.agrees()?;
        if !profile.allows(&self.beginning.repo) {
            return Err(format!(
                "the profile {} may not work on {}",
                profile.id,
                self.beginning.repo.display()
            ));
        }
        let context = &self.beginning.context;
        if let Some(folder) = context.iter().find(|f| !profile.allows(f)) {
            return Err(format!(
                "the profile {} may not read {}",
                profile.id,
                folder.display()
            ));
        }
        context_holds(context, Some(tree))?;
        let hidden = profiles
            .iter()
            .filter(|p| p.id != profile.id && p.config_dir != profile.config_dir)
            .filter_map(|p| p.config_dir.clone())
            .collect::<Vec<_>>();
        let (sandbox, temp, hidden) = match profile.provider {
            Kind::Claude => {
                let writes = agent.access == Access::Write;
                let all = self.hidden(&profiles)?;
                let sandbox = Sandbox::claude(tree, scratch, &all, profile, writes, context)?;
                (Some(sandbox), None, hidden)
            }
            Kind::Codex => {
                // It confines itself: its rules are tried, as crc's are.
                let program = provider::program(profile)?;
                let mut tried = self.codex.borrow_mut();
                let probe = || sandbox::probe_codex(&program);
                tried.entry(program.clone()).or_insert_with(probe).clone()?;
                let repo = &self.beginning.repo;
                let mut all = sandbox::hidden(self.store.dir(), &profiles, repo, context)?;
                // It has no rule by name, so each one there is hidden.
                all.extend(sandbox::secret_files(tree, false)?);
                for folder in context {
                    all.extend(sandbox::secret_files(folder, true)?);
                }
                let temp = Temp::new("crc-step")?;
                let places: Vec<PathBuf> = std::iter::once(tree.to_owned())
                    .chain(context.iter().cloned())
                    .collect();
                (None, Some(temp), sandbox::beside(all, &places)?)
            }
        };
        let prompt = if self.beginning.is_folder() {
            // No commit says what is to be followed there.
            self.run.prompt(key)?
        } else {
            let repo = Repo::at(&self.beginning.repo)?;
            rules::before(&self.run.prompt(key)?, &repo, &self.beginning.base)?
        };
        let prompt = rules::besides(&prompt, context);
        Ok(What::Agent {
            sandbox,
            profile: Box::new(profile.clone()),
            request: Box::new(Request {
                prompt,
                dir: tree.to_owned(),
                access: agent.access,
                shell: agent.shell,
                schema: agent.schema.clone(),
                session: Session::New,
                max_turns: agent.max_turns,
                scratch: scratch.to_owned(),
                temp: temp.as_ref().map(|t| t.path().to_owned()),
                hidden,
                read_only: Vec::new(),
                reads: context.clone(),
            }),
            _temp: temp,
        })
    }
}

/// The files of all `parts`, each made from `base`, and what to say of it.
/// Where two disagree nobody chooses, and it fails.
fn put_together(
    repo: &Repo,
    run: &str,
    name: &str,
    base: &str,
    parts: &[(String, Files)],
) -> Result<(Files, Value), String> {
    let start = repo.tree_of(base)?;
    let (mut commit, mut tree) = (base.to_owned(), start.clone());
    let mut touched: BTreeMap<PathBuf, Vec<&str>> = BTreeMap::new();
    for (part, files) in parts {
        for file in repo.changed(base, &files.tree)? {
            touched.entry(file.path).or_default().push(part);
        }
        tree = match repo.merge(&commit, &files.commit)? {
            Merged::Clean(tree) => tree,
            Merged::Conflicts(paths) => {
                let said = paths.iter().map(|path| {
                    let who = touched.get(path).map(|w| w.join(" and "));
                    format!("{} ({})", path.display(), who.unwrap_or_default())
                });
                let said: Vec<String> = said.collect();
                return Err(format!("they disagree on {}", said.join(", ")));
            }
        };
        commit = repo.keep(run, name, &tree, base)?;
    }
    // Fits line by line, which is not yet that it fits.
    let both = touched.iter().filter(|(_, who)| who.len() > 1);
    let both = both.map(|(path, _)| json::string(path.to_string_lossy().as_ref()));
    let output = json::object([("changed_by_several", Value::Array(both.collect()))]);
    let changed = tree != start;
    Ok((
        Files {
            commit,
            tree,
            changed,
        },
        output,
    ))
}

fn limits(step: &Step) -> Limits {
    Limits {
        wait: Some(Duration::from_secs(u64::from(step.timeout_minutes) * 60)),
        ..Limits::default()
    }
}

/// Keeps what a command printed, `printed` being the end of `total` bytes.
fn write_log(path: &Path, printed: &[u8], total: usize) -> std::io::Result<()> {
    use std::io::Write;
    let mut from = 0;
    let mut text = String::new();
    if total > printed.len() {
        // A credential cut in half has no form to know it by. Without a
        // line's end there is no saying where the next thing begins.
        from = printed
            .iter()
            .position(|b| *b == b'\n')
            .map_or(printed.len(), |n| n + 1);
        text = format!(
            "[the first {} bytes are not kept]\n",
            total - printed.len() + from
        );
    }
    text += &redact::clean(&String::from_utf8_lossy(&printed[from..]), &[]);
    acts::create(path)?.write_all(text.as_bytes())
}

/// The run's inputs and the answers so far, each in a file named as a flow
/// names it: `inputs/task`, `steps/plan`. A command reads
/// them there, so nothing anyone wrote is ever part of a command line.
fn write_inputs(dir: &Path, run: &Run) -> Result<(), String> {
    let wrong = |e: std::io::Error| format!("{}: {e}", dir.display());
    if dir.exists() {
        std::fs::remove_dir_all(dir).map_err(wrong)?;
    }
    for part in ["inputs", "steps"] {
        std::fs::create_dir_all(dir.join(part)).map_err(wrong)?;
    }
    for (name, value) in run.inputs() {
        std::fs::write(dir.join("inputs").join(name), value).map_err(wrong)?;
    }
    // In order, so the last pass of a loop is the one that stays.
    for (key, place) in run.places() {
        if let Some(output) = &place.output {
            let text = output.as_text().unwrap_or_else(|| json::pretty(output));
            std::fs::write(dir.join("steps").join(&key.step), text).map_err(wrong)?;
        }
    }
    Ok(())
}

/// The worktree of one step, and how it was before.
struct Site {
    run: String,
    /// What its snapshot is called.
    snapshot: String,
    repo: Repo,
    base: String,
    tree: Tree,
    before: Files,
    writes: bool,
}

impl Site {
    /// Looks at what the step left, now that nothing of it runs. A success
    /// whose files cannot be kept is none.
    fn settle(&self, outcome: Outcome) -> (Outcome, Left) {
        let state = self.tree.state(&self.base);
        let output = match outcome {
            Ok(output) => output,
            Err(ended) => {
                let changed = state.map_or(true, |s| s.tree != self.before.tree);
                return (Err(ended), Left::Spoiled(changed));
            }
        };
        let kept = state.and_then(|state| {
            let changed = state.tree != self.before.tree;
            if changed && !self.writes {
                return Err("it changed files, and was only to read them".into());
            }
            let commit = if changed {
                self.repo
                    .keep(&self.run, &self.snapshot, &state.tree, &self.base)?
            } else {
                self.before.commit.clone()
            };
            Ok(Files {
                commit,
                tree: state.tree,
                changed,
            })
        });
        match kept {
            Ok(files) => (Ok(output), Left::Files(files)),
            Err(why) => (Err(Ended::failed(why)), Left::Spoiled(true)),
        }
    }
}

/// A step ready to start, with nothing of the run in it.
struct Job {
    what: What,
    /// `None` in a run on a folder, which is read where it is.
    site: Option<Site>,
    tree: PathBuf,
    /// For its time only: Codex leaves its answer there as it was.
    scratch: PathBuf,
    /// What it printed, for a command.
    log: PathBuf,
    /// What it did, for an agent.
    acts: PathBuf,
    limits: Limits,
}

enum What {
    Agent {
        /// `None` for a program that confines itself.
        sandbox: Option<Sandbox>,
        profile: Box<Profile>,
        request: Box<Request>,
        /// The request's, for as long as the step takes.
        _temp: Option<Temp>,
    },
    Shell {
        shell: Shell,
        sandbox: Sandbox,
        inputs: PathBuf,
    },
}

impl Job {
    fn carry_out(&self, cancel: &Cancel, process: &mut dyn FnMut(Process)) -> Outcome {
        let mut known = Vec::new();
        let outcome = match &self.what {
            What::Agent {
                sandbox,
                profile,
                request,
                ..
            } => {
                let secret = profile
                    .env
                    .iter()
                    .filter(|(k, _)| redact::is_secret_name(k));
                known.extend(secret.map(|(_, value)| value.clone()));
                self.agent(sandbox.as_ref(), profile, request, &known, cancel, process)
            }
            What::Shell {
                shell,
                sandbox,
                inputs,
            } => self.shell(shell, sandbox, inputs, cancel, process),
        };
        let _ = std::fs::remove_dir_all(&self.scratch);
        // Here, before anyone else has it: what is kept, what the next step
        // is told and what a person sees are the same.
        match outcome {
            Ok(output) => Ok(output.map(|v| redact::clean_value(v, &known))),
            Err(Ended::Failed { why, again }) => Err(Ended::Failed {
                why: redact::clean(&why, &known),
                again,
            }),
            Err(Ended::Cancelled) => Err(Ended::Cancelled),
        }
    }

    fn agent(
        &self,
        sandbox: Option<&Sandbox>,
        profile: &Profile,
        request: &Request,
        known: &[String],
        cancel: &Cancel,
        process: &mut dyn FnMut(Process),
    ) -> Outcome {
        let never = |why| Ended::Failed { why, again: false };
        let program = provider::program(profile).map_err(never)?;
        let (launch, decoder) = provider::launch(profile, &program, request).map_err(never)?;
        let launch = match sandbox {
            Some(sandbox) => sandbox.around(launch),
            None if launch.confines_itself => launch,
            None => return Err(never("nothing would confine it".into())),
        };
        let mut acts = acts::Writer::new(&self.acts, &self.tree, known);
        let outcome = provider::run(
            &launch,
            decoder,
            request.schema.as_ref(),
            &self.limits,
            cancel,
            &mut |happened| match happened {
                Happened::Process { pid, at: Some(at) } => process((pid, at)),
                Happened::Process { .. } => {}
                Happened::Event(event) => acts.take(&event),
            },
        );
        match outcome.result {
            Ok(answer) => Ok(Some(
                answer.value.unwrap_or_else(|| json::string(&answer.text)),
            )),
            Err(failure) if failure.why == Why::Cancelled => Err(Ended::Cancelled),
            Err(failure) => Err(Ended::Failed {
                // The same account, the same login, the same limit.
                again: !matches!(failure.why, Why::Start | Why::Login | Why::Limit),
                why: failure.said,
            }),
        }
    }

    fn shell(
        &self,
        shell: &Shell,
        sandbox: &Sandbox,
        inputs: &Path,
        cancel: &Cancel,
        process: &mut dyn FnMut(Process),
    ) -> Outcome {
        // Looked up here: once the sandbox has started, a program that is
        // not there is only an exit code.
        let name = &shell.run[0];
        let program = if name.contains('/') {
            let path = self.tree.join(name);
            (provider::is_program(&path).then_some(path))
                .ok_or_else(|| format!("{name} is not a program"))
        } else {
            provider::installed(name)
        };
        let program = program.map_err(|why| Ended::Failed { why, again: false })?;
        let mut command = sandbox.command(&program);
        command
            .args(&shell.run[1..])
            .env("CRC_FLOW_INPUTS", inputs)
            .current_dir(&self.tree);
        let mut printed = process::Tail::new(LOG);
        let mut total = 0;
        let exit = process::run(
            &mut command,
            None,
            &self.limits,
            cancel,
            &mut |said| match said {
                Said::Started { pid, at: Some(at) } => process((pid, at)),
                Said::Started { .. } => {}
                Said::Out(bytes) | Said::Err(bytes) => {
                    total += bytes.len();
                    printed.push(bytes);
                }
            },
        )
        .map_err(|e| Ended::Failed {
            why: format!("{}: {e}", shell.run[0]),
            again: false,
        })?;
        // A run is not worse for a log that could not be written.
        let _ = write_log(&self.log, &printed.into_bytes(), total);
        match exit.end {
            End::Cancelled => Err(Ended::Cancelled),
            End::TimedOut => Err(Ended::failed("stopped at its time limit")),
            End::Signalled(n) => Err(Ended::failed(format!("ended by signal {n}"))),
            End::Exited(0) if !exit.drained => Err(Ended::failed(
                "something it started kept its output open; the end may be missing",
            )),
            End::Exited(0) => match shell.artifacts.iter().find(|a| !self.left(a)) {
                Some(missing) => Err(Ended::failed(format!("it left no file {missing}"))),
                None => Ok(None),
            },
            End::Exited(code) => Err(Ended::failed(format!("exit code {code}"))),
        }
    }

    /// Whether there is a file at `artifact`, and in the tree, whatever the
    /// links on the way say.
    fn left(&self, artifact: &str) -> bool {
        let inside = Path::new(artifact)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        let real = |path: &Path| std::fs::canonicalize(path).ok();
        match (real(&self.tree), real(&self.tree.join(artifact))) {
            (Some(tree), Some(file)) => inside && file.starts_with(tree) && file.is_file(),
            _ => false,
        }
    }
}

/// Stops what the runner of run `id` left running when it is gone, so an
/// agent does not work on for nobody until a person looks at the run.
/// Nothing is written: the next runner still finds those steps interrupted.
/// What a runner that is there started is never touched.
pub fn stop_strays(store: &Store, id: &str) -> Result<(), String> {
    let path = lock_path(store, id);
    // Without one there never was a runner, and nothing was started.
    if !path.exists() {
        return Ok(());
    }
    let left = {
        // Held while they are read, so none of them is a new runner's.
        let Some(_lock) = claim(&path) else {
            return Ok(());
        };
        let (run, ..) = store.load(id)?;
        let mut left = Vec::new();
        for key in run.running() {
            left.extend(store.process(id, &key)?);
        }
        left
    };
    // A runner that comes meanwhile stops these same ones first, and what it
    // starts after them started later.
    for process in left {
        stop_left(process);
    }
    Ok(())
}

/// Stops what a runner that is gone left running, if it is still the process
/// that was noted and not a later one with its number.
fn stop_left((pid, at): Process) {
    let same = || crate::platform::process_started(pid) == Some(at);
    if pid <= 1 || !same() {
        return;
    }
    send_signal(-pid, process::SIGTERM);
    let until = Instant::now() + Duration::from_secs(5);
    while same() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    // Also when it went by itself, as what it started may not have: its
    // number is not given out again while its group has anyone left. Not
    // when another process has the number, as the group can be that one's.
    if crate::platform::process_started(pid).is_none_or(|now| now == at) {
        send_signal(-pid, SIGKILL);
    }
}

/// Kills this runner, for the test that does so at every point where it
/// writes: `CRC_FLOW_DIE_AT=n` is the nth of them. Never in a release.
struct Deaths(Option<u32>);

impl Deaths {
    fn new() -> Deaths {
        let at = std::env::var("CRC_FLOW_DIE_AT").ok();
        Deaths(
            at.filter(|_| cfg!(debug_assertions))
                .and_then(|n| n.parse().ok()),
        )
    }

    fn maybe(&mut self) {
        match &mut self.0 {
            Some(0) => {
                send_signal(std::process::id() as i32, SIGKILL);
                std::thread::sleep(Duration::from_secs(60));
            }
            Some(left) => *left -= 1,
            None => {}
        }
    }
}

/// Whether `dir` is the top folder of a Git repository, its own or a
/// worktree's. Asked of the file system only: no Git runs in a folder that
/// is only read.
pub(super) fn is_repo_top(dir: &Path) -> bool {
    dir.join(".git").symlink_metadata().is_ok()
}

/// That each folder a run reads is still what it was when the run began:
/// the same real path, a folder, the top of a Git repository, and apart from
/// the worktree `tree` it changes. Asked before each step that reads them,
/// as a run can wait for days: a folder swapped for a link, even to one the
/// account may read, is not read in its place.
pub(super) fn context_holds(context: &[PathBuf], tree: Option<&Path>) -> Result<(), String> {
    for folder in context {
        let gone = |why: &str| format!("{}, which the run reads, {why}", folder.display());
        match std::fs::canonicalize(folder) {
            Ok(real) if real == *folder => {}
            Ok(real) => return Err(gone(&format!("is now {}", real.display()))),
            Err(e) => return Err(gone(&format!("is gone: {e}"))),
        }
        if !folder.is_dir() {
            return Err(gone("is no folder any more"));
        }
        if !is_repo_top(folder) {
            return Err(gone("is no Git repository any more"));
        }
        if let Some(file) = sandbox::git_credentials(folder) {
            return Err(gone(&format!("has a credential in {}", file.display())));
        }
        if let Some(tree) = tree
            && (tree.starts_with(folder) || folder.starts_with(tree))
        {
            return Err(gone(&format!("is in or around {}", tree.display())));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_duplicate_descriptor_cannot_keep_a_finished_runner_active() {
        let temp = Temp::new("flow-lock").unwrap();
        let path = temp.path().join("runner.lock");
        let held = claim(&path).unwrap();
        // Model the copy in a child between fork and exec without a timing race.
        let inherited = held.0.try_clone().unwrap();
        assert!(try_claim(&path).is_none());
        drop(held);
        let next = try_claim(&path).expect("the next runner can start immediately");
        drop(inherited);
        assert!(try_claim(&path).is_none());
        drop(next);
        assert!(try_claim(&path).is_some());
    }

    /// A folder a run reads that is swapped, moved into its worktree or
    /// stops being a repository is not read.
    #[test]
    fn a_folder_a_run_reads_is_read_only_as_it_was() {
        let temp = Temp::new("flow-test").unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        for dir in ["api/.git", "notes/.git", "plain", "tree"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let api = root.join("api");
        let tree = root.join("tree");
        assert_eq!(
            context_holds(std::slice::from_ref(&api), Some(&tree)),
            Ok(())
        );
        // The worktree in it, or it in the worktree.
        let wrong = context_holds(std::slice::from_ref(&root), Some(&tree)).unwrap_err();
        assert!(wrong.contains("is no Git repository"), "{wrong}");
        let inside = tree.join("api");
        std::fs::create_dir_all(inside.join(".git")).unwrap();
        let wrong = context_holds(std::slice::from_ref(&inside), Some(&tree)).unwrap_err();
        assert!(wrong.contains("in or around"), "{wrong}");
        // Not a repository.
        let plain = root.join("plain");
        let wrong = context_holds(std::slice::from_ref(&plain), None).unwrap_err();
        assert!(wrong.contains("no Git repository"), "{wrong}");
        // Swapped for a link to another repository it could read.
        std::fs::rename(&api, root.join("api-was")).unwrap();
        std::os::unix::fs::symlink(root.join("notes"), &api).unwrap();
        let wrong = context_holds(std::slice::from_ref(&api), Some(&tree)).unwrap_err();
        assert!(wrong.contains("is now"), "{wrong}");
        // Gone.
        std::fs::remove_file(&api).unwrap();
        let wrong = context_holds(std::slice::from_ref(&api), None).unwrap_err();
        assert!(wrong.contains("is gone"), "{wrong}");
    }

    #[test]
    fn a_log_is_private_and_begins_with_a_whole_line() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("crc-log-{}", std::process::id()));
        let path = dir.join("logs/a-0-1.log");
        let token = "ghp_".to_owned() + &"a1B2".repeat(9);
        let printed = format!("{}\nand {token}\n", &token[20..]);
        write_log(&path, printed.as_bytes(), printed.len() + 20).unwrap();
        let kept = std::fs::read_to_string(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        // One line that never ended has nothing that can be kept.
        write_log(&path, &token.as_bytes()[9..], 1000).unwrap();
        let cut = std::fs::read_to_string(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(kept, "[the first 41 bytes are not kept]\nand [removed]\n");
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(cut, "[the first 1000 bytes are not kept]\n");
    }

    /// `script` in a process group of its own, its leader reaped once it
    /// ends.
    fn group(script: &str) -> Process {
        use std::os::unix::process::CommandExt;
        let mut child = Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .spawn()
            .unwrap();
        let pid = child.id() as i32;
        let at = crate::platform::process_started(pid).unwrap();
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        (pid, at)
    }

    /// Whether nobody is left in the group `pid`, given a moment.
    fn gone(pid: i32) -> bool {
        let until = Instant::now() + Duration::from_secs(5);
        while send_signal(-pid, 0) {
            if Instant::now() > until {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        true
    }

    #[test]
    fn what_was_left_is_stopped_whole() {
        let (pid, at) = group("sleep 30");
        stop_left((pid, at));
        assert!(gone(pid));
    }

    /// What the step started is stopped also when the step itself ended at
    /// the first ask.
    #[test]
    fn what_was_left_outlives_its_leader_only_for_a_moment() {
        let (pid, at) = group("(trap '' TERM; sleep 30) & sleep 30");
        // For the trap to be set.
        std::thread::sleep(Duration::from_millis(300));
        stop_left((pid, at));
        assert!(gone(pid));
    }

    /// A process with the number that started at another time is a later
    /// one, and so is its group.
    #[test]
    fn a_later_process_with_the_number_is_left_alone() {
        let (pid, (seconds, micros)) = group("sleep 30");
        stop_left((pid, (seconds, micros + 1)));
        let alive = send_signal(-pid, 0);
        send_signal(-pid, SIGKILL);
        assert!(alive);
    }
}
