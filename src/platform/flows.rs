//! Flows in the window: the list of runs in the sidebar, and the run chosen
//! beside it, across the whole page: its head with how it stands and what
//! can be done, then its steps and the chosen step side by side, each
//! scrolled on its own, or one under the other on a narrow page. With no
//! run chosen, the page has the runs as a table.
//!
//! What it shows was read by a worker (`window/flows.rs`). Nothing here
//! touches the disk.

pub mod compose;
mod header;
mod overview;
mod page;
mod start;
pub mod timeline;

use crate::flow::api::{self, Group, Row, Standing, What};
use crate::flow::state::{Key, Status};
use crate::project::icons;
use crate::render::{
    font::Atlas,
    layout::{self, Theme, Viewport},
    metal::GlyphInstance,
};
use crate::text::buffer::Buffer;
use std::sync::mpsc;

/// A run's row: its task, then how it stands.
pub const ROW: f32 = 54.0;
/// A group's heading.
const HEADING: f32 = 28.0;
/// A line of text on the page.
const LINE: f32 = 20.0;
/// The page's margin.
const MARGIN: f32 = 24.0;
/// From this width of the page on, the steps and the chosen step are side
/// by side.
const BREAK: f32 = 1000.0;
/// The steps' column there, at its narrowest and widest.
const STEPS_LEAST: f32 = 380.0;
const STEPS_MOST: f32 = 560.0;

const GROUPS: [(Group, &str); 3] = [
    (Group::Yours, "Waiting on you"),
    (Group::Running, "Running"),
    (Group::Ended, "Ended"),
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    NewFlow,
    Example,
    TryReview,
    RefreshAgents,
    /// A run's row, by its place in the list.
    Select(usize),
    TryAgain,
    /// A step on the page, by its place there.
    Step(usize),
    /// A finding of the chosen step, by its place.
    Finding(usize),
    /// What the chosen step's agent did: shown, or folded away.
    Acts,
    /// What the chosen review found, as the task of a new Fix flow.
    FixFindings,
    /// The command of something that can be done now, by its place.
    Act(usize),
    /// The run's page could not be read: once more.
    ReadAgain,
    /// A button of the gate.
    Decide(Decision),
    /// The gate's field for why it is turned down.
    Reason,
    /// A finding shown on the gate, by its place.
    GateFinding(usize),
    /// The decision the run waits for, shown beside the steps.
    Gate,
    /// The guide to flows, in the browser.
    OpenGuide,
    /// The new flow's task, and its check.
    Task,
    Check,
    /// The kind of new flow.
    Kind(crate::flow::builtin::Builtin),
    /// The agent for a role of the new flow, by the role's place.
    Agent(usize, crate::provider::profile::Kind),
    /// A repository in the new flow's folder, by its place, marked to be
    /// changed or read.
    Mark(usize, bool),
    /// Another repository for the new flow.
    ChooseRepo,
    Start,
    /// The yes to an agent's working in the repository, and the no.
    Allow,
    CancelAllow,
    /// What an ended run committed: pushed, or a pull request opened for
    /// it. Only asked for here; the card says what a yes does.
    Publish(What),
    /// The card's yes, and its no.
    Confirm,
    Dismiss,
    /// The run's pull request, in the browser.
    OpenPull,
}

/// What a person can say at a gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
    /// A loop out of passes: one more round of it.
    More,
    /// Or what it came to, as if its end had been reached.
    Take,
    /// Or the end of the run.
    End,
}

impl Decision {
    pub fn label(self) -> &'static str {
        match self {
            Decision::Approve => "Approve",
            Decision::Reject => "Reject",
            Decision::More => "One More Round",
            Decision::Take => "Take It as It Is",
            Decision::End => "End",
        }
    }

    /// Whether it needs a reason typed first.
    pub fn needs_reason(self) -> bool {
        matches!(self, Decision::Reject | Decision::End)
    }

    fn word(self) -> &'static str {
        match self {
            Decision::Approve => "approve",
            Decision::Reject => "reject",
            Decision::More => "more",
            Decision::Take => "take",
            Decision::End => "end",
        }
    }
}

/// What on the gate has the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GateFocus {
    Reason,
    /// A button, by a click or Tab: only then does Space press it.
    Button(Decision),
}

/// A decision as the run's runner is asked it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Ask {
    Approve(Key),
    Reject(Key, String),
    More(String),
    Take(String),
    End(String, String),
}

/// A decision sent to a worker, for the run it is about.
type Deciding = (String, Decision, mpsc::Receiver<Result<String, String>>);

/// Pushing what an ended run committed, or opening its pull request: what a
/// yes does, worked out on a worker, then done there.
pub struct Sending {
    pub run: String,
    pub what: What,
    pub plan: Option<api::Plan>,
    /// Why it could not be worked out, or was not done.
    pub failed: Option<String>,
    reading: Option<mpsc::Receiver<Result<api::Plan, String>>>,
    doing: Option<mpsc::Receiver<Result<api::Done, String>>>,
}

impl Sending {
    pub fn doing(&self) -> bool {
        self.doing.is_some()
    }

    fn busy(&self) -> bool {
        self.reading.is_some() || self.doing.is_some()
    }
}

/// What a yes on a push's or a pull request's card came to.
pub type Sent = (What, Result<api::Done, String>);

/// What can be done now with what a run committed: a push, then a pull
/// request where the remote is on GitHub.
pub fn offered(published: &api::Published) -> Option<What> {
    match (&published.pushed, &published.pull_request) {
        (None, _) if published.remote => Some(What::Push),
        (Some(_), None) if published.github => Some(What::OpenPr),
        _ => None,
    }
}

/// A read of one run's page, for the run and the step it was asked for,
/// with where its steps stand in the flow's order.
type Reading = mpsc::Receiver<Result<(api::Page, timeline::Levels), String>>;

/// Where a line of the list is.
enum Line {
    Heading(&'static str, usize),
    Run(usize),
}

#[derive(Default)]
pub struct Panel {
    /// The runs as last read, `None` before the first answer.
    rows: Option<Vec<Row>>,
    /// Why the last read failed. The list shows this instead of old rows.
    error: Option<String>,
    reading: Option<mpsc::Receiver<Result<Vec<Row>, String>>>,
    /// Something changed after the read under way began.
    pub stale: bool,
    /// How many reads there were, for the self-test.
    reads: usize,
    retries: usize,
    /// The run on the page, by id: the list moves under it.
    pub selected: Option<String>,
    /// The run whose menu is open, by id.
    pub menu_run: Option<String>,
    /// Tells when the files change, while Flows shows.
    pub watcher: Option<crate::project::watch::Watcher>,
    /// The look at a run under way is scheduled.
    pub ticking: bool,
    /// How far the list and the page are scrolled, in points, and how far
    /// they go as last drawn.
    scroll: f32,
    scroll_end: f32,
    page_scroll: f32,
    page_end: f32,
    /// The selected row is to be brought into view.
    reveal: bool,
    /// The chosen run's task and why, cut into lines: for which text and
    /// which width.
    wrapped: Option<(String, f32, Vec<String>)>,
    wrapped_why: Option<(String, f32, Vec<String>)>,
    hits: Vec<(Viewport, Action)>,
    /// What the page shows, for the self-test.
    page: &'static str,
    /// The chosen run's page as last read, by the run's id.
    run_page: Option<(String, Result<api::Page, String>)>,
    page_reading: Option<(String, Reading)>,
    /// Something changed after the read of the page under way began.
    pub page_stale: bool,
    /// The step chosen on the page; `None` for the one most worth a look.
    step: Option<Key>,
    /// The arrows go through the steps, not the runs.
    pub on_steps: bool,
    /// The chosen step's row is to be brought into view.
    reveal_step: bool,
    /// Where the chosen run's steps stand in its flow's order, as last read.
    levels: timeline::Levels,
    /// The steps' places on the page in the order the timeline shows them.
    order: Vec<usize>,
    /// The steps' column, while it is beside the chosen step, as last
    /// drawn; it scrolls on its own then.
    steps_rect: Option<Viewport>,
    steps_scroll: f32,
    steps_end: f32,
    texts: page::Texts,
    /// Whether what a step's agent did is shown, as chosen, by run and
    /// step. One not chosen shows it only when the step failed.
    acts_open: std::collections::BTreeMap<(String, Key), bool>,
    /// Why the gate is turned down, as it is typed.
    pub reason: Buffer,
    pub gate_focus: Option<GateFocus>,
    /// A decision under way, on a worker.
    deciding: Option<Deciding>,
    /// What was done from the run's head, for that run, on a worker.
    acting: Option<(String, mpsc::Receiver<Result<String, api::Refused>>)>,
    /// What a refusal there offered instead, for that run.
    instead: Option<(String, api::Next)>,
    /// What the last one came to, for its run: a failure stays on the gate.
    decided: Option<(String, Result<String, String>)>,
    /// The runs that wait on you whose wait was told; `None` before the
    /// first read, which tells none.
    pub told: Option<std::collections::BTreeSet<String>>,
    /// The list was read since the waits were last looked at.
    pub fresh: bool,
    /// A new flow, at the top of the page while no run is chosen.
    pub compose: compose::Composer,
    /// A push or a pull request asked for, by the run it is of.
    sending: Option<Sending>,
    /// What a yes on its card does, cut into lines.
    wrapped_says: Option<(String, usize, Vec<String>)>,
}

impl Panel {
    /// A read is under way, of the list or of a page, or a push.
    pub fn busy(&self) -> bool {
        self.reading.is_some()
            || self.page_reading.is_some()
            || self.sending.as_ref().is_some_and(Sending::busy)
    }

    /// A read of the list is under way.
    pub fn list_busy(&self) -> bool {
        self.reading.is_some()
    }

    /// The run whose page is to be read, and the step asked for on it.
    pub fn page_wanted(&self) -> Option<(String, Option<Key>)> {
        Some((self.selected.clone()?, self.step.clone()))
    }

    pub fn page_busy(&self) -> bool {
        self.page_reading.is_some()
    }

    /// Waits for the page of `id`, which a worker sends.
    pub fn expect_page(&mut self, id: String, answer: Reading) {
        self.page_stale = false;
        self.page_reading = Some((id, answer));
    }

    /// Takes the page once it is there. Whether it was.
    pub fn poll_page(&mut self) -> bool {
        let Some((id, reading)) = &self.page_reading else {
            return false;
        };
        let answer = match reading.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("the read stopped".into()),
        };
        let id = id.clone();
        self.page_reading = None;
        // Another run was chosen meanwhile: its own read follows.
        if self.selected.as_ref() == Some(&id) {
            let answer = answer.map(|(page, levels)| {
                self.levels = levels;
                page
            });
            self.run_page = Some((id, answer));
        }
        true
    }

    /// The page of the chosen run, once it is read.
    fn page_of_selected(&self) -> Option<&Result<api::Page, String>> {
        let (id, page) = self.run_page.as_ref()?;
        (self.selected.as_ref() == Some(id)).then_some(page)
    }

    fn read_page(&self) -> Option<&api::Page> {
        self.page_of_selected()?.as_ref().ok()
    }

    /// What the chosen run waits for you to decide, as last read.
    pub fn gate(&self) -> Option<&api::Gate> {
        self.read_page()?.gate.as_ref()
    }

    /// The gate's buttons, in their order: the yes last.
    pub fn buttons(&self) -> Vec<Decision> {
        match self.gate().map(|g| &g.asks) {
            Some(api::Asks::Step(_)) => vec![Decision::Reject, Decision::Approve],
            Some(api::Asks::Loop { .. }) => vec![Decision::End, Decision::Take, Decision::More],
            None => Vec::new(),
        }
    }

    /// Whether `decision` can be made now.
    pub fn can(&self, decision: Decision) -> bool {
        let Some(gate) = self.gate() else {
            return false;
        };
        if self.deciding.is_some() || !self.buttons().contains(&decision) {
            return false;
        }
        match decision {
            Decision::Approve => gate.refused.is_none(),
            d if d.needs_reason() => !self.reason.rope.to_string().trim().is_empty(),
            _ => true,
        }
    }

    /// The run and what its runner is asked, when `decision` can be made.
    pub fn ask(&self, decision: Decision) -> Option<(String, Ask)> {
        if !self.can(decision) {
            return None;
        }
        let gate = self.gate()?;
        let why = self.reason.rope.to_string().trim().to_owned();
        let ask = match (&gate.asks, decision) {
            (api::Asks::Step(key), Decision::Approve) => Ask::Approve(key.clone()),
            (api::Asks::Step(key), Decision::Reject) => Ask::Reject(key.clone(), why),
            (api::Asks::Loop { id, .. }, Decision::More) => Ask::More(id.clone()),
            (api::Asks::Loop { id, .. }, Decision::Take) => Ask::Take(id.clone()),
            (api::Asks::Loop { id, .. }, Decision::End) => Ask::End(id.clone(), why),
            _ => return None,
        };
        Some((self.selected.clone()?, ask))
    }

    /// Whether a field has the keys: the gate's, or the new flow's.
    pub fn typing(&self) -> bool {
        self.field().is_some()
    }

    /// Whether the new flow shows: the runs were read, and none is chosen.
    pub fn composing(&self) -> bool {
        self.selected.is_none() && self.rows.is_some() && self.error.is_none()
    }

    /// The field that has the keys, if one does.
    pub fn field(&self) -> Option<&Buffer> {
        if self.gate_focus == Some(GateFocus::Reason) && self.gate().is_some() {
            return Some(&self.reason);
        }
        self.compose.field().filter(|_| self.composing())
    }

    pub fn field_mut(&mut self) -> Option<&mut Buffer> {
        if self.gate_focus == Some(GateFocus::Reason) && self.gate().is_some() {
            return Some(&mut self.reason);
        }
        if !self.composing() {
            return None;
        }
        self.compose.field_mut()
    }

