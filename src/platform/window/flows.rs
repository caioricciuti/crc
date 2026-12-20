//! Flows in the window: when the runs are read, the list's clicks, keys and
//! menu, and the decisions taken at a gate.
//!
//! The runs are read on a worker: once at launch, on entering Flows, on
//! coming to the front, when the files change, and, for as long as a run is
//! under way, on a timer, so that a run that starts to wait on you is
//! counted on the Dock and told even with Flows out of sight. With none
//! under way there is no timer. The chosen run's page is read, while Flows
//! shows, after each, and when another run or step is chosen.
//!
//! A decision goes to the run's runner on a worker, as `crc --flow approve`
//! would send it: its answer can take seconds. Return never decides, and
//! Space only presses the button a click or Tab gave the focus.
//!
//! A new flow is begun on a worker too, after the agents on this Mac were
//! looked for, each time Flows is entered, and the repository it would work
//! on was found, or the repositories in a folder that is in none. Return in
//! its task starts it, and Command-Return in either of its fields. On the
//! marks of those repositories, Up and Down go from one to the next, Space
//! and Return mark one changed or read again, Left reads it and Right
//! changes it.

use super::*;
use crate::flow::{api, store};
use crate::platform::flows::compose::{self, Field};
use crate::platform::flows::{Action, Ask, Decision, GateFocus, ROW};
use crate::project::watch::Watcher;

/// How long after a look at a run under way comes the next, with crc in
/// front and without. Its runner keeps the file open, and what it writes is
/// told by the system only once it closes it.
const LOOK_EVERY: f64 = 1.0;
const LOOK_AWAY: f64 = 5.0;

impl EditorView {
    /// Flows shows now: what was read last time, until the new answer.
    pub(super) fn flows_entered(&self) {
        // The next look at the shorter wait.
        if let Some(mut state) = self.state_mut() {
            state.flows.ticking = false;
        }
        self.cancel_flows_tick();
        self.watch_flows();
        self.read_flows();
        self.compose_entered();
    }

    /// The new flow: the agents looked for again, and the window's folder
    /// looked at, unless another was chosen here.
    fn compose_entered(&self) {
        let folder = self
            .state()
            .and_then(|state| state.tree.root().map(Path::to_path_buf));
        let look = self
            .state_mut()
            .is_some_and(|mut state| state.flows.compose.follow_folder(folder));
        if look {
            self.look_at_flow_repo();
        }
        self.detect_agents();
    }

