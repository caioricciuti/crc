//! The palette and go to line: opening it for a mode, its keys, clicks and
//! wheel, and running what was picked.

use super::*;

/// Keep the persisted choice separate from the preview. Rendering a frame
/// never writes config.toml or changes the appearance of the native window.
#[derive(Clone, Copy)]
pub(super) struct ThemePicker {
    saved: ThemeChoice,
    pub(super) system_dark: bool,
}

impl ThemePicker {
    pub(super) fn choices(self, query: &str) -> impl Iterator<Item = ThemeChoice> {
        let filter = query.trim().to_lowercase();
        ThemeChoice::ALL.into_iter().filter(move |choice| {
            filter.is_empty()
                || choice.name().contains(&filter)
                || choice.label().to_lowercase().contains(&filter)
                || Self::detail(*choice).to_lowercase().contains(&filter)
        })
    }

    fn detail(choice: ThemeChoice) -> &'static str {
        match choice {
            ThemeChoice::System => "Follow macOS",
            ThemeChoice::Dracula => "Dark · violet and pink",
            ThemeChoice::TokyoNight => "Dark · midnight and blue",
            ThemeChoice::Dark => "Ink and iris",
            ThemeChoice::Forest => "Dark · pine and mint",
            ThemeChoice::Ember => "Dark · charcoal and apricot",
            ThemeChoice::Light => "Paper and indigo",
            ThemeChoice::Sand => "Light · linen and clay",
            ThemeChoice::Glacier => "Light · ice and ocean blue",
        }
    }

    pub(super) fn rows(self, query: &str) -> Vec<(layout::PaletteRow, Pick)> {
        self.choices(query)
            .map(|choice| {
                (
                    layout::PaletteRow {
                        title: choice.label().into(),
                        detail: if choice == ThemeChoice::System {
                            if self.system_dark {
                                "Following macOS · Dark"
                            } else {
                                "Following macOS · Light"
                            }
                        } else {
                            Self::detail(choice)
                        }
                        .into(),
                        shortcut: if choice == self.saved {
                            "✓ Current".into()
                        } else {
                            String::new()
                        },
                        icon: None,
                    },
                    Pick::Theme(choice),
                )
            })
            .collect()
    }
}

impl EditorView {
    /// Opens the go-to-line field.
    pub(super) fn open_goto(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        close_fields(&mut state);
        state.goto = Some(Buffer::new());
        drop(state);
        self.request_redraw();
        self.pump();
    }

    /// Keys while the go-to-line field is open.
    pub(super) fn handle_goto_key(&self, event: &NSEvent) -> bool {
        const ESCAPE: u16 = 53;
        if event
            .modifierFlags()
            .contains(NSEventModifierFlags::Command)
        {
            return false;
        }
        let code = match event.keyCode() {
            key::KEYPAD_ENTER => key::RETURN,
            code => code,
        };

        match code {
            ESCAPE => {
                if let Some(mut state) = self.state_mut() {
                    state.goto = None;
                }
            }
            key::RETURN => {
                let target = {
                    let Some(state) = self.state() else {
                        return false;
                    };
                    state
                        .goto
                        .as_ref()
                        .and_then(|b| b.rope.to_string().trim().parse::<usize>().ok())
                };
                {
                    let Some(mut state) = self.state_mut() else {
                        return false;
                    };
                    state.goto = None;
                    if let Some(line) = target {
                        // People count lines from one; the buffer counts from
                        // zero.
                        state.docs.active_mut().goto_line(line.saturating_sub(1));
                    }
                }
                let (rows, cols) = self.grid();
                self.ivars()
                    .state
                    .borrow_mut()
                    .docs
                    .active_mut()
                    .scroll_to_cursor(rows, cols);
            }
            key::DELETE | key::FORWARD_DELETE | key::LEFT | key::RIGHT | key::HOME | key::END => {
                let Some(mut state) = self.state_mut() else {
                    return false;
                };
                if let Some(b) = &mut state.goto {
                    field_key(b, code, event.modifierFlags());
                }
            }
            // Text, through the input system like everywhere else.
            // `commit_text` keeps only the digits for this field.
            _ => return self.interpret(event),
        }
        self.request_redraw();
        self.pump();
        true
    }

    /// Opens the Cmd-P palette. The project index arrives from its worker.
    pub(super) fn open_palette(&self) {
        self.open_palette_with("");
    }