    /// Whether Return starts the new flow: only from its task. Never at a
    /// gate, which no key decides but Space on a button.
    pub fn return_starts(&self) -> bool {
        self.composing() && self.compose.focus == Some(compose::Field::Task)
    }

    /// Whether Command-Return does: from either of the new flow's fields.
    pub fn command_return_starts(&self) -> bool {
        self.composing() && self.compose.focus.is_some()
    }

    /// Tab: the next of the field and the buttons that can act, around;
    /// `back` for Shift-Tab.
    pub fn focus_next(&mut self, back: bool) {
        if self.gate().is_none() {
            return;
        }
        let mut stops = vec![GateFocus::Reason];
        let buttons = self.buttons().into_iter().filter(|d| self.can(*d));
        stops.extend(buttons.map(GateFocus::Button));
        let at = self
            .gate_focus
            .and_then(|f| stops.iter().position(|s| *s == f));
        let next = match (at, back) {
            (None, false) => 0,
            (None, true) => stops.len() - 1,
            (Some(at), false) => (at + 1) % stops.len(),
            (Some(at), true) => (at + stops.len() - 1) % stops.len(),
        };
        self.gate_focus = Some(stops[next]);
    }

    /// The button Space presses: only one that has the focus.
    pub fn focused_button(&self) -> Option<Decision> {
        match self.gate_focus {
            Some(GateFocus::Button(d)) if self.gate().is_some() => Some(d),
            _ => None,
        }
    }

    /// Waits for the decision on `run`, which a worker sends.
    pub fn expect_decision(
        &mut self,
        run: String,
        decision: Decision,
        answer: mpsc::Receiver<Result<String, String>>,
    ) {
        self.decided = None;
        self.deciding = Some((run, decision, answer));
    }

    pub fn deciding(&self) -> bool {
        self.deciding.is_some()
    }

    /// What a decision came to, once it is there. What the gate had typed
    /// goes with a yes or a no that was taken.
    pub fn poll_decision(&mut self) -> Option<(Decision, Result<String, String>)> {
        let (run, decision, answer) = self.deciding.as_ref()?;
        let said = match answer.try_recv() {
            Ok(said) => said,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("the decision was not sent".into()),
        };
        let (run, decision) = (run.clone(), *decision);
        self.deciding = None;
        if said.is_ok() && self.selected.as_ref() == Some(&run) {
            self.reason = Buffer::new();
            self.gate_focus = None;
        }
        self.decided = Some((run, said.clone()));
        Some((decision, said))
    }

    /// What can be done now with what the chosen run committed.
    pub fn offered(&self) -> Option<What> {
        offered(self.read_page()?.published.as_ref()?)
    }

    /// The run to work out `what` for: when it is what can be done, and
    /// nothing is under way.
    pub fn publish_wanted(&self, what: What) -> Option<String> {
        if self.sending.as_ref().is_some_and(Sending::busy) || self.offered() != Some(what) {
            return None;
        }
        self.selected.clone()
    }

    /// Waits for what a yes to `what` does with what `run` committed, which
    /// a worker sends.
    pub fn expect_plan(
        &mut self,
        run: String,
        what: What,
        answer: mpsc::Receiver<Result<api::Plan, String>>,
    ) {
        self.wrapped_says = None;
        self.sending = Some(Sending {
            run,
            what,
            plan: None,
            failed: None,
            reading: Some(answer),
            doing: None,
        });
    }

    /// The push or the pull request on the chosen run's card, once it can
    /// be done: what it is, for which run, and what a yes does.
    pub fn confirm(&self) -> Option<(String, What, api::Plan)> {
        let sending = self.sending.as_ref()?;
        if sending.busy() || self.selected.as_ref() != Some(&sending.run) {
            return None;
        }
        Some((sending.run.clone(), sending.what, sending.plan.clone()?))
    }

    /// Waits for the yes on the card to be done, which a worker sends.
    pub fn expect_done(&mut self, answer: mpsc::Receiver<Result<api::Done, String>>) {
        if let Some(sending) = &mut self.sending {
            sending.failed = None;
            sending.doing = Some(answer);
        }
    }

    /// Puts the card away, unless what it asked for is under way.
    pub fn dismiss(&mut self) {
        if !self.sending.as_ref().is_some_and(Sending::doing) {
            self.sending = None;
        }
    }

    /// Takes what a worker sent about a push or a pull request: whether
    /// anything came, and what a yes came to once it is done. One that was
    /// done takes its card away.
    pub fn poll_sending(&mut self) -> (bool, Option<Sent>) {
        let Some(sending) = &mut self.sending else {
            return (false, None);
        };
        if let Some(reading) = &sending.reading {
            let read = match reading.try_recv() {
                Ok(read) => read,
                Err(mpsc::TryRecvError::Empty) => return (false, None),
                Err(mpsc::TryRecvError::Disconnected) => Err("it was not worked out".into()),
            };
            sending.reading = None;
            match read {
                Ok(plan) => sending.plan = Some(plan),
                Err(why) => sending.failed = Some(why),
            }
            return (true, None);
        }
        let Some(doing) = &sending.doing else {
            return (false, None);
        };
        let said = match doing.try_recv() {
            Ok(said) => said,
            Err(mpsc::TryRecvError::Empty) => return (false, None),
            Err(mpsc::TryRecvError::Disconnected) => Err("it was not sent".into()),
        };
        sending.doing = None;
        let what = sending.what;
        match &said {
            Ok(_) => self.sending = None,
            Err(why) => sending.failed = Some(why.clone()),
        }
        (true, Some((what, said)))
    }

    /// Where the chosen run's pull request is.
    pub fn pull_request(&self) -> Option<String> {
        let published = self.read_page()?.published.as_ref()?;
        published.pull_request.clone()
    }

    /// The file a finding on the gate names, as [`Self::finding`].
    pub fn gate_finding(&self, index: usize) -> Option<Result<(std::path::PathBuf, u64), String>> {
        let gate = self.gate()?;
        let (_, found) = gate.findings.get(index)?;
        let Some(tree) = &gate.tree else {
            return Some(Err("The worktree of this run is gone".into()));
        };
        Some(inside(tree, &found.file).map(|path| (path, found.line)))
    }

    /// How many runs wait for a decision of yours.
    pub fn waiting(&self) -> usize {
        let rows = self.rows().iter();
        rows.filter(|r| r.standing == Standing::Waiting).count()
    }

    /// The runs that began to wait on you since this was last asked, each
    /// with its title, and those that stopped. The first read tells none:
    /// those waits were there before crc was. `showing` is the run in front
    /// of you, which is told by being there.
    pub fn waits(&mut self, showing: Option<&str>) -> (Vec<(String, String)>, Vec<String>) {
        let waiting: std::collections::BTreeSet<String> = (self.rows().iter())
            .filter(|r| r.standing == Standing::Waiting)
            .map(|r| r.id.clone())
            .collect();
        let Some(told) = &mut self.told else {
            self.told = Some(waiting);
            return (Vec::new(), Vec::new());
        };
        let ended: Vec<String> = told.difference(&waiting).cloned().collect();
        let mut began = Vec::new();
        for row in self.rows.iter().flatten() {
            if waiting.contains(&row.id) && told.insert(row.id.clone()) && showing != Some(&row.id)
            {
                began.push((row.id.clone(), row.title.clone()));
            }
        }
        for id in &ended {
            told.remove(id);
        }
        (began, ended)
    }

    /// The step the page shows, as asked for or as read.
    fn shown_step(&self) -> Option<Key> {
        let page = self.read_page()?;
        let read = page.chosen.as_ref().and_then(|d| d.key.clone());
        self.step.clone().or(read)
    }

    /// Whether the decision the run waits for is shown, not a step: until
    /// a step is chosen.
    fn showing_gate(&self) -> bool {
        self.gate().is_some() && self.step.is_none()
    }

    /// Chooses the step at `index` on the page.
    pub fn choose_step(&mut self, index: usize) {
        let Some(key) = self
            .read_page()
            .and_then(|p| p.steps.get(index))
            .map(|s| s.key.clone())
        else {
            return;
        };
        if self.steps_rect.is_some() && self.step.as_ref() != Some(&key) {
            // Beside the steps: another step's detail from its top.
            self.page_scroll = 0.0;
        }
        self.step = Some(key);
        self.on_steps = true;
        self.reveal_step = true;
    }

    /// Shows the decision the run waits for beside its steps again.
    pub fn show_gate(&mut self) {
        if self.steps_rect.is_some() && self.step.is_some() {
            self.page_scroll = 0.0;
        }
        self.step = None;
        self.on_steps = false;
    }

    /// The step `by` places from the one shown, the first when none is.
    pub fn step_by(&mut self, by: isize) {
        let Some(page) = self.read_page() else {
            return;
        };
        let Some(last) = page.steps.len().checked_sub(1) else {
            return;
        };
        // In the order the timeline shows them.
        let order: Vec<usize> = match self.order.len() == page.steps.len() {
            true => self.order.clone(),
            false => (0..page.steps.len()).collect(),
        };
        let shown = self.shown_step();
        let at = (order.iter()).position(|&n| Some(&page.steps[n].key) == shown.as_ref());
        let to = match at {
            Some(at) => order[at.saturating_add_signed(by).min(last)],
            None => order[0],
        };
        self.choose_step(to);
    }

    /// The arrows go to the steps, from the one shown. Whether there are any.
    pub fn to_steps(&mut self) -> bool {
        let Some(shown) = self.shown_step() else {
            return false;
        };
        self.step = Some(shown);
        self.on_steps = true;
        self.reveal_step = true;
        true
    }

    /// The run and what is done to it by the button at `index` of its
    /// head; none while something done there is under way.
    pub fn act(&self, index: usize) -> Option<(String, api::RunAct)> {
        if self.acting.is_some() {
            return None;
        }
        let act = self.next().get(index)?.act.clone();
        Some((self.selected.clone()?, act))
    }

    /// What can be done now at the head of the chosen run: what its page
    /// offers, and what a refusal there offered instead.
    pub fn next(&self) -> Vec<api::Next> {
        let mut next = self.read_page().map(|p| p.next.clone()).unwrap_or_default();
        if let Some((run, instead)) = &self.instead
            && self.selected.as_ref() == Some(run)
        {
            next.push(instead.clone());
        }
        next
    }

    /// Waits for what was done to `run`, which a worker says.
    pub fn expect_act(
        &mut self,
        run: String,
        answer: mpsc::Receiver<Result<String, api::Refused>>,
    ) {
        self.instead = None;
        self.acting = Some((run, answer));
    }

    pub fn acting(&self) -> bool {
        self.acting.is_some()
    }

    /// How what was done went, once it is said.
    pub fn poll_act(&mut self) -> Option<Result<String, String>> {
        let (run, answer) = self.acting.as_ref()?;
        let said = match answer.try_recv() {
            Ok(said) => said,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("it was not done".to_owned().into()),
        };
        let run = run.clone();
        self.acting = None;
        Some(said.map_err(|refused| {
            self.instead = refused.instead.map(|next| (run, next));
            refused.why
        }))
    }

    /// The file a finding names, in the worktree of its step, with its
    /// line; or why it cannot be opened.
    pub fn finding(&self, index: usize) -> Option<Result<(std::path::PathBuf, u64), String>> {
        let detail = self.read_page()?.chosen.as_ref()?;
        let found = detail.review.as_ref()?.findings.get(index)?;
        let Some(tree) = &detail.tree else {
            return Some(Err("The worktree of this step is gone".into()));
        };
        Some(inside(tree, &found.file).map(|path| (path, found.line)))
    }

    /// Whether what the shown step's agent did is listed: as chosen for
    /// it, else only when the step failed.
    fn acts_shown(&self) -> bool {
        let (Some(id), Some(page), Some(key)) =
            (&self.selected, self.read_page(), self.shown_step())
        else {
            return false;
        };
        let failed = (page.steps.iter())
            .find(|s| s.key == key)
            .is_some_and(|s| matches!(s.status, Status::Failed(_)));
        let chosen = self.acts_open.get(&(id.clone(), key)).copied();
        chosen.unwrap_or(failed)
    }

    /// Shows what the shown step's agent did, or folds it away.
    pub fn toggle_acts(&mut self) {
        let open = self.acts_shown();
        if let (Some(id), Some(key)) = (self.selected.clone(), self.shown_step()) {
            self.acts_open.insert((id, key), !open);
        }
    }

    /// The new flow, set to fix what the shown review found, in the run's
    /// repository: no run is chosen then, and nothing starts until Start is
    /// pressed. Whether there was such a review.
    pub fn fix_findings(&mut self) -> bool {
        let Some(repo) = self.selected_index().map(|n| self.rows()[n].repo.clone()) else {
            return false;
        };
        let shown = self.shown_step();
        let Some(review) = (self.read_page())
            .and_then(|p| p.chosen.as_ref())
            .filter(|d| d.key.is_some() && d.key == shown)
            .and_then(|d| d.review.as_ref())
            .filter(|r| !r.findings.is_empty())
        else {
            return false;
        };
        let task = page::fix_task(&review.findings);
        self.selected = None;
        self.forget_page();
        self.page_scroll = 0.0;
        self.reason = Buffer::new();
        self.gate_focus = None;
        self.compose
            .prefill(crate::flow::builtin::Builtin::Fix, repo, &task);
        true
    }

    /// Waits for `answer`, which a worker sends.
    pub fn expect(&mut self, answer: mpsc::Receiver<Result<Vec<Row>, String>>) {
        self.reads += 1;
        self.stale = false;
        self.reading = Some(answer);
    }