    /// Looks for the agents on this Mac on a worker. A test instance runs
    /// none of the person's programs: it looks only when it is asked to,
    /// with its own on `PATH`.
    fn detect_agents(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.flows.compose.detecting() {
                return;
            }
            let look = !self.ivars().testing || std::env::var_os("CRC_FLOW_DETECT").is_some();
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            std::thread::spawn(move || {
                let found = if look {
                    crate::provider::probe::detect()
                } else {
                    crate::provider::profile::Kind::ALL
                        .into_iter()
                        .map(|provider| crate::provider::probe::Detected {
                            provider,
                            program: None,
                            version: None,
                            signed_in: false,
                            account: None,
                            problem: Some("not looked for in a test".into()),
                        })
                        .collect()
                };
                let _ = tx.send(found);
                wake();
            });
            state.flows.compose.expect_agents(rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Looks for the repository the new flow's folder is in, or those in it,
    /// on a worker.
    fn look_at_flow_repo(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some(folder) = state.flows.compose.folder.clone() else {
                return;
            };
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            let dir = folder.clone();
            std::thread::spawn(move || {
                let _ = tx.send(compose::look(&dir));
                wake();
            });
            state.flows.compose.expect_repo(folder, rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Another repository for the new flow, from the folder panel. A test
    /// instance takes it from `CRC_FLOW_FOLDER` instead.
    fn choose_flow_repo(&self) {
        let start = self
            .state()
            .and_then(|state| state.flows.compose.folder.clone());
        let chosen = if self.ivars().testing {
            let folder = std::env::var_os("CRC_FLOW_FOLDER").map(std::path::PathBuf::from);
            if folder.is_none()
                && let Some(mut state) = self.state_mut()
            {
                state.message = Some(("would show the folder panel".into(), Instant::now()));
            }
            folder
        } else {
            choose_folder_from(
                MainThreadMarker::from(self),
                start.as_deref(),
                "Choose a folder or repository",
            )
        };
        let Some(folder) = chosen else {
            return;
        };
        if let Some(mut state) = self.state_mut() {
            state.flows.compose.choose_folder(folder);
        }
        self.look_at_flow_repo();
    }

    /// Begins the new flow on a worker, when it can begin; with `allow`,
    /// once the person let its agents work in the repository.
    pub(super) fn start_flow(&self, allow: bool) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Ok(ask) = state.flows.compose.ask() else {
                return;
            };
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            std::thread::spawn(move || {
                let _ = tx.send(compose::begin(&ask, allow));
                wake();
            });
            state.flows.compose.expect_start(rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Flows is left: the runs are still looked at, for the count and the
    /// notifications, but at the slower pace, and the gate gives up the keys.
    pub(super) fn flows_left(&self) {
        if let Some(mut state) = self.state_mut() {
            state.flows.ticking = false;
            state.flows.gate_focus = None;
            state.flows.compose.focus = None;
        }
        self.cancel_flows_tick();
        self.arm_flows_tick();
    }

    /// At launch: the runs are read once, and watched from then on.
    pub(super) fn flows_launched(&self) {
        // What a runner that was killed left running, stopped once at launch.
        std::thread::spawn(|| {
            if let Some(dir) = store::default_dir() {
                let _ = api::stop_strays(&dir);
            }
        });
        self.watch_flows();
        self.read_flows();
    }

    fn cancel_flows_tick(&self) {
        let _: () = unsafe {
            msg_send![
                objc2::class!(NSObject),
                cancelPreviousPerformRequestsWithTarget: self,
                selector: sel!(flowsTick:),
                object: None::<&AnyObject>
            ]
        };
    }

    /// Reads the runs on a worker. While a read is under way, another
    /// follows it: what changed meanwhile may not be in its answer.
    pub(super) fn read_flows(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.flows.list_busy() {
                state.flows.stale = true;
                return;
            }
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            std::thread::spawn(move || {
                let rows = match store::default_dir() {
                    // The folder is always the same one, so only the file's
                    // name is worth the room.
                    Some(dir) => api::rows(&dir)
                        .map_err(|why| why.replace(&format!("{}/", dir.display()), "")),
                    None => Err("there is no home folder".into()),
                };
                let _ = tx.send(rows);
                wake();
            });
            state.flows.expect(rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Reads the chosen run's page on a worker, with the step chosen on it.
    /// While a read is under way, another follows it.
    pub(super) fn read_flow_page(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.surface != Surface::Flows {
                return;
            }
            let Some((id, step)) = state.flows.page_wanted() else {
                return;
            };
            if state.flows.page_busy() {
                state.flows.page_stale = true;
                return;
            }
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            let run = id.clone();
            std::thread::spawn(move || {
                let page = match store::default_dir() {
                    Some(dir) => api::page(&dir, &run, step.as_ref())
                        .map(|page| (page, levels(&dir, &run)))
                        .map_err(|why| why.replace(&format!("{}/", dir.display()), "")),
                    None => Err("there is no home folder".into()),
                };
                let _ = tx.send(page);
                wake();
            });
            state.flows.expect_page(id, rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Takes the runs, the page or a decision a worker sent, once they are
    /// there.
    pub(super) fn poll_flows(&self) {
        let (list, again, page, page_again, decided, started, composed, compare) = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let (composed, started) = state.flows.compose.poll();
            if let Some(started) = &started {
                let said = if started.without_changes {
                    "Flow started; your uncommitted changes are not in it"
                } else {
                    "Flow started"
                };
                state.say(layout::Feedback::Success, said);
            }
            let list = state.flows.poll();
            let page = state.flows.poll_page();
            let decided = state.flows.poll_decision();
            if let Some((_, said)) = &decided {
                match said {
                    Ok(said) => state.say(layout::Feedback::Success, said.clone()),
                    Err(why) => state.say(layout::Feedback::Failure, format!("Not done: {why}")),
                }
            }
            let acted = state.flows.poll_act();
            match &acted {
                Some(Ok(said)) => state.say(layout::Feedback::Success, said.clone()),
                Some(Err(why)) => state.say(layout::Feedback::Failure, format!("Not done: {why}")),
                None => {}
            }
            let decided = decided.map(|_| ()).or(acted.map(|_| ()));
            // A card that changed is drawn again whatever else came.
            let (_, sent) = state.flows.poll_sending();
            let sent = sent.map(|(what, said)| {
                match &said {
                    Ok(api::Done::Pushed(pushed)) => state.say(
                        layout::Feedback::Success,
                        format!("Pushed to {}/{}", pushed.remote, pushed.remote_branch),
                    ),
                    Ok(api::Done::Opened(_)) => {
                        state.say(layout::Feedback::Success, "Pull request opened")
                    }
                    Ok(api::Done::Compare(_)) => {}
                    Err(why) => {
                        let what = match what {
                            api::What::Push => "Not pushed",
                            api::What::OpenPr => "No pull request opened",
                        };
                        state.say(layout::Feedback::Failure, format!("{what}: {why}"));
                    }
                }
                said
            });
            // A page to open it on is opened once nothing is borrowed.
            let compare = match &sent {
                Some(Ok(api::Done::Compare(url))) => Some(url.clone()),
                _ => None,
            };
            // What the runs are now, after either.
            let decided = decided.map(|_| ()).or(sent.map(|_| ()));
            (
                list,
                state.flows.stale,
                page,
                state.flows.page_stale,
                decided,
                started.map(|s| s.id),
                composed,
                compare,
            )
        };
        if let Some(url) = compare {
            self.open_url(&url);
        }
        if started.is_some() {
            // The run begun, which is chosen once the list has it.
            self.read_flows();
        }
        if decided.is_some() {
            // What the runner made of it.
            self.read_flows();
            self.read_flow_page();
        }
        if !list && !page {
            if composed {
                self.pump();
            }
            self.request_redraw();
            self.resume_display_link();
            return;
        }
        if list && again {
            self.read_flows();
        } else if list {
            self.arm_flows_tick();
        }
        // The page follows the list: what moved there moved on it too.
        if list || page_again {
            self.read_flow_page();
        }
        self.request_redraw();
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
        // The count on the Dock and what is told follow what was read.
        self.pump();
        self.resume_display_link();
    }

    /// Has the runs looked at again soon, while one is under way: often
    /// with Flows in front of you, else now and then.
    fn arm_flows_tick(&self) {
        let front = self.in_front();
        let every = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.flows.ticking || !state.flows.any_running() {
                return;
            }
            state.flows.ticking = true;
            if front && state.surface == Surface::Flows {
                LOOK_EVERY
            } else {
                LOOK_AWAY
            }
        };
        let _: () = unsafe {
            msg_send![self, performSelector: sel!(flowsTick:),
                withObject: None::<&AnyObject>, afterDelay: every]
        };
    }

    pub(super) fn flows_tick(&self) {
        if let Some(mut state) = self.state_mut() {
            state.flows.ticking = false;
        }
        self.read_flows();
    }

    /// crc came to the front: the runs as they are now, and the next look
    /// at the shorter wait again.
    pub(super) fn flows_to_front(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.flows.watcher.is_none() {
                return;
            }
            state.flows.ticking = false;
        }
        self.cancel_flows_tick();
        self.read_flows();
    }

    /// Watches the flows folder. Until there is one, the folder it will be
    /// in: looking makes nothing.
    fn watch_flows(&self) {
        let Some(dir) = store::default_dir() else {
            return;
        };
        let Some(there) = dir.ancestors().find(|p| p.is_dir()) else {
            return;
        };
        let rest = dir.strip_prefix(there).unwrap_or(Path::new(""));
        let dir = crate::platform::canonical(there).join(rest);
        let missing = there.to_path_buf();
        let is_there = rest.as_os_str().is_empty();
        // The view lives for the process; the handler runs on the main
        // thread.
        let view = self as *const EditorView;
        let watcher = Watcher::tree(
            &missing,
            Box::new(move |_| {
                let view = unsafe { &*view };
                view.flows_written(&dir, is_there);
            }),
        );
        if let Some(mut state) = self.state_mut() {
            state.flows.watcher = watcher;
        }
    }

    /// Something was written under the folder watched for `dir`, which is
    /// that folder when it `is_there`.
    fn flows_written(&self, dir: &Path, is_there: bool) {
        let Some(files) = self
            .state()
            .and_then(|state| Some(state.flows.watcher.as_ref()?.take_files()))
        else {
            return;
        };
        // No names: more happened than was counted.
        if !files.is_empty() && !files.iter().any(|file| about_runs(dir, file)) {
            return;
        }
        if !is_there && dir.is_dir() {
            self.watch_flows();
        }
        self.read_flows();
    }

    /// A press in the sidebar or on the page.
    pub(super) fn flows_click(&self, x: f32, y: f32) {
        let Some(action) = self.state().and_then(|state| state.flows.hit(x, y)) else {
            // Anywhere else: the gate and the new flow give up the keys.
            if let Some(mut state) = self.state_mut() {
                let had = state.flows.gate_focus.take().is_some()
                    | state.flows.compose.focus.take().is_some();
                drop(state);
                if had {
                    self.request_redraw();
                }
            }
            return;
        };
        if let Some(mut state) = self.state_mut() {
            state.flows.gate_focus = match action {
                Action::Reason => Some(GateFocus::Reason),
                Action::Decide(decision) => Some(GateFocus::Button(decision)),
                _ => None,
            };
            // The new flow's buttons leave the keys where they were.
            let flows = &mut state.flows;
            flows.compose.focus = match action {
                Action::Task => Some(Field::Task),
                Action::Check => Some(Field::Check),
                Action::Kind(_)
                | Action::Agent(..)
                | Action::Mark(..)
                | Action::ChooseRepo
                | Action::Start
                | Action::Allow
                | Action::CancelAllow
                | Action::OpenGuide => flows.compose.focus,
                _ => None,
            };
        }
        match action {
            Action::NewFlow => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.new_flow();
                }
                self.compose_entered();
            }
            Action::RefreshAgents => self.detect_agents(),
            Action::TryReview => {
                if let Some(mut state) = self.state_mut()
                    && state.flows.compose.can_use_example()
                {
                    state.flows.new_flow();
                    state
                        .flows
                        .compose
                        .set_kind(crate::flow::builtin::Builtin::Review);
                    state.flows.compose.use_example();
                }
            }
            Action::Example => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.use_example();
                }
            }
            Action::Select(index) => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.select(index);
                }
                self.read_flow_page();
            }
            Action::TryAgain => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.forget_error();
                }
                self.read_flows();
            }
            Action::Step(index) => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.choose_step(index);
                }
                self.read_flow_page();
            }
            Action::Finding(index) => self.open_finding(index),
            Action::Acts => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.toggle_acts();
                }
            }
            Action::FixFindings => {
                let set = (self.state_mut()).is_some_and(|mut state| state.flows.fix_findings());
                if set {
                    self.look_at_flow_repo();
                }
            }
            Action::Act(index) => self.act(index),
            Action::ReadAgain => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.forget_page_error();
                }
                self.read_flow_page();
            }
            Action::Decide(decision) => self.decide(decision),
            Action::Reason => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.reason.move_line_end(Motion::Move);
                }
            }
            Action::Gate => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.show_gate();
                }
                self.read_flow_page();
            }
            Action::GateFinding(index) => {
                let found = self
                    .state()
                    .and_then(|state| state.flows.gate_finding(index));
                self.open_found(found);
            }
            Action::Task => {
                if let Some(mut state) = self.state_mut() {
                    let State {
                        flows, renderer, ..
                    } = &mut *state;
                    flows.compose.place(&mut renderer.atlas, x, y);
                }
            }
            Action::Check => {
                if let Some(mut state) = self.state_mut() {
                    let State {
                        flows, renderer, ..
                    } = &mut *state;
                    if let Some(at) = flows.compose.check_at {
                        place_field_caret(&mut renderer.atlas, &mut flows.compose.check, x - at.x);
                    }
                }
            }
            Action::Kind(kind) => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.set_kind(kind);
                }
            }
            Action::Agent(role, kind) => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.pick(role, kind);
                }
            }
            Action::Mark(n, change) => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.mark(n, change);
                }
            }
            Action::ChooseRepo => self.choose_flow_repo(),
            Action::Start => self.start_flow(false),
            Action::Allow => self.start_flow(true),
            Action::CancelAllow => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.cancel_confirm();
                }
            }
            Action::OpenGuide => {
                let url = std::ffi::OsStr::new(crate::flow::guide::URL);
                if let Err(e) = self.open(false, url)
                    && let Some(mut state) = self.state_mut()
                {
                    state.say(
                        layout::Feedback::Failure,
                        format!("The guide could not be opened: {e}"),
                    );
                    drop(state);
                    self.resume_display_link();
                }
            }
            Action::Publish(what) => self.publishing(what),
            Action::Confirm => self.publish_confirmed(),
            Action::Dismiss => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.dismiss();
                }
            }
            Action::OpenPull => {
                if let Some(url) = self.state().and_then(|state| state.flows.pull_request()) {
                    self.open_url(&url);
                }
            }
        }
        self.request_redraw();
        self.pump();
    }

    /// Sends `decision` to the chosen run's runner, on a worker, when it can
    /// be made now.
    pub(super) fn decide(&self, decision: Decision) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some((run, ask)) = state.flows.ask(decision) else {
                return;
            };
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            let id = run.clone();
            std::thread::spawn(move || {
                let _ = tx.send(decide_on(&id, ask));
                wake();
            });
            state.flows.expect_decision(run, decision, rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Does what the button at `index` of the chosen run's head says, on a
    /// worker.
    fn act(&self, index: usize) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some((run, act)) = state.flows.act(index) else {
                return;
            };
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            let id = run.clone();
            std::thread::spawn(move || {
                let said = (flows_store().map_err(api::Refused::from))
                    .and_then(|store| api::act(&store, &id, &act));
                let _ = tx.send(said);
                wake();
            });
            state.flows.expect_act(run, rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// Works out on a worker what `what` does with what the chosen run
    /// committed, for its card. Nothing is done until its yes.
    fn publishing(&self, what: api::What) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some(run) = state.flows.publish_wanted(what) else {
                return;
            };
            let (tx, rx) = mpsc::channel();
            let wake = self.wake(EditorView::poll_flows);
            let id = run.clone();
            std::thread::spawn(move || {
                let plan = flows_store().and_then(|store| api::publishing(&store, &id, what));
                let _ = tx.send(plan);
                wake();
            });
            state.flows.expect_plan(run, what, rx);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// The yes on the card: done on a worker, as it was shown. A push can
    /// wait for the touch of a key. A page in the browser is only opened.
    fn publish_confirmed(&self) {
        let compare = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some((run, what, plan)) = state.flows.confirm() else {
                return;
            };
            match plan {
                api::Plan::Compare(url) => {
                    state.flows.dismiss();
                    Some(url)
                }
                plan => {
                    let (tx, rx) = mpsc::channel();
                    let wake = self.wake(EditorView::poll_flows);
                    std::thread::spawn(move || {
                        let agent = crate::platform::settings::Settings::load().ssh_auth_sock;
                        let done = flows_store().and_then(|store| {
                            api::publish(&store, &run, what, &plan, agent.as_deref())
                        });
                        let _ = tx.send(done);
                        wake();
                    });
                    state.flows.expect_done(rx);
                    None
                }
            }
        };
        if let Some(url) = compare {
            self.open_url(&url);
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// `url` in the browser, or why not on the status line.
    fn open_url(&self, url: &str) {
        if !url.starts_with("https://") {
            return;
        }
        if let Err(e) = self.open(false, std::ffi::OsStr::new(url))
            && let Some(mut state) = self.state_mut()
        {
            state.say(
                layout::Feedback::Failure,
                format!("Could not open {url}: {e}"),
            );
            drop(state);
            self.resume_display_link();
        }
    }

    /// crc in front, in Flows, on the gate of the run `id`: where a
    /// notification of it takes you. Nothing is decided by getting there.
    pub(super) fn open_flow_gate(&self, id: &str) {
        self.status_item_show();
        if self
            .state()
            .is_some_and(|state| state.surface != Surface::Flows)
        {
            self.set_surface(Surface::Flows);
        }
        if let Some(mut state) = self.state_mut() {
            state.flows.show_run(id);
        }
        self.read_flow_page();
        self.request_redraw();
        self.pump();
    }

    /// Opens what a finding names, from the worktree of its step, at its
    /// line: in the editor, so Flows is left.
    fn open_finding(&self, index: usize) {
        let found = self.state().and_then(|state| state.flows.finding(index));
        self.open_found(found);
    }

    fn open_found(&self, found: Option<Result<(std::path::PathBuf, u64), String>>) {
        let Some(found) = found else {
            return;
        };
        let (path, line) = match found {
            Ok(found) => found,
            Err(why) => {
                if let Some(mut state) = self.state_mut() {
                    state.say(layout::Feedback::Failure, why);
                }
                self.resume_display_link();
                return;
            }
        };
        self.leave_flows();
        if !self.load_path(&path.to_string_lossy()) {
            return;
        }
        if line > 0 {
            let (rows, cols) = self.grid();
            if let Some(mut state) = self.state_mut() {
                let buffer = state.docs.active_mut();
                buffer.goto_line(line as usize - 1);
                buffer.scroll_to_cursor(rows, cols);
            }
        }
        self.sync_title();
        self.reparse();
    }

    /// The keys while Flows shows and no field over it has them. Nothing
    /// typed goes on to the document or the terminal behind it.
    pub(super) fn flows_key(&self, event: &NSEvent) -> bool {
        const ESCAPE: u16 = 53;
        const SPACE: u16 = 49;
        let flags = event.modifierFlags();
        let enter = matches!(event.keyCode(), key::RETURN | key::KEYPAD_ENTER);
        if flags.contains(NSEventModifierFlags::Command) {
            // Command-Return starts the new flow from either of its fields.
            if enter
                && self
                    .state()
                    .is_some_and(|state| state.flows.command_return_starts())
            {
                self.start_flow(false);
                return true;
            }
            return false;
        }
        let (typing, gate, composing) = self.state().map_or((false, false, false), |state| {
            (
                state.flows.typing(),
                state.flows.gate().is_some(),
                state.flows.composing(),
            )
        });
        let marking = composing && self.state().is_some_and(|s| s.flows.compose.marking());
        if marking {
            let code = event.keyCode();
            let pressed = match code {
                key::UP | key::DOWN => {
                    let by = if code == key::UP { -1 } else { 1 };
                    self.state_mut().map(|mut s| s.flows.compose.move_mark(by))
                }
                key::LEFT | key::RIGHT => {
                    let change = Some(code == key::RIGHT);
                    self.state_mut()
                        .map(|mut s| s.flows.compose.press_mark(change))
                }
                SPACE | key::RETURN | key::KEYPAD_ENTER => self
                    .state_mut()
                    .map(|mut s| s.flows.compose.press_mark(None)),
                _ => None,
            };
            if pressed.is_some() {
                self.request_redraw();
                return true;
            }
        }
        match event.keyCode() {
            // Never a decision: no button of a gate is the default. Only
            // the new flow's task starts it.
            key::RETURN | key::KEYPAD_ENTER => {
                if self
                    .state()
                    .is_some_and(|state| state.flows.return_starts())
                {
                    self.start_flow(false);
                }
                return true;
            }
            key::TAB if gate => {
                if let Some(mut state) = self.state_mut() {
                    let back = flags.contains(NSEventModifierFlags::Shift);
                    state.flows.focus_next(back);
                }
                self.request_redraw();
                return true;
            }
            key::TAB if composing => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.compose.focus_next();
                }
                self.request_redraw();
                return true;
            }
            ESCAPE => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.gate_focus = None;
                    if state.flows.compose.confirm.is_some() {
                        state.flows.compose.cancel_confirm();
                    } else {
                        state.flows.compose.focus = None;
                    }
                }
                self.request_redraw();
                return true;
            }
            _ if typing => return self.flows_field_key(event),
            SPACE => {
                let pressed = self.state().and_then(|state| state.flows.focused_button());
                if let Some(decision) = pressed {
                    self.decide(decision);
                }
                return true;
            }
            _ => {}
        }
        // Right goes into the chosen run's steps, Left back to the runs.
        let by = match event.keyCode() {
            key::UP => -1,
            key::DOWN => 1,
            key::HOME => isize::MIN,
            key::END => isize::MAX,
            key::RIGHT => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.to_steps();
                }
                self.request_redraw();
                return true;
            }
            key::LEFT => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.on_steps = false;
                }
                self.request_redraw();
                return true;
            }
            _ => return true,
        };
        if let Some(mut state) = self.state_mut() {
            if state.flows.on_steps {
                state.flows.step_by(by);
            } else {
                state.flows.step(by);
            }
        }
        // Another run, or another step of it.
        self.read_flow_page();
        self.request_redraw();
        true
    }

    /// A key in the gate's field or the new flow's: it edits the text, as
    /// the other fields' do. Up and Down stay in it, and go a line up and
    /// down the new flow's task.
    fn flows_field_key(&self, event: &NSEvent) -> bool {
        let flags = event.modifierFlags();
        let motion = if flags.contains(NSEventModifierFlags::Shift) {
            Motion::Extend
        } else {
            Motion::Move
        };
        let code = event.keyCode();
        match code {
            key::UP | key::DOWN => {
                let Some(mut state) = self.state_mut() else {
                    return false;
                };
                let State {
                    flows, renderer, ..
                } = &mut *state;
                if flows.return_starts() {
                    let by = if code == key::UP { -1 } else { 1 };
                    flows.compose.vertical(&mut renderer.atlas, by, motion);
                }
            }
            key::DELETE | key::LEFT | key::RIGHT | key::HOME | key::END => {
                let Some(mut state) = self.state_mut() else {
                    return false;
                };
                let Some(field) = state.flows.field_mut() else {
                    return false;
                };
                match code {
                    key::DELETE if flags.contains(NSEventModifierFlags::Option) => {
                        field.delete_word_backward();
                    }
                    key::DELETE => field.backspace(),
                    key::LEFT => field.move_left(motion),
                    key::RIGHT => field.move_right(motion),
                    key::HOME => field.move_line_start(motion),
                    _ => field.move_line_end(motion),
                }
            }
            _ => return self.interpret(event),
        }
        self.request_redraw();
        self.pump();
        true
    }

    pub(super) fn flows_wheel(&self, x: f32, y: f32, dy: f64, precise: bool) {
        let points = if precise {
            -dy as f32
        } else {
            -dy as f32 * ROW
        };
        let chrome = self.chrome();
        if let Some(mut state) = self.state_mut() {
            if chrome.sidebar.is_some_and(|r| r.contains(x, y)) {
                state.flows.scroll_by(points);
            } else if chrome.page.is_some_and(|r| r.contains(x, y)) {
                state.flows.scroll_page_at(x, y, points);
            }
        }
        self.request_redraw();
    }

    /// A run's menu. There is none elsewhere in Flows.
    pub(super) fn flows_context_menu(&self, x: f32, y: f32) -> Option<Retained<NSMenu>> {
        {
            let mut state = self.state_mut()?;
            let Some(Action::Select(index)) = state.flows.hit(x, y) else {
                return None;
            };
            state.flows.select(index);
            state.flows.menu_run = state.flows.id_at(index);
        }
        self.read_flow_page();
        self.request_redraw();
        let mtm = MainThreadMarker::from(self);
        let menu = context_menu_new(mtm);
        menu.addItem(&menu_item(mtm, "Copy Run ID", sel!(flowCopyId:)));
        Some(menu)
    }

    pub(super) fn flow_copy_id(&self) {
        if let Some(mut state) = self.state_mut()
            && let Some(id) = state.flows.menu_run.take()
        {
            clipboard::write_text(&id);
            state.say(layout::Feedback::Info, "Run ID copied");
        }
        self.request_redraw();
        self.resume_display_link();
    }

    /// To the editor when Flows shows: what comes next is the editor's, and
    /// would go unseen.
    pub(super) fn leave_flows(&self) {
        if self
            .state()
            .is_some_and(|state| state.surface == Surface::Flows)
        {
            self.set_surface(Surface::Editor);
        }
    }
}

