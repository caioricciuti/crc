//! Flows in the window: when the runs are read, and the list's clicks, keys
//! and menu.
//!
//! The runs are read on a worker, and only while Flows shows: on entering,
//! on coming to the front, when the files change, and, for as long as a run
//! is under way, on a timer. With none under way there is no timer. The
//! chosen run's page is read after each, and when another run or step is
//! chosen.

use super::*;
use crate::flow::{api, store};
use crate::platform::flows::{Action, ROW};
use crate::project::watch::Watcher;

/// How long after a look at a run under way comes the next, with crc in
/// front and without. Its runner keeps the file open, and what it writes is
/// told by the system only once it closes it.
const LOOK_EVERY: f64 = 1.0;
const LOOK_AWAY: f64 = 5.0;

impl EditorView {
    /// Flows shows now: what was read last time, until the new answer.
    pub(super) fn flows_entered(&self) {
        self.watch_flows();
        self.read_flows();
    }

    /// Flows is left: nothing looks at the runs any more.
    pub(super) fn flows_left(&self) {
        if let Some(mut state) = self.state_mut() {
            state.flows.watcher = None;
            state.flows.stale = false;
            state.flows.ticking = false;
        }
        self.cancel_flows_tick();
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
            if state.surface != Surface::Flows {
                return;
            }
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

    /// Takes the runs, or the page, a worker read, once they are there.
    pub(super) fn poll_flows(&self) {
        let (list, again, page, page_again) = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let list = state.flows.poll();
            let page = state.flows.poll_page();
            (list, state.flows.stale, page, state.flows.page_stale)
        };
        if !list && !page {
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
        self.resume_display_link();
    }

    /// Has the runs looked at again soon, while one is under way.
    fn arm_flows_tick(&self) {
        let every = if self.in_front() {
            LOOK_EVERY
        } else {
            LOOK_AWAY
        };
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if state.surface != Surface::Flows || state.flows.ticking || !state.flows.any_running()
            {
                return;
            }
            state.flows.ticking = true;
        }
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
            if state.surface != Surface::Flows {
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
            return;
        };
        match action {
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
            Action::Copy(index) => {
                if let Some(mut state) = self.state_mut()
                    && let Some(command) = state.flows.command(index)
                {
                    clipboard::write_text(&command);
                    state.say(layout::Feedback::Info, "Command copied");
                }
                self.resume_display_link();
            }
            Action::ReadAgain => {
                if let Some(mut state) = self.state_mut() {
                    state.flows.forget_page_error();
                }
                self.read_flow_page();
            }
        }
        self.request_redraw();
        self.pump();
    }

    /// Opens what a finding names, from the worktree of its step, at its
    /// line: in the editor, so Flows is left.
    fn open_finding(&self, index: usize) {
        let Some(found) = self.state().and_then(|state| state.flows.finding(index)) else {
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
        if event
            .modifierFlags()
            .contains(NSEventModifierFlags::Command)
        {
            return false;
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
                state.flows.scroll_page_by(points);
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