    /// Takes the answer once it is there. Whether it was.
    pub fn poll(&mut self) -> bool {
        let Some(reading) = &self.reading else {
            return false;
        };
        let answer = match reading.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("the read stopped".into()),
        };
        self.reading = None;
        self.take(answer);
        true
    }

    fn take(&mut self, answer: Result<Vec<Row>, String>) {
        self.fresh = true;
        match answer {
            Ok(rows) => {
                if let Some(id) = &self.selected
                    && !rows.iter().any(|r| r.id == *id)
                {
                    self.selected = None;
                    self.page_scroll = 0.0;
                    self.forget_page();
                }
                self.rows = Some(rows);
                self.error = None;
                // The run just begun here, once the list has it.
                if let Some(id) = self.compose.started.take() {
                    if self.rows().iter().any(|r| r.id == id) {
                        self.show_run(&id);
                    } else {
                        self.compose.started = Some(id);
                    }
                }
            }
            // The choice stays for when it can be read again.
            Err(why) => {
                self.rows = None;
                self.error = Some(why);
            }
        }
    }

    /// Forgets what went wrong, so the next read shows that it is one.
    pub fn forget_error(&mut self) {
        self.retries += 1;
        self.error = None;
    }

    /// Forgets the page that could not be read, for the same reason.
    pub fn forget_page_error(&mut self) {
        if self.run_page.as_ref().is_some_and(|(_, p)| p.is_err()) {
            self.run_page = None;
        }
    }

    fn forget_page(&mut self) {
        self.step = None;
        self.on_steps = false;
    }

    pub(crate) fn rows(&self) -> &[Row] {
        self.rows.as_deref().unwrap_or_default()
    }

    /// Whether a runner works on one of them.
    pub fn any_running(&self) -> bool {
        self.rows().iter().any(|r| r.standing == Standing::Running)
    }

    fn selected_index(&self) -> Option<usize> {
        let id = self.selected.as_ref()?;
        self.rows().iter().position(|r| r.id == *id)
    }

    /// Leave the run untouched and return to the draft for this window.
    pub fn new_flow(&mut self) {
        self.selected = None;
        self.forget_page();
        self.page_scroll = 0.0;
        self.steps_scroll = 0.0;
        self.gate_focus = None;
        self.compose.cancel_confirm();
        self.compose.focus = Some(compose::Field::Task);
    }

    pub fn select(&mut self, index: usize) {
        let Some(id) = self.rows().get(index).map(|r| r.id.clone()) else {
            return;
        };
        if self.selected.as_ref() != Some(&id) {
            self.page_scroll = 0.0;
            self.forget_page();
            self.reason = Buffer::new();
            self.gate_focus = None;
        }
        self.compose.focus = None;
        self.selected = Some(id);
        self.on_steps = false;
        self.reveal = true;
    }

    /// Shows the run `id` with its gate at the top, read or not yet.
    pub fn show_run(&mut self, id: &str) {
        if self.selected.as_deref() != Some(id) {
            self.forget_page();
            self.reason = Buffer::new();
        }
        self.selected = Some(id.to_owned());
        self.gate_focus = None;
        self.compose.focus = None;
        self.on_steps = false;
        self.page_scroll = 0.0;
        self.reveal = true;
    }

    /// The row `by` places from the chosen one, the first when none is.
    pub fn step(&mut self, by: isize) {
        let Some(last) = self.rows().len().checked_sub(1) else {
            return;
        };
        let to = match self.selected_index() {
            Some(at) => at.saturating_add_signed(by).min(last),
            None => 0,
        };
        self.select(to);
    }

    pub fn id_at(&self, index: usize) -> Option<String> {
        self.rows().get(index).map(|r| r.id.clone())
    }

    pub fn scroll_by(&mut self, points: f32) {
        self.scroll = (self.scroll + points).clamp(0.0, self.scroll_end);
    }

    pub fn scroll_page_by(&mut self, points: f32) {
        self.page_scroll = (self.page_scroll + points).clamp(0.0, self.page_end);
    }

    /// Scrolls what of the page is at `(x, y)`: the steps' column when it
    /// is beside the chosen step, else the rest.
    pub fn scroll_page_at(&mut self, x: f32, y: f32, points: f32) {
        match self.steps_rect {
            Some(rect) if rect.contains(x, y) => {
                self.steps_scroll = (self.steps_scroll + points).clamp(0.0, self.steps_end);
            }
            _ => self.scroll_page_by(points),
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Action> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, action)| action.clone())
    }

    /// A region by the name a self-test script uses, as last drawn:
    /// `flows.run.0` (by the place in the list), `flows.step.0`,
    /// `flows.finding.0`, `flows.acts` (what the step's agent did, shown or
    /// not), `flows.fix` (its findings to fix), `flows.act.0`,
    /// `flows.again`, `flows.read-again`,
    /// `flows.gate` (its line among the steps), and the gate's `flows.reason`, `flows.approve`, `flows.reject`,
    /// `flows.more`, `flows.take`, `flows.end`, `flows.gate-finding.0`, and
    /// the new flow's `flows.task`, `flows.check`, `flows.kind.review`,
    /// `flows.agent.1.codex` (by the role's place), `flows.repo`,
    /// `flows.mark.0.change` and `flows.mark.0.read` (by the place of the
    /// repository in the folder),
    /// `flows.start`, `flows.allow`, `flows.cancel-allow` and `flows.guide`,
    /// and an ended run's `flows.push`, `flows.open-pr`, `flows.confirm`,
    /// `flows.dismiss` and `flows.pull`.
    pub fn named(&self, name: &str) -> Option<Viewport> {
        let want = match name.strip_prefix("flows.")? {
            "again" => Action::TryAgain,
            "read-again" => Action::ReadAgain,
            "reason" => Action::Reason,
            "approve" => Action::Decide(Decision::Approve),
            "reject" => Action::Decide(Decision::Reject),
            "more" => Action::Decide(Decision::More),
            "take" => Action::Decide(Decision::Take),
            "end" => Action::Decide(Decision::End),
            "gate" => Action::Gate,
            "guide" => Action::OpenGuide,
            "task" => Action::Task,
            "check" => Action::Check,
            "repo" => Action::ChooseRepo,
            "new" => Action::NewFlow,
            "example" => Action::Example,
            "try-review" => Action::TryReview,
            "refresh-agents" => Action::RefreshAgents,
            "start" => Action::Start,
            "acts" => Action::Acts,
            "fix" => Action::FixFindings,
            "allow" => Action::Allow,
            "cancel-allow" => Action::CancelAllow,
            "push" => Action::Publish(What::Push),
            "open-pr" => Action::Publish(What::OpenPr),
            "confirm" => Action::Confirm,
            "dismiss" => Action::Dismiss,
            "pull" => Action::OpenPull,
            rest if rest.starts_with("kind.") => {
                let kind = crate::flow::builtin::Builtin::named(&rest[5..])?;
                Action::Kind(kind)
            }
            rest if rest.starts_with("mark.") => {
                let (n, mark) = rest[5..].split_once('.')?;
                let change = match mark {
                    "change" => true,
                    "read" => false,
                    _ => return None,
                };
                Action::Mark(n.parse().ok()?, change)
            }
            rest if rest.starts_with("agent.") => {
                let (n, kind) = rest[6..].split_once('.')?;
                let kind = crate::provider::profile::Kind::ALL
                    .into_iter()
                    .find(|k| k.name() == kind)?;
                Action::Agent(n.parse().ok()?, kind)
            }
            rest => {
                let (what, n) = rest.split_once('.')?;
                let n = n.parse().ok()?;
                match what {
                    "run" => Action::Select(n),
                    "step" => Action::Step(n),
                    "finding" => Action::Finding(n),
                    "act" => Action::Act(n),
                    "gate-finding" => Action::GateFinding(n),
                    _ => return None,
                }
            }
        };
        self.hits
            .iter()
            .find(|(_, a)| *a == want)
            .map(|(rect, _)| *rect)
    }

    /// For the self-test: each run as `title=standing@repository`, the
    /// chosen one starred.
    pub fn report_rows(&self) -> String {
        let selected = self.selected_index();
        let rows = self.rows().iter().enumerate().map(|(i, r)| {
            let star = if selected == Some(i) { "*" } else { "" };
            format!("{star}{}={}@{}", r.title, r.standing.word(), r.place)
        });
        rows.collect::<Vec<_>>().join(" | ")
    }

    /// For the self-test: whether Flows is `on`, what the list and the page
    /// show, the reads so far, and what would cause another.
    pub fn report(&self, on: bool) -> String {
        let list = match (&self.error, &self.rows) {
            (Some(_), _) => "error",
            (None, None) => "loading",
            (None, Some(rows)) if rows.is_empty() => "empty",
            _ => "rows",
        };
        format!(
            "{} list={list} page={} scroll={:.0}/{:.0} reads={} ticking={} watching={} columns={} detail={:.0}/{:.0} timeline={:.0}/{:.0} retries={}",
            if on { "on" } else { "off" },
            if self.page.is_empty() { "-" } else { self.page },
            self.scroll,
            self.scroll_end,
            self.reads,
            self.ticking,
            self.watcher.is_some(),
            if self.steps_rect.is_some() { 2 } else { 1 },
            self.page_scroll,
            self.page_end,
            self.steps_scroll,
            self.steps_end,
            self.retries,
        )
    }

    /// For the self-test: the chosen run's page, as read. Each step with
    /// how it stands, the step shown starred, what it shows, and the
    /// commands of what can be done.
    pub fn report_page(&self) -> String {
        let page = match self.page_of_selected() {
            _ if self.selected.is_none() => return "-".into(),
            None => return "loading".into(),
            Some(Err(why)) => return format!("error {why}"),
            Some(Ok(page)) => page,
        };
        let shown = self.shown_step();
        let steps = page.steps.iter().map(|s| {
            let star = if Some(&s.key) == shown.as_ref() {
                "*"
            } else {
                ""
            };
            format!("{star}{}={}", s.key, s.status.word())
        });
        let mut shows = Vec::new();
        if let Some(detail) = page.chosen.as_ref().filter(|d| d.key == shown) {
            let parts = [
                ("asked", detail.asked.is_some()),
                ("answer", detail.answer.is_some()),
                ("printed", detail.printed.is_some()),
                ("acts", detail.acts.is_some()),
                ("tree", detail.tree.is_some()),
            ];
            shows.extend(
                parts
                    .iter()
                    .filter(|(_, is)| *is)
                    .map(|(w, _)| w.to_string()),
            );
            if let Some(review) = &detail.review {
                shows.push(format!("findings:{}", review.findings.len()));
            }
            match &detail.changes {
                Some(Ok(c)) => shows.push(format!("files:{}", c.files.len())),
                Some(Err(_)) => shows.push("changes:error".into()),
                None => {}
            }
        } else {
            shows.push("reading".into());
        }
        let next: Vec<&str> = page.next.iter().map(|n| n.command.as_str()).collect();
        let mut said = format!(
            "steps={} shows={}{} keys={} next={}",
            steps.collect::<Vec<_>>().join(","),
            shows.join(","),
            if self.showing_gate() { " decision" } else { "" },
            if self.on_steps { "steps" } else { "runs" },
            next.join(" | "),
        );
        if let Some(gate) = &page.gate {
            said += &format!(" gate={}", self.report_gate(gate));
        }
        if page.signing.is_some() {
            said += " signing";
        }
        if !page.reads.is_empty() {
            let names: Vec<String> = (page.reads.iter())
                .map(|f| {
                    f.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            said += &format!(" reads={}", names.join(","));
            if !page.reads_changed.is_empty() {
                said += &format!(" reads_changed={}", page.reads_changed.len());
            }
        }
        if let Some(published) = &page.published {
            let stands = match (&published.pushed, &published.pull_request) {
                (_, Some(_)) => "opened",
                (Some(_), None) => "pushed",
                (None, None) => "committed",
            };
            let offer = match offered(published) {
                Some(What::Push) => "push",
                Some(What::OpenPr) => "open-pr",
                None => "-",
            };
            said += &format!(" published={stands} offer={offer}");
        }
        if let Some(sending) = self
            .sending
            .as_ref()
            .filter(|s| Some(&s.run) == self.selected.as_ref())
        {
            let stage = match sending {
                s if s.reading.is_some() => "reading",
                s if s.doing.is_some() => "doing",
                s if s.failed.is_some() => "failed",
                _ => "shown",
            };
            let what = match sending.what {
                What::Push => "push",
                What::OpenPr => "open-pr",
            };
            said += &format!(" sending={what}:{stage}");
        }
        if (page.chosen.as_ref()).is_some_and(|d| d.key == shown && d.acts.is_some()) {
            said += if self.acts_shown() {
                " acts=open"
            } else {
                " acts=shut"
            };
        }
        // The steps the timeline shows as run at once, each group by `+`.
        let plan = timeline::plan(&page.steps, &self.levels);
        let mut groups: Vec<Vec<String>> = Vec::new();
        for (entry, together) in &plan.entries {
            match entry {
                timeline::Entry::Together(_) => groups.push(Vec::new()),
                timeline::Entry::Step(n) if *together => {
                    if let Some(group) = groups.last_mut() {
                        group.push(page.steps[*n].key.to_string());
                    }
                }
                _ => {}
            }
        }
        if !groups.is_empty() {
            let groups: Vec<String> = groups.iter().map(|g| g.join("+")).collect();
            said += &format!(" together={}", groups.join(","));
        }
        said
    }

    /// For the self-test: what the gate asks, how its checks stand, what it
    /// would let in, which buttons can act and what has the keys.
    fn report_gate(&self, gate: &api::Gate) -> String {
        let asks = match &gate.asks {
            api::Asks::Step(key) => format!("step:{key}"),
            api::Asks::Loop { id, .. } => format!("loop:{id}"),
        };
        let checks: Vec<String> = (gate.checks.iter())
            .map(|c| format!("{}:{:?}", c.key, c.stands).to_lowercase())
            .collect();
        let lines = match &gate.changes {
            Some(Ok(c)) => {
                let lines: usize = c.files.iter().map(|f| f.lines.len()).sum();
                format!("{}/{lines}", c.files.len())
            }
            Some(Err(_)) => "error".into(),
            None => "-".into(),
        };
        let buttons: Vec<String> = (self.buttons().into_iter())
            .map(|d| format!("{}:{}", d.word(), if self.can(d) { "on" } else { "off" }))
            .collect();
        let focus = match self.gate_focus {
            Some(GateFocus::Reason) => "reason",
            Some(GateFocus::Button(d)) => d.word(),
            None => "-",
        };
        format!(
            "{asks} checks={} findings={} files={lines} refused={} buttons={} focus={focus}{}",
            checks.join(","),
            gate.findings.len(),
            gate.refused.is_some(),
            buttons.join(","),
            if self.deciding.is_some() {
                " deciding"
            } else {
                ""
            },
        )
    }

    /// For the self-test: the new flow, as [`compose::Composer::report`].
    pub fn report_compose(&self) -> String {
        self.compose.report()
    }

    /// The status line's: how many runs want something.
    pub fn status(&self) -> String {
        let count = |group| {
            let rows = self.rows().iter();
            rows.filter(|r| r.standing.group() == group).count()
        };
        let mut said = Vec::new();
        match count(Group::Yours) {
            0 => {}
            n => said.push(format!("{n} waiting on you")),
        }
        match count(Group::Running) {
            0 => {}
            n => said.push(format!("{n} running")),
        }
        said.join(" \u{b7} ")
    }

    /// The list's lines and where each starts; its whole height last.
    fn lines(&self) -> (Vec<(f32, Line)>, f32) {
        let mut lines = Vec::new();
        let mut y = 0.0;
        for (group, title) in GROUPS {
            let of = |r: &Row| r.standing.group() == group;
            let count = self.rows().iter().filter(|r| of(r)).count();
            if count == 0 {
                continue;
            }
            lines.push((y, Line::Heading(title, count)));
            y += HEADING;
            for (i, _) in self.rows().iter().enumerate().filter(|(_, r)| of(r)) {
                lines.push((y, Line::Run(i)));
                y += ROW;
            }
            y += layout::UI_GAP;
        }
        (lines, y)
    }

    /// Draws the list in `column`, when the sidebar shows, and the page.
    /// `now` is in seconds since 1970.
    pub fn draw(
        &mut self,
        column: Option<Viewport>,
        page: Viewport,
        now: u64,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) {
        self.hits.clear();
        let page = if let Some(column) = column {
            self.draw_list(column, now, atlas, theme, out);
            page
        } else if self.selected_index().is_some() {
            let (bar, body) = page.split_top(layout::SIDEBAR_HEADER_HEIGHT);
            self.draw_new_button(bar, atlas, theme, out);
            body
        } else {
            page
        };
        self.draw_page(page, now, atlas, theme, out);
    }

    fn draw_new_button(
        &mut self,
        bar: Viewport,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) {
        let width = (bar.width - 20.0).clamp(0.0, 110.0);
        let rect = Viewport {
            x: bar.x + bar.width - width - 10.0,
            y: bar.y + (layout::SIDEBAR_HEADER_HEIGHT - layout::UI_CONTROL) * 0.5,
            width,
            height: layout::UI_CONTROL,
        };
        layout::Button::new(rect)
            .label("New flow")
            .icon(icons::ADD)
            .tone(layout::Tone::Primary)
            .tip("Return to your draft without stopping this run")
            .draw(out, atlas, theme);
        self.hits.push((rect, Action::NewFlow));
    }

    fn draw_list(
        &mut self,
        column: Viewport,
        now: u64,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) {
        layout::push_rect(
            out,
            atlas,
            [column.x, column.y],
            [column.width, column.height],
            theme.sidebar_background,
        );
        layout::push_sidebar_title(
            out,
            atlas,
            column,
            "Runs",
            if self.selected_index().is_some() {
                5
            } else {
                0
            },
            theme,
        );
        if self.selected_index().is_some() {
            self.draw_new_button(column, atlas, theme, out);
        }
        let list = Viewport {
            y: column.y + layout::SIDEBAR_HEADER_HEIGHT,
            height: (column.height - layout::SIDEBAR_HEADER_HEIGHT).max(0.0),
            ..column
        };
        if self.error.is_some() {
            // The page says why, and has the way out of it.
            note(list, "Not readable", "", atlas, theme, out);
            return;
        }
        if self.rows.is_none() {
            let rows = (list.height / ROW).floor().min(5.0) as usize;
            for n in 0..rows {
                let row = Viewport {
                    x: column.x + 16.0,
                    y: list.y + n as f32 * ROW,
                    width: (column.width - 32.0).max(0.0),
                    height: ROW,
                };
                layout::push_skeleton_row(out, row, 0.0, (0.8, 0.5), true, theme);
            }
            return;
        }
        if self.rows().is_empty() {
            let mut state = layout::EmptyState::new(
                "No runs yet",
                "Start with a read-only review to find regressions and missing tests.",
            )
            .icon(icons::FLOW);
            if self.compose.can_use_example() {
                state = state.button("Try a review", Some(icons::SEARCH));
            }
            let height = state.height(atlas, list.width).min(list.height);
            if let Some(rect) =
                layout::push_empty_state(out, atlas, Viewport { height, ..list }, state, theme)
            {
                self.hits.push((rect, Action::TryReview));
            }
            return;
        }
        let (lines, height) = self.lines();
        self.scroll_end = (height - list.height).max(0.0);
        if std::mem::take(&mut self.reveal)
            && let Some(at) = self.selected_index()
            && let Some(n) = lines
                .iter()
                .position(|(_, l)| matches!(l, Line::Run(i) if *i == at))
        {
            // With its heading, when it is right under it.
            let top = match n.checked_sub(1).map(|n| &lines[n]) {
                Some((y, Line::Heading(..))) => *y,
                _ => lines[n].0,
            };
            let bottom = lines[n].0 + ROW;
            self.scroll = self.scroll.max(bottom - list.height).min(top);
        }
        self.scroll = self.scroll.clamp(0.0, self.scroll_end);
        let (first, first_hit) = (out.len(), self.hits.len());
        let spots = layout::hotspots_len();
        for (at, line) in &lines {
            let y = list.y + at - self.scroll;
            let tall = match line {
                Line::Heading(..) => HEADING,
                Line::Run(_) => ROW,
            };
            if y + tall <= list.y || y >= list.y + list.height {
                continue;
            }
            match line {
                Line::Heading(title, count) => {
                    let row = Viewport {
                        x: column.x + 12.0,
                        y,
                        width: (column.width - 24.0).max(0.0),
                        height: HEADING,
                    };
                    layout::push_counted_heading(
                        out,
                        atlas,
                        row,
                        title,
                        Some(*count),
                        theme.status_text,
                        theme,
                    );
                }
                Line::Run(i) => {
                    let row = Viewport {
                        x: column.x + 4.0,
                        y,
                        width: (column.width - 8.0).max(0.0),
                        height: ROW,
                    };
                    self.draw_row(*i, row, now, atlas, theme, out);
                    self.hits.push((row, Action::Select(*i)));
                }
            }
        }
        clip(out, first, list);
        layout::clip_hotspots(spots, list);
        for (rect, _) in &mut self.hits[first_hit..] {
            let end = (rect.y + rect.height).min(list.y + list.height);
            rect.y = rect.y.max(list.y);
            rect.height = end - rect.y;
        }
    }

    fn draw_row(
        &self,
        index: usize,
        row: Viewport,
        now: u64,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) {
        let run = &self.rows()[index];
        let tip = (layout::ui_text_width(atlas, &run.title) > row.width - 24.0)
            .then_some(run.title.as_str());
        if self.selected.as_ref() == Some(&run.id) {
            layout::push_selection(out, row.inset(2.0, 1.0), theme);
        } else if layout::hovered(row) {
            layout::push_rounded_rect(out, row, layout::UI_RADIUS, theme.row_hover);
        }
        layout::hotspot(row, layout::Cursor::Pointing, tip);
        let line = |y: f32| Viewport {
            x: row.x + 14.0,
            y: row.y + y,
            width: (row.width - 24.0).max(0.0),
            height: LINE,
        };
        layout::push_strong(out, atlas, line(6.0), &run.title, theme.text);
        // How it stands is never cut, its age neither: the repository's name
        // gives way.
        let under = line(27.0);
        let (word, ink) = header::standing(run.standing, None, theme);
        let word_w = layout::ui_text_width(atlas, word).min(under.width);
        layout::push_ui_text(out, atlas, under, word, ink);
        let age = age(run, now);
        let age_w = layout::ui_text_width(atlas, &age);
        layout::push_ui_text_right(out, atlas, under, &age, theme.gutter_text);
        let place = Viewport {
            x: under.x + word_w + 8.0,
            width: (under.width - word_w - 8.0 - age_w - 8.0).max(0.0),
            ..under
        };
        layout::push_ui_text_elided(out, atlas, place, &run.place, theme.gutter_text);
    }

    fn draw_page(
        &mut self,
        page: Viewport,
        now: u64,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) {
        let (start, first_hit, spots) = (out.len(), self.hits.len(), layout::hotspots_len());
        // The window grew, the text got shorter, or a step is to be brought
        // into view: drawn again from where it scrolls to now.
        for pass in 0..4 {
            if self.draw_page_once(page, now, atlas, theme, out) || pass == 3 {
                break;
            }
            out.truncate(start);
            self.hits.truncate(first_hit);
            layout::clip_hotspots(
                spots,
                Viewport {
                    height: 0.0,
                    ..page
                },
            );
        }
        self.hits.retain(|(rect, _)| rect.height > 0.0);
    }

    /// Draws the page once. Whether where it is scrolled to stood; if not,
    /// it is to be drawn again.
    fn draw_page_once(
        &mut self,
        page: Viewport,
        now: u64,
        atlas: &mut Atlas,
        theme: &Theme,
        out: &mut Vec<GlyphInstance>,
    ) -> bool {
        self.steps_rect = None;
        layout::push_rect(
            out,
            atlas,
            [page.x, page.y],
            [page.width, page.height],
            theme.tab_active,
        );
        if let Some(why) = &self.error {
            self.page = "error";
            let state = layout::EmptyState::new("The runs could not be read", why)
                .icon(icons::WARNING)
                .button("Try Again", Some(icons::REFRESH));
            if let Some(button) = layout::push_empty_state(out, atlas, page, state, theme) {
                self.hits.push((button, Action::TryAgain));
            }
            return true;
        }
        if self.rows.is_none() {
            self.page = "loading";
            return true;
        }
        let marks = (out.len(), self.hits.len(), layout::hotspots_len());
        let Some(at) = self.selected_index() else {
            let rows = self.rows.as_deref().unwrap_or_default();
            let width = (page.width - MARGIN * 2.0).clamp(0.0, 920.0);
            let mut pen = page::Pen {
                atlas,
                theme,
                out,
                hits: &mut self.hits,
                page,
                x: page.x + (page.width - width) * 0.5,
                width,
            };
            let top = page.y + 20.0 - self.page_scroll;
            // A new flow at the top, and the runs across the page under it.
            let y = self.compose.draw(&mut pen, top);
            let y = if rows.is_empty() {
                self.page = "empty";
                y
            } else {
                self.page = "none";
                overview::draw(&mut pen, y + 36.0, rows, now)
            };
            fence(out, &mut self.hits, marks, page);
            let (end, scroll) = settle(y, self.page_scroll, page, MARGIN);
            let stood = scroll == self.page_scroll;
            (self.page_end, self.page_scroll) = (end, scroll);
            return stood;
        };
        self.page = "run";
        let run = self.rows()[at].clone();
        let shown = self.shown_step();
        let showing_gate = self.showing_gate();
        let acts_open = self.acts_shown();
        let buttons: Vec<(Decision, bool)> = self
            .buttons()
            .into_iter()
            .map(|d| (d, self.can(d)))
            .collect();
        let failed = match &self.decided {
            Some((id, Err(why))) if self.selected.as_ref() == Some(id) => Some(why.clone()),
            _ => None,
        };
        // Before the page is lent out below.
        let next = self.next();
        // Lent out while it is drawn, and given back before anything else.
        let kept = self.run_page.take();
        let read = kept
            .as_ref()
            .filter(|(id, _)| self.selected.as_ref() == Some(id))
            .map(|(_, page)| page);
        let read_ok = read.and_then(|r| r.as_ref().ok());
        let plan = read_ok.map_or_else(timeline::Plan::default, |p| {
            timeline::plan(&p.steps, &self.levels)
        });
        self.order = plan.order.clone();
        let controls = page::Controls {
            reason: &self.reason,
            focus: self.gate_focus,
            buttons: &buttons,
            deciding: self.deciding.is_some(),
            failed: failed.as_deref(),
        };
        let now_ms = now as i64 * 1000;
        let says = (self.sending.as_ref())
            .filter(|s| Some(&s.run) == self.selected.as_ref())
            .map(|s| (s, s.plan.as_ref().map(api::Plan::says)));
        let sending = says.as_ref().map(|(s, says)| header::Sending {
            what: s.what,
            says: says.as_deref(),
            browser: matches!(s.plan, Some(api::Plan::Compare(_))),
            doing: s.doing(),
            failed: s.failed.as_deref(),
        });
        let head = header::Head {
            run: &run,
            page: read_ok,
            next: &next,
            controls: &controls,
            now: now_ms,
            began: began(&run, now),
            sending,
        };
        let gate_line = (read_ok.and_then(|p| p.gate.as_ref()))
            .map(|g| format!("Your decision \u{b7} {}", page::headline(g)));
        let chosen = || match showing_gate {
            true => timeline::Chosen::Gate,
            false => timeline::Chosen::Step(shown.as_ref()),
        };
        let mut pen = page::Pen {
            atlas,
            theme,
            out,
            hits: &mut self.hits,
            page,
            x: page.x + MARGIN,
            width: (page.width - MARGIN * 2.0).max(0.0),
        };

        // Wide: the head stays, and the two columns scroll under it, unless
        // the head would take most of the page.
        let mut wide = page.width >= BREAK;
        let mut head_end = 0.0;
        if wide {
            let kept = (&mut self.wrapped_why, &mut self.wrapped_says);
            head_end = header::draw(&mut pen, page.y + 20.0, &head, kept);
            if head_end - page.y > page.height * 0.45 {
                wide = false;
                pen.out.truncate(marks.0);
                pen.hits.truncate(marks.1);
                layout::clip_hotspots(
                    marks.2,
                    Viewport {
                        height: 0.0,
                        ..page
                    },
                );
            }
        }
        let stood;
        if wide {
            fence(pen.out, pen.hits, marks, page);
            let body = Viewport {
                y: head_end,
                height: (page.y + page.height - head_end).max(0.0),
                ..page
            };
            layout::push_rect(
                pen.out,
                pen.atlas,
                [page.x, head_end],
                [page.width, 1.0],
                theme.hairline,
            );
            if let Some(Err(why)) = read {
                // Nothing to put side by side: why, across the page.
                let marks = (pen.out.len(), pen.hits.len(), layout::hotspots_len());
                pen.page = body;
                unreadable(&mut pen, body.y + 40.0, why);
                fence(pen.out, pen.hits, marks, body);
                (self.steps_end, self.steps_scroll) = (0.0, 0.0);
                (self.page_end, self.page_scroll) = (0.0, 0.0);
                self.run_page = kept;
                return true;
            }
            let left_w = (page.width * 0.36).clamp(STEPS_LEAST, STEPS_MOST).round();
            let left = Viewport {
                y: body.y + 1.0,
                height: (body.height - 1.0).max(0.0),
                width: left_w,
                ..body
            };
            let right = Viewport {
                x: page.x + left_w + 1.0,
                width: (page.width - left_w - 1.0).max(0.0),
                ..left
            };
            layout::push_rect(
                pen.out,
                pen.atlas,
                [page.x + left_w, left.y],
                [1.0, left.height],
                theme.hairline,
            );
            self.steps_rect = Some(left);

            // The steps, the task above them.
            let marks = (pen.out.len(), pen.hits.len(), layout::hotspots_len());
            pen.page = left;
            pen.x = left.x + 16.0;
            pen.width = (left.width - 28.0).max(0.0);
            let mut y = left.y + 18.0 - self.steps_scroll;
            y = task(&mut pen, y, &run, &mut self.wrapped);
            let mut rows = Vec::new();
            match read {
                None => y = page::skeleton(&mut pen, y, 5),
                Some(Err(_)) => {}
                Some(Ok(p)) => {
                    let gate = gate_line.as_deref();
                    (y, rows) =
                        timeline::draw(&mut pen, y, &p.steps, &plan, gate, chosen(), now_ms);
                }
            }
            fence(pen.out, pen.hits, marks, left);
            let (steps_end, mut steps_scroll) = settle(y, self.steps_scroll, left, 8.0);
            if self.reveal_step
                && let Some((_, row)) = rows.iter().find(|(n, _)| {
                    read_ok.is_some_and(|p| Some(&p.steps[*n].key) == shown.as_ref())
                })
            {
                self.reveal_step = false;
                let top = row + self.steps_scroll - left.y;
                steps_scroll = steps_scroll
                    .max(top + page::STEP + 16.0 - left.height)
                    .min(top - 16.0)
                    .clamp(0.0, steps_end);
            }

            // The decision or the chosen step, beside them.
            let marks = (pen.out.len(), pen.hits.len(), layout::hotspots_len());
            pen.page = right;
            pen.x = right.x + 28.0;
            pen.width = (right.width - 56.0).max(0.0);
            let mut y = right.y + 18.0 - self.page_scroll;
            match read {
                None => y = page::skeleton(&mut pen, y, 3),
                Some(Err(why)) => y = unreadable(&mut pen, y, why),
                Some(Ok(p)) => {
                    y = detail(
                        &mut pen,
                        y,
                        p,
                        showing_gate,
                        shown.as_ref(),
                        &mut self.texts,
                        acts_open,
                        now_ms,
                    );
                }
            }
            fence(pen.out, pen.hits, marks, right);
            let (page_end, page_scroll) = settle(y, self.page_scroll, right, MARGIN);
            stood = steps_scroll == self.steps_scroll && page_scroll == self.page_scroll;
            (self.steps_end, self.steps_scroll) = (steps_end, steps_scroll);
            (self.page_end, self.page_scroll) = (page_end, page_scroll);
        } else {
            // Narrow: all of it one under the other, scrolled as one.
            let mut y = page.y + 20.0 - self.page_scroll;
            let kept = (&mut self.wrapped_why, &mut self.wrapped_says);
            y = header::draw(&mut pen, y, &head, kept);
            layout::push_rect(
                pen.out,
                pen.atlas,
                [page.x, y],
                [page.width, 1.0],
                theme.hairline,
            );
            y += 20.0;
            y = task(&mut pen, y, &run, &mut self.wrapped);
            let mut rows = Vec::new();
            match read {
                None => y = page::skeleton(&mut pen, y, 5),
                Some(Err(why)) => y = unreadable(&mut pen, y, why),
                Some(Ok(p)) => {
                    let gate = gate_line.as_deref();
                    (y, rows) =
                        timeline::draw(&mut pen, y, &p.steps, &plan, gate, chosen(), now_ms);
                    y = detail(
                        &mut pen,
                        y,
                        p,
                        showing_gate,
                        shown.as_ref(),
                        &mut self.texts,
                        acts_open,
                        now_ms,
                    );
                }
            }
            fence(pen.out, pen.hits, marks, page);
            let (page_end, mut scroll) = settle(y, self.page_scroll, page, MARGIN);
            if self.reveal_step
                && let Some((_, row)) = rows.iter().find(|(n, _)| {
                    read_ok.is_some_and(|p| Some(&p.steps[*n].key) == shown.as_ref())
                })
            {
                self.reveal_step = false;
                let top = row + self.page_scroll - page.y;
                scroll = scroll
                    .max(top + page::STEP + MARGIN - page.height)
                    .min(top - MARGIN)
                    .clamp(0.0, page_end);
            }
            stood = scroll == self.page_scroll;
            (self.page_end, self.page_scroll) = (page_end, scroll);
        }
        self.run_page = kept;
        stood
    }
}

/// What is shown of the chosen step, or the decision the run waits for.
#[allow(clippy::too_many_arguments)]
fn detail(
    pen: &mut page::Pen,
    y: f32,
    read: &api::Page,
    showing_gate: bool,
    shown: Option<&Key>,
    texts: &mut page::Texts,
    acts_open: bool,
    now: i64,
) -> f32 {
    if let Some(gate) = read.gate.as_ref().filter(|_| showing_gate) {
        return page::gate_body(pen, y, gate, texts);
    }
    let Some(step) = read.steps.iter().find(|s| Some(&s.key) == shown) else {
        return y;
    };
    let detail = (read.chosen.as_ref()).filter(|d| d.key.as_ref() == Some(&step.key));
    page::detail(pen, y, step, detail, texts, acts_open, now)
}

/// How far a region scrolls, given where what it holds ends as drawn at
/// `scroll`, with `pad` under it; and `scroll` kept to that.
fn settle(end: f32, scroll: f32, region: Viewport, pad: f32) -> (f32, f32) {
    let height = end + scroll + pad - region.y;
    let most = (height - region.height).max(0.0);
    (most, scroll.min(most).max(0.0))
}

/// Cuts what was drawn since `marks`, the quads, the presses and the
/// pointer's spots, to `region`, from its top to its bottom.
fn fence(
    out: &mut Vec<GlyphInstance>,
    hits: &mut [(Viewport, Action)],
    marks: (usize, usize, usize),
    region: Viewport,
) {
    clip(out, marks.0, region);
    layout::clip_hotspots(marks.2, region);
    for (rect, _) in &mut hits[marks.1..] {
        let end = (rect.y + rect.height).min(region.y + region.height);
        rect.y = rect.y.max(region.y);
        rect.height = end - rect.y;
    }
}

/// The run's whole task, when it says more than its title.
fn task(
    pen: &mut page::Pen,
    y: f32,
    run: &Row,
    kept: &mut Option<(String, f32, Vec<String>)>,
) -> f32 {
    let task = run.task.trim();
    if task.is_empty() || task == run.title.trim() {
        return y;
    }
    let y = pen.title(y, "Task");
    let lines = wrapped(kept, task, pen.width.min(page::PROSE), pen.atlas);
    pen.lines(y, lines, pen.theme.text) + 20.0
}

/// Why the run's page could not be read, and a way to try again.
fn unreadable(pen: &mut page::Pen, y: f32, why: &str) -> f32 {
    let state = layout::EmptyState::new("This run could not be read", why)
        .icon(icons::WARNING)
        .button("Try Again", Some(icons::REFRESH));
    let height = state.height(pen.atlas, pen.width);
    let rect = pen.row(y, height);
    if let Some(button) = layout::push_empty_state(pen.out, pen.atlas, rect, state, pen.theme) {
        pen.hits.push((button, Action::ReadAgain));
    }
    y + height
}

/// `file` in `tree`, when it is there and no way out of it: a finding names
/// what a model said, and it can say anything.
fn inside(tree: &std::path::Path, file: &str) -> Result<std::path::PathBuf, String> {
    let gone = || format!("{file} is not in the worktree of this step");
    let relative = std::path::Path::new(file.trim_start_matches("./"));
    let normal = relative
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    if file.is_empty() || !normal {
        return Err(gone());
    }
    let path = std::fs::canonicalize(tree.join(relative)).map_err(|_| gone())?;
    let tree = std::fs::canonicalize(tree).map_err(|_| gone())?;
    if path.starts_with(&tree) && path.is_file() {
        Ok(path)
    } else {
        Err(gone())
    }
}

/// A word at the top of the list, where its first row would be.
fn note(
    list: Viewport,
    title: &str,
    hint: &str,
    atlas: &mut Atlas,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    let state = layout::EmptyState::new(title, hint);
    let height = state.height(atlas, list.width).min(list.height);
    let rect = Viewport { height, ..list };
    layout::push_empty_state(out, atlas, rect, state, theme);
}

fn age(run: &Row, now: u64) -> String {
    crate::project::worktree::age_of(now as i64 - run.began / 1000)
}

fn began(run: &Row, now: u64) -> String {
    crate::project::git::ago(run.began / 1000, now as i64)
}

/// `text` in lines no wider than `width`, kept until either changes: a task
/// can be long, and the page is drawn often.
fn wrapped<'a>(
    kept: &'a mut Option<(String, f32, Vec<String>)>,
    text: &str,
    width: f32,
    atlas: &mut Atlas,
) -> &'a [String] {
    if kept
        .as_ref()
        .is_none_or(|(of, at, _)| of != text || *at != width)
    {
        let mut lines = Vec::new();
        for paragraph in text.lines() {
            // An empty line is one, between paragraphs.
            break_up(atlas, paragraph.trim_end(), width, &mut lines);
        }
        *kept = Some((text.to_owned(), width, lines));
    }
    kept.as_ref().map_or(&[], |(_, _, lines)| lines)
}