/// The runs, to change one: only the file's name in what is said.
fn flows_store() -> Result<store::Store, String> {
    let dir = store::default_dir().ok_or("there is no home folder")?;
    store::Store::open(&dir).map_err(|why| why.replace(&format!("{}/", dir.display()), ""))
}

/// Has the runner of `run` take `ask`, and says how that went.
fn decide_on(run: &str, ask: Ask) -> Result<String, String> {
    let store = flows_store()?;
    let done = match &ask {
        Ask::Approve(key) => api::approve(&store, run, key.clone()),
        Ask::Reject(key, why) => api::reject(&store, run, key.clone(), why),
        Ask::More(id) => api::one_more(&store, run, id),
        Ask::Take(id) => api::take(&store, run, id),
        Ask::End(id, why) => api::give_up(&store, run, id, why),
    };
    match done {
        Ok(()) => Ok(match ask {
            Ask::Approve(key) => format!("{key} approved"),
            Ask::Reject(key, _) => format!("{key} rejected"),
            Ask::More(id) => format!("One more round of {id}"),
            Ask::Take(id) => format!("{id} taken as it is"),
            Ask::End(id, _) => format!("The run ended at {id}"),
        }),
        Err(api::Error::NoAnswer) => {
            Err("its runner has not answered yet, and it may still happen".into())
        }
        Err(api::Error::NotAgreed) => Err("the flow was changed since you agreed to it".into()),
        Err(api::Error::Unbound(role)) => Err(format!("nobody is named for the role {role}")),
        Err(api::Error::Said(why)) => Err(why),
    }
}