    /// Opens the palette with `prefix` typed: `@` for the document's
    /// symbols, `#` for the project's.
    pub(super) fn open_palette_with(&self, prefix: &str) {
        self.show_palette(prefix, None);
    }

    pub(super) fn open_theme_picker(&self) {
        let Some(saved) = self.state().map(|state| state.theme_choice) else {
            return;
        };
        self.show_palette(
            "",
            Some(ThemePicker {
                saved,
                system_dark: self.system_is_dark(),
            }),
        );
    }

    fn show_palette(&self, prefix: &str, picker: Option<ThemePicker>) {
        if let Some(mut state) = self.state_mut() {
            close_fields(&mut state);
        }
        // Before the field takes the keyboard: validation asks the editor
        // which commands apply, and a focused field changes the answer.
        let commands = commands::from_menu(MainThreadMarker::from(self), |item| {
            let Some(action) = item.action() else {
                return false;
            };
            let handles: bool = unsafe { msg_send![self, respondsToSelector: action] };
            // Hide, Quit and Minimize belong to the app and the window.
            !handles || unsafe { msg_send![self, validateMenuItem: item] }
        });
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            state.commands = commands;
            let document = {
                let buffer = state.docs.active();
                buffer
                    .extension()
                    .and_then(|e| Language::from_extension(&e))
                    .map(|language| (language, buffer.rope.clone()))
            };
            let root = state.tree.root().map(Path::to_path_buf);
            state.symbols.reset(document, root);
            state.branch_list = None;
            state.repo_list = None;
            state.deleted_list = None;
            state.lsp.action_list = None;
            state.mcp_url_prompt = false;
            state.task_prompt = false;
            state.commit_prompt = None;
            let mut query = Buffer::new();
            if !prefix.is_empty() {
                query.insert(prefix);
            }
            state.theme_picker = picker;
            let selected = picker
                .and_then(|p| p.choices("").position(|c| c == p.saved))
                .unwrap_or(0);
            state.palette = Some((query, selected));
            state.palette_scroll = if picker.is_some() {
                let count = ThemeChoice::ALL.len();
                let visible =
                    layout::palette_visible_rows(layout::palette_rect(state.viewport, count));
                layout::palette_follow(0, selected, count, visible)
            } else {
                0
            };
        }
        self.request_redraw();
        self.pump();
    }

    /// Option-Cmd-F: the palette finding text in every terminal's output,
    /// as Find in the terminal does, with each match's session.
    pub(super) fn open_terminal_search(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            close_fields(&mut state);
            state.branch_list = None;
            state.repo_list = None;
            state.deleted_list = None;
            state.lsp.action_list = None;
            state.mcp_url_prompt = false;
            state.task_prompt = false;
            state.commit_prompt = None;
            state.palette = Some((Buffer::new(), 0));
            state.palette_scroll = 0;
            state.term_search = Some(Default::default());
        }
        self.request_redraw();
        self.pump();
    }

    /// After a change: a new query in Find in Terminals is searched once
    /// typing pauses, and the display link runs until it is.
    pub(super) fn sync_terminal_search(&self) {
        let changed = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let State {
                palette,
                term_search,
                ..
            } = &mut *state;
            let (Some((query, _)), Some(search)) = (palette.as_ref(), term_search.as_mut()) else {
                return;
            };
            search.note(&query.rope.to_string())
        };
        if changed {
            self.resume_display_link();
        }
    }

    /// Starts Find in Terminals' search once typing has paused, and takes
    /// its answer when the worker has it.
    pub(super) fn poll_terminal_search(&self) {
        self.sync_terminal_search();
        let sessions = self.state().and_then(|state| {
            let search = state.term_search.as_ref()?;
            if !search.due(Instant::now()) {
                return None;
            }
            // With the find bar's options, so its matches are these.
            let options = state
                .find
                .as_ref()
                .map(|bar| bar.options)
                .unwrap_or_default();
            let sessions = if search.typed().is_empty() {
                Vec::new()
            } else {
                searched_sessions(&state)
            };
            Some((sessions, options))
        });
        let arrived = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let State {
                term_search,
                palette,
                palette_scroll,
                ..
            } = &mut *state;
            let Some(search) = term_search.as_mut() else {
                return;
            };
            let started = sessions.is_some();
            if let Some((sessions, options)) = sessions {
                search.start(sessions, options);
            }
            // A new list: its first row is the one chosen.
            let arrived = search.poll() || started;
            if arrived && let Some((_, selected)) = palette {
                *selected = 0;
                *palette_scroll = 0;
            }
            arrived
        };
        if arrived {
            self.request_redraw();
        }
    }

    pub(super) fn palette_click(&self, x: f32, y: f32) {
        let chosen = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let rows = open_palette_rows(&state);
            let count = rows.len();
            let rect = layout::palette_rect(state.viewport, count);
            if !rect.contains(x, y) || layout::palette_escape(rect).contains(x, y) {
                drop(state);
                self.close_palette();
                return;
            }
            if y < rect.y + 52.0 {
                let State {
                    palette, renderer, ..
                } = &mut *state;
                if let Some((query, _)) = palette {
                    place_field_caret(
                        &mut renderer.atlas,
                        query,
                        x - rect.x - layout::PALETTE_INPUT_PAD,
                    );
                }
                drop(state);
                self.request_redraw();
                self.pump();
                return;
            }
            let Some(row) = layout::palette_row_at(rect, x, y) else {
                return;
            };
            let first = state.palette_scroll.min(layout::palette_max_scroll(
                count,
                layout::palette_visible_rows(rect),
            ));
            rows.into_iter().nth(first + row).map(|(_, pick)| pick)
        };
        if let Some(pick) = chosen {
            self.close_palette();
            self.run_pick(pick);
        }
    }

    /// Does what a palette row offers, clicked or chosen with Return.
    pub(super) fn run_pick(&self, pick: Pick) {
        match pick {
            Pick::Action(server, action) => self.run_code_action(server, action),
            Pick::Branch(name) => self.switch_branch(name, false),
            Pick::NewBranch(name) => self.switch_branch(name, true),
            Pick::DeleteBranch(name, unmerged) => self.delete_branch(name, unmerged),
            Pick::RenameBranch(name) => self.open_branch_picker(BranchIntent::RenameTo(name)),
            Pick::RenameBranchTo(old, new) => self.rename_branch(old, new),
            Pick::McpUrl(url) => self.add_mcp_url(url),
            Pick::NewTask(name) => self.create_task(name),
            Pick::NewWorkspace(name) => self.create_workspace(name),
            Pick::NewWorkspaceChosen(name) => self.create_workspace_chosen(name),
            Pick::NewWorkspaceFolderless(name) => self.create_folderless_workspace(name),
            Pick::NewRemoteWorkspace(host, path) => self.create_remote_workspace(host, path),
            Pick::CommitAll(message) => self.agent_commit_all(message),
            Pick::Repo(path) => self.select_repo(&path),
            Pick::Recover(path) => self.recover_file(path),
            Pick::Symbol(path, line) => {
                self.leave_flows();
                self.go_to_symbol(path, line);
            }
            Pick::Command(at) => self.run_command(at),
            Pick::Theme(choice) => self.settings_action(
                crate::platform::settings_page::Action::Choose("theme", choice.name()),
            ),
            // By id, not place: a session may have closed, or the list
            // moved, since the row was drawn.
            Pick::Session(id) => {
                let tab = self
                    .state()
                    .and_then(|state| state.terminal.tabs.iter().position(|t| t.id() == id));
                if let Some(tab) = tab {
                    self.show_session(tab);
                }
            }
            Pick::Workspace(id) => {
                let index = self.state().and_then(|state| state.agents.by_id(&id));
                if let Some(index) = index {
                    self.select_task(index);
                }
            }
            // Its session, if it is still open, with the find bar on it.
            Pick::TerminalHit { term, start, query } => {
                let tab = self.state().and_then(|state| {
                    state
                        .terminal
                        .tabs
                        .iter()
                        .position(|t| Arc::as_ptr(&t.session.term) as usize == term)
                });
                if let Some(tab) = tab {
                    self.show_session(tab);
                    self.open_terminal_find_at(&query, start);
                }
            }
            Pick::File(path) => {
                self.load_path(&path.to_string_lossy());
                // The title follows after the frame that shows the file:
                // setTitle can take several ms (PERF-001).
                if let Some(mut state) = self.state_mut() {
                    state.title_sync_pending = true;
                }
                self.reparse();
                if let Some(mut state) = self.state_mut() {
                    state.tree.reveal(&path);
                }
                self.request_redraw();
                self.pump();
            }
        }
    }

    /// Sends a command's action as its menu item would: to the editor when
    /// it handles it, otherwise down the responder chain to the window and
    /// the app. The editor first, because it is where the palette lives
    /// whether or not its window is key.
    pub(super) fn run_command(&self, action: Sel) {
        let handles: bool = unsafe { msg_send![self, respondsToSelector: action] };
        if handles {
            // It returns the action's result as an object, void or not.
            let _: *mut AnyObject =
                unsafe { msg_send![self, performSelector: action, withObject: None::<&AnyObject>] };
        } else {
            let app = NSApplication::sharedApplication(MainThreadMarker::from(self));
            // SAFETY: the action is a menu item's, taking one sender argument
            // as every action does; a nil target is the responder chain.
            unsafe { app.sendAction_to_from(action, None, None) };
        }
    }

    /// Wheel and trackpad scrolling of the palette's list, a row at a time,
    /// keeping the part of a trackpad delta that has not made a row yet.
    pub(super) fn palette_wheel(&self, event: &NSEvent) {
        self.palette_wheel_by(event.scrollingDeltaY(), event.hasPreciseScrollingDeltas());
    }

    pub(super) fn palette_wheel_by(&self, dy: f64, precise: bool) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        if state.palette.is_none() {
            return;
        }
        let count = state.palette_count;
        let visible = layout::palette_visible_rows(layout::palette_rect(state.viewport, count));
        state.palette_scroll_carry -= if precise {
            dy / (layout::PALETTE_ROW as f64 * 0.5)
        } else {
            dy
        };
        let rows = state.palette_scroll_carry.trunc() as isize;
        state.palette_scroll_carry -= rows as f64;
        let max = layout::palette_max_scroll(count, visible);
        let scroll = layout::scroll_clamped(state.palette_scroll.min(max), rows, count, visible);
        if scroll != state.palette_scroll {
            state.palette_scroll = scroll;
            drop(state);
            self.request_redraw();
            self.pump();
        }
    }

    pub(super) fn close_palette(&self) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            state.palette = None;
            state.theme_picker = None;
            state.term_search = None;
            state.branch_list = None;
            state.repo_list = None;
            state.deleted_list = None;
            state.lsp.action_list = None;
            state.mcp_url_prompt = false;
            state.task_prompt = false;
            state.commit_prompt = None;
        }
        self.request_redraw();
        self.pump();
    }

    /// Keys while the palette is open. Returns whether it consumed them.
    pub(super) fn handle_palette_key(&self, event: &NSEvent) -> bool {
        const ESCAPE: u16 = 53;
        let flags = event.modifierFlags();
        let code = match event.keyCode() {
            key::KEYPAD_ENTER => key::RETURN,
            code => code,
        };
        if flags.contains(NSEventModifierFlags::Command) {
            // Cmd-Delete clears the field to the left of the caret. It has no
            // menu item, so returning false here left it doing nothing at all;
            // everything else with Command still belongs to the menus.
            if code == key::DELETE {
                let Some(mut state) = self.state_mut() else {
                    return false;
                };
                if let Some((query, selected)) = &mut state.palette {
                    if query.selection().is_none() {
                        query.move_line_start(Motion::Extend);
                    }
                    query.backspace();
                    *selected = 0;
                    state.palette_scroll = 0;
                    drop(state);
                    self.request_redraw();
                    self.pump();
                    return true;
                }
            }
            return false;
        }

        match code {
            ESCAPE => {
                self.close_palette();
                return true;
            }
            key::RETURN => {
                let chosen = {
                    let Some(state) = self.state() else {
                        return false;
                    };
                    let Some(selected) = state.palette.as_ref().map(|(_, s)| *s) else {
                        return false;
                    };
                    open_palette_rows(&state)
                        .into_iter()
                        .nth(selected)
                        .map(|(_, pick)| pick)
                };
                self.close_palette();
                if let Some(pick) = chosen {
                    self.run_pick(pick);
                }
                return true;
            }
            key::UP | key::DOWN => {
                let Some(mut state) = self.state_mut() else {
                    return false;
                };
                let count = open_palette_rows(&state).len();
                let visible =
                    layout::palette_visible_rows(layout::palette_rect(state.viewport, count));
                if let Some((_, selected)) = &mut state.palette {
                    if code == key::DOWN {
                        *selected = (*selected + 1).min(count.saturating_sub(1));
                    } else {
                        *selected = selected.saturating_sub(1);
                    }
                    let selected = *selected;
                    state.palette_scroll =
                        layout::palette_follow(state.palette_scroll, selected, count, visible);
                }
                drop(state);
                self.request_redraw();
                self.pump();
                return true;
            }
            _ => {}
        }

        {
            let mut as_text = false;
            let Some(mut state) = self.state_mut() else {
                return false;
            };
            let Some((query, selected)) = &mut state.palette else {
                return false;
            };
            // The field used to ignore modifiers on every key, so Option-
            // Delete removed one character instead of a word and Cmd-Delete
            // did the same. A query field is a text field; the standard
            // editing combinations have to reach it.
            let option = flags.contains(NSEventModifierFlags::Option);
            match code {
                key::DELETE if flags.contains(NSEventModifierFlags::Control) && !option => {
                    if query.selection().is_none() {
                        query.select_all();
                    }
                    query.backspace();
                }
                key::TAB => return true,
                _ => as_text = !field_key(query, code, flags),
            }
            if as_text {
                drop(state);
                return self.interpret(event);
            }
            // Any change to the query invalidates which row was selected.
            *selected = 0;
        }
        self.request_redraw();
        self.pump();
        true
    }
}

