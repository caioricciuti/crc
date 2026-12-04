//! Documents and the disk: opening, saving and Save As, reverting, the
//! checks for files changed on disk, and the session kept across launches.

use super::*;

/// The questions asked on the way out, and what they settled. Closing the
/// window and quitting both ask about every unsaved document; closing the
/// last window then terminates the app, which would ask again, by then
/// with no window to cancel back to. A quit that does not happen after all
/// (a restart that failed, say) starts over: the next one asks again.
#[derive(Default)]
pub(super) struct QuitGate {
    confirmed: bool,
    /// What was open when the questions started. Answering Don't Save
    /// closes the tab, and the session written at quit should still list it.
    session: Option<Session>,
}

impl QuitGate {
    /// Whether the unsaved documents still have to be asked about.
    pub(super) fn needs_prompt(&self) -> bool {
        !self.confirmed
    }

    /// Every question answered; `session` is what to write at quit.
    pub(super) fn confirm(&mut self, session: Option<Session>) {
        self.confirmed = true;
        self.session = session;
    }

    /// The quit was called off: the next one asks again, and the session
    /// it would have written is forgotten.
    pub(super) fn cancel(&mut self) {
        self.confirmed = false;
        self.session = None;
    }

    /// Quitting is certain: the session to write, once.
    pub(super) fn take_session(&mut self) -> Option<Session> {
        self.session.take()
    }
}

/// Answers for a test instance's unsaved-changes alerts, taken in order
/// from `CRC_DISCARD_ANSWER` (`save`, `dont-save` or `cancel`, comma
/// separated); the last one repeats.
static SCRIPTED_ANSWERS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn scripted_answer(script: &str, asked: usize) -> usize {
    let answers: Vec<&str> = script.split(',').map(str::trim).collect();
    match answers.get(asked).or(answers.last()) {
        Some(&"save") => 0,
        Some(&"dont-save") => 2,
        _ => 1,
    }
}

impl EditorView {
    /// Saves a document the formatter just changed, without formatting it
    /// again on the way out.
    pub(super) fn save_formatted(&self) {
        if let Some(mut state) = self.state_mut() {
            state.saving_formatted = true;
        }
        self.save(false);
        if let Some(mut state) = self.state_mut() {
            state.saving_formatted = false;
        }
    }

    /// Runs the open panel and opens the chosen file in a tab.
    pub(super) fn open_file(&self) -> bool {
        // As open_folder: a test instance never shows the panel.
        if self.ivars().testing {
            if let Some(mut state) = self.state_mut() {
                state.message = Some(("would show the Open panel".into(), Instant::now()));
            }
            return true;
        }
        match choose_path(MainThreadMarker::from(self), false, None) {
            Some(path) => self.load_path(&path.to_string_lossy()),
            None => false,
        }
    }

    /// Snapshots what is open, for the next launch.
    pub(super) fn capture_session(&self) -> Option<Session> {
        let state = self.state()?;
        let frame = self.window().map(|w| {
            let f = w.frame();
            (f.origin.x, f.origin.y, f.size.width, f.size.height)
        });
        let session_path = |buffer: &Buffer| {
            buffer.path.clone().or_else(|| {
                state
                    .queries
                    .get(&buffer.id())
                    .filter(|view| view.preview)
                    .map(|view| view.source.clone())
            })
        };
        Some(Session {
            frame,
            sidebar_width: state.sidebar_width,
            // As the editor has it: its own height whether or not it is
            // maximized, which is not kept.
            terminal_open: Some(state.terminal.open),
            terminal_height: state.terminal.height,
            folder: state.tree.root().map(Path::to_path_buf),
            // Every pane's files, focused pane first; they come back in one
            // pane. Splits are a way of looking, not something to restore.
            files: all_docs(&state)
                .flat_map(|d| d.iter().filter_map(session_path))
                .collect(),
            // An index into `files`, which leaves out untitled documents, so
            // count only the named ones in front of the active tab. An
            // untitled active tab is not in the list: the named one before
            // it stands in, not the one after.
            active: {
                let before = state
                    .docs
                    .iter()
                    .take(state.docs.active_index())
                    .filter(|b| session_path(b).is_some())
                    .count();
                if session_path(state.docs.active()).is_some() {
                    before
                } else {
                    before.saturating_sub(1)
                }
            },
            sidebar: state.sidebar,
            recent: state.recent_projects.clone(),
        })
    }

