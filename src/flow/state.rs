//! Where a run stands, and what may happen next.
//!
//! A run is what its events add up to: the same events in the same order
//! always give the same state, so starting again after a crash is reading
//! them back. Nothing here starts a process, reads a clock or touches a
//! file. An event that does not fit the state is an error and changes
//! nothing.

use super::deed::Deed;
use super::def::{Condition, Flow, Git, Loop, Node, Reference, Step, Template, Work};
use crate::json::{self, Value};
use std::collections::BTreeMap;
use std::fmt;

/// The rules a run goes by from its beginning to its end. They are written
/// down with it: events are read back by the rules they were written by.
///
/// 1: the last pass of a loop runs whole.
/// 2: it stops where nobody would look at what comes; see [`Loop::after_until`].
pub const RULES: u32 = 2;

/// One running of a step: in a loop, each pass has its own.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub step: String,
    /// From 1 in a loop, 0 outside of one.
    pub pass: u32,
}

impl Key {
    pub fn new(step: &str, pass: u32) -> Key {
        Key {
            step: step.to_owned(),
            pass,
        }
    }
}

impl std::str::FromStr for Key {
    type Err = String;

    /// As [`Key`] prints: `test`, `review#2`.
    fn from_str(text: &str) -> Result<Key, String> {
        let (step, pass) = match text.split_once('#') {
            Some((step, pass)) => (step, pass.parse().ok()),
            None => (text, Some(0)),
        };
        pass.map(|pass| Key::new(step, pass))
            .ok_or_else(|| format!("{text:?} is not a step of a run"))
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self.pass {
            0 => f.write_str(&self.step),
            pass => write!(f, "{}#{pass}", self.step),
        }
    }
}

/// The files of a worktree when a step was done there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Files {
    /// The snapshot that has them.
    pub commit: String,
    /// The id of their tree: the same for the same files, and only then.
    pub tree: String,
    /// Whether the step changed any.
    pub changed: bool,
}

/// What crc pushed of a run's commit once the run was over.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pushed {
    pub commit: String,
    /// Its branch here.
    pub local_branch: String,
    pub remote: String,
    /// Its branch there.
    pub remote_branch: String,
    /// Where a person sees that branch, when the remote is on GitHub.
    pub url: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Recorded before the step's process is started.
    Started(Key),
    /// Only for what was seen to succeed, with an agent's answer and the
    /// files it left.
    Succeeded(Key, Option<Value>, Option<Files>),
    Failed {
        key: Key,
        why: String,
        /// Whether trying the same again could help.
        again: bool,
        /// Whether its worktree has files in it that nothing vouches for.
        spoiled: bool,
    },
    /// It could not even be started.
    Refused(Key, String),
    /// The runner was gone while it ran. What it did is not known.
    Interrupted(Key),
    Cancelled(Key),
    /// Its condition did not hold.
    Skipped(Key),
    /// A person is being asked.
    Asked(Key),
    /// A person is being asked for a yes to exactly this; see
    /// [`super::deed::Deed`].
    Proposed(Key, Value),
    Approved(Key),
    Rejected(Key, String),
    /// A person has a failed or interrupted step tried once more.
    Retried(Key),
    LoopSkipped(String),
    Pass(String, u32),
    LoopDone(String),
    /// Out of passes, or its end could not be judged.
    LoopFailed(String, String),
    /// Out of passes, and a person is being asked how to go on.
    LoopAsked(String),
    /// They want one more.
    LoopMore(String),
    /// They take what is there as if its end had been reached.
    LoopTaken(String),
    /// They want neither.
    LoopRefused(String, String),
    /// Nothing more starts: a limit of the whole run was reached.
    Halted(String),
    CancelAsked,
    /// What a run that succeeded committed was pushed, by a person's hand.
    Pushed(Pushed),
    /// A pull request was opened for what was pushed: where it is.
    PrOpened(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Pending,
    Running,
    /// For a person.
    Waiting,
    Succeeded,
    Failed(String),
    Interrupted,
    Skipped,
    Cancelled,
}