/// Every session's text for Find in Terminals, in tab order, with where
/// it is: its workspace when it has one, and its title. A session whose
/// terminal is locked (its output being parsed) is waited for: its reader
/// holds the lock for one slice of output at a time, so the wait is short,
/// and the busy session is the one most likely to hold what is looked for.
fn searched_sessions(state: &State) -> Vec<crate::platform::terminal::Searched> {
    let tasks = &state.agents.tasks;
    state
        .terminal
        .tabs
        .iter()
        .map(|tab| {
            let hay = session_haystack(&tab.session.term);
            let title = tab.name();
            let place = match crate::platform::agents::task_of(tasks, tab) {
                Some(task) => format!("{} / {title}", tasks[task].name()),
                None => title,
            };
            crate::platform::terminal::Searched {
                term: Arc::as_ptr(&tab.session.term) as usize,
                place,
                hay,
            }
        })
        .collect()
}

/// A session's text for Find in Terminals: its lines copied out under the
/// terminal's lock, which is taken however busy the session is, and made
/// into text once it is let go.
fn session_haystack(term: &std::sync::Mutex<crate::term::Term>) -> crate::term::Haystack {
    let lines = term.lock().unwrap_or_else(|e| e.into_inner()).find_lines();
    lines.haystack()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn filtered_theme_rows_keep_the_saved_mark_and_the_preview_in_sync() {
        let picker = ThemePicker {
            saved: ThemeChoice::Ember,
            system_dark: false,
        };
        for query in ["", " Dark ", "light", "EMB", "macOS", "no such theme"] {
            let rows = picker.rows(query);
            assert_eq!(rows.len(), picker.choices(query).count());
            for ((row, pick), choice) in rows.iter().zip(picker.choices(query)) {
                assert!(matches!(pick, Pick::Theme(value) if *value == choice));
                assert_eq!(!row.shortcut.is_empty(), choice == picker.saved);
            }
        }
        assert_eq!(picker.rows("dark").len(), 5);
        assert_eq!(picker.rows("light").len(), 3);
        assert_eq!(picker.rows("tokyo night")[0].0.title, "Tokyo Night");
        assert_eq!(picker.rows("dracula")[0].0.title, "Dracula");
        assert_eq!(picker.rows("system")[0].0.detail, "Following macOS · Light");
        assert_eq!(picker.rows("EMB")[0].0.title, "Ember");
        assert!(picker.rows("no such theme").is_empty());
    }

    #[test]
    fn find_in_terminals_waits_for_a_busy_session() {
        let term = Arc::new(std::sync::Mutex::new(crate::term::Term::new(20, 5)));
        term.lock().unwrap().advance(b"a needle here");
        // Its reader, mid-slice: the lock is held for a moment.
        let busy = term.clone();
        let (locked, is_locked) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let guard = busy.lock().unwrap();
            locked.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            drop(guard);
        });
        is_locked.recv().unwrap();
        let started = Instant::now();
        let hay = session_haystack(&term);
        assert!(
            started.elapsed() >= Duration::from_millis(40),
            "waited for it"
        );
        assert!(hay.text.contains("a needle here"), "{:?}", hay.text);
    }
}