/// Where the steps of run `id` stand in its flow's order, read from the
/// flow it was begun with. None when that cannot be read: the timeline then
/// keeps the page's order and marks nothing as at once.
fn levels(dir: &Path, id: &str) -> crate::platform::flows::timeline::Levels {
    let Ok(Some(store)) = store::Store::look(dir) else {
        return Default::default();
    };
    match api::load(&store, id) {
        Ok(seen) => crate::platform::flows::timeline::levels(&seen.run.flow().nodes),
        Err(_) => Default::default(),
    }
}

/// Whether `file` says that a run began, moved on or got a runner: not what
/// its steps write into their worktrees.
fn about_runs(dir: &Path, file: &Path) -> bool {
    if dir.starts_with(file) {
        return true;
    }
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
    match file.parent() {
        Some(parent) if parent == dir => name.starts_with("flows.db"),
        _ => file.starts_with(dir.join("runs")) && name == "runner.lock",
    }
}

/// Whether a menu item does something while Flows shows. The document, the
/// terminal and the project are behind it then, and nothing may change them
/// unseen: those that are left say where they take you, or are about crc.
pub(super) fn has_item(state: &State, action: Sel) -> bool {
    if state.surface != Surface::Flows {
        return true;
    }
    let fields = [
        sel!(undo:),
        sel!(redo:),
        sel!(cut:),
        sel!(copy:),
        sel!(paste:),
        sel!(selectAll:),
    ];
    if fields.contains(&action) {
        return keys(state) != Keys::Flows;
    }
    [
        sel!(aboutCrc:),
        sel!(addMcpServer:),
        sel!(addMcpServerUrl:),
        sel!(checkForUpdates:),
        sel!(copyMcpServerCommand:),
        sel!(copyPhonePairingLink:),
        sel!(findInProject:),
        sel!(findInTerminals:),
        sel!(flowCopyId:),
        sel!(newDocument:),
        sel!(newTask:),
        sel!(newTerminal:),
        sel!(newWorkspace:),
        sel!(nextWaitingAgent:),
        sel!(openClaude:),
        sel!(openDocument:),
        sel!(openFolder:),
        sel!(openQuickly:),
        sel!(openSettings:),
        sel!(chooseTheme:),
        sel!(reportProblem:),
        sel!(restartApp:),
        sel!(restartToUpdate:),
        sel!(showCommands:),
        sel!(showCrashLogs:),
        sel!(showFlows:),
        sel!(showMcp:),
        sel!(showSourceControl:),
        sel!(statusItemPick:),
        sel!(statusItemShow:),
        sel!(terminate:),
        sel!(toggleAgents:),
        sel!(toggleSidebar:),
        sel!(toggleTerminal:),
        sel!(zoomActual:),
        sel!(zoomIn:),
        sel!(zoomOut:),
    ]
    .contains(&action)
}

#[cfg(test)]
mod tests {
    use super::about_runs;
    use std::path::Path;

    #[test]
    fn only_the_runs_own_files_cause_a_read() {
        let about = |file: &str| about_runs(Path::new("/s/flows"), Path::new(file));
        for file in [
            "/s/flows",
            "/s/flows/flows.db",
            "/s/flows/flows.db-wal",
            "/s/flows/runs/a/runner.lock",
        ] {
            assert!(about(file), "{file}");
        }
        for file in [
            "/s/history.db",
            "/s/flows.db",
            "/s/flows/runs/a/logs/build-0-1.log",
            "/s/flows/runs/a/trees/x/flows.db",
            "/s/other/runs/a/runner.lock",
        ] {
            assert!(!about(file), "{file}");
        }
    }
}