impl Status {
    /// The word a flow's conditions and crc's output use.
    pub fn word(&self) -> &'static str {
        match self {
            Status::Pending => "pending",
            Status::Running => "running",
            Status::Waiting => "waiting",
            Status::Succeeded => "succeeded",
            Status::Failed(_) => "failed",
            Status::Interrupted => "interrupted",
            Status::Skipped => "skipped",
            Status::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub status: Status,
    /// How often it was started.
    pub attempts: u32,
    /// How often it may be.
    allowed: u32,
    pub output: Option<Value>,
    /// What it left in its worktree.
    pub files: Option<Files>,
    /// What a person was asked to let it do, and whether they did. Only for
    /// this try.
    pub deed: Option<Value>,
    approved: bool,
}

/// A worktree of the flow, by the steps that were done in it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tree {
    /// Goes up when a step failed or was cut off halfway in it. The next one
    /// works in a new folder, with the files of the last good step.
    pub generation: u32,
    /// What the last step that writes left, `None` for the run's start.
    pub files: Option<Files>,
}

#[derive(Clone, Debug, PartialEq)]
enum Round {
    /// In this pass.
    In(u32),
    /// This was the last, and a person says whether it stays so.
    Asked(u32),
    Done(u32),
    Failed(u32, String),
    Skipped,
}