/// A paragraph in as many lines as it takes: broken after a space, and inside
/// a word only when the word alone is too long (a path, or a text in a script
/// without spaces).
fn break_up(atlas: &mut Atlas, line: &str, width: f32, lines: &mut Vec<String>) {
    // A label is cut after so many characters, however narrow they are.
    let long = |line: &str| line.chars().nth(layout::UI_TEXT_CHARS).is_some();
    if !long(line) && layout::ui_text_width(atlas, line) <= width {
        lines.push(line.to_owned());
        return;
    }
    let mut part = String::new();
    let mut taken = 0.0;
    for (n, c) in line.chars().enumerate() {
        let w = layout::ui_text_width(atlas, c.encode_utf8(&mut [0; 4]));
        // A space may hang over the end: the line is broken there anyway.
        if n > 0 && c != ' ' && (taken + w > width || long(&format!("{part}{c}"))) {
            let rest = match part.rfind(' ') {
                Some(space) => {
                    let rest = part.split_off(space + 1);
                    part.pop();
                    rest
                }
                None => String::new(),
            };
            lines.push(std::mem::replace(&mut part, rest));
            taken = layout::ui_text_width(atlas, &part);
        }
        part.push(c);
        taken += w;
    }
    lines.push(part);
}

/// Draws the lines that are on `page`. Where they end.
#[allow(clippy::too_many_arguments)]
fn paragraph(
    lines: &[String],
    x: f32,
    y: f32,
    width: f32,
    page: Viewport,
    colour: [f32; 4],
    atlas: &mut Atlas,
    out: &mut Vec<GlyphInstance>,
) -> f32 {
    for (n, line) in lines.iter().enumerate() {
        let row = Viewport {
            x,
            y: y + n as f32 * LINE,
            width,
            height: LINE,
        };
        if row.y + LINE > page.y && row.y < page.y + page.height {
            layout::push_ui_text_elided(out, atlas, row, line, colour);
        }
    }
    y + lines.len() as f32 * LINE
}