    /// A successful Git snapshot is the authority: failed switches never
    /// change tabs, and switches made in a terminal follow the same path.
    pub(super) fn sync_branch_session(&self) {
        let (key, previous, initial, surface) = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some(root) = state.git.root().map(Path::to_path_buf) else {
                return;
            };
            let branch = state.git.branch();
            // Detached HEAD gets a separate set, never a named branch's.
            if branch.is_empty() {
                return;
            }
            let key = (root, branch);
            if state.branch_session.as_ref() == Some(&key) {
                return;
            }
            let previous = state.branch_session.replace(key.clone());
            let initial = std::mem::replace(&mut state.branch_restore_initial, false);
            (key, previous, initial, state.surface)
        };
        if let Some((root, branch)) = previous.as_ref()
            && let Some(session) = self.capture_session()
        {
            session.save_branch(root, branch);
        }
        // A file passed explicitly at launch wins over remembered tabs.
        if previous.is_none() && !initial {
            return;
        }
        let Some(session) = Session::load_branch(&key.0, &key.1) else {
            return;
        };
        // Preserve dirty, untitled, read-only review tabs and files outside
        // this checkout. Close through the normal path for history/LSP cleanup.
        loop {
            let next = self.state().and_then(|state| {
                let eligible = |b: &&Buffer| {
                    !b.is_dirty()
                        && !b.is_read_only()
                        && b.path.as_deref().is_some_and(|p| p.starts_with(&key.0))
                };
                if let Some(tab) = state.docs.iter().position(|b| eligible(&b)) {
                    return Some((state.focused_pane, tab));
                }
                state.panes.iter().enumerate().find_map(|(slot, pane)| {
                    let pane_index = if slot >= state.focused_pane {
                        slot + 1
                    } else {
                        slot
                    };
                    pane.docs
                        .iter()
                        .position(|b| eligible(&b))
                        .map(|tab| (pane_index, tab))
                })
            });
            let Some((pane, tab)) = next else { break };
            self.focus_pane(pane);
            self.close_tab(tab);
        }
        let active = session.files.get(session.active).cloned();
        for path in &session.files {
            if let Some(path) = path.to_str() {
                self.load_path(path);
            }
        }
        if let Some(path) = active.and_then(|p| p.to_str().map(str::to_owned)) {
            self.load_path(&path);
        }
        // Opening the files went to the editor: back to what was showing.
        self.set_surface(surface);
        self.sync_title();
        self.request_redraw();
    }

    /// Asks about every document with unsaved changes, one at a time, showing
    /// each as it is asked about. Returns whether the window may go.
    ///
    /// Closing the window and quitting take every tab with them, not only the
    /// one in front, so asking about the active document alone let the rest
    /// vanish without a word.
    pub(super) fn confirm_discard_all(&self) -> bool {
        if self.state().is_some_and(|state| !state.quit.needs_prompt()) {
            return true;
        }
        // Where the person was: the pane, and the document by identity,
        // since the loop moves between panes.
        let (original_pane, original_doc) = {
            let Some(state) = self.state() else {
                return false;
            };
            (state.focused_pane, state.docs.active().id())
        };
        // Documents answered with Don't Save. They stay open until every
        // question is answered: a Cancel later in the round calls the whole
        // quit off, and nothing may have gone by then.
        let mut dropped: Vec<u64> = Vec::new();
        loop {
            let asking = |b: &Buffer| b.is_dirty() && !dropped.contains(&b.id());
            // Whichever pane has a dirty document comes to the front first.
            let elsewhere = {
                let Some(state) = self.state() else {
                    return false;
                };
                (0..pane_count(&state)).find(|p| {
                    *p != state.focused_pane
                        && state.panes[p - usize::from(*p > state.focused_pane)]
                            .docs
                            .iter()
                            .any(asking)
                })
            };
            let next = {
                let Some(state) = self.state() else {
                    return false;
                };
                state.docs.iter().position(asking)
            };
            let index = match (next, elsewhere) {
                (Some(index), _) => index,
                (None, Some(pane)) => {
                    self.focus_pane(pane);
                    continue;
                }
                (None, None) => break,
            };

            // The alert names the active document and Save acts on it, so
            // bring the one in question to the front. It spins a nested run
            // loop, which is why nothing is borrowed across it.
            self.activate_tab(index);
            self.request_redraw();
            self.pump();

            match self.ask_about_active() {
                Discard::Cancel => {
                    if let Some(mut state) = self.state_mut() {
                        state.quit.cancel();
                    }
                    self.focus_pane(original_pane);
                    let at = {
                        let Some(state) = self.state() else {
                            return false;
                        };
                        state.docs.iter().position(|b| b.id() == original_doc)
                    };
                    if let Some(at) = at {
                        self.activate_tab(at);
                    }
                    self.request_redraw();
                    self.pump();
                    return false;
                }
                // Saved: no longer dirty, so the scan moves on by itself.
                Discard::Saved => {}
                // Not saved and not wanted: the scan skips it from here.
                Discard::Dropped => {
                    if let Some(state) = self.state() {
                        dropped.push(state.docs.active().id());
                    }
                }
            }
        }
        // Every question answered, so the window is going. The session
        // is taken before the dropped tabs close: it should list them.
        let session = self.capture_session();
        if let Some(mut state) = self.state_mut() {
            for id in dropped {
                for docs in all_docs_mut(&mut state) {
                    let at = docs.iter().position(|b| b.id() == id);
                    if let Some(index) = at {
                        docs.close(index);
                    }
                }
            }
            state.quit.confirm(session);
        }
        true
    }

    /// Asks about unsaved changes in the active document. Returns whether it
    /// is safe to proceed.
    ///
    /// This is the only thing standing between a stray Cmd-W and losing an
    /// afternoon's work, so it is a real modal, not a status-line note.
    pub(super) fn confirm_discard(&self) -> bool {
        !matches!(self.ask_about_active(), Discard::Cancel)
    }

    /// Save found the file changed (or gone) since it was opened.
    pub(super) fn ask_about_conflict(&self, missing: bool) -> Conflict {
        let name = self
            .state()
            .map(|state| state.docs.active().display_name())
            .unwrap_or_default();
        let mtm = MainThreadMarker::from(self);
        let answer = if missing {
            ask(
                mtm,
                &format!("\u{201c}{name}\u{201d} was deleted on disk."),
                "Saving will create the file again with the text in this tab.",
                &["Save Anyway", "Cancel"],
            )
        } else {
            ask(
                mtm,
                &format!("\u{201c}{name}\u{201d} has changed on disk since you opened it."),
                "Overwrite keeps the text in this tab. Reload takes the version on \
                 disk and drops your changes; Undo brings them back.",
                &["Overwrite", "Cancel", "Reload"],
            )
        };
        match answer {
            0 => Conflict::Overwrite,
            2 if !missing => Conflict::Reload,
            _ => Conflict::Cancel,
        }
    }

    /// File > Revert to Saved: back to what is on disk, asking first when
    /// that drops unsaved changes.
    pub(super) fn revert_to_saved(&self) {
        let (has_path, dirty) = {
            let Some(state) = self.state() else {
                return;
            };
            let active = state.docs.active();
            (active.path.is_some(), active.is_dirty())
        };
        if !has_path {
            return;
        }
        if dirty && !self.confirm_revert() {
            return;
        }
        let Some(result) = self
            .state_mut()
            .map(|mut state| state.docs.active_mut().reload())
        else {
            return;
        };
        self.after_reload(true);
        let Some(mut state) = self.state_mut() else {
            return;
        };
        state.message = Some((
            match result {
                Ok(()) => "reverted to the saved version".to_string(),
                Err(e) => format!("revert failed: {e}"),
            },
            Instant::now(),
        ));
        drop(state);
        self.sync_title();
    }

    pub(super) fn confirm_revert(&self) -> bool {
        let Some(name) = self.state().map(|state| state.docs.active().display_name()) else {
            return false;
        };
        ask(
            MainThreadMarker::from(self),
            &format!("Revert \u{201c}{name}\u{201d} to the saved version?"),
            "Your unsaved changes will be replaced by the file on disk. Undo brings them back.",
            &["Revert", "Cancel"],
        ) == 0
    }

    /// Looks at every open file and takes in what changed behind the editor.
    ///
    /// A clean tab follows the disk: this is what makes an edit by Claude
    /// Code, a `git checkout` or another editor show up instead of sitting
    /// stale until a save fails. A tab with unsaved changes is left alone
    /// and told, since choosing between two versions is the user's call,
    /// which Save then asks. A deleted file marks its tab unsaved: the text
    /// in the tab is now the only copy.
    pub(super) fn check_open_files(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let active_id = state.docs.active().id();
        let mut background = Vec::new();
        let mut reloaded = Vec::new();
        let mut conflicts = Vec::new();
        let mut missing = Vec::new();
        let mut lsp_dirty = Vec::new();
        let mut active_changed = false;
        for docs in all_docs_mut(&mut state) {
            for buffer in docs.iter_mut() {
                let Some(name) = buffer
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                else {
                    continue;
                };
                match buffer.disk_state() {
                    DiskState::Unchanged => {}
                    DiskState::Changed if buffer.is_dirty() => {
                        if !buffer.conflict_noticed {
                            buffer.conflict_noticed = true;
                            conflicts.push(name);
                        }
                    }
                    // A large file is read on a worker; its tab is replaced
                    // when the read is done (`poll_reloads`).
                    DiskState::Changed
                        if buffer.path.as_deref().is_some_and(|p| {
                            std::fs::metadata(p).is_ok_and(|m| m.len() > RELOAD_INLINE_BYTES)
                        }) =>
                    {
                        if let Some(path) = buffer.path.clone() {
                            background.push((buffer.id(), path));
                        }
                    }
                    DiskState::Changed => match buffer.reload() {
                        Ok(()) => {
                            buffer.conflict_noticed = false;
                            reloaded.push(name);
                            lsp_dirty.push(buffer.id());
                            active_changed |= buffer.id() == active_id;
                        }
                        Err(_) => {
                            // Unreadable right now, mid-write most likely.
                            // The next batch or save tries again.
                        }
                    },
                    DiskState::Missing => {
                        if !buffer.is_dirty() || !buffer.conflict_noticed {
                            buffer.note_missing_on_disk();
                            buffer.conflict_noticed = true;
                            missing.push(name);
                        }
                    }
                }
            }
        }
        for id in lsp_dirty {
            state.lsp.dirty.insert(id, Instant::now());
            state.gutter.dirty.insert(id, Instant::now());
        }
        for (id, path) in background {
            if !state.reloads.pending.insert(id) {
                continue;
            }
            let tx = state.reloads.channel.0.clone();
            std::thread::spawn(move || {
                let _ = tx.send((id, Buffer::read_disk(&path)));
            });
        }
        // One file's: its name starts it, shown as it is spelled.
        let named = |text: String| Some(Said::worded(text).spelled());
        let message = match (reloaded.len(), conflicts.len(), missing.len()) {
            (0, 0, 0) => None,
            (1, 0, 0) => named(format!("{} changed on disk, reloaded", reloaded[0])),
            (n, 0, 0) => Some(Said::worded(format!("{n} files changed on disk, reloaded"))),
            (_, 1, 0) => named(format!(
                "{} changed on disk; you have unsaved changes, Save will ask",
                conflicts[0]
            )),
            (_, 0, 1) => named(format!("{} was deleted on disk", missing[0])),
            _ => Some(Said::worded("files changed on disk; see each tab")),
        };
        if let Some(message) = message {
            state.tell(message);
        }
        drop(state);
        if active_changed {
            self.after_reload(false);
        }
        self.sync_title();
        self.resume_display_link();
        self.request_redraw();
    }

    /// Takes the large files read for a reload by `check_open_files`, into
    /// tabs that are still clean and whose file has not changed again.
    pub(super) fn poll_reloads(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let mut names = Vec::new();
        let mut active_changed = false;
        let active_id = state.docs.active().id();
        while let Ok((id, read)) = state.reloads.channel.1.try_recv() {
            state.reloads.pending.remove(&id);
            let Ok(read) = read else { continue };
            let mut all = all_docs_mut(&mut state);
            let Some(buffer) = all
                .iter_mut()
                .flat_map(|d| d.iter_mut())
                .find(|b| b.id() == id)
            else {
                continue;
            };
            let current = buffer
                .path
                .as_deref()
                .and_then(|p| crate::text::buffer::DiskStamp::of(p).ok());
            if buffer.is_dirty() || current != read.stamp() {
                continue;
            }
            buffer.apply_disk(read);
            if let Some(name) = buffer.path.as_ref().and_then(|p| p.file_name()) {
                names.push(name.to_string_lossy().into_owned());
            }
            active_changed |= id == active_id;
            drop(all);
            state.lsp.dirty.insert(id, Instant::now());
            state.gutter.dirty.insert(id, Instant::now());
        }
        if names.is_empty() {
            return;
        }
        state.tell(match names.as_slice() {
            [one] => Said::worded(format!("{one} changed on disk, reloaded")).spelled(),
            many => Said::worded(format!("{} files changed on disk, reloaded", many.len())),
        });
        drop(state);
        if active_changed {
            self.after_reload(false);
        }
        self.sync_title();
        self.request_redraw();
    }

    /// The active document's text was replaced from disk: everything keyed
    /// on it starts over. `announce` is for the explicit reloads, which
    /// also drop the completion popup and any live search.
    pub(super) fn after_reload(&self, announce: bool) {
        self.reparse();
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let active = state.docs.active();
            let id = active.id();
            if active.path.is_some() {
                state.lsp.dirty.insert(id, Instant::now());
                state.gutter.dirty.insert(id, Instant::now());
            }
            state.completion = None;
            if announce {}
        }
        self.request_redraw();
    }

    pub(super) fn ask_about_active(&self) -> Discard {
        let (dirty, name) = {
            let Some(state) = self.state() else {
                return Discard::Cancel;
            };
            (
                state.docs.active().is_dirty(),
                state.docs.active().display_name(),
            )
        };
        if !dirty {
            return Discard::Saved;
        }

        let answer = if self.ivars().testing {
            // A test instance cannot answer a modal: it takes the answers
            // from the environment, in order, and cancels without one.
            let asked = SCRIPTED_ANSWERS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            scripted_answer(
                &std::env::var("CRC_DISCARD_ANSWER").unwrap_or_default(),
                asked,
            )
        } else {
            // Save first: the first button is the default.
            ask(
                MainThreadMarker::from(self),
                &format!("Do you want to save the changes to \u{201c}{name}\u{201d}?"),
                "Your changes will be lost if you don't save them.",
                &["Save", "Cancel", "Don't Save"],
            )
        };
        match answer {
            // A save that was cancelled from its panel, or failed, is a
            // cancel: the work is still only in memory.
            0 if self.save(false) => Discard::Saved,
            2 => {
                // The changes are gone from the editor, not from history.
                self.history_closed_unsaved();
                Discard::Dropped
            }
            _ => Discard::Cancel,
        }
    }

    /// Where a save goes: `Some(None)` to the document's own file,
    /// `Some(Some(path))` where the save panel said, `None` when it was
    /// cancelled. The panel shows for Save As and for an untitled document.
    pub(super) fn choose_save_path(&self, force_panel: bool) -> Option<Option<std::path::PathBuf>> {
        let untitled = self.state()?.docs.active().path.is_none();
        if force_panel || untitled {
            let mtm = MainThreadMarker::from(self);
            let Some(panel) = save_panel(mtm) else {
                // No panel is a cancel: the text stays in memory.
                if let Some(mut state) = self.state_mut() {
                    state.message = Some((NO_PANEL.into(), Instant::now()));
                }
                self.request_redraw();
                return None;
            };
            let suggested = {
                let state = self.state()?;
                state
                    .docs
                    .active()
                    .path
                    .as_ref()
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "Untitled.txt".to_string())
            };
            panel.setNameFieldStringValue(&NSString::from_str(&suggested));
            if crate::platform::jank::modal(|| panel.runModal()) != MODAL_RESPONSE_OK {
                return None;
            }
            let path = panel.URL()?.path()?;
            Some(Some(std::path::PathBuf::from(path.to_string())))
        } else {
            Some(None)
        }
    }

    /// What follows a save: settings and ignore rules re-read when the file
    /// was one of those, the servers told, and format or organize on save.
    pub(super) fn after_saved(&self, saved_path: Option<std::path::PathBuf>, ok: bool) {
        // By name or once resolved: a save reports the real path, and a
        // home under /var is really /private/var.
        let is = |target: Option<std::path::PathBuf>| {
            saved_path
                .as_deref()
                .zip(target.as_deref())
                .is_some_and(|(a, b)| same_file(a, b))
        };
        if is(crate::platform::settings::Settings::path()) {
            self.apply_settings_file();
        }
        if is(crate::mcp_client::config::path()) {
            self.mcp_config_saved();
        }
        // The watcher ignores this process's own writes, so a .gitignore
        // saved here would otherwise leave the Explorer showing the old rules.
        if saved_path.as_deref().is_some_and(changes_ignore_rules) {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if let Some(root) = state.tree.root().map(Path::to_path_buf) {
                state.watch.ignored_rx = Some(spawn_ignored(root));
            }
        }
        if ok {
            self.resume_display_link();
        }
        if let Some(path) = saved_path {
            self.lsp_flush_changes();
            self.lsp_sync_open();
            let Some(mut state) = self.state_mut() else {
                return;
            };
            for server in state.lsp.servers.values_mut() {
                server.did_save(&path);
            }
            // Saved first, formatted after: a server that never answers
            // cannot hold a save hostage. The formatted text is saved again.
            let format = state.format_on_save && !state.saving_formatted;
            let organize = state.organize_on_save && !state.saving_formatted;
            drop(state);
            // Organize first; it goes on to format once its edits are in.
            if !(organize && self.organize_imports(true)) && format {
                self.format_document(true);
            }
        }
    }

    /// Saves, falling back to a Save As panel when there is no path yet.
    /// Returns whether the file actually reached disk.
    pub(super) fn save(&self, force_panel: bool) -> bool {
        if let Some(mut state) = self.state_mut()
            && state.docs.active().is_frozen()
        {
            state.message = Some(("a version from history is not saved".into(), Instant::now()));
            return false;
        }
        let Some(chosen) = self.choose_save_path(force_panel) else {
            return false;
        };

        let Some(mut state) = self.state_mut() else {
            return false;
        };
        let mut result = state.docs.active_mut().save(chosen.as_deref());
        // Save As onto the tab's own file is a plain save, conflicts and all.
        let own_file = match (&chosen, &state.docs.active().path) {
            (None, _) => true,
            (Some(chosen), Some(current)) => same_file(chosen, current),
            (Some(_), None) => false,
        };
        if let Err(e) = &result
            && matches!(
                e.kind(),
                std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::NotFound
            )
            && own_file
        {
            // Someone else changed or removed the file. The alert spins a
            // nested run loop, so the borrow goes first.
            let missing = e.kind() == std::io::ErrorKind::NotFound;
            drop(state);
            match self.ask_about_conflict(missing) {
                Conflict::Overwrite => {
                    let Some(again) = self.state_mut() else {
                        return false;
                    };
                    state = again;
                    result = state.docs.active_mut().save_overwriting(chosen.as_deref());
                }
                Conflict::Reload => {
                    let Some(again) = self.state_mut() else {
                        return false;
                    };
                    state = again;
                    result = state.docs.active_mut().reload();
                    drop(state);
                    self.after_reload(true);
                    let Some(mut state) = self.state_mut() else {
                        return false;
                    };
                    state.message = Some((
                        match &result {
                            Ok(()) => "reloaded from disk".to_string(),
                            Err(e) => format!("reload failed: {e}"),
                        },
                        Instant::now(),
                    ));
                    drop(state);
                    self.sync_title();
                    return false;
                }
                Conflict::Cancel => {
                    let Some(again) = self.state_mut() else {
                        return false;
                    };
                    state = again;
                    state.message = Some(("not saved".to_string(), Instant::now()));
                    return false;
                }
            }
        }
        let ok = result.is_ok();
        match result {
            Ok(()) => {
                let path = state.docs.active().path.clone();
                let said = match path {
                    Some(p) => Said::new(
                        layout::Feedback::Success,
                        format!("saved {}", state.name_for(&p)),
                    )
                    .detail(shown_path(&p)),
                    None => Said::new(layout::Feedback::Success, "saved"),
                };
                state.tell(said);
            }
            Err(e) => state.say(layout::Feedback::Failure, format!("save failed: {e}")),
        }
        if ok {
            note_files_written(&mut state);
        }
        let saved_path = ok.then(|| state.docs.active().path.clone()).flatten();
        drop(state);
        self.after_saved(saved_path, ok);
        self.sync_title();
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::{QuitGate, scripted_answer};
    use crate::platform::session::Session;

    /// Regression: the flag that skips the questions was set at confirm
    /// and never cleared, so a quit called off after it (a restart that
    /// failed) left the next Cmd-Q quitting with no prompt at all.
    #[test]
    fn a_cancelled_quit_asks_again() {
        let mut gate = QuitGate::default();
        assert!(gate.needs_prompt());
        gate.confirm(Some(Session::default()));
        assert!(!gate.needs_prompt());
        gate.cancel();
        assert!(gate.needs_prompt());
        assert!(
            gate.take_session().is_none(),
            "the stale session is forgotten"
        );
        gate.confirm(Some(Session::default()));
        assert!(gate.take_session().is_some());
        assert!(gate.take_session().is_none(), "written once");
    }

    #[test]
    fn scripted_answers_are_taken_in_order_and_the_last_repeats() {
        assert_eq!(scripted_answer("dont-save,cancel", 0), 2);
        assert_eq!(scripted_answer("dont-save,cancel", 1), 1);
        assert_eq!(scripted_answer("dont-save,cancel", 2), 1);
        assert_eq!(scripted_answer("save", 5), 0);
        assert_eq!(scripted_answer("dont-save", 3), 2);
        assert_eq!(scripted_answer("", 0), 1);
        assert_eq!(scripted_answer("dont-save, save", 1), 0);
    }
}