impl Round {
    fn pass(&self) -> u32 {
        match self {
            Round::In(n) | Round::Asked(n) | Round::Done(n) | Round::Failed(n, _) => *n,
            Round::Skipped => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunStatus {
    /// Something runs, or is about to.
    Running,
    /// Only a person can move it on.
    Waiting,
    /// It was cut off in a step, and a person decides about that.
    Paused,
    Succeeded,
    Failed(String),
    Cancelled,
}

impl RunStatus {
    pub fn word(&self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Waiting => "waiting",
            RunStatus::Paused => "paused",
            RunStatus::Succeeded => "succeeded",
            RunStatus::Failed(_) => "failed",
            RunStatus::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Run {
    flow: Flow,
    inputs: BTreeMap<String, String>,
    places: BTreeMap<Key, Place>,
    rounds: BTreeMap<String, Round>,
    trees: BTreeMap<String, Tree>,
    halted: Option<String>,
    cancel: bool,
    agent_runs: u32,
    rules: u32,
    /// The passes a person allowed beyond a loop's own, by its id.
    more: BTreeMap<String, u32>,
    /// The agent runs those take, beside the flow's limit.
    more_agent_runs: u32,
    pushed: Option<Pushed>,
    pull_request: Option<String>,
}

impl Run {
    /// A run of `flow` that has not begun, by the [`RULES`] it was begun
    /// under. Every input has to be one the flow asks for, and every one it
    /// needs has to be there.
    pub fn new(flow: Flow, given: &BTreeMap<String, String>, rules: u32) -> Result<Run, String> {
        if !(1..=RULES).contains(&rules) {
            return Err(format!("it goes by rules this crc does not know ({rules})"));
        }
        if let Some(name) = given
            .keys()
            .find(|name| !flow.inputs.iter().any(|i| i.name == **name))
        {
            return Err(format!("{} has no input called {name}", flow.name));
        }
        let mut inputs = BTreeMap::new();
        for input in &flow.inputs {
            let value = given.get(&input.name).or(input.default.as_ref());
            match value {
                Some(value) if !(input.required && value.trim().is_empty()) => {
                    inputs.insert(input.name.clone(), value.clone());
                }
                _ => return Err(format!("the input {} is needed", input.name)),
            }
        }
        let mut run = Run {
            flow,
            inputs,
            places: BTreeMap::new(),
            rounds: BTreeMap::new(),
            trees: BTreeMap::new(),
            halted: None,
            cancel: false,
            agent_runs: 0,
            rules,
            more: BTreeMap::new(),
            more_agent_runs: 0,
            pushed: None,
            pull_request: None,
        };
        let outside: Vec<Step> = run
            .flow
            .nodes
            .iter()
            .filter_map(|n| match n {
                Node::Step(s) => Some(s.clone()),
                Node::Loop(_) => None,
            })
            .collect();
        run.open(&outside, 0);
        Ok(run)
    }

    fn open(&mut self, steps: &[Step], pass: u32) {
        for step in steps {
            self.places.insert(
                Key::new(&step.id, pass),
                Place {
                    status: Status::Pending,
                    attempts: 0,
                    allowed: step.attempts,
                    output: None,
                    files: None,
                    deed: None,
                    approved: false,
                },
            );
        }
    }

    pub fn flow(&self) -> &Flow {
        &self.flow
    }

    pub fn inputs(&self) -> &BTreeMap<String, String> {
        &self.inputs
    }

    /// Every running of a step so far, and those still to come outside of
    /// loops.
    pub fn places(&self) -> &BTreeMap<Key, Place> {
        &self.places
    }

    pub fn step(&self, key: &Key) -> Option<&Step> {
        self.flow
            .nodes
            .iter()
            .flat_map(|n| n.steps())
            .find(|s| s.id == key.step)
    }

    /// The worktree `name` as it stands.
    pub fn tree(&self, name: &str) -> Tree {
        self.trees.get(name).cloned().unwrap_or_default()
    }

    /// Leaves the folder of the step's worktree as it is, for a new one.
    fn spoil(&mut self, key: &Key) {
        let name = self.step(key).and_then(Step::tree).map(|t| t.0.to_owned());
        if let Some(name) = name {
            self.trees.entry(name).or_default().generation += 1;
        }
    }

    fn the_loop(&self, id: &str) -> Option<&Loop> {
        self.flow.nodes.iter().find_map(|n| match n {
            Node::Loop(l) if l.id == id => Some(l),
            _ => None,
        })
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel
    }

    pub fn is_halted(&self) -> bool {
        self.halted.is_some()
    }

    /// What was pushed of its commit after it was over.
    pub fn pushed(&self) -> Option<&Pushed> {
        self.pushed.as_ref()
    }

    /// Where the pull request opened for that is.
    pub fn pull_request(&self) -> Option<&str> {
        self.pull_request.as_deref()
    }

    /// The commit the run made, and its branch: of its one commit step that
    /// made one. `None` with none, and with more than one.
    pub fn committed(&self) -> Option<(String, String)> {
        let mut made = self.places.iter().filter_map(|(key, place)| {
            let work = self.step(key).map(|s| &s.work);
            if !matches!(work, Some(Work::Git(Git::Commit { .. })))
                || place.status != Status::Succeeded
            {
                return None;
            }
            let output = place.output.as_ref()?;
            let text = |name: &str| Some(output.get(name)?.as_str()?.to_owned());
            Some((text("commit")?, text("branch")?))
        });
        let first = made.next()?;
        made.next().is_none().then_some(first)
    }

    pub fn running(&self) -> Vec<Key> {
        self.with(|s| *s == Status::Running)
    }

    fn with(&self, wanted: impl Fn(&Status) -> bool) -> Vec<Key> {
        self.places
            .iter()
            .filter(|(_, p)| wanted(&p.status))
            .map(|(k, _)| k.clone())
            .collect()
    }

    // What an event does.

    pub fn apply(&mut self, event: &Event) -> Result<(), String> {
        let illegal = |what: &str| Err(format!("{what} does not fit: {event:?}"));
        match event {
            Event::Started(key) => {
                if !self.ready().contains(key) {
                    return illegal("a start");
                }
                let agent = matches!(self.step(key).map(|s| &s.work), Some(Work::Agent(_)));
                self.agent_runs += u32::from(agent);
                let place = self.place(key)?;
                place.attempts += 1;
                place.status = Status::Running;
            }
            Event::Succeeded(key, output, files) => {
                let place = self.in_state(key, &Status::Running)?;
                place.status = Status::Succeeded;
                place.output = output.clone();
                place.files = files.clone();
                let tree = self.step(key).and_then(Step::tree);
                if let Some((name, true)) = tree.map(|(name, writes)| (name.to_owned(), writes)) {
                    self.trees.entry(name).or_default().files = files.clone();
                }
            }
            Event::Failed {
                key,
                why,
                again,
                spoiled,
            } => {
                let stopped = self.cancel || self.halted.is_some();
                let place = self.in_state(key, &Status::Running)?;
                place.approved = false;
                place.status = if *again && !stopped && place.attempts < place.allowed {
                    Status::Pending
                } else {
                    Status::Failed(why.clone())
                };
                if *spoiled {
                    self.spoil(key);
                }
            }
            Event::Refused(key, why) => {
                self.in_state(key, &Status::Pending)?.status = Status::Failed(why.clone());
            }
            Event::Interrupted(key) => {
                let alone = self.step(key).is_some_and(|s| s.retry_interrupted);
                let writes = self.step(key).and_then(Step::tree).is_some_and(|t| t.1);
                let place = self.in_state(key, &Status::Running)?;
                place.approved = false;
                place.status = if alone {
                    // Being cut off is not the step's failure.
                    place.allowed += 1;
                    Status::Pending
                } else {
                    Status::Interrupted
                };
                if writes {
                    self.spoil(key);
                }
            }
            Event::Cancelled(key) => {
                if !self.cancel {
                    return illegal("a cancelled step in a run that goes on");
                }
                self.in_state(key, &Status::Running)?.status = Status::Cancelled;
            }
            Event::Skipped(key) => {
                self.in_state(key, &Status::Pending)?.status = Status::Skipped;
            }
            Event::Asked(key) => {
                if !matches!(self.step(key).map(|s| &s.work), Some(Work::Human { .. })) {
                    return illegal("asking a person");
                }
                self.in_state(key, &Status::Pending)?.status = Status::Waiting;
            }
            Event::Proposed(key, deed) => {
                if self.to_propose().as_ref() != Some(key) {
                    return illegal("a proposal");
                }
                let place = self.in_state(key, &Status::Pending)?;
                place.status = Status::Waiting;
                place.deed = Some(deed.clone());
            }
            Event::Approved(key) => {
                self.may_approve(key)?;
                let asked = self.asks_first(key);
                let place = self.in_state(key, &Status::Waiting)?;
                // A yes to a proposal is not yet its being done.
                place.approved = asked;
                place.status = match asked {
                    true => Status::Pending,
                    false => Status::Succeeded,
                };
            }
            Event::Rejected(key, why) => {
                if self.over().is_some() {
                    return illegal("a decision in a run that is over");
                }
                self.in_state(key, &Status::Waiting)?.status = Status::Failed(why.clone());
            }
            Event::Retried(key) => {
                if self.cancel {
                    return illegal("a retry in a cancelled run");
                }
                // A pass that is past, or a loop that gave up, is history.
                if key.pass > 0 && self.round_of(key) != Some(&Round::In(key.pass)) {
                    return illegal("a retry in a loop that moved on");
                }
                let human = matches!(self.step(key).map(|s| &s.work), Some(Work::Human { .. }));
                // What went on without it has used its failure already.
                let tolerated = self.step(key).is_some_and(|s| s.continue_on_failure);
                let place = self.place(key)?;
                match place.status {
                    Status::Interrupted => {}
                    Status::Failed(_) if !tolerated => {}
                    _ => return illegal("a retry"),
                }
                if !human {
                    place.allowed = place.attempts + 1;
                }
                place.approved = false;
                place.deed = None;
                place.status = Status::Pending;
                self.halted = None;
            }
            Event::LoopSkipped(id) => {
                if self.the_loop(id).is_none() || self.rounds.contains_key(id) {
                    return illegal("skipping a loop");
                }
                self.rounds.insert(id.clone(), Round::Skipped);
            }
            Event::Pass(id, pass) => {
                let Some(l) = self.the_loop(id) else {
                    return illegal("a pass");
                };
                let next = match self.rounds.get(id) {
                    None => 1,
                    Some(Round::In(n)) if self.settled(l, *n) => n + 1,
                    _ => return illegal("a pass"),
                };
                if *pass != next || *pass > self.passes(l) {
                    return illegal("a pass");
                }
                let steps = l.steps.clone();
                self.open(&steps, *pass);
                self.rounds.insert(id.clone(), Round::In(*pass));
            }
            Event::LoopDone(id) => {
                let pass = self.ended_pass(id, event)?;
                self.rounds.insert(id.clone(), Round::Done(pass));
            }
            Event::LoopFailed(id, why) => {
                // Also before its first pass, when its condition has no answer.
                let pass = match self.rounds.get(id) {
                    None if self.the_loop(id).is_some() => 0,
                    _ => self.ended_pass(id, event)?,
                };
                self.rounds
                    .insert(id.clone(), Round::Failed(pass, why.clone()));
            }
            Event::LoopAsked(id) => match (self.the_loop(id), self.rounds.get(id)) {
                (Some(l), Some(&Round::In(n))) if l.asks && self.is_exhausted(l, n) => {
                    self.rounds.insert(id.clone(), Round::Asked(n));
                }
                _ => return illegal("asking about a loop"),
            },
            Event::LoopMore(id) => {
                let (pass, held) = self.asked_about(id)?;
                let agent = |s: &&Step| matches!(s.work, Work::Agent(_));
                // What was held back of this pass, and all of the next.
                let next = self.the_loop(id).map_or(&[][..], |l| &l.steps);
                let takes = held.iter().filter_map(|key| self.step(key));
                let takes = takes.chain(next).filter(agent).count();
                self.more_agent_runs += takes as u32;
                *self.more.entry(id.clone()).or_default() += 1;
                self.rounds.insert(id.clone(), Round::In(pass));
            }
            Event::LoopTaken(id) => {
                let (pass, held) = self.asked_about(id)?;
                self.skip(&held)?;
                self.rounds.insert(id.clone(), Round::Done(pass));
            }
            Event::LoopRefused(id, why) => {
                let (pass, held) = self.asked_about(id)?;
                self.skip(&held)?;
                self.rounds
                    .insert(id.clone(), Round::Failed(pass, why.clone()));
            }
            Event::Halted(why) => {
                if self.over().is_some() {
                    return illegal("a halt of a run that is over");
                }
                self.halted = Some(why.clone());
            }
            Event::CancelAsked => {
                if matches!(
                    self.over(),
                    Some(RunStatus::Succeeded | RunStatus::Cancelled)
                ) {
                    return illegal("cancelling a run that is over");
                }
                self.cancel = true;
            }
            Event::Pushed(pushed) => {
                if self.over() != Some(RunStatus::Succeeded) {
                    return illegal("a push of a run that did not succeed");
                }
                let made = (pushed.commit.clone(), pushed.local_branch.clone());
                if self.committed() != Some(made) {
                    return illegal("a push of what the run did not commit");
                }
                match &self.pushed {
                    // The same, told again.
                    Some(was) if was == pushed => {}
                    Some(_) => return illegal("a second push"),
                    None => self.pushed = Some(pushed.clone()),
                }
            }
            Event::PrOpened(url) => {
                if self.over() != Some(RunStatus::Succeeded) || self.pushed.is_none() {
                    return illegal("a pull request of what was not pushed");
                }
                match &self.pull_request {
                    Some(was) if was == url => {}
                    Some(_) => return illegal("a second pull request"),
                    None => self.pull_request = Some(url.clone()),
                }
            }
        }
        Ok(())
    }

    fn place(&mut self, key: &Key) -> Result<&mut Place, String> {
        self.places
            .get_mut(key)
            .ok_or_else(|| format!("there is no step {key} in this run"))
    }

    fn in_state(&mut self, key: &Key, wanted: &Status) -> Result<&mut Place, String> {
        let place = self.place(key)?;
        if place.status != *wanted {
            return Err(format!(
                "{key} is {}, not {}",
                place.status.word(),
                wanted.word()
            ));
        }
        Ok(place)
    }

    fn ended_pass(&self, id: &str, event: &Event) -> Result<u32, String> {
        match (self.the_loop(id), self.rounds.get(id)) {
            (Some(l), Some(Round::In(n))) if self.settled(l, *n) => Ok(*n),
            _ => Err(format!("the end of a loop does not fit: {event:?}")),
        }
    }

    /// The pass a person is asked about, and what was held back of it.
    fn asked_about(&self, id: &str) -> Result<(u32, Vec<Key>), String> {
        if let Some(over) = self.over() {
            return Err(format!("the run is {}", over.word()));
        }
        match (self.the_loop(id), self.rounds.get(id)) {
            (Some(l), Some(&Round::Asked(pass))) => Ok((pass, self.held(l, pass))),
            _ => Err(format!("{id} is not a loop that waits for a decision")),
        }
    }

    fn skip(&mut self, keys: &[Key]) -> Result<(), String> {
        for key in keys {
            self.in_state(key, &Status::Pending)?.status = Status::Skipped;
        }
        Ok(())
    }

    fn round_of(&self, key: &Key) -> Option<&Round> {
        let l = self.flow.nodes.iter().find_map(|n| match n {
            Node::Loop(l) if l.steps.iter().any(|s| s.id == key.step) => Some(l),
            _ => None,
        })?;
        self.rounds.get(&l.id)
    }

    /// Whether `key` waits for a yes and may have one. What a gate requires
    /// has to have passed, where skipped is not passed, and on the very files
    /// that are there now. A commit is of the files it was proposed with, so
    /// those have to be the ones there now too.
    pub fn may_approve(&self, key: &Key) -> Result<(), String> {
        let Some(place) = self.places.get(key).filter(|p| p.status == Status::Waiting) else {
            return Err(format!("{key} is not waiting for a decision"));
        };
        if let Some(over) = self.over() {
            return Err(format!("the run is {}", over.word()));
        }
        if let Some(Work::Git(Git::Commit { tree, .. })) = self.step(key).map(|s| &s.work) {
            let Some(Deed::Commit { tree: proposed, .. }) =
                place.deed.as_ref().and_then(Deed::read)
            else {
                return Err(format!("what {key} would commit cannot be read"));
            };
            if self.tree(tree).files.is_none_or(|now| now.tree != proposed) {
                return Err(format!(
                    "the files in {tree} changed since {key} was proposed; it has to be proposed again"
                ));
            }
        }
        if let Some(step) = self.step(key) {
            for id in step.requires_fresh() {
                let Some(place) = self
                    .latest(id, key)
                    .filter(|p| p.status == Status::Succeeded)
                else {
                    return Err(format!("{key} requires {id}, which has not passed"));
                };
                let name = self.step(&Key::new(id, 0)).and_then(Step::tree);
                let now = name.and_then(|(name, _)| self.tree(name).files);
                let (Some(ran), Some(now)) = (&place.files, now) else {
                    return Err(format!(
                        "{key} requires {id}, and nobody knows on which files"
                    ));
                };
                if ran.changed {
                    return Err(format!(
                        "{key} requires {id}, which changed files itself, so it shows nothing of them"
                    ));
                }
                if ran.tree != now.tree {
                    return Err(format!(
                        "{key} requires {id}, and the files were changed since it ran"
                    ));
                }
            }
        }
        Ok(())
    }

    // What comes next.

    /// Whether what needs this may go on.
    fn passable(&self, step: &Step, pass: u32) -> bool {
        match self
            .places
            .get(&Key::new(&step.id, pass))
            .map(|p| &p.status)
        {
            Some(Status::Succeeded | Status::Skipped) => true,
            Some(Status::Failed(_)) => step.continue_on_failure,
            _ => false,
        }
    }

    fn settled(&self, l: &Loop, pass: u32) -> bool {
        l.steps.iter().all(|s| self.passable(s, pass))
    }

    /// How many passes `l` may take, with those a person added.
    pub fn passes(&self, l: &Loop) -> u32 {
        l.max + self.more.get(&l.id).copied().unwrap_or(0)
    }

    /// The loops that are out of passes and wait for a person, each with how
    /// many it took.
    pub fn asking(&self) -> Vec<(&Loop, u32)> {
        let rounds = self.rounds.iter().filter_map(|(id, round)| match round {
            Round::Asked(pass) => Some((self.the_loop(id)?, *pass)),
            _ => None,
        });
        rounds.collect()
    }

    /// What is left to do in the last pass of `l` though it is known not to
    /// have been enough: no pass follows to look at it.
    fn held(&self, l: &Loop, pass: u32) -> Vec<Key> {
        if self.rules < 2 || pass < self.passes(l) {
            return Vec::new();
        }
        // Any of its steps stands for the pass. Until what it looks at is
        // over there is no answer, or one that can still change.
        let inside = Key::new(&l.steps[0].id, pass);
        let looks_at = l.until.parts.iter().filter_map(|part| part.left.step());
        let known = looks_at
            .filter_map(|id| l.steps.iter().find(|s| s.id == id))
            .all(|s| self.passable(s, pass));
        if !known || self.judge(Some(&l.until), Some(&inside)) != Ok(false) {
            return Vec::new();
        }
        let after = l.after_until().into_iter();
        after
            .map(|s| Key::new(&s.id, pass))
            .filter(|key| {
                let place = self.places.get(key);
                place.is_some_and(|p| p.status == Status::Pending)
            })
            .collect()
    }

    /// Whether `pass` is the last `l` may take, was not enough, and has
    /// nothing under way but what is held back.
    fn is_exhausted(&self, l: &Loop, pass: u32) -> bool {
        let held = self.held(l, pass);
        let inside = Key::new(&l.steps[0].id, pass);
        let still = |s: &Step| held.iter().any(|key| key.step == s.id);
        pass >= self.passes(l)
            && l.steps.iter().all(|s| self.passable(s, pass) || still(s))
            && self.judge(Some(&l.until), Some(&inside)) == Ok(false)
    }

    fn node_over(&self, node: &Node) -> bool {
        match node {
            Node::Step(s) => self.passable(s, 0),
            Node::Loop(l) => matches!(
                self.rounds.get(&l.id),
                Some(Round::Done(_) | Round::Skipped)
            ),
        }
    }

    fn node_free(&self, needs: &[String]) -> bool {
        needs.iter().all(|need| {
            self.flow
                .nodes
                .iter()
                .any(|n| n.id() == need && self.node_over(n))
        })
    }

    /// Steps that are pending with everything they need behind them.
    fn free(&self) -> Vec<(&Step, Key)> {
        let mut free: Vec<(&Step, u32)> = Vec::new();
        for node in &self.flow.nodes {
            match node {
                Node::Step(s) if self.node_free(&s.needs) => free.push((s, 0)),
                Node::Step(_) => {}
                Node::Loop(l) => {
                    let Some(Round::In(pass)) = self.rounds.get(&l.id) else {
                        continue;
                    };
                    let behind = |need: &String| {
                        l.steps
                            .iter()
                            .any(|s| s.id == *need && self.passable(s, *pass))
                    };
                    let held = self.held(l, *pass);
                    let now = l
                        .steps
                        .iter()
                        .filter(|s| s.needs.iter().all(behind))
                        .filter(|s| !held.iter().any(|key| key.step == s.id));
                    free.extend(now.map(|s| (s, *pass)));
                }
            }
        }
        free.into_iter()
            .map(|(step, pass)| (step, Key::new(&step.id, pass)))
            .filter(|(_, key)| {
                self.places
                    .get(key)
                    .is_some_and(|p| p.status == Status::Pending)
            })
            .collect()
    }

    /// Why nothing new may begin.
    fn stopped(&self) -> bool {
        self.cancel
            || self.halted.is_some()
            || self.broken().is_some()
            || self
                .places
                .values()
                .any(|p| p.status == Status::Interrupted)
    }

    /// The failure the run does not go on after.
    fn broken(&self) -> Option<String> {
        let step = self.places.iter().find_map(|(key, place)| {
            let Status::Failed(why) = &place.status else {
                return None;
            };
            let tolerated = self.step(key).is_some_and(|s| s.continue_on_failure);
            (!tolerated).then(|| format!("{key}: {why}"))
        });
        step.or_else(|| {
            self.rounds.iter().find_map(|(id, round)| match round {
                Round::Failed(_, why) => Some(format!("{id}: {why}")),
                _ => None,
            })
        })
    }

    /// The next thing that follows by itself, with nothing to start and
    /// nobody to ask. It is recorded like everything else.
    pub fn automatic(&self) -> Option<Event> {
        if self.stopped() {
            return None;
        }
        for node in &self.flow.nodes {
            let Node::Loop(l) = node else { continue };
            match self.rounds.get(&l.id) {
                None if self.node_free(&l.needs) => {
                    return Some(match self.judge(l.when.as_ref(), None) {
                        Ok(true) => Event::Pass(l.id.clone(), 1),
                        Ok(false) => Event::LoopSkipped(l.id.clone()),
                        Err(why) => Event::LoopFailed(l.id.clone(), why),
                    });
                }
                Some(Round::In(pass)) if l.asks && self.is_exhausted(l, *pass) => {
                    return Some(Event::LoopAsked(l.id.clone()));
                }
                Some(Round::In(pass)) if !self.settled(l, *pass) => {
                    if self.is_exhausted(l, *pass)
                        && let Some(key) = self.held(l, *pass).into_iter().next()
                    {
                        return Some(Event::Skipped(key));
                    }
                }
                Some(Round::In(pass)) => {
                    // Any of its steps stands for the pass.
                    let inside = Key::new(&l.steps[0].id, *pass);
                    return Some(match self.judge(Some(&l.until), Some(&inside)) {
                        Ok(true) => Event::LoopDone(l.id.clone()),
                        Ok(false) if *pass < self.passes(l) => Event::Pass(l.id.clone(), pass + 1),
                        Ok(false) => Event::LoopFailed(
                            l.id.clone(),
                            format!("exhausted: {pass} passes, and its end was not reached"),
                        ),
                        Err(why) => Event::LoopFailed(l.id.clone(), why),
                    });
                }
                _ => {}
            }
        }
        for (step, key) in self.free() {
            // A step tried again was judged already, on the same values.
            let tried = self.places.get(&key).is_some_and(|p| p.attempts > 0);
            let holds = tried
                || match self.judge(step.when.as_ref(), Some(&key)) {
                    Ok(holds) => holds,
                    Err(why) => return Some(Event::Refused(key, why)),
                };
            if !holds {
                return Some(Event::Skipped(key));
            }
            match step.work {
                Work::Human { .. } => return Some(Event::Asked(key)),
                Work::Agent(_) if self.agent_runs >= self.most_agent_runs() => {
                    return Some(Event::Refused(
                        key,
                        format!("the limit of {} agent runs", self.most_agent_runs()),
                    ));
                }
                _ => {}
            }
        }
        None
    }

    /// The flow's limit, and what the passes a person added take.
    fn most_agent_runs(&self) -> u32 {
        self.flow.limits.agent_runs + self.more_agent_runs
    }

    fn asks_first(&self, key: &Key) -> bool {
        self.step(key).is_some_and(Step::asks_first)
    }

    /// Whether a person said yes to what `key` does, or need not.
    fn is_let(&self, key: &Key) -> bool {
        !self.asks_first(key) || self.places.get(key).is_some_and(|p| p.approved)
    }

    /// The step whose doing has to be worked out now, for a person to say
    /// yes to.
    pub fn to_propose(&self) -> Option<Key> {
        if self.stopped() || self.automatic().is_some() {
            return None;
        }
        let mut free = self.free().into_iter().map(|(_, key)| key);
        free.find(|key| !self.is_let(key))
    }

    /// The steps to start now, as many as may run at once. Empty while
    /// something is still to follow by itself.
    pub fn ready(&self) -> Vec<Key> {
        if self.stopped() || self.automatic().is_some() {
            return Vec::new();
        }
        let room = (self.flow.limits.parallel as usize).saturating_sub(self.running().len());
        let free = self.free().into_iter().map(|(_, key)| key);
        free.filter(|key| self.is_let(key)).take(room).collect()
    }

    fn over(&self) -> Option<RunStatus> {
        match self.status() {
            s @ (RunStatus::Succeeded | RunStatus::Failed(_) | RunStatus::Cancelled) => Some(s),
            _ => None,
        }
    }

    pub fn status(&self) -> RunStatus {
        if self.places.values().any(|p| p.status == Status::Running) {
            return RunStatus::Running;
        }
        if self.cancel {
            return RunStatus::Cancelled;
        }
        if let Some(why) = self.broken().or_else(|| self.halted.clone()) {
            return RunStatus::Failed(why);
        }
        if self
            .places
            .values()
            .any(|p| p.status == Status::Interrupted)
        {
            return RunStatus::Paused;
        }
        if self.flow.nodes.iter().all(|n| self.node_over(n)) {
            return RunStatus::Succeeded;
        }
        if self.automatic().is_none() && self.to_propose().is_none() && self.ready().is_empty() {
            return RunStatus::Waiting;
        }
        RunStatus::Running
    }

    // What steps and conditions see of the run.

    /// The running of step `id` that `from` sees: its own pass inside its
    /// own loop, else the last there was.
    fn latest(&self, id: &str, from: &Key) -> Option<&Place> {
        let own = |key: &Key| {
            self.flow
                .nodes
                .iter()
                .find(|n| n.steps().iter().any(|s| s.id == key.step))
                .map(|n| n.id())
        };
        let key = Key::new(id, 0);
        let node = own(&key)?;
        let pass = if own(from) == Some(node) {
            from.pass
        } else {
            self.rounds.get(node).map_or(0, Round::pass)
        };
        self.places.get(&Key::new(id, pass))
    }

    fn value(&self, reference: &Reference, from: Option<&Key>) -> Option<Value> {
        // Outside of everything, for a loop's own condition.
        let nowhere = Key::new("", 0);
        let from = from.unwrap_or(&nowhere);
        match reference {
            Reference::Input(name) => self.inputs.get(name).map(|v| json::string(v)),
            Reference::Status(id) => Some(json::string(
                // A step of a loop that was skipped has no place.
                self.latest(id, from).map_or("skipped", |p| p.status.word()),
            )),
            Reference::Output(id, path) => {
                let output = self.latest(id, from)?.output.as_ref()?;
                path.iter().try_fold(output, |v, k| v.get(k)).cloned()
            }
        }
    }

    fn judge(&self, condition: Option<&Condition>, from: Option<&Key>) -> Result<bool, String> {
        let Some(condition) = condition else {
            return Ok(true);
        };
        condition
            .holds(&mut |r| self.value(r, from))
            .map_err(|r| format!("its condition needs {r}, which there is not"))
    }

    /// What an agent or a person is asked, with everything put in.
    pub fn prompt(&self, key: &Key) -> Result<String, String> {
        let template = match self.step(key).map(|s| &s.work) {
            Some(Work::Agent(agent)) => &agent.prompt,
            Some(Work::Human { prompt, .. }) => prompt,
            _ => return Err(format!("{key} asks nothing")),
        };
        self.fill(key, template)
    }

    /// `template` of step `key`, with everything put in.
    pub fn fill(&self, key: &Key, template: &Template) -> Result<String, String> {
        template
            .fill(&mut |r| {
                let value = self.value(r, Some(key))?;
                Some(value.as_text().unwrap_or_else(|| json::pretty(&value)))
            })
            .map_err(|r| format!("it needs {r}, which there is not"))
    }
}