/// Cuts what was drawn since `first` to `rect`, from its top to its bottom.
fn clip(out: &mut Vec<GlyphInstance>, first: usize, rect: Viewport) {
    let (top, bottom) = (rect.y, rect.y + rect.height);
    let drawn = out.split_off(first);
    for mut quad in drawn {
        if quad.pos[1] < bottom && quad.pos[1] + quad.size[1] > top {
            layout::clip_vertical(&mut quad, top, bottom);
            out.push(quad);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(id: &str, standing: Standing) -> Row {
        Row {
            id: id.into(),
            task: format!("Task {id}"),
            title: format!("Task {id}"),
            flow: "tidy".into(),
            repo: "/somewhere/garden".into(),
            place: "garden".into(),
            standing,
            why: String::new(),
            began: 0,
        }
    }

    fn panel(rows: Vec<Row>) -> Panel {
        let mut panel = Panel::default();
        panel.take(Ok(rows));
        panel
    }

    const WINDOW: Viewport = Viewport {
        x: 0.0,
        y: 40.0,
        width: 240.0,
        height: 300.0,
    };

    fn draw(panel: &mut Panel, page_width: f32) -> Vec<GlyphInstance> {
        draw_in(panel, page_width, WINDOW.height)
    }

    fn draw_in(panel: &mut Panel, page_width: f32, height: f32) -> Vec<GlyphInstance> {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let column = Viewport { height, ..WINDOW };
        let page = Viewport {
            x: WINDOW.width,
            width: page_width,
            ..column
        };
        panel.draw(Some(column), page, 1, &mut atlas, &Theme::dark(), &mut out);
        out
    }

    /// Tall enough for the steps and the chosen one's first parts.
    const TALL: f32 = 1400.0;

    #[test]
    fn the_choice_stays_with_its_run_when_the_list_moves() {
        let (a, b) = (run("a", Standing::Running), run("b", Standing::Failed));
        let mut panel = panel(vec![a.clone(), b.clone()]);
        panel.select(0);
        let a = Row {
            standing: Standing::Succeeded,
            ..a
        };
        panel.take(Ok(vec![run("c", Standing::Waiting), b.clone(), a]));
        assert_eq!(panel.selected_index(), Some(2));
        // A list that cannot be read does not lose it.
        panel.take(Err("no".into()));
        assert_eq!(panel.selected.as_deref(), Some("a"));
        panel.take(Ok(vec![b]));
        assert_eq!(panel.selected, None);
    }

    #[test]
    fn the_arrows_go_through_the_list_and_stop_at_its_ends() {
        let mut panel = panel(vec![
            run("a", Standing::Waiting),
            run("b", Standing::Running),
            run("c", Standing::Failed),
        ]);
        let mut at = |by| {
            panel.step(by);
            panel.selected.clone().unwrap()
        };
        assert_eq!([at(1), at(1), at(1), at(1)], ["a", "b", "c", "c"]);
        assert_eq!([at(-1), at(-1), at(-1)], ["b", "a", "a"]);
        Panel::default().step(1);
    }

    #[test]
    fn a_long_list_stays_in_its_column_and_shows_what_is_chosen() {
        let rows = (0..40).map(|n| run(&n.to_string(), Standing::Failed));
        let mut panel = panel(rows.collect());
        let top = WINDOW.y + layout::SIDEBAR_HEADER_HEIGHT;
        let bottom = WINDOW.y + WINDOW.height;
        for select in [None, Some(39), Some(20), Some(0)] {
            if let Some(select) = select {
                panel.select(select);
            }
            let out = draw(&mut panel, 500.0);
            for quad in &out {
                assert!(quad.pos[1] >= WINDOW.y - 0.01);
                assert!(quad.pos[1] + quad.size[1] <= bottom + 0.01);
            }
            for (rect, action) in &panel.hits {
                if matches!(action, Action::NewFlow) {
                    assert!(rect.y >= WINDOW.y && rect.y + rect.height <= top);
                    continue;
                }
                let min_y = if rect.x < WINDOW.width { top } else { WINDOW.y };
                assert!(
                    rect.y >= min_y && rect.y + rect.height <= bottom + 0.01,
                    "{action:?} {rect:?}"
                );
                assert!(rect.height > 0.0);
            }
            if let Some(select) = select {
                let row = panel.named(&format!("flows.run.{select}")).unwrap();
                assert!((row.height - ROW).abs() < 0.01, "{select}: {row:?}");
            }
        }
        assert_eq!(panel.scroll, 0.0, "the first shows with its heading");
        panel.scroll_by(1e6);
        assert_eq!(panel.scroll, panel.scroll_end);
    }

    #[test]
    fn a_task_of_one_long_word_is_broken_up_and_none_of_it_lost() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        for task in ["i".repeat(500), "\u{6f22}\u{5b57}".repeat(90)] {
            let mut kept = None;
            let lines = wrapped(&mut kept, &task, 300.0, &mut atlas).to_vec();
            assert_eq!(lines.concat(), task);
            for line in &lines {
                assert!(layout::ui_text_width(&mut atlas, line) <= 301.0);
                assert!(line.chars().count() <= layout::UI_TEXT_CHARS);
            }
        }
        // Wide enough for more than a label takes: still whole words.
        let task = "a bed of beans ".repeat(30);
        let mut kept = None;
        let lines = wrapped(&mut kept, task.trim(), 2000.0, &mut atlas);
        assert!(lines.len() > 1);
        assert_eq!(lines.join(" "), task.trim());
        // Every line is as full as it can be, also where the limit on a label
        // is met just before the width is.
        let task = "the rain of last week and who is away ".repeat(12);
        for width in [300.0, 640.0, 660.0, 680.0, 700.0] {
            let mut kept = None;
            let lines = wrapped(&mut kept, task.trim(), width, &mut atlas).to_vec();
            assert_eq!(lines.join(" "), task.trim());
            for pair in lines.windows(2) {
                let word = pair[1].split(' ').next().unwrap();
                let more = format!("{} {word}", pair[0]);
                assert!(
                    more.chars().count() > layout::UI_TEXT_CHARS
                        || layout::ui_text_width(&mut atlas, &more) > width - 2.0,
                    "{width}: {pair:?}"
                );
            }
        }
        let mut kept = None;
        let lines = wrapped(&mut kept, "one\n\ntwo", 300.0, &mut atlas);
        assert_eq!(lines, ["one", "", "two"]);
    }

    #[test]
    fn every_state_draws_in_the_narrowest_column() {
        let mut waiting = run("a", Standing::Waiting);
        waiting.task = "word ".repeat(400);
        let mut chosen = panel(vec![waiting]);
        chosen.select(0);
        let mut failed = Panel::default();
        failed.take(Err("flows.db: file is not a database".into()));
        for (mut panel, page) in [
            (Panel::default(), "loading"),
            (panel(Vec::new()), "empty"),
            (panel(vec![run("a", Standing::Cancelled)]), "none"),
            (chosen, "run"),
            (failed, "error"),
        ] {
            for width in [0.0, 20.0, 160.0, 900.0] {
                draw(&mut panel, width);
                assert_eq!(panel.page, page);
            }
            assert_eq!(panel.named("flows.again").is_some(), page == "error");
        }
    }

    use crate::flow::api::{Changed, Changes, Cut, Detail, Found, Next, Page, Review, StepLine};
    use crate::flow::state::Status;
    use crate::project::git::{DiffKind, DiffLine};

    fn line(step: &str, pass: u32, status: Status, round: bool) -> StepLine {
        StepLine {
            key: Key::new(step, pass),
            round: round.then(|| api::Round {
                id: "rounds".into(),
                passes: 2,
                word: "done".into(),
            }),
            status,
            who: "builder \u{b7} personal".into(),
            attempts: 1,
            began: Some(0),
            ended: Some(9000),
        }
    }

    /// A run that went round a loop and failed, its review chosen, with a
    /// long diff and much printed.
    fn story(lines: usize) -> Page {
        let diff = (0..lines).map(|n| DiffLine {
            kind: if n % 2 == 0 {
                DiffKind::Added
            } else {
                DiffKind::Removed
            },
            old: Some(n),
            new: Some(n),
            text: format!("let bed_{n} = water(rain);"),
            hunk: None,
        });
        let found = |file: &str| Found {
            severity: "high".into(),
            file: file.into(),
            line: 3,
            problem: "Beds of someone who is away are still planned. ".repeat(6),
        };
        Page {
            id: "a".into(),
            standing: Standing::Failed,
            why: "check: exit code 2".into(),
            steps: vec![
                line("build", 0, Status::Succeeded, false),
                line("review", 1, Status::Succeeded, true),
                line("fix", 1, Status::Succeeded, false),
                line("review", 2, Status::Succeeded, true),
                line("fix", 2, Status::Skipped, false),
                line("check", 0, Status::Failed("exit code 2".into()), false),
            ],
            next: vec![Next {
                say: "Try check again".into(),
                command: "crc --flow resume a check".into(),
                act: api::RunAct::Retry("check".parse().unwrap()),
            }],
            chosen: Some(Detail {
                key: Some(Key::new("review", 1)),
                asked: Some(Cut {
                    text: "Review it. ".repeat(80),
                    left_out: 0,
                }),
                review: Some(Review {
                    verdict: Some("change".into()),
                    summary: "Who is away is not read.".into(),
                    findings: vec![found("planner.py"), found("tests/test_planner.py")],
                }),
                printed: Some(Cut {
                    text: (0..400).map(|n| format!("ok {n}\n")).collect(),
                    left_out: 200,
                }),
                acts: Some(Vec::new()),
                attempt: 1,
                changes: Some(Ok(Changes {
                    files: vec![Changed {
                        path: "planner.py".into(),
                        kind: 'M',
                        lines: diff.collect(),
                        added: lines / 2,
                        removed: lines / 2,
                    }],
                    more_files: 3,
                    more_lines: 10,
                })),
                ..Detail::default()
            }),
            gate: None,
            signing: None,
            published: None,
            reads: Vec::new(),
            reads_seen: Vec::new(),
            reads_changed: Vec::new(),
        }
    }

    /// A run whose commit waits for a decision, with `lines` lines of what
    /// it would commit.
    fn waiting(lines: usize, refused: Option<&str>) -> Page {
        let mut page = story(4);
        page.standing = Standing::Waiting;
        page.next.clear();
        let diff = (0..lines).map(|n| DiffLine {
            kind: DiffKind::Added,
            old: None,
            new: Some(n),
            text: format!("plant(bed_{n})"),
            hunk: None,
        });
        page.gate = Some(api::Gate {
            asks: api::Asks::Step(Key::new("commit", 0)),
            says: Some(Cut {
                text: "Commit 1 file(s) on the new branch flow/a/w\nfrom 0123abcd:\n  M planner.py\nWith the message:\n  Keep it\nThe repository's commit hooks are not run.".into(),
                left_out: 0,
            }),
            deed: true,
            commits: true,
            signs: true,
            changes: Some(Ok(Changes {
                files: vec![Changed {
                    path: "planner.py".into(),
                    kind: 'M',
                    lines: diff.collect(),
                    added: lines,
                    removed: 0,
                }],
                more_files: 0,
                more_lines: 0,
            })),
            checks: vec![
                api::Check {
                    clean: false,
                    key: Key::new("check", 0),
                    verifies: "tests".into(),
                    required: true,
                    stands: api::Stands::Here,
                },
                api::Check {
                    clean: false,
                    key: Key::new("lint", 0),
                    verifies: "style".into(),
                    required: false,
                    stands: api::Stands::Stale,
                },
            ],
            findings: vec![(
                Key::new("review", 2),
                Found {
                    severity: "medium".into(),
                    file: "planner.py".into(),
                    line: 9,
                    problem: "Rain is read twice.".into(),
                },
            )],
            tree: None,
            refused: refused.map(str::to_owned),
        });
        page
    }

    /// Run `a` succeeded with a commit, pushed as `pushed` says.
    fn committed(pushed: bool, pull_request: bool, github: bool) -> Page {
        let mut page = story(4);
        page.standing = Standing::Succeeded;
        page.next.clear();
        let branch = "flow/plant-the-seeds-0a1b2c";
        page.published = Some(api::Published {
            commit: "0123456789abcdef".into(),
            branch: branch.into(),
            pushed: pushed.then(|| crate::flow::state::Pushed {
                commit: "0123456789abcdef".into(),
                local_branch: branch.into(),
                remote: "origin".into(),
                remote_branch: branch.into(),
                url: None,
            }),
            pull_request: pull_request.then(|| "https://github.com/sample/garden/pull/1".into()),
            remote: true,
            github,
        });
        page
    }

    #[test]
    fn what_a_run_committed_is_pushed_only_by_the_yes_on_its_card() {
        let mut panel = chosen(Ok(committed(false, false, true)));
        draw_in(&mut panel, 700.0, TALL);
        let push = panel.named("flows.push").expect("Push");
        assert_eq!(
            panel.hit(push.x + 2.0, push.y + 2.0),
            Some(Action::Publish(What::Push))
        );
        assert!(panel.named("flows.open-pr").is_none(), "not before a push");
        assert!(
            panel
                .report_page()
                .contains(" published=committed offer=push")
        );
        assert_eq!(panel.publish_wanted(What::OpenPr), None);

        // A press asks what it would do, and shows it: nothing more.
        let run = panel.publish_wanted(What::Push).unwrap();
        let (tx, rx) = mpsc::channel();
        panel.expect_plan(run, What::Push, rx);
        assert_eq!(panel.publish_wanted(What::Push), None, "one at a time");
        assert_eq!(panel.confirm(), None, "nothing to say yes to yet");
        draw_in(&mut panel, 700.0, TALL);
        assert!(
            panel.named("flows.push").is_none(),
            "the card is there instead"
        );
        assert!(panel.report_page().contains(" sending=push:reading"));
        let deed = crate::flow::deed::Deed::Push {
            commit: "0123456789abcdef".into(),
            branch: "flow/plant-the-seeds-0a1b2c".into(),
            remote: "origin".into(),
            url: "git@github.com:sample/garden.git".into(),
            settings: "00ff00ff00ff00ff".into(),
        };
        let plan = api::Plan::Deed(deed);
        tx.send(Ok(plan.clone())).unwrap();
        assert_eq!(panel.poll_sending(), (true, None));
        draw_in(&mut panel, 700.0, TALL);
        let yes = panel.named("flows.confirm").expect("the yes");
        let no = panel.named("flows.dismiss").expect("the no");
        assert!(no.x + no.width < yes.x, "the no comes first");
        assert_eq!(panel.hit(yes.x + 2.0, yes.y + 2.0), Some(Action::Confirm));
        assert!(panel.report_page().contains(" sending=push:shown"));
        assert_eq!(panel.confirm(), Some(("a".into(), What::Push, plan)));

        // Under way it stays, and a failure keeps the card for another try.
        let (tx, rx) = mpsc::channel();
        panel.expect_done(rx);
        panel.dismiss();
        assert_eq!(panel.confirm(), None);
        assert!(panel.report_page().contains(" sending=push:doing"));
        assert!(panel.busy());
        draw_in(&mut panel, 700.0, TALL);
        tx.send(Err("the key was not touched".into())).unwrap();
        assert_eq!(
            panel.poll_sending(),
            (
                true,
                Some((What::Push, Err("the key was not touched".into())))
            )
        );
        assert!(panel.report_page().contains(" sending=push:failed"));
        assert!(panel.confirm().is_some());
        let (tx, rx) = mpsc::channel();
        panel.expect_done(rx);
        let pushed = committed(true, false, true)
            .published
            .unwrap()
            .pushed
            .unwrap();
        tx.send(Ok(api::Done::Pushed(pushed.clone()))).unwrap();
        assert_eq!(
            panel.poll_sending(),
            (true, Some((What::Push, Ok(api::Done::Pushed(pushed)))))
        );
        assert!(!panel.report_page().contains(" sending="));
        panel.dismiss();

        // Pushed: a pull request is next, where the remote is on GitHub.
        let mut panel = chosen(Ok(committed(true, false, true)));
        draw_in(&mut panel, 700.0, TALL);
        assert!(
            panel
                .report_page()
                .contains(" published=pushed offer=open-pr")
        );
        assert!(panel.named("flows.open-pr").is_some());
        assert!(panel.named("flows.push").is_none());
        let mut panel = chosen(Ok(committed(true, false, false)));
        draw_in(&mut panel, 700.0, TALL);
        assert!(panel.report_page().contains(" published=pushed offer=-"));
        assert!(panel.named("flows.open-pr").is_none());
        let mut panel = chosen(Ok(committed(true, true, true)));
        draw_in(&mut panel, 700.0, TALL);
        assert!(panel.report_page().contains(" published=opened offer=-"));
        let pull = panel.named("flows.pull").expect("its pull request");
        assert_eq!(
            panel.hit(pull.x + 2.0, pull.y + 2.0),
            Some(Action::OpenPull)
        );
        assert_eq!(
            panel.pull_request().as_deref(),
            Some("https://github.com/sample/garden/pull/1")
        );
        // At the narrowest, all of it stays on the page.
        let mut panel = chosen(Ok(committed(false, false, true)));
        let out = draw(&mut panel, 320.0);
        within_page(&panel, &out);
    }

    /// A panel with run `a` chosen and its page read.
    fn chosen(page: Result<Page, String>) -> Panel {
        let mut panel = panel(vec![run("a", Standing::Failed), run("b", Standing::Failed)]);
        panel.select(0);
        panel.run_page = Some(("a".into(), page));
        panel
    }

    fn within_page(panel: &Panel, out: &[GlyphInstance]) {
        let bottom = WINDOW.y + WINDOW.height;
        for quad in out {
            assert!(quad.pos[1] >= WINDOW.y - 0.01, "{:?}", quad.pos);
            assert!(
                quad.pos[1] + quad.size[1] <= bottom + 0.01,
                "{:?}",
                quad.pos
            );
        }
        for (rect, action) in &panel.hits {
            assert!(
                rect.y >= WINDOW.y && rect.y + rect.height <= bottom + 0.01,
                "{action:?}"
            );
            assert!(rect.height > 0.0, "{action:?}");
        }
    }

    #[test]
    fn a_runs_page_stays_on_the_page_at_every_width_and_scroll() {
        let mut panel = chosen(Ok(story(2000)));
        for width in [0.0, 20.0, 160.0, 320.0, 900.0] {
            panel.page_scroll = 0.0;
            let out = draw(&mut panel, width);
            within_page(&panel, &out);
            assert_eq!(panel.page, "run");
            if width >= 320.0 {
                // Two thousand lines of diff and four hundred printed go
                // well past the window; only what shows is drawn.
                assert!(panel.page_end > 2000.0 * 20.0, "{}", panel.page_end);
                assert!(out.len() < 4000, "{width}: {} quads", out.len());
            }
            for scroll in [500.0, 20000.0, 1e9] {
                panel.scroll_page_by(scroll);
                let out = draw(&mut panel, width);
                within_page(&panel, &out);
                assert!(panel.page_scroll <= panel.page_end);
            }
        }
    }

    #[test]
    fn a_step_is_chosen_by_a_click_or_the_arrows_and_brought_into_view() {
        let mut panel = chosen(Ok(story(40)));
        draw_in(&mut panel, 600.0, TALL);
        assert_eq!(panel.shown_step(), Some(Key::new("review", 1)));
        assert!(panel.report_page().contains("*review#1=succeeded"));
        assert!(panel.report_page().contains("findings:2"));
        let step = panel.named("flows.step.5").expect("the check's row");
        assert_eq!(panel.hit(step.x + 4.0, step.y + 4.0), Some(Action::Step(5)));
        panel.choose_step(5);
        assert_eq!(
            panel.page_wanted(),
            Some(("a".into(), Some(Key::new("check", 0))))
        );
        // Until its detail is read, the page has the review's: the check's
        // shows as being read.
        assert!(panel.report_page().contains("shows=reading keys=steps"));
        panel.step_by(-1);
        panel.step_by(-10);
        assert_eq!(panel.step, Some(Key::new("build", 0)));
        panel.step_by(isize::MAX);
        assert_eq!(panel.step, Some(Key::new("check", 0)));
        // From far down the page, the chosen row comes back into view.
        panel.scroll_page_by(1e9);
        draw(&mut panel, 600.0);
        assert!(panel.named("flows.step.0").is_none());
        panel.step_by(-5);
        draw(&mut panel, 600.0);
        let row = panel.named("flows.step.0").expect("in view again");
        assert!((row.height - page::STEP).abs() < 0.01, "{row:?}");
        // Another run forgets the step and the keys go back to the runs.
        panel.select(1);
        assert_eq!((panel.step.clone(), panel.on_steps), (None, false));
        assert_eq!(panel.report_page(), "loading");
    }

    #[test]
    fn findings_and_commands_are_there_to_click() {
        let mut panel = chosen(Ok(story(4)));
        draw_in(&mut panel, 600.0, TALL);
        let act = panel.named("flows.act.0").unwrap();
        assert_eq!(panel.hit(act.x + 2.0, act.y + 2.0), Some(Action::Act(0)));
        let check = "check".parse().unwrap();
        assert_eq!(
            panel.act(0),
            Some(("a".to_owned(), api::RunAct::Retry(check)))
        );
        // One at a time.
        let (tx, rx) = mpsc::channel();
        panel.expect_act("a".into(), rx);
        assert_eq!(panel.act(0), None);
        // A refusal that offers to throw the work away: one more button,
        // for this run only, until something else is done.
        let discard = api::Next {
            say: "Throw Away Its Work and Remove It".into(),
            command: "crc --flow remove a --discard".into(),
            act: api::RunAct::Discard,
        };
        tx.send(Err(api::Refused {
            why: "its worktree has work in no commit, which would be gone".into(),
            instead: Some(discard.clone()),
        }))
        .unwrap();
        assert!(matches!(panel.poll_act(), Some(Err(why)) if why.contains("no commit")));
        assert_eq!(panel.next().last(), Some(&discard));
        assert_eq!(panel.act(1), Some(("a".to_owned(), api::RunAct::Discard)));
        draw_in(&mut panel, 600.0, TALL);
        assert!(panel.named("flows.act.1").is_some());
        let (_tx, rx) = mpsc::channel();
        panel.expect_act("a".into(), rx);
        assert_eq!(panel.next().len(), 1, "offered once");
        let found = panel.named("flows.finding.1").unwrap();
        assert_eq!(
            panel.hit(found.x + 2.0, found.y + 2.0),
            Some(Action::Finding(1))
        );
        // No worktree: it says so, and opens nothing.
        assert_eq!(
            panel.finding(0),
            Some(Err("The worktree of this step is gone".into()))
        );
    }

    #[test]
    fn a_page_being_read_or_unreadable_says_so() {
        let mut panel = panel(vec![run("a", Standing::Failed)]);
        panel.select(0);
        draw(&mut panel, 600.0);
        assert_eq!(
            (panel.page, panel.report_page().as_str()),
            ("run", "loading")
        );
        // Read for a run chosen before: not this one's.
        let (tx, rx) = mpsc::channel();
        panel.expect_page("other".into(), rx);
        tx.send(Ok((story(1), Default::default()))).unwrap();
        assert!(panel.poll_page());
        assert_eq!(panel.report_page(), "loading");
        let mut panel = chosen(Err("run a, event 3: does not fit".into()));
        draw(&mut panel, 600.0);
        assert!(panel.report_page().starts_with("error "));
        assert!(panel.named("flows.read-again").is_some());
        panel.forget_page_error();
        assert_eq!(panel.report_page(), "loading");
    }

    #[test]
    fn a_gate_approves_only_by_a_press_and_rejects_only_with_a_reason() {
        let mut panel = chosen(Ok(waiting(40, None)));
        draw_in(&mut panel, 700.0, TALL);
        assert_eq!(
            panel.buttons(),
            [Decision::Reject, Decision::Approve],
            "the yes last"
        );
        // Nothing has the keys at first: Space presses nothing.
        assert_eq!((panel.gate_focus, panel.focused_button()), (None, None));
        assert!(!panel.typing());
        let approve = panel.named("flows.approve").expect("Approve");
        assert_eq!(
            panel.hit(approve.x + 2.0, approve.y + 2.0),
            Some(Action::Decide(Decision::Approve))
        );
        let reject = panel.named("flows.reject").expect("Reject");
        assert!(reject.x + reject.width < approve.x, "Reject comes first");
        let field = panel.named("flows.reason").expect("the field");
        // Before the buttons: beside them, or above them where narrow.
        assert!(
            field.y + field.height <= approve.y || field.x + field.width <= reject.x,
            "the field comes first"
        );
        assert_eq!(
            panel.hit(field.x + 4.0, field.y + 4.0),
            Some(Action::Reason)
        );
        // Reject waits for why.
        assert!(panel.can(Decision::Approve));
        assert!(!panel.can(Decision::Reject));
        assert_eq!(panel.ask(Decision::Reject), None);
        panel.reason.insert("  ");
        assert!(!panel.can(Decision::Reject), "blank is no reason");
        panel.reason.insert("the beds are wrong");
        assert_eq!(
            panel.ask(Decision::Reject),
            Some((
                "a".into(),
                Ask::Reject(Key::new("commit", 0), "the beds are wrong".into())
            ))
        );
        assert_eq!(
            panel.ask(Decision::Approve),
            Some(("a".into(), Ask::Approve(Key::new("commit", 0))))
        );
        // Tab: the field, then each button, around.
        panel.focus_next(false);
        assert!(panel.typing());
        panel.focus_next(false);
        assert_eq!(panel.focused_button(), Some(Decision::Reject));
        panel.focus_next(false);
        assert_eq!(panel.focused_button(), Some(Decision::Approve));
        panel.focus_next(false);
        assert!(panel.typing());
        panel.focus_next(true);
        assert_eq!(panel.focused_button(), Some(Decision::Approve));
        let report = panel.report_page();
        assert!(
            report.contains(
                "gate=step:commit checks=check:here,lint:stale findings=1 files=1/40 \
                 refused=false buttons=reject:on,approve:on focus=approve"
            ),
            "{report}"
        );
        // While it is under way, nothing more is sent.
        let (tx, rx) = mpsc::channel();
        panel.expect_decision("a".into(), Decision::Approve, rx);
        assert!(!panel.can(Decision::Approve) && !panel.can(Decision::Reject));
        assert!(panel.report_page().contains(" deciding"));
        draw_in(&mut panel, 700.0, TALL);
        tx.send(Err("its runner has not answered yet".into()))
            .unwrap();
        assert_eq!(
            panel.poll_decision(),
            Some((
                Decision::Approve,
                Err("its runner has not answered yet".into())
            ))
        );
        // A decision not taken keeps what was typed, and says why.
        assert_eq!(panel.reason.rope.to_string(), "  the beds are wrong");
        let (tx, rx) = mpsc::channel();
        panel.expect_decision("a".into(), Decision::Reject, rx);
        tx.send(Ok("commit rejected".into())).unwrap();
        assert!(panel.poll_decision().is_some());
        assert_eq!(panel.reason.rope.to_string(), "");
        assert_eq!(panel.gate_focus, None);
    }

    #[test]
    fn return_starts_a_new_flow_only_from_its_task_and_never_at_a_gate() {
        let mut panel = panel(vec![run("a", Standing::Running)]);
        assert!(panel.composing());
        assert!(!panel.typing() && !panel.return_starts() && !panel.command_return_starts());
        panel.compose.focus = Some(compose::Field::Task);
        assert!(panel.typing() && panel.return_starts() && panel.command_return_starts());
        panel.field_mut().unwrap().insert("Water the beds");
        assert_eq!(panel.compose.task.rope.to_string(), "Water the beds");
        // The check: Command-Return starts, Return does not.
        panel.compose.focus = Some(compose::Field::Check);
        assert!(!panel.return_starts() && panel.command_return_starts());
        // A run chosen: its page, and the new flow gives up the keys.
        panel.select(0);
        assert!(!panel.composing() && !panel.typing() && !panel.return_starts());
        assert_eq!(panel.compose.focus, None);
        // At a gate its field has the keys, and Return starts nothing.
        let mut panel = chosen(Ok(waiting(4, None)));
        draw_in(&mut panel, 700.0, TALL);
        panel.compose.focus = Some(compose::Field::Task);
        panel.focus_next(false);
        assert!(panel.typing());
        assert!(!panel.return_starts() && !panel.command_return_starts());
        panel.field_mut().unwrap().insert("why");
        assert_eq!(panel.reason.rope.to_string(), "why");
        assert_eq!(panel.compose.task.rope.to_string(), "");
    }

    #[test]
    fn quick_review_only_appears_for_an_empty_first_draft() {
        let mut panel = panel(vec![]);
        draw_in(&mut panel, 800.0, TALL);
        assert!(panel.named("flows.try-review").is_some());
        panel.compose.task.insert("My draft");
        draw_in(&mut panel, 800.0, TALL);
        assert!(panel.named("flows.try-review").is_none());
    }

    #[test]
    fn returning_to_the_form_keeps_the_draft_and_running_job() {
        let mut panel = panel(vec![run("a", Standing::Running)]);
        panel.compose.use_example();
        let draft = panel.compose.task.rope.to_string();
        panel.select(0);
        draw(&mut panel, 800.0);
        assert!(panel.named("flows.new").is_some());
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        panel.draw(None, WINDOW, 0, &mut atlas, &Theme::dark(), &mut vec![]);
        assert!(panel.named("flows.new").is_some());
        panel.page_scroll = 500.0;
        panel.new_flow();
        draw_in(&mut panel, 800.0, TALL);
        assert!(panel.any_running());
        assert_eq!(panel.selected, None);
        assert_eq!(panel.page_scroll, 0.0);
        assert_eq!(panel.compose.task.rope.to_string(), draft);
        assert!(panel.named("flows.task").is_some());
        assert!(panel.named("flows.example").is_none());
    }

    #[test]
    fn the_new_flow_is_on_the_page_with_runs_and_without() {
        for rows in [Vec::new(), vec![run("a", Standing::Waiting)]] {
            let mut panel = panel(rows);
            for width in [420.0, 1700.0] {
                let out = draw_in(&mut panel, width, TALL);
                for name in [
                    "task",
                    "check",
                    "kind.review",
                    "repo",
                    "start",
                    "guide",
                    "example",
                ] {
                    let rect = panel.named(&format!("flows.{name}")).expect(name);
                    assert!(rect.x + rect.width <= WINDOW.width + width + 0.5, "{name}");
                }
                // Nothing past the page's end.
                assert!(out.iter().all(|q| q.pos[0] <= WINDOW.width + width + 0.5));
            }
            // A review runs no check.
            panel
                .compose
                .set_kind(crate::flow::builtin::Builtin::Review);
            draw_in(&mut panel, 900.0, TALL);
            assert!(panel.named("flows.check").is_none());
        }
        // The run begun is chosen once the list has it.
        let mut panel = panel(vec![run("a", Standing::Waiting)]);
        panel.compose.started = Some("b".into());
        panel.take(Ok(vec![run("a", Standing::Waiting)]));
        assert_eq!(panel.selected, None);
        panel.take(Ok(vec![
            run("a", Standing::Waiting),
            run("b", Standing::Running),
        ]));
        assert_eq!(panel.selected.as_deref(), Some("b"));
        assert_eq!(panel.compose.started, None);
    }

    #[test]
    fn a_gate_that_cannot_be_approved_says_why() {
        let mut panel = chosen(Ok(waiting(
            4,
            Some("commit requires check, and the files were changed since it ran"),
        )));
        draw_in(&mut panel, 700.0, TALL);
        assert!(!panel.can(Decision::Approve));
        assert_eq!(panel.ask(Decision::Approve), None);
        // Tab skips the button that cannot act.
        panel.focus_next(false);
        panel.focus_next(false);
        assert!(panel.typing(), "nothing else to go to");
        // A loop out of passes: one more, take it, or end with a reason.
        let mut page = waiting(4, None);
        if let Some(gate) = &mut page.gate {
            gate.asks = api::Asks::Loop {
                id: "rounds".into(),
                passes: 2,
            };
        }
        let mut panel = chosen(Ok(page));
        draw_in(&mut panel, 700.0, TALL);
        assert_eq!(
            panel.buttons(),
            [Decision::End, Decision::Take, Decision::More]
        );
        for name in ["flows.end", "flows.take", "flows.more"] {
            assert!(panel.named(name).is_some(), "{name}");
        }
        assert_eq!(
            panel.ask(Decision::More),
            Some(("a".into(), Ask::More("rounds".into())))
        );
        assert_eq!(panel.ask(Decision::End), None);
        panel.reason.insert("enough");
        assert_eq!(
            panel.ask(Decision::End),
            Some(("a".into(), Ask::End("rounds".into(), "enough".into())))
        );
    }

    #[test]
    fn what_a_yes_does_is_seen_whole_at_the_narrowest_width() {
        let branch = format!("flow/{}/the-watering-plan-by-rain-and-away", "a".repeat(40));
        let mut page = waiting(4, None);
        if let Some(gate) = &mut page.gate {
            gate.says = Some(Cut {
                text: format!(
                    "Commit 1 file(s) on the new branch {branch}\nWith the message:\n  {}",
                    "Plan the watering by the rain and who is away ".repeat(3)
                ),
                left_out: 0,
            });
        }
        let mut panel = chosen(Ok(page));
        for width in [200.0, 320.0, 900.0] {
            draw_in(&mut panel, width, TALL);
            let (_, columns, lines) = panel.texts.deed.clone().expect("the card's lines");
            let joined: String = lines.iter().map(|l| l.trim()).collect::<Vec<_>>().join("");
            assert!(joined.contains(&branch), "{width}: {lines:?}");
            assert!(
                lines.iter().all(|l| l.chars().count() <= columns),
                "{lines:?}"
            );
            // The message's lines keep its indent.
            let last = lines.last().unwrap();
            assert!(
                last.starts_with("  ") && !last.starts_with("   "),
                "{last:?}"
            );
        }
    }

    #[test]
    fn a_long_gate_diff_scrolls_to_its_end_drawing_only_what_shows() {
        let mut panel = chosen(Ok(waiting(60_000, None)));
        for width in [0.0, 320.0, 900.0] {
            panel.page_scroll = 0.0;
            let out = draw(&mut panel, width);
            within_page(&panel, &out);
            if width >= 320.0 {
                assert!(panel.page_end > 60_000.0 * 20.0, "{}", panel.page_end);
                assert!(out.len() < 4000, "{width}: {} quads", out.len());
            }
            panel.scroll_page_by(1e9);
            let out = draw(&mut panel, width);
            within_page(&panel, &out);
            assert_eq!(panel.page_scroll, panel.page_end);
            if width >= 320.0 {
                assert!(out.len() < 4000, "{width}: {} quads at the end", out.len());
            }
        }
    }

    #[test]
    fn a_wide_page_has_its_steps_beside_the_chosen_one_each_scrolled_alone() {
        let mut panel = chosen(Ok(story(2000)));
        draw_in(&mut panel, 1400.0, 800.0);
        let steps = panel.steps_rect.expect("two columns");
        assert!(panel.report(true).contains(" columns=2 "));
        let row = panel.named("flows.step.5").expect("the check's row");
        let copy = panel
            .named("flows.act.0")
            .expect("what can be done, in the head");
        assert!(steps.contains(row.x + 4.0, row.y + 4.0));
        assert!(copy.y + copy.height <= steps.y, "the head is above");
        // The detail goes far; the steps stay where they are.
        assert!(panel.page_end > 2000.0 * 20.0, "{}", panel.page_end);
        assert_eq!(panel.steps_end, 0.0);
        panel.scroll_page_at(steps.x + steps.width + 40.0, steps.y + 10.0, 5000.0);
        let out = draw_in(&mut panel, 1400.0, 800.0);
        assert_eq!(panel.page_scroll, 5000.0);
        assert_eq!(
            panel.named("flows.step.5"),
            Some(row),
            "the steps did not move"
        );
        assert!(out.len() < 4000, "{} quads", out.len());
        for quad in &out {
            assert!(quad.pos[1] >= WINDOW.y - 0.01, "{:?}", quad.pos);
            assert!(
                quad.pos[1] + quad.size[1] <= WINDOW.y + 800.01,
                "{:?}",
                quad.pos
            );
        }
        // Another step: its detail from the top.
        panel.choose_step(0);
        assert_eq!(panel.page_scroll, 0.0);
        // Narrow: one column, as before.
        draw_in(&mut panel, 900.0, 800.0);
        assert!(panel.steps_rect.is_none());
        assert!(panel.report(true).contains(" columns=1 "));
    }

    #[test]
    fn a_gate_is_shown_beside_the_steps_until_a_step_is_chosen() {
        let mut panel = chosen(Ok(waiting(40, None)));
        draw_in(&mut panel, 1400.0, 900.0);
        assert!(panel.report_page().contains(" decision keys="));
        assert!(panel.named("flows.gate").is_some());
        assert!(panel.named("flows.approve").is_some());
        panel.choose_step(0);
        draw_in(&mut panel, 1400.0, 900.0);
        assert!(!panel.report_page().contains(" decision "));
        // Its buttons stay in the head while a step is looked at.
        assert!(panel.named("flows.approve").is_some());
        panel.show_gate();
        assert!(panel.report_page().contains(" decision keys="));
    }

    #[test]
    fn how_a_run_stands_is_only_what_the_engine_says() {
        let theme = Theme::dark();
        let words: Vec<&str> = [
            Standing::Running,
            Standing::Waiting,
            Standing::Paused,
            Standing::CutOff,
            Standing::Succeeded,
            Standing::Failed,
            Standing::Cancelled,
        ]
        .iter()
        .map(|s| header::standing(*s, None, &theme).0)
        .collect();
        assert_eq!(
            words,
            [
                "Running",
                "Waiting on you",
                "Paused",
                "Interrupted",
                "Succeeded",
                "Failed",
                "Cancelled"
            ]
        );
        let page = waiting(4, None);
        let mut gate = page.gate.clone().unwrap();
        assert_eq!(
            header::standing(Standing::Waiting, Some(&gate), &theme).0,
            "Waiting for approval"
        );
        // check passed here, lint on files changed since.
        assert_eq!(header::verification(&gate, &theme).0, "Stale verification");
        gate.checks[1].stands = api::Stands::Here;
        assert_eq!(header::verification(&gate, &theme).0, "Verified");
        gate.checks[0].stands = api::Stands::NotRun;
        assert_eq!(header::verification(&gate, &theme).0, "Unverified");
        gate.checks.clear();
        assert_eq!(header::verification(&gate, &theme).0, "Unverified");
    }

    #[test]
    fn a_wait_is_told_once_and_not_the_ones_crc_found_at_launch() {
        let mut panel = panel(vec![run("a", Standing::Waiting)]);
        // The first read tells none.
        assert_eq!(panel.waits(None), (Vec::new(), Vec::new()));
        assert_eq!(panel.waiting(), 1);
        panel.take(Ok(vec![
            run("a", Standing::Waiting),
            run("b", Standing::Waiting),
            run("c", Standing::Running),
        ]));
        assert_eq!(
            panel.waits(None),
            (vec![("b".into(), "Task b".into())], Vec::new())
        );
        assert_eq!(panel.waits(None), (Vec::new(), Vec::new()), "once");
        // One in front of you is told by being there.
        panel.take(Ok(vec![run("c", Standing::Waiting)]));
        let (began, mut ended) = panel.waits(Some("c"));
        ended.sort();
        assert_eq!((began, ended), (Vec::new(), vec!["a".into(), "b".into()]));
        assert_eq!(panel.waiting(), 1);
    }

    #[test]
    fn a_finding_opens_only_a_file_inside_its_worktree() {
        let temp = crate::project::TempTree::new(
            "flows-inside",
            &[
                ("tree/a.txt", "a\n"),
                ("tree/sub/b.txt", "b\n"),
                ("secret.txt", "s\n"),
            ],
        );
        let tree = temp.0.join("tree");
        let real = |p: &str| std::fs::canonicalize(temp.0.join(p)).unwrap();
        assert_eq!(inside(&tree, "a.txt"), Ok(real("tree/a.txt")));
        assert_eq!(inside(&tree, "./sub/b.txt"), Ok(real("tree/sub/b.txt")));
        std::os::unix::fs::symlink(temp.0.join("secret.txt"), tree.join("link")).unwrap();
        for file in [
            "../secret.txt",
            "/etc/hosts",
            "sub",
            "",
            "missing.txt",
            "link",
        ] {
            assert!(inside(&tree, file).is_err(), "{file}");
        }
    }
}
