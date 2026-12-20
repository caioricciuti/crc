//! The window, the event loop, and the bridge from AppKit into the editor.
//!
//! Frames are drawn on demand, not on a timer. A keystroke lays out and
//! presents immediately in the same call stack as the event, which is both
//! the lowest-latency way to do it and the easiest to measure honestly.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ProtocolObject, Sel};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSCursor, NSDragOperation, NSDraggingContext,
    NSDraggingDestination, NSDraggingInfo, NSDraggingSource, NSEvent, NSEventModifierFlags,
    NSEventType, NSMenu, NSMenuDelegate, NSMenuItem, NSOpenPanel, NSPasteboardTypeFileURL,
    NSPasteboardTypePNG, NSPasteboardTypeTIFF, NSRequestUserAttentionType, NSSavePanel, NSScreen,
    NSTextInputClient, NSTrackingArea, NSTrackingAreaOptions, NSView, NSWindow,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask, NSWindowTitleVisibility,
};
use objc2_foundation::{
    NSArray, NSAttributedString, NSAttributedStringKey, NSFileManager, NSNotFound, NSNotification,
    NSObject, NSObjectProtocol, NSPoint, NSRange, NSRangePointer, NSRect, NSRunLoop,
    NSRunLoopCommonModes, NSSize, NSString, NSUInteger, NSURL,
};
use objc2_metal::MTLCreateSystemDefaultDevice;
use objc2_quartz_core::{CADisplayLink, CALayer, CAMetalLayer};

use crate::platform::clipboard;
use crate::platform::commands::{self, Command};
use crate::platform::latency::Latency;
use crate::platform::recovery;
use crate::platform::search::{self, Options as SearchOptions, ProjectHit};
use crate::platform::selftest::{self, Step};
use crate::platform::session::Session;
use crate::platform::settings::ThemeChoice;
use crate::platform::switcher;
use crate::platform::symbols;
use crate::project::finder::Finder;
use crate::project::tree::{Entry as TreeEntry, Tree};
use crate::render::font::Atlas;
use crate::render::layout::{self, Button, Chrome, Frame, Hit, Theme, Tone, Viewport};
use crate::render::metal::{DRAWABLE_FORMAT, FrameTiming, GlyphInstance, Renderer};
use crate::syntax::{Language, Span, SyntaxStore};
use crate::text::buffer::{Buffer, DiskState, Motion};
use crate::text::documents::Documents;

mod agents;
mod appearance;
mod changes;
mod claude;
mod completion;
mod conflicts;
mod dropped;
mod explorer;
mod files;
mod find;
mod flows;
mod git_menu;
mod home;
mod http;
mod input;
mod inspector;
mod issues;
mod local_history;
mod lsp;
mod lsp_features;
mod mcp;
mod menubar;
mod notify;
mod palette;
mod phone;
mod preview;
mod project;
mod query;
mod render;
mod review;
mod scrub;
mod search_view;
mod selftest_play;
mod sidebar;
mod state;
mod table;
mod tabs;
mod terminal;
mod tree_drag;
pub use crate::render::layout::Surface;
use mcp::{mcp_details, mcp_url_rows};
use preview::{preview_displaced, say_not_markdown};
use state::{
    Blame, Gutter, Heat, Lsp, MessageAction, ProjectSearch, Reloads, Said, Watch, message_lasts_of,
    shown_note,
};
use table::{active_table, sync_tables, table_grid};
use tree_drag::TreeDrag;

struct ProjectIndexResult {
    root: std::path::PathBuf,
    tree: Tree,
    finder: Finder,
    tree_version: u64,
    /// Why the root could not be read, when it could not: the sidebar and
    /// the finder are empty then, and the status line says so.
    error: Option<String>,
}

fn spawn_project_index(root: std::path::PathBuf) -> mpsc::Receiver<ProjectIndexResult> {
    spawn_project_scan(move || {
        let mut tree = Tree::new();
        tree.open(&root);
        Some((root, tree, 0))
    })
}

fn spawn_project_refresh(mut tree: Tree, tree_version: u64) -> mpsc::Receiver<ProjectIndexResult> {
    spawn_project_scan(move || {
        let root = tree.root()?.to_path_buf();
        tree.refresh();
        Some((root, tree, tree_version))
    })
}

/// On a worker: `read_tree` reads the sidebar, then the finder scans the
/// same root. Nothing is sent when there is no root.
fn spawn_project_scan(
    read_tree: impl FnOnce() -> Option<(std::path::PathBuf, Tree, u64)> + Send + 'static,
) -> mpsc::Receiver<ProjectIndexResult> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Some((root, tree, tree_version)) = read_tree() else {
            return;
        };
        let mut finder = Finder::new();
        finder.scan(&root);
        let error = std::fs::read_dir(&root)
            .err()
            .map(|e| format!("Could not read {}: {e}", root.display()));
        let _ = tx.send(ProjectIndexResult {
            error,
            root,
            tree,
            finder,
            tree_version,
        });
    });
    rx
}

/// Makes `dir` the project: the sidebar, Source Control and the finder
/// start over there, read on workers.
fn set_project_root(state: &mut State, dir: &Path) {
    // What was done to another folder's files is not this one's to undo.
    if state.tree.root() != Some(dir) {
        state.explorer.forget_steps();
    }
    state.tree.set_root(dir);
    state.workspace = crate::project::workspace::Workspace::open(dir);
    state.git = git_panel_for(&state.workspace);
    state.git.ssh_auth_sock = state.ssh_auth_sock.clone();
    state.home = None;
    state.home_since = visit_workspace(dir);
    start_home_summary(state);
    state.tree_version = 0;
    state.watch.children_pending.clear();
    state.finder = Finder::new();
    state.watch.index_rx = Some(spawn_project_index(dir.to_path_buf()));
}

/// Rereads the sidebar and the finder after the project changed on disk.
/// A scan already running is outdated by the version bump.
fn start_project_refresh(state: &mut State) {
    state.tree_version += 1;
    state.watch.children_pending.clear();
    state.watch.index_rx = Some(spawn_project_refresh(
        state.tree.clone(),
        state.tree_version,
    ));
}

/// macOS virtual key codes. These are physical positions and do not shift
/// with the keyboard layout, which is what navigation keys want.
mod key {
    pub const RETURN: u16 = 36;
    /// Enter on the numeric keypad. Its `characters` is U+0003, a control
    /// character, so treated as text it was filtered out and did nothing.
    pub const KEYPAD_ENTER: u16 = 76;
    pub const TAB: u16 = 48;
    pub const DELETE: u16 = 51;
    pub const FORWARD_DELETE: u16 = 117;
    pub const HOME: u16 = 115;
    pub const END: u16 = 119;
    pub const PAGE_UP: u16 = 116;
    pub const PAGE_DOWN: u16 = 121;
    pub const LEFT: u16 = 123;
    pub const RIGHT: u16 = 124;
    pub const DOWN: u16 = 125;
    pub const UP: u16 = 126;
    pub const SPACE: u16 = 49;
    pub const F1: u16 = 122;
    pub const F2: u16 = 120;
    pub const F5: u16 = 96;
    pub const F12: u16 = 111;
    pub const F: u16 = 3;
    pub const K: u16 = 40;
    pub const O: u16 = 31;
    pub const Y: u16 = 16;
}

/// What a key event's `characters` contributes as typed text.
///
/// AppKit reports keys that have no character, the function keys, Help,
/// Insert, keypad Clear and the rest, as code points in the private-use block
/// U+F700..U+F8FF. They are not control characters, so a filter that only
/// dropped those let fn-F5 insert an invisible U+F708 into the file.
fn typed_text(characters: &str) -> String {
    characters
        .chars()
        .filter(|c| !c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(c))
        .collect()
}

/// Text an input method committed to the document. A lone control
/// character is a key (Return and Tab are handled by key code before they
/// get here, keypad Enter is U+0003); in a longer run, line breaks and tabs
/// are text: dictation's "new line", a text replacement's second line.
fn inserted_text(characters: &str) -> String {
    let mut chars = characters.chars();
    if chars.next().is_none() || chars.next().is_none() {
        return typed_text(characters);
    }
    characters
        .chars()
        .filter(|&c| {
            matches!(c, '\n' | '\r' | '\t')
                || (!c.is_control() && !('\u{f700}'..='\u{f8ff}').contains(&c))
        })
        .collect()
}

/// Whether `dir` is too big a folder to become the project for a file
/// opened from it: home, anything above it, and the standard folders that
/// hold everything. Scanning and watching those costs more than the
/// sidebar is worth.
fn too_broad_to_adopt(dir: &Path) -> bool {
    let dir = crate::platform::canonical(dir);
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return dir.parent().is_none();
    };
    let home = crate::platform::canonical(&home);
    home.starts_with(&dir)
        || ["Desktop", "Documents", "Downloads", "Library"]
            .iter()
            .any(|name| dir == home.join(name))
}

/// A pasted string cut down to what a one-row field can hold: its first
/// line, without control characters.
fn single_line(text: &str) -> String {
    typed_text(text.lines().next().unwrap_or(""))
}

/// Text for the commit message: its lines kept, without control
/// characters. A lone line break is Return.
fn message_text(text: &str) -> String {
    text.split('\n')
        .map(typed_text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Makes a held key repeat, rather than open the accent menu.
///
/// Being a real text input client is what makes dead keys and input methods
/// work, and it also opts the view into press-and-hold: hold `e`, get a menu
/// of accents instead of `eeee`. In a code editor the repeat is worth more,
/// and the accents are still a dead key away. Registered, not written: it is
/// only this app's default, and `defaults write dev.ricciuti.crc
/// ApplePressAndHoldEnabled -bool true` turns the menu back on.
fn prefer_key_repeat() {
    let key = NSString::from_str("ApplePressAndHoldEnabled");
    let off = objc2_foundation::NSNumber::new_bool(false);
    let defaults = objc2_foundation::NSDictionary::from_slices(&[&*key], &[&*off]);
    // SAFETY: a dictionary of string keys to property-list values, which is
    // what registerDefaults takes.
    unsafe {
        objc2_foundation::NSUserDefaults::standardUserDefaults()
            .registerDefaults(defaults.cast_unchecked());
    }
}

/// What a double-click on the title bar does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TitleBarDoubleClick {
    Zoom,
    Minimize,
    Nothing,
}

/// The "Double-click a window's title bar to" choice in Desktop & Dock.
/// `AppleActionOnDoubleClick` holds it ("Maximize", "Fill", "Minimize",
/// "None"); older systems only wrote `AppleMiniaturizeOnDoubleClick`.
/// Unset means Zoom, as AppKit's own title bar does.
fn title_bar_double_click_from(action: Option<&str>, minimize: bool) -> TitleBarDoubleClick {
    match action {
        Some("Minimize") => TitleBarDoubleClick::Minimize,
        Some("None") => TitleBarDoubleClick::Nothing,
        Some(_) => TitleBarDoubleClick::Zoom,
        None if minimize => TitleBarDoubleClick::Minimize,
        None => TitleBarDoubleClick::Zoom,
    }
}

fn title_bar_double_click() -> TitleBarDoubleClick {
    let defaults = objc2_foundation::NSUserDefaults::standardUserDefaults();
    let action = defaults
        .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
        .map(|value| value.to_string());
    let minimize = defaults.boolForKey(&NSString::from_str("AppleMiniaturizeOnDoubleClick"));
    title_bar_double_click_from(action.as_deref(), minimize)
}

/// The text in what the input system hands over, which is an `NSString` or
/// an `NSAttributedString` depending on who is asking.
fn text_of(string: &AnyObject) -> String {
    if let Some(attributed) = string.downcast_ref::<NSAttributedString>() {
        return attributed.string().to_string();
    }
    string
        .downcast_ref::<NSString>()
        .map(NSString::to_string)
        .unwrap_or_default()
}

/// What a drag selects in, set by how many clicks started it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectUnit {
    Character,
    Word,
    Line,
}

/// Completion at the caret: what the server and the worker offered, merged
/// and ranked, and which suggestion is picked.
struct CompletionPopup {
    /// The buffer it belongs to; a switch closes it.
    buffer: u64,
    /// Where the word (or path segment) being completed starts. The text
    /// from here to the caret is the prefix.
    anchor: usize,
    /// The server request whose reply fills `items`; older replies are
    /// ignored. Zero when there is no server.
    request: u64,
    /// The worker question whose answer fills `local`.
    generation: u64,
    items: Vec<crate::lsp::Completion>,
    local: Vec<crate::complete::Candidate>,
    boosts: Vec<crate::complete::Boost>,
    /// What is offered, best first.
    shown: Vec<crate::complete::Candidate>,
    selected: usize,
    /// Picked with the arrows: Return accepts only then. Until you choose,
    /// Return is a new line and Tab takes the suggestion.
    chosen: bool,
    /// Completing a path segment rather than a word.
    path: bool,
    /// What the history is keyed on.
    context: String,
    language: String,
}

impl CompletionPopup {
    fn refilter(&mut self, prefix: &str) {
        let mut all: Vec<crate::complete::Candidate> = self
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| crate::complete::Candidate {
                label: item.label.clone(),
                insert: crate::lsp::client::completion_text(item).to_owned(),
                source: crate::complete::Source::Server,
                why: item.detail.clone().unwrap_or_default(),
                // The server's own order, gently.
                weight: 1.0 - (index as f32 * 0.002).min(0.5),
                server: Some(index),
            })
            .collect();
        // A server that answers knows the file; the fixed lists follow it.
        let served = !self.items.is_empty();
        all.extend(self.local.iter().cloned().map(|mut candidate| {
            if served && candidate.source == crate::complete::Source::Dictionary {
                candidate.weight = crate::complete::dictionary::WEIGHT_UNDER_SERVER;
            }
            candidate
        }));
        let previous = self.shown.get(self.selected).map(|c| c.label.clone());
        self.shown = crate::complete::rank(prefix, all, &self.boosts, 40);
        // Keep the pick when it is still there; otherwise the best.
        self.selected = previous
            .filter(|_| self.chosen)
            .and_then(|label| self.shown.iter().position(|c| c.label == label))
            .unwrap_or(0);
    }
}

/// The Markdown preview pane beside a document: the web view once WebKit
/// is ready, and the edits it has seen.
struct HtmlPreview {
    buffer: u64,
    /// The document's folder: the page's base URL, and the one place it
    /// may load files from.
    folder: Option<std::path::PathBuf>,
    web: Option<crate::platform::webview::WebPreview>,
    /// The newest page, not yet in the view.
    page: Option<String>,
    /// The text as of the last look; a different tree is an edit.
    observed: crate::text::rope::Rope,
    /// The last edit not yet made into a new page.
    changed_at: Option<Instant>,
    /// The page takes the whole tab, the text hidden behind it.
    only: bool,
}

impl HtmlPreview {
    /// Something is on its way: keep the display link running.
    fn busy(&self) -> bool {
        self.changed_at.is_some()
            || self.page.is_some()
            || self.web.as_ref().is_none_or(|w| !w.is_shown())
    }
}

/// Quiet time after an edit before the preview is asked again.
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(150);

/// Organize Imports waiting on the server: the request, the document and
/// its text when asked, and whether a save asked.
struct Organizing {
    request: u64,
    path: std::path::PathBuf,
    snapshot: crate::text::rope::Rope,
    save: bool,
}

/// The lightbulb: code actions the server has at a caret. Empty when it
/// has none, so the caret is not asked about again.
struct Bulb {
    buffer: u64,
    path: std::path::PathBuf,
    caret: usize,
    server: Language,
    actions: Vec<crate::lsp::CodeAction>,
}

impl Bulb {
    /// Whether it is drawn: some action can run.
    fn shows(&self) -> bool {
        self.actions.iter().any(|a| a.disabled.is_none())
    }
}

/// What applying a workspace edit came to.
#[derive(Default)]
struct EditOutcome {
    /// Open documents edited, and left unsaved.
    open: usize,
    /// Files edited on disk.
    written: usize,
    failed: Vec<std::path::PathBuf>,
}

impl EditOutcome {
    /// "2 files", "1 file, 1 open and unsaved", "; could not edit a.rs".
    fn describe(&self) -> String {
        let files = self.open + self.written;
        let mut text = format!("{files} file{}", if files == 1 { "" } else { "s" });
        if self.open > 0 {
            text.push_str(&format!(", {} open and unsaved", self.open));
        }
        if !self.failed.is_empty() {
            let names: Vec<String> = self
                .failed
                .iter()
                .filter_map(|p| p.file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .collect();
            text.push_str(&format!("; could not edit {}", names.join(", ")));
        }
        text
    }
}

/// The view, for a callback on another thread to wake the main thread
/// with. The view lives for the process; see the display link.
struct ViewPointer(*const EditorView);
unsafe impl Send for ViewPointer {}
unsafe impl Sync for ViewPointer {}

/// One wake in flight: the poll to run on the main thread, with its view.
struct QueuedPoll {
    view: *const EditorView,
    poll: fn(&EditorView),
}

/// Runs a queued poll on the main thread and frees what `wake` queued.
unsafe extern "C" fn poll_on_main(context: *mut std::ffi::c_void) {
    // SAFETY: `wake` queued exactly this box, and it runs once.
    let queued = unsafe { Box::from_raw(context as *mut QueuedPoll) };
    let _jank = crate::platform::jank::enter("wake");
    // SAFETY: the view lives for the process; see `ViewPointer`.
    (queued.poll)(unsafe { &*queued.view });
}

/// The per-pane state of a pane that does not have the keyboard.
struct PaneStore {
    docs: Documents,
    tab_scroll: usize,
    tab_hits: Vec<layout::TabHit>,
}

fn pane_count(state: &State) -> usize {
    state.panes.len() + 1
}

/// Every pane in order, the focused one taken out of the state's own
/// fields. The inverse is [`restore_panes`].
fn take_panes(state: &mut State) -> Vec<PaneStore> {
    let focused = PaneStore {
        docs: std::mem::replace(&mut state.docs, Documents::new(Buffer::new())),
        tab_scroll: std::mem::take(&mut state.tab_scroll),
        tab_hits: std::mem::take(&mut state.tab_hits),
    };
    let mut all = std::mem::take(&mut state.panes);
    let at = state.focused_pane.min(all.len());
    all.insert(at, focused);
    all
}

/// Puts `all` back with pane `focus` in the state's own fields.
fn restore_panes(state: &mut State, mut all: Vec<PaneStore>, focus: usize) {
    let focus = focus.min(all.len().saturating_sub(1));
    let focused = all.remove(focus);
    state.docs = focused.docs;
    state.tab_scroll = focused.tab_scroll;
    state.tab_hits = focused.tab_hits;
    state.panes = all;
    state.focused_pane = focus;
}

/// Every pane's documents, focused first.
fn all_docs(state: &State) -> impl Iterator<Item = &Documents> {
    std::iter::once(&state.docs).chain(state.panes.iter().map(|p| &p.docs))
}

/// The pane and tab where `path` is open in a pane without the keyboard,
/// as `focus_pane` numbers panes (the focused one keeps its place).
fn pane_holding(state: &State, path: &Path) -> Option<(usize, usize)> {
    let key = crate::platform::canonical(path);
    state
        .panes
        .iter()
        .enumerate()
        .find_map(|(slot, pane)| {
            pane.docs
                .index_of(&key)
                .or_else(|| {
                    pane.docs.iter().position(|buffer| {
                        state
                            .queries
                            .get(&buffer.id())
                            .is_some_and(|view| view.preview && same_file(&view.source, &key))
                    })
                })
                .map(|tab| (slot, tab))
        })
        .map(|(slot, tab)| (slot + usize::from(slot >= state.focused_pane), tab))
}

/// The document `id` in whichever pane has it. Takes the fields, not the
/// state, for callers that hold other fields of it at the same time.
fn buffer_by_id<'a>(docs: &'a Documents, panes: &'a [PaneStore], id: u64) -> Option<&'a Buffer> {
    std::iter::once(docs)
        .chain(panes.iter().map(|p| &p.docs))
        .flat_map(|d| d.iter())
        .find(|b| b.id() == id)
}

fn buffer_by_id_mut<'a>(
    docs: &'a mut Documents,
    panes: &'a mut [PaneStore],
    id: u64,
) -> Option<&'a mut Buffer> {
    std::iter::once(docs)
        .chain(panes.iter_mut().map(|p| &mut p.docs))
        .flat_map(|d| d.iter_mut())
        .find(|b| b.id() == id)
}

fn all_docs_mut(state: &mut State) -> Vec<&mut Documents> {
    let State { docs, panes, .. } = state;
    std::iter::once(docs)
        .chain(panes.iter_mut().map(|p| &mut p.docs))
        .collect()
}

/// What the inline sidebar field will do with its name when committed.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarEditKind {
    NewFile,
    NewFolder,
    Rename(std::path::PathBuf),
}

struct SidebarEdit {
    kind: SidebarEditKind,
    /// The folder the name is relative to.
    parent: std::path::PathBuf,
    /// The visible row the field occupies, and its indent.
    row: usize,
    depth: usize,
    field: Buffer,
    /// What is wrong with the name as typed, kept in step with the text.
    check: project::NameCheck,
}

impl SidebarEdit {
    fn replaces(&self) -> bool {
        matches!(self.kind, SidebarEditKind::Rename(_))
    }

    fn field(&self) -> layout::SidebarField {
        layout::SidebarField {
            row: self.row,
            inserted: !self.replaces(),
        }
    }
}

/// The sidebar's open name field, for turning a pointer into a tree row.
fn sidebar_field(state: &State) -> Option<layout::SidebarField> {
    state.sidebar_edit.as_ref().map(SidebarEdit::field)
}

/// Which text the Edit menu is acting on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Focus {
    Document,
    /// The find bar's query, where a change moves the match.
    FindQuery,
    /// The line-number field, which holds digits only.
    Goto,
    /// The replacement field or the palette query.
    Field,
    /// The commit message, which holds several lines.
    Message,
    /// A field of the Search view, where a change searches again.
    Search(crate::platform::search_panel::Field),
}

/// Whether to log scroll events. Checked once: an env lookup per scroll
/// event would be a syscall on the input path.
fn debug_scroll() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CRC_DEBUG_SCROLL").is_some())
}

/// Lines scrolled per notch of a wheel that reports notches, not points.
const WHEEL_LINES_PER_NOTCH: f64 = 3.0;

/// Each half of a caret blink, the macOS default.
const CARET_BLINK: Duration = Duration::from_millis(530);

/// Whether the caret is showing `since` the last input, and how long until
/// that changes. It starts in the on half, so typing keeps it solid.
fn caret_phase(since: Duration) -> (bool, Duration) {
    let period = CARET_BLINK.as_millis();
    let at = since.as_millis();
    let visible = (at / period).is_multiple_of(2);
    (
        visible,
        Duration::from_millis((period - at % period) as u64),
    )
}

/// Bounds on the sidebar, so a drag cannot make it useless or swallow the
/// editor.
const SIDEBAR_MIN: f32 = 140.0;
const SIDEBAR_MAX: f32 = 600.0;
/// How close to the divider counts as grabbing it.
const DIVIDER_GRAB: f32 = 5.0;

struct State {
    /// Editor, Agents or Flows: the only place that says which.
    surface: Surface,
    /// Git marks per open document, and the work that keeps them current.
    gutter: Gutter,
    /// Who last changed the caret's line, for the status line.
    blame: Blame,
    /// Git > Blame Heat: how recently each line changed, in the gutter.
    heat: Heat,
    /// Local history: which versions of the open files to keep, sent to
    /// the thread that keeps them.
    history: crate::history::recorder::Recorder,
    /// Language servers, and what is asked of them.
    lsp: Lsp,
    /// What keeps the project tree and index current.
    watch: Watch,
    git: crate::platform::git_panel::Panel,
    /// The open folder's repositories; Source Control shows one.
    workspace: crate::project::workspace::Workspace,
    /// What Home shows for the workspace, and the read in flight.
    home: Option<crate::project::workspace::Summary>,
    home_rx: Option<mpsc::Receiver<crate::project::workspace::Summary>>,
    /// The workspace's previous visit, for "since you were last here".
    home_since: Option<u64>,
    /// MCP servers and the sidebar panel that lists them.
    mcp: crate::platform::mcp_panel::Panel,
    /// The Settings page.
    settings_page: crate::platform::settings_page::Page,
    /// The agents' sessions being counted, for the terminal tabs.
    review: review::Review,
    /// Files changed while a terminal was working, being noted for review.
    review_scan: Option<mpsc::Receiver<()>>,
    /// The call behind each MCP answer tab, so Cmd-Return there runs it
    /// again.
    mcp_calls: HashMap<u64, crate::mcp_client::call::Call>,
    git_open: bool,
    /// The tab a Source Control diff is shown in, by buffer id. The diff
    /// is on screen exactly when that tab is the active one.
    diff_tab: Option<u64>,
    /// The GitHub issue each issue tab shows, by buffer id.
    issue_tabs: HashMap<u64, issues::IssueTab>,
    /// Git > File History: a file's versions in a read-only tab beside it.
    scrub: Option<scrub::Scrub>,
    /// The versions File History last showed (All, Commits, Local): the
    /// next history opens with them.
    scrub_filter: scrub::Filter,
    /// File History last marked a version's changes against the working
    /// tree, not the version before: the next history does too.
    scrub_compare: bool,
    /// Whether the commit message field has the keyboard. Source control is
    /// docked, not modal, so it only takes typing when it is asked to.
    git_focus: bool,
    /// The tab the pointer is over, so its close button can appear. A row of
    /// crosses on every tab is a wall of targets; one under the pointer is
    /// the affordance without the clutter.
    hovered_tab: Option<usize>,
    /// F2's field: the new name, and where the rename was asked.
    rename: Option<RenameField>,
    /// The field open on a cell of the active document's grid.
    cell_edit: Option<crate::platform::table::CellEdit>,
    /// The SQL field open in the active table document's strip.
    query: Option<crate::platform::table::QueryField>,
    /// A DuckDB query out on the worker.
    query_job: Option<query::QueryJob>,
    data_preview_attempts: HashSet<u64>,
    /// Result tabs, by buffer id: the query each one shows the outcome of.
    queries: HashMap<u64, crate::platform::table::QueryView>,
    /// `format_on_save` from the settings.
    format_on_save: bool,
    /// Set while saving what a format-on-save produced, so that save does
    /// not ask for another format.
    saving_formatted: bool,
    /// `word_wrap` from the settings.
    word_wrap: crate::platform::settings::WordWrap,
    /// `ssh_auth_sock` from the settings, for fetch, pull and push.
    ssh_auth_sock: Option<std::path::PathBuf>,
    /// The palette is picking a branch: the local branches, read when it
    /// opened. `None` in every other mode.
    branch_list: Option<BranchPick>,
    /// Set while the palette picks a repository of the workspace.
    repo_list: Option<Vec<RepoRow>>,
    /// Set while the palette picks a deleted file to recover.
    deleted_list: Option<Vec<local_history::DeletedRow>>,
    /// What Recover Deleted File waits for from its worker.
    history_rx: Option<mpsc::Receiver<local_history::Reply>>,
    /// Set while the palette takes a URL for a new MCP server.
    mcp_url_prompt: bool,
    /// The palette is taking a new task's name.
    task_prompt: bool,
    /// The palette is taking a commit message for everything in this
    /// workspace, by name.
    commit_prompt: Option<String>,
    /// The branch picker's list, being read by a worker.
    branch_rx: Option<mpsc::Receiver<Result<BranchPick, String>>>,
    branch_session: Option<(std::path::PathBuf, String)>,
    branch_restore_initial: bool,
    /// `organize_imports_on_save` from the settings.
    organize_on_save: bool,
    /// Merge conflicts found in open documents, keyed by buffer id.
    conflict_scans: HashMap<u64, crate::platform::conflicts::Scan>,
    /// CSV and TSV documents parsed as tables, keyed by buffer id.
    tables: HashMap<u64, crate::platform::table::TableView>,
    /// Conflicts are shown as columns rather than in the text.
    conflict_side: bool,
    /// The Claude Code started here runs the review hooks.
    agent_review: bool,
    /// A turn of it that ended on a temporary API error is told to
    /// continue; see [`crate::platform::retry`].
    auto_continue: bool,
    /// A session that starts waiting while not in front of you posts a
    /// notification; see notify.rs.
    notify_waiting: bool,
    /// What the conflict controls' cursor rects were built for.
    conflict_cursor_key: Option<(u64, usize, usize, usize, usize, bool)>,
    /// The pages' targets and the bulb, as last drawn, so their
    /// pointing-hand cursor rects are rebuilt when they move.
    pointer_targets: Vec<Viewport>,
    /// The controls of the last frame (see `layout::ui`), for cursor
    /// rectangles and tooltips, and the one under the pointer.
    hotspots: Vec<layout::Hotspot>,
    hot: Option<usize>,
    /// Where the status line drew the branch in the last frame: the run
    /// it is in, cut or whole. `None` while there is no branch, or no
    /// room for it.
    status_branch: Option<Viewport>,
    /// Where the status line last drew the button of a message that
    /// asks for something, for hit-testing clicks.
    status_action: Option<Viewport>,
    /// The code font as asked for, and its size in points. The atlas holds
    /// the resolved face; this is what a rebuild at a new size starts from.
    font: String,
    font_size: f32,
    /// From the settings file: system, dark or light.
    theme_choice: ThemeChoice,
    theme_picker: Option<palette::ThemePicker>,
    /// From the settings file: whether the caret blinks at all.
    caret_blink: bool,
    /// The last frame drew a line too long to shape; the status says so.
    unshaped_on_screen: bool,
    /// The completion worker, started with the first question.
    completer: Option<crate::complete::worker::Worker>,
    completion_generation: u64,
    /// Where the suggestion chips were drawn, for clicks.
    completion_chips: Vec<(layout::Viewport, usize)>,
    /// An update check in flight, and whether someone asked for it (which
    /// changes what an answer says and does).
    update: Option<(bool, mpsc::Receiver<crate::platform::update::Outcome>)>,
    /// A newer release being downloaded and checked.
    update_install: Option<(
        String,
        mpsc::Receiver<Result<crate::platform::update::Ready, String>>,
    )>,
    /// A checked release, waiting for Restart to Update.
    update_ready: Option<crate::platform::update::Ready>,
    /// A restart asked to quit: what the quit does before the app opens
    /// again.
    restart_on_quit: Option<crate::platform::update::Restart>,
    /// The app on disk was replaced under this running copy, and it was
    /// said once.
    replaced: bool,
    /// When the app on disk was last looked at for that.
    replaced_checked: Instant,
    /// What launching found to say (terminals started again), shown when
    /// the folder has opened instead of "Folder opened".
    restore_note: Option<String>,
    /// This process's claim on the session helpers
    /// ([`crate::term::hold::claim`]), kept open for as long as it runs.
    /// Without it another crc holds them: this one starts no helper and
    /// takes none back, so its terminals end with it.
    held_lock: Option<std::fs::File>,
    /// The last key or click. The caret is solid for a blink phase after
    /// it, so it never vanishes under your typing.
    caret_since: Instant,
    /// Large files changed on disk, being read by a worker for a reload.
    reloads: Reloads,
    /// The completion list, while one is open.
    completion: Option<CompletionPopup>,
    /// The peek at one Git change of the active document, while it is open.
    peek: Option<changes::Peek>,
    /// A name being typed into the tree, for a file or folder about to be
    /// created or an item being renamed. The way VS Code does it: no panel.
    sidebar_edit: Option<SidebarEdit>,
    /// A workspace's name being edited in its Agents row: its id, and the
    /// field.
    agents_edit: Option<(String, Buffer)>,
    /// Every open document of the focused pane. There is always at least
    /// one. The other panes keep theirs in `panes`, and focusing a pane
    /// swaps its documents in here, so everything that edits, saves, finds
    /// or draws "the document" keeps working on whichever pane has the keys.
    docs: Documents,
    /// The panes without the keyboard, in pane order with the focused one
    /// left out. See [`pane_stores`] for the full ordering.
    panes: Vec<PaneStore>,
    /// Which pane, in the full order, is the one in the fields above.
    focused_pane: usize,
    native_preview: Option<NativePreview>,
    /// The Markdown preview beside the active document (Cmd-E).
    html_preview: Option<HtmlPreview>,
    /// The page's share of the editor column while it is beside the text.
    preview_share: f32,
    /// The project tree behind the sidebar.
    tree: Tree,
    tree_version: u64,
    /// The find bar. Both fields are `Buffer`s, which means editing them
    /// gets the cursor, selection and boundary behaviour that already exists
    /// rather than two more, worse, text inputs.
    find: Option<FindBar>,
    /// The find bar's matches in the active document, kept while neither
    /// changes: drawing asks for them every frame.
    find_cache: Option<FindCache>,
    /// The last search: its query and options, kept when the bar closes
    /// and offered when it opens with nothing selected, as every Mac
    /// find does. Shared between the document's bar and the terminal's.
    last_find: Option<(String, SearchOptions)>,
    /// The Search view: project search and Find References, in the
    /// sidebar while `search_open`; `search_focus` is its field with
    /// the keyboard.
    search: crate::platform::search_panel::Panel,
    search_open: bool,
    search_focus: Option<crate::platform::search_panel::Field>,
    /// Whether the sidebar is showing.
    sidebar: bool,
    /// Sidebar width in logical points, draggable.
    sidebar_width: f32,
    /// What the held press is dragging, if anything.
    drag: Option<Drag>,
    /// Rows of the Explorer the system is carrying, from when their drag
    /// left the window until the system's is over: see `tree_drag/out.rs`.
    tree_out: Option<tree_drag::Out>,
    /// Lines of autoscroll owed but not yet amounting to a whole one.
    autoscroll_carry: f32,
    /// Text an input method is still composing: the accent waiting for its
    /// letter, syllables waiting to become a word. Shown at the caret, and
    /// not part of the document until it is committed.
    marked: Option<String>,
    /// Where the input method puts the caret inside `marked`, in chars.
    marked_caret: usize,
    /// Input events still to be played, when `CRC_SELFTEST` named a script.
    selftest: std::collections::VecDeque<Step>,
    /// Confirms that a scripted click reached the native project menu action.
    project_menu_requested: bool,
    /// The folder a breadcrumb click would list, under the self-test.
    crumb_menu_requested: Option<String>,
    /// The paths behind the open breadcrumb menu's items, by tag.
    crumb_paths: Vec<std::path::PathBuf>,
    /// Where the last scripted press was, for drags given relative to it.
    selftest_pointer: (f64, f64),
    /// Duration of the most recent scripted click through the AppKit handler.
    last_selftest_click_ms: f64,
    /// The layout the current cursor rects were built for.
    cursor_rects_for: Option<(f32, f32, f32, f32, Option<f32>)>,
    /// Scroll distance not yet amounting to a whole column or line.
    scroll_carry: (f64, f64),
    renderer: Renderer,
    /// Reused every frame so steady-state typing allocates nothing.
    glyphs: Vec<GlyphInstance>,
    theme: Theme,
    latency: Latency,
    layer: Retained<CAMetalLayer>,
    /// Logical size of the drawing area.
    viewport: Viewport,
    /// Set once a frame has been presented, so the status line can say
    /// whether the numbers mean anything yet.
    drew_once: bool,
    /// The slowest keystroke seen, with the phase breakdown that explains it.
    /// A single outlier is worth keeping in full rather than averaging away.
    worst: Option<(std::time::Duration, FrameTiming)>,
    /// A transient note for the status line: save results, errors.
    message: Option<(String, Instant)>,
    /// What `message` is and asks for, when whoever set it said so; see
    /// `State::say`.
    said: Option<Said>,
    /// What config.toml could not use, said again after the file AppKit
    /// opens at launch has said "opened": that arrives after `run` is done.
    launch_note: Option<String>,
    /// Where the tab bar last drew each tab, for hit-testing clicks.
    tab_hits: Vec<layout::TabHit>,
    /// First tab shown when the strip is narrower than all open tabs.
    tab_scroll: usize,
    tab_scroll_carry: f64,
    /// The home screen's rows, as of the last frame that drew it.
    home_hits: Vec<layout::HomeHit>,
    /// How far the home screen is scrolled, and where it was drawn.
    home_view: layout::HomeView,
    /// Project folders opened before, most recent first.
    recent_projects: Vec<std::path::PathBuf>,
    /// Which tab a context menu was opened on. The menu action fires later,
    /// by which time the pointer has moved, so the target has to be recorded
    /// at click time rather than looked up again.
    context_tab: Option<usize>,
    /// The Source Control row a context menu was opened on: a change and
    /// the section it is listed under.
    context_change: Option<(usize, crate::platform::git_panel::Group)>,
    /// The "Changed by agents" row a context menu was opened on, by its
    /// index in the panel's list of them.
    context_agent: Option<usize>,
    /// The MCP row a context menu was opened on.
    context_mcp: Option<crate::platform::mcp_panel::Action>,
    /// Parse trees, one per open document that has a grammar.
    syntax: SyntaxStore,
    /// Reused each frame so highlighting allocates nothing in steady state.
    spans: Vec<Span>,
    /// Indexed project files for the Cmd-P palette.
    finder: Finder,
    /// A project search or Find References in flight.
    project_search: ProjectSearch,
    /// Find in Terminals, while the palette searches every session.
    term_search: Option<crate::platform::terminal::SearchAll>,
    /// A request in flight: the id of its response tab's buffer, and where
    /// the reply arrives.
    http: Option<(u64, mpsc::Receiver<crate::http::view::Answer>)>,
    /// Response tabs, by buffer id. The buffer holds the text of the chosen
    /// segment; this holds the request and the reply it came from.
    responses: HashMap<u64, crate::http::view::View>,
    /// Whether the project tree has the keyboard: after a click on a folder
    /// row or a right-click on any row, until a click elsewhere or typing
    /// in the document. Only then does Cmd-Delete trash the tree's
    /// selection; the selection itself outlives focus, and used to be enough,
    /// so Cmd-Delete while typing moved a file to the Trash.
    sidebar_keys: bool,
    /// The Explorer's file work: a copy running, a cut waiting for its
    /// paste, and the operations done.
    explorer: explorer::Files,
    /// Terminal sessions under the editor, Claude Code among them.
    terminal: crate::platform::terminal::Panel,
    /// Agents mode and its task list.
    agents: crate::platform::agents::Panel,
    /// Flows and its runs.
    flows: crate::platform::flows::Panel,
    /// Agents was left for Flows: the editor has yet to go to the selected
    /// workspace's folder, when it is next entered.
    editor_to_follow: bool,
    /// Claude Code's way into this window, while a project is open.
    claude: Option<crate::platform::claude::Bridge>,
    /// The root a bridge was last started for, so a failure is reported
    /// once rather than retried every frame.
    claude_tried: Option<std::path::PathBuf>,
    /// Phone access, listening for as long as the app runs; `None` when
    /// the settings leave it off or it could not start.
    phone: Option<crate::phone::Server>,
    /// The ssh tunnel that brings the public name to that server, kept
    /// open beside it; `None` when the settings ask for none or it could
    /// not be started.
    phone_tunnel: Option<crate::phone::tunnel::Tunnel>,
    /// Palette state: the query buffer and which row is selected. `None`
    /// when it is closed. The query is a Buffer for the same reason the find
    /// bar's is: editing it should behave like editing text.
    palette: Option<(Buffer, usize)>,
    /// The menu's enabled commands, read when the palette opens, for its
    /// `>` mode.
    commands: Vec<Command>,
    /// The palette's `@` and `#` modes: what the active document and the
    /// project index define.
    symbols: symbols::Symbols,
    /// The palette's first visible row, and the part of a scroll that has
    /// not made a whole row yet.
    palette_scroll: usize,
    /// How many rows the palette showed at the last frame. The ranking is
    /// a search over every file and command; cursor rects and the wheel
    /// only need its length.
    palette_count: usize,
    palette_scroll_carry: f64,
    /// Cmd-L's line-number field. `None` when closed.
    goto: Option<Buffer>,
    /// Launched as `crc <file>` and no folder opened since. That is a
    /// quick edit, often as `$EDITOR`, and quitting it must not replace the
    /// saved session of the real project with one stray file.
    ephemeral_session: bool,
    /// The questions asked on the way to closing the window or quitting,
    /// and the session to write once quitting is certain.
    quit: files::QuitGate,
    /// The session written a moment after the tabs or the folder change,
    /// so a crash or a kill keeps them (the write at quit is the last).
    session_autosave: crate::platform::session::Autosave,

    // ---- frame pacing ----------------------------------------------------
    /// When the last frame was presented, to decide whether drawing now would
    /// outrun the display.
    last_draw: Option<Instant>,
    /// When the oldest unpresented input arrived. Latency is measured from
    /// here to the frame that actually shows it, so time spent waiting for a
    /// vsync counts against us rather than hiding.
    pending_input: Option<Instant>,
    /// Opening a file from the palette updates AppKit's title after the new
    /// content frame has been submitted; setTitle can take several ms.
    title_sync_pending: bool,
    /// One refresh interval, learned from the display link. 120Hz until it
    /// tells us otherwise.
    frame_interval: Duration,
}

struct NativePreview {
    path: std::path::PathBuf,
    view: Retained<AnyObject>,
}

impl NativePreview {
    fn new(path: &Path, frame: NSRect) -> Option<Self> {
        // QuickLookUI is linked in build.rs. NSURL implements QLPreviewItem,
        // so no data source or format-specific decoder is needed here.
        let class = AnyClass::get(c"QLPreviewView")?;
        let allocated: *mut AnyObject = unsafe { msg_send![class, alloc] };
        let initialized: *mut AnyObject = unsafe { msg_send![allocated, initWithFrame: frame] };
        let view = unsafe { Retained::from_raw(initialized)? };
        let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
        unsafe {
            let _: () = msg_send![&*view, setPreviewItem: &*url];
        }
        Some(Self {
            path: path.to_path_buf(),
            view,
        })
    }
}

/// NSModalResponseOK. The constant is not in the generated bindings, and
/// its value is fixed API.
const MODAL_RESPONSE_OK: isize = 1;

/// Runs the open panel for one file, or with `directories` one folder, and
/// answers the path picked.
/// Whether a self-test asked for the system panels to come back nil.
fn nil_panel() -> bool {
    std::env::var_os("CRC_SELFTEST").is_some() && std::env::var_os("CRC_NIL_PANEL").is_some()
}

/// A Save panel, or `None` when AppKit gives none.
///
/// `+[NSSavePanel savePanel]` returned nil once on macOS 27 (BUG-031).
/// objc2's generated `NSSavePanel::savePanel` panics on nil, and a release
/// build aborts on panic: Cmd-S quit the app. Asking for an `Option`
/// lets the caller say so and keep the text.
pub(super) fn save_panel(mtm: MainThreadMarker) -> Option<Retained<NSSavePanel>> {
    let _ = mtm;
    if nil_panel() {
        return None;
    }
    unsafe { msg_send![<NSSavePanel as objc2::ClassType>::class(), savePanel] }
}

/// An Open panel, or `None` when AppKit gives none; see [`save_panel`].
fn open_panel(mtm: MainThreadMarker) -> Option<Retained<NSOpenPanel>> {
    let _ = mtm;
    if nil_panel() {
        return None;
    }
    unsafe { msg_send![<NSOpenPanel as objc2::ClassType>::class(), openPanel] }
}

/// What the status line says when AppKit gives no panel.
const NO_PANEL: &str = "macOS did not open the panel; nothing was saved or opened, try again";

fn choose_path(
    mtm: MainThreadMarker,
    directories: bool,
    message: Option<&str>,
) -> Option<std::path::PathBuf> {
    let panel = open_panel(mtm)?;
    panel.setCanChooseFiles(!directories);
    panel.setCanChooseDirectories(directories);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(directories);
    if let Some(message) = message {
        panel.setMessage(Some(&NSString::from_str(message)));
    }
    if crate::platform::jank::modal(|| panel.runModal()) != MODAL_RESPONSE_OK {
        return None;
    }
    Some(panel.URL()?.path()?.to_string().into())
}

/// A folder chosen in an Open panel that starts in `start`; `None` when
/// cancelled or AppKit gives no panel.
fn choose_folder_from(
    mtm: MainThreadMarker,
    start: Option<&Path>,
    message: &str,
) -> Option<std::path::PathBuf> {
    let panel = open_panel(mtm)?;
    panel.setCanChooseFiles(false);
    panel.setCanChooseDirectories(true);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setMessage(Some(&NSString::from_str(message)));
    if let Some(start) = start {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&start.to_string_lossy()));
        panel.setDirectoryURL(Some(&url));
    }
    if crate::platform::jank::modal(|| panel.runModal()) != MODAL_RESPONSE_OK {
        return None;
    }
    Some(panel.URL()?.path()?.to_string().into())
}

/// Keeps the completion list on the word it was opened for: filtered by
/// what has been typed since its anchor, closed once the caret is before
/// the anchor, in another document, or past a space or a `/` (a path
/// completion starts again after the slash). Whether it is still open.
/// What was typed in `buffer` since `popup` opened: its anchor to the caret,
/// while the popup is on this document and the caret has not gone before it.
fn typed_since(buffer: &Buffer, popup: &CompletionPopup) -> Option<String> {
    let caret = buffer.cursor();
    (popup.buffer == buffer.id() && caret >= popup.anchor)
        .then(|| buffer.rope.slice_to_string(popup.anchor..caret))
}

fn follow_completion(state: &mut State) -> bool {
    let prefix = state
        .completion
        .as_ref()
        .and_then(|popup| typed_since(state.docs.active(), popup))
        .filter(|prefix| !prefix.contains(char::is_whitespace) && !prefix.contains('/'));
    match (prefix, &mut state.completion) {
        (Some(prefix), Some(popup)) => {
            popup.refilter(&prefix);
            true
        }
        _ => {
            state.completion = None;
            false
        }
    }
}

/// After files were written to disk by crc: Git status and the project
/// index look again.
fn note_files_written(state: &mut State) {
    state.git.refresh();
    if let Some(indexer) = &state.watch.indexer {
        indexer.poke();
    }
}

/// The documents in a debounce map (`lsp_dirty`, `gutter_dirty`) whose
/// last edit is at least `pause` old.
fn due(dirty: &HashMap<u64, Instant>, pause: Duration) -> Vec<u64> {
    dirty
        .iter()
        .filter(|(_, at)| at.elapsed() >= pause)
        .map(|(id, _)| *id)
        .collect()
}

/// A debounce stamp past any pause: the next flush takes the document.
fn overdue() -> Instant {
    Instant::now() - Duration::from_secs(1)
}

/// After documents were edited in place by something other than typing:
/// the server gets the text on its next flush, without waiting out the
/// pause, and the gutter's change marks are worked out again.
fn note_documents_edited(state: &mut State, ids: impl IntoIterator<Item = u64>) {
    for id in ids {
        state.lsp.dirty.insert(id, overdue());
        state.gutter.dirty.insert(id, Instant::now());
    }
}

/// After the user edited the active document, by key or by menu: the
/// server and the gutter catch up once typing pauses, each edit pushing the
/// pause back.
fn note_typed(state: &mut State) {
    let buffer = state.docs.active();
    if buffer.path.is_some() {
        let id = buffer.id();
        state.lsp.dirty.insert(id, Instant::now());
        state.gutter.dirty.insert(id, Instant::now());
    }
}

/// What the self-test's `webjs probe` asks the preview page: each
/// image's natural width, the scroll offset, the first heading and how
/// much text there is.
const PREVIEW_PROBE: &str = "Array.from(document.images).map(function(i){return i.naturalWidth}).join('/') + ' scroll=' + Math.round(scrollY) + ' h1=' + (document.querySelector('h1') ? document.querySelector('h1').textContent : '-') + ' text=' + document.body.innerText.length";

/// Whether `buffer` is Markdown, which Cmd-E shows rendered. It opens as
/// styled text: the rendered view cannot select, find or scroll by line.
fn is_markdown(buffer: &Buffer) -> bool {
    buffer
        .extension()
        .is_some_and(|e| crate::markdown::is_markdown_extension(&e))
}

/// Opens `view` in the response tab titled `title`, reusing the tab that
/// already has that title. Returns the id of the tab's buffer.
fn show_response(state: &mut State, title: &str, view: crate::http::view::View) -> u64 {
    let (text, ext) = view.text(view.segment);
    match state.docs.index_of_label(title) {
        Some(index) => {
            state.docs.switch(index);
            state.docs.active_mut().regenerate(&text);
        }
        None => state
            .docs
            .push(Buffer::generated(title, ext.unwrap_or("txt"), &text)),
    }
    let buffer = state.docs.active_mut();
    buffer.display_ext = ext;
    let id = buffer.id();
    state.responses.insert(id, view);
    reveal_active_tab(state);
    id
}

/// Whether the active document is an MCP call, or the answer to one.
fn is_mcp_call(state: &State) -> bool {
    let buffer = state.docs.active();
    if state.mcp_calls.contains_key(&buffer.id()) {
        return true;
    }
    let head = buffer
        .rope
        .slice_to_string(0..buffer.rope.len_bytes().min(400));
    crate::mcp_client::call::looks_like_call(&head)
}

/// Whether Cmd-Return has a request to send: a `.http` document, or a
/// response tab, which re-sends its own request.
fn can_send_from(state: &State) -> bool {
    let buffer = state.docs.active();
    is_mcp_call(state)
        || state.responses.contains_key(&buffer.id())
        || buffer
            .path
            .as_deref()
            .is_some_and(crate::http::is_request_file)
}

fn reveal_active_tab(state: &mut State) {
    let active = state.docs.active_index();
    if !state.tab_hits.iter().any(|hit| hit.index == active) {
        let next = layout::tab_width_ui(&state.docs, active, &mut state.renderer.atlas);
        if let Some(last) = state.tab_hits.last()
            && active == last.index + 1
            && last.x1 + next <= chrome_of(state).tabs.x + chrome_of(state).tabs.width
        {
            return;
        }
        state.tab_scroll = active;
    }
}

/// The find bar's state: two fields and which one has focus.
struct FindCache {
    buffer: u64,
    text: crate::text::rope::Rope,
    query: String,
    options: SearchOptions,
    matches: Vec<search::Match>,
}

/// The find bar's matches in `buffer`, from the cache while the text, the
/// query and the options are the ones it was made for. `None` without a
/// query, for an invalid pattern, or past the size find works on.
fn find_matches<'a>(
    cache: &'a mut Option<FindCache>,
    bar: &FindBar,
    buffer: &Buffer,
) -> Option<&'a [search::Match]> {
    if bar.query.rope.len_bytes() == 0
        || buffer.rope.len_bytes() > 2 * 1024 * 1024
        || bar.terminal.is_some()
    {
        return None;
    }
    fill_find_cache(cache, bar, buffer).ok()
}

/// Makes `cache` hold the find bar's matches in `buffer`, searching only
/// when the text, query or options changed since it was filled. An invalid
/// pattern is the error.
fn fill_find_cache<'a>(
    cache: &'a mut Option<FindCache>,
    bar: &FindBar,
    buffer: &Buffer,
) -> Result<&'a [search::Match], String> {
    let query = bar.query.rope.to_string();
    let fresh = cache.as_ref().is_some_and(|c| {
        c.buffer == buffer.id()
            && c.text.same_as(&buffer.rope)
            && c.query == query
            && c.options == bar.options
    });
    if !fresh {
        let matches = search::find(&buffer.rope.to_string(), &query, "", bar.options)?;
        *cache = Some(FindCache {
            buffer: buffer.id(),
            text: buffer.rope.clone(),
            query,
            options: bar.options,
            matches,
        });
    }
    Ok(cache.as_ref().map_or(&[], |c| c.matches.as_slice()))
}

struct FindBar {
    query: Buffer,
    replacement: Buffer,
    /// Tab moves between them.
    replacing: bool,
    /// Whether the replace row shows under the find row: the chevron at
    /// the bar's left, or Tab, opens it.
    show_replace: bool,
    /// Whether typing goes to the bar. A click in the text gives the
    /// document the keys and leaves the bar open with its matches drawn;
    /// Cmd-F or a click on a field gives them back.
    has_keys: bool,
    options: SearchOptions,
    /// Searching the terminal with the keyboard rather than the document:
    /// its matches and the current one. Drawn over the terminal's top
    /// rows, with no replace row.
    terminal: Option<crate::platform::terminal::Find>,
}

/// F2's field. The name goes to the server that knows `path`.
struct RenameField {
    field: Buffer,
    path: std::path::PathBuf,
    at: crate::lsp::Position,
    language: Language,
}

/// Signature help, shown while the caret stays in the call.
struct SignatureTip {
    buffer: u64,
    /// The caret when it was asked for; moving before it closes the tip.
    anchor: usize,
    signature: crate::lsp::Signature,
}

/// What a held press is dragging. One at a time: `mouseDown:` clears it
/// before deciding what the press started, `mouseUp:` clears it again.
enum Drag {
    /// The sidebar's divider.
    Divider,
    /// The divider between the text and the page beside it.
    PreviewDivider,
    /// The terminal panel's top edge.
    Terminal,
    /// The editor's scrollbar thumb: where on the thumb the press landed,
    /// so the thumb does not jump under the pointer.
    Scrollbar(f32),
    /// Along a file history's timeline: the version under the pointer.
    Timeline,
    /// A tab across the strip, by its current index.
    Tab(usize),
    /// The Explorer's rows onto a folder: see `tree_drag.rs`.
    Tree(TreeDrag),
    /// Across the Source Control diff, selecting its lines.
    DiffLines,
    /// A press that began in the text, the only kind of drag that selects.
    Select {
        /// What it selects in.
        unit: SelectUnit,
        /// What the press itself selected, which a drag never shrinks below.
        pressed: std::ops::Range<usize>,
        /// An Option-press: the corner a box selection starts from, and
        /// whether the pointer has left that cell yet. Until it has, the
        /// press is a click that added a caret.
        boxed: Option<(crate::text::buffer::BoxCorner, bool)>,
        /// Where the pointer last was. Kept because a pointer held still
        /// past the edge sends no events, and the view still has to keep
        /// scrolling under it.
        point: Option<(f32, f32)>,
    },
}

pub struct Ivars {
    /// Scripted NSEvents have timestamp zero. Do not let physical input alter
    /// fixtures when AppKit temporarily makes an automated window key.
    testing: bool,
    state: RefCell<State>,
    /// Input has changed something that is not on screen yet.
    ///
    /// Outside the `RefCell` on purpose. Asking for a redraw is what every
    /// path does when it cannot do anything else, including the path taken
    /// because the state is already borrowed, so it must not need a borrow.
    needs_redraw: Cell<bool>,
    /// The last frame drew a spinner or a progress bar, so the display
    /// link keeps drawing (at a gentler pace) until one draws none.
    animating: Cell<bool>,
    /// Set while `keyDown:` is handing an event to the input system. Text
    /// that arrives then is a keystroke, and `keyDown:` redraws and times it.
    /// Text that arrives at any other moment (the emoji picker, dictation, a
    /// text replacement) has to get itself onto the screen.
    in_key_down: Cell<bool>,
    /// Delay nested redraw requests until the outer key handler can attach
    /// its input timestamp to the changed frame.
    handling_key: Cell<bool>,
    /// Set while the terminal is half way through a change that is put
    /// back before anyone should see it (a session started for the phone):
    /// `pump` draws nothing until it is.
    holding_frame: Cell<bool>,
    /// Native self-test guard against drawing an unmeasured intermediate frame.
    draws_during_key_handler: Cell<u64>,
    /// Watcher changes (tree, git) and a window size that arrived while the
    /// state was borrowed, from a main-queue block run inside a modal loop.
    /// The display link applies them on its next tick.
    deferred_change: Cell<(bool, bool)>,
    deferred_size: Cell<Option<NSSize>>,
    /// Paused whenever there is nothing to draw, so an idle editor does not
    /// wake the CPU 120 times a second. Outside the state so it can be
    /// resumed while the state is borrowed.
    display_link: std::cell::OnceCell<Retained<CADisplayLink>>,
    /// Scrolling left over from the last event, in lines, for the views
    /// that scroll by whole lines, and which one it belongs to: a rest
    /// built up over the terminal is not paid out in the Git list.
    wheel_rest: Cell<(Option<WheelTarget>, f64)>,
}

/// A view that scrolls by whole lines under the wheel.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WheelTarget {
    Readme,
    Terminal,
    Review,
    Git,
}

define_class!(
    // SAFETY:
    // - NSView has no subclassing requirements beyond being used on the main
    //   thread, which `thread_kind` enforces.
    // - EditorView does not implement Drop.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrcEditorView"]
    #[ivars = Ivars]
    struct EditorView;

    impl EditorView {
        /// A blink toggle, armed by the frame before it.
        #[unsafe(method(caretBlink:))]
        fn caret_blink(&self, _sender: Option<&AnyObject>) {
            self.request_redraw();
            self.pump();
        }

        /// The menu bar item's Show crc.
        #[unsafe(method(statusItemShow:))]
        fn status_item_show_action(&self, _sender: Option<&AnyObject>) {
            self.status_item_show();
        }

        /// A workspace's row in the menu bar item's menu, by the id it
        /// carries.
        #[unsafe(method(statusItemPick:))]
        fn status_item_pick_action(&self, sender: Option<&NSMenuItem>) {
            let id = sender
                .and_then(|item| item.representedObject())
                .and_then(|object| object.downcast::<NSString>().ok())
                .map(|id| id.to_string());
            match id {
                Some(id) => self.status_item_pick(&id),
                None => self.status_item_show(),
            }
        }

        /// An idle snapshot fell due with no frame to notice it.
        #[unsafe(method(historyTick:))]
        fn history_tick_fired(&self, _sender: Option<&AnyObject>) {
            self.history_tick();
        }

        #[unsafe(method(acceptsFirstResponder))]
        fn accepts_first_responder(&self) -> bool {
            true
        }

        /// Top-left origin, y increasing downward, matching the coordinate
        /// space the layout and the shader already use.
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }

        /// One tracking area covering the view, rebuilt whenever it resizes.
        /// Without it the window never hears about the pointer moving, which
        /// is why nothing could react to hover.
        #[unsafe(method(updateTrackingAreas))]
        fn update_tracking_areas(&self) {
            let _: () = unsafe { msg_send![super(self), updateTrackingAreas] };
            let existing = self.trackingAreas();
            for area in existing.iter() {
                self.removeTrackingArea(&area);
            }
            let options = NSTrackingAreaOptions::MouseEnteredAndExited
                | NSTrackingAreaOptions::MouseMoved
                | NSTrackingAreaOptions::ActiveInKeyWindow
                | NSTrackingAreaOptions::InVisibleRect;
            let area = unsafe {
                NSTrackingArea::initWithRect_options_owner_userInfo(
                    NSTrackingArea::alloc(),
                    self.visibleRect(),
                    options,
                    Some(self),
                    None,
                )
            };
            self.addTrackingArea(&area);
        }

        #[unsafe(method(mouseMoved:))]
        fn mouse_moved(&self, event: &NSEvent) {
            let _jank = crate::platform::jank::enter("mouseMoved");
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            self.note_hover(point.x as f32, point.y as f32);
            self.terminal_link_hover(point.x as f32, point.y as f32, event.modifierFlags());
            self.terminal_mouse_hover(event, point.x as f32, point.y as f32);
        }

        #[unsafe(method(mouseExited:))]
        fn mouse_exited(&self, _event: &NSEvent) {
            self.note_hover(f32::NAN, f32::NAN);
            self.terminal_link_hover(f32::NAN, f32::NAN, NSEventModifierFlags::empty());
        }

        /// Command pressed or let go over a terminal: the link under the
        /// pointer shows, or stops showing, without the pointer moving.
        #[unsafe(method(flagsChanged:))]
        fn flags_changed(&self, event: &NSEvent) {
            // A test instance's pointer is where its script last put it.
            let point = if self.ivars().testing {
                (event.timestamp() == 0.0)
                    .then(|| self.state().map(|state| state.selftest_pointer))
                    .flatten()
            } else {
                self.window().map(|window| {
                    let at = self.convertPoint_fromView(window.mouseLocationOutsideOfEventStream(), None);
                    (at.x, at.y)
                })
            };
            if let Some((x, y)) = point {
                self.terminal_link_hover(x as f32, y as f32, event.modifierFlags());
            }
            // Option pressed or let go with rows of the Explorer held: the
            // drop would copy, or move again.
            if !self.ivars().testing || event.timestamp() == 0.0 {
                self.tree_drag_flags(event.modifierFlags());
            }
            let _: () = unsafe { msg_send![super(self), flagsChanged: event] };
        }

        /// The tooltip of the control under `point`, asked by AppKit once
        /// the pointer has rested on one of the rectangles added in
        /// `resetCursorRects`.
        #[unsafe(method_id(view:stringForToolTip:point:userData:))]
        fn tool_tip(
            &self,
            _view: &NSView,
            _tag: isize,
            point: NSPoint,
            _data: *mut std::ffi::c_void,
        ) -> Retained<NSString> {
            let text = self
                .state()
                .and_then(|state| {
                    let at = layout::hotspot_at(&state.hotspots, point.x as f32, point.y as f32)?;
                    state.hotspots[at].tip.clone()
                })
                .unwrap_or_default();
            // A signed commit on the blame heat strip is checked the first
            // time its tooltip shows.
            self.check_heat_tip(&text);
            NSString::from_str(&text)
        }

        #[unsafe(method(keyDown:))]
        fn key_down(&self, event: &NSEvent) {
            let _jank = crate::platform::jank::enter("keyDown");
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            // Timestamp before any of our own work, so nothing we do hides
            // inside the measurement.
            let started = Instant::now();
            // Escape gives up a terminal tab being dragged along its strip
            // or onto a pane, and is spent: the shell under it hears nothing.
            if event.keyCode() == 53 && self.cancel_terminal_tab_drag() {
                return;
            }
            // And a drag in the Explorer: nothing moves.
            if event.keyCode() == 53 && self.cancel_tree_drag() {
                return;
            }
            // Mid-composition every key belongs to the input method: arrows
            // move through its candidates, Return commits, Escape cancels.
            // Acting on them here as well would move the caret out from
            // under the text being composed.
            self.ivars().handling_key.set(true);
            let Some(composing) = self.state().map(|state| state.marked.is_some()) else {
                return;
            };
            let changed = if composing {
                self.interpret(event)
            } else {
                self.handle_key(event)
            };
            self.ivars().handling_key.set(false);
            if changed {
                let Some(edited) = self.state().map(|state| state.docs.active().has_pending_edits()) else {
                    return;
                };
                self.lsp_after_key(edited);
                self.reparse();
                self.note_input(started);
                self.pump();
            }
        }

        #[unsafe(method(mouseDown:))]
        fn mouse_down(&self, event: &NSEvent) {
            let _jank = crate::platform::jank::enter("mouseDown");
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            let started = Instant::now();
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let (x, y) = (point.x as f32, point.y as f32);
            // The control under the press shows it is held.
            layout::set_pointer(Some((x, y)));
            layout::set_pressed(Some((x, y)));
            if self.state().is_some_and(|state| layout::hotspot_at(&state.hotspots, x, y).is_some()) {
                self.request_redraw();
            }
            let chrome = self.chrome();
            // A press only starts a text selection if it lands in the text.
            if let Some(mut state) = self.state_mut() {
                state.drag = None;
                state.terminal.tab_drag = None;
            }
            // A press anywhere but the grid commits the cell being edited,
            // then goes on as it would have; the grid's own press sorts out
            // whether it landed on the field.
            if self.state().is_some_and(|state| state.cell_edit.is_some())
                && !chrome.text.contains(x, y)
            {
                self.commit_cell_edit(None);
            }
            // A press anywhere but the table's strip closes the Query field,
            // its text kept; the strip's own controls are sorted out below.
            if self.state().is_some_and(|state| state.query.is_some())
                && !chrome.response.is_some_and(|strip| strip.contains(x, y))
            {
                if let Some(mut state) = self.state_mut() {
                    query::close_query_field(&mut state);
                }
                if let Some(window) = self.window() {
                    window.invalidateCursorRectsForView(self);
                }
            }
            // The peek at a Git change takes a click on it; a click anywhere
            // else closes it and goes on as it would have.
            let peek = {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                let click = changes::peek_click(&state, x, y);
                if click.is_none() {
                    state.peek = None;
                }
                click
            };
            if let Some(click) = peek {
                self.peek_action(click);
                return;
            }

            // The MCP page owns the editor column while it is open.
            let mcp_page_action = {
                let Some(state) = self.state() else {
                    return;
                };
                (mcp_details(&state)
                    && state.palette.is_none()
                    && details_rect(&chrome).contains(x, y))
                .then(|| state.mcp.hit(x, y))
            };
            if let Some(action) = mcp_page_action {
                if let Some(action) = action {
                    self.mcp_action(action);
                }
                return;
            }
            // And the Settings page.
            let settings_action = {
                let Some(state) = self.state() else {
                    return;
                };
                (column_of(&state) == Column::Settings
                    && state.palette.is_none()
                    && details_rect(&chrome).contains(x, y))
                .then(|| state.settings_page.hit(x, y))
            };
            if let Some(action) = settings_action {
                if let Some(action) = action {
                    self.settings_action(action);
                }
                return;
            }
            // The scrollbar thumb, before anything that treats a press in
            // the text as a caret placement. A press on the track outside
            // the thumb brings the thumb to the pointer.
            {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                let plain = state.palette.is_none() && !state.git_open && state.goto.is_none();
                let m = state.renderer.atlas.metrics;
                let track = layout::scrollbar_track(chrome.text);
                let thumb = layout::scrollbar_thumb(state.docs.active(), chrome.text, m.line_height);
                if plain && let Some(thumb) = thumb && track.contains(x, y) {
                    let rows = chrome.text.rows(m.line_height);
                    let grab = if thumb.contains(x, y) {
                        y - thumb.y
                    } else {
                        let line = layout::scrollbar_line_at(
                            state.docs.active(),
                            chrome.text,
                            m.line_height,
                            y - thumb.height / 2.0,
                        );
                        state.docs.active_mut().scroll_to(line, rows);
                        thumb.height / 2.0
                    };
                    state.drag = Some(Drag::Scrollbar(grab));
                    drop(state);
                    self.request_redraw();
                    self.pump();
                    return;
                }
            }
            // Anywhere but the sidebar takes the keyboard from the tree, and
            // the terminal has it exactly when the press is in the terminal.
            {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                if !chrome.sidebar.is_some_and(|rect| rect.contains(x, y))
                    || !sidebar::explorer_showing(&state)
                {
                    state.sidebar_keys = false;
                }
                state.terminal.focus = chrome.terminal.is_some_and(|rect| rect.contains(x, y));
                // A program told of focus hears it went before any press.
                let key = self.key_window();
                terminal::report_focus(&mut state, key);
            }

            // Clicking away from a half-typed accent abandons it, here and in
            // the input system, which would otherwise finish it wherever the
            // caret went.
            let Some(composing) = self.state_mut().map(|mut state| state.marked.take().is_some()) else {
                return;
            };
            if composing && let Some(context) = self.inputContext() {
                context.discardMarkedText();
            }

            // Control-click is a right click. AppKit turns it into one inside
            // NSView's own mouseDown:, which this override replaces.
            if event.modifierFlags().contains(NSEventModifierFlags::Control) {
                // A program in the terminal that asked for the mouse hears
                // it as the right button.
                if self.terminal_mouse_press(event, x, y, crate::term::mouse::Button::Right) {
                    return;
                }
                // Asked through the runtime, as AppKit itself would ask.
                let menu: Option<Retained<NSMenu>> =
                    unsafe { msg_send![self, menuForEvent: event] };
                if let Some(menu) = menu {
                    crate::platform::jank::modal(|| {
                        NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self)
                    });
                }
                return;
            }

            if self.state().is_some_and(|state| state.palette.is_some()) {
                self.palette_click(x, y);
                return;
            }
            // A click anywhere else is the end of a name being typed: kept
            // if there is one, dropped if the field is empty. A click on the
            // tree itself goes no further, so the row it hit cannot shift
            // under it as the field disappears.
            if self.state().is_some_and(|state| state.sidebar_edit.is_some()) {
                self.finish_sidebar_edit(true);
                if chrome.sidebar.is_some_and(|rect| rect.contains(x, y)) {
                    return;
                }
            }
            if self.state().is_some_and(|state| state.agents_edit.is_some()) {
                self.finish_agents_edit(true);
                if chrome.sidebar.is_some_and(|rect| rect.contains(x, y)) {
                    return;
                }
            }
            let hit = {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                frame_of(&mut state).hit(x, y).cloned()
            };
            match hit {
                Some(Hit::ToolbarSidebar) => {
                    self.action_toggle_sidebar(sel!(toggleSidebar:), None);
                    return;
                }
                Some(Hit::ToolbarProject) => {
                    let menu = project_menu(self);
                    if self.ivars().testing {
                        // A real AppKit popup starts its own event loop; the
                        // script cannot send its next step until it returns.
                        if let Some(mut state) = self.state_mut() {
                            state.project_menu_requested = true;
                        }
                    } else {
                        crate::platform::jank::modal(|| {
                            NSMenu::popUpContextMenu_withEvent_forView(&menu, event, self)
                        });
                    }
                    return;
                }
                Some(Hit::ToolbarSearch) => {
                    self.open_palette();
                    return;
                }
                // The divider's grab reaches into the text, over the first
                // cell of the gutter: a change's mark there is clicked, as
                // its pointer, drawn over the divider's, says.
                Some(Hit::SidebarDivider)
                    if let Some(line) = self
                        .state()
                        .and_then(|state| changes::change_bar_under(&state, event, x, y)) =>
                {
                    self.click_change_bar(line);
                    return;
                }
                // And the blame heat strip, where no change bar took it.
                Some(Hit::SidebarDivider)
                    if let Some(line) = self
                        .state()
                        .and_then(|state| git_menu::heat_under(&state, event, x, y)) =>
                {
                    self.click_heat(line);
                    return;
                }
                // Grabbing the divider starts a resize rather than anything else.
                Some(Hit::SidebarDivider) => {
                    if let Some(mut state) = self.state_mut() {
                        state.drag = Some(Drag::Divider);
                    }
                    return;
                }
                Some(Hit::PreviewDivider) => {
                    if let Some(mut state) = self.state_mut() {
                        state.drag = Some(Drag::PreviewDivider);
                    }
                    return;
                }
                Some(Hit::Activity(index)) => {
                    self.activate(index);
                    return;
                }
                Some(Hit::Breadcrumb(index)) => {
                    self.breadcrumb_menu(index, event);
                    return;
                }
                Some(Hit::SidebarAction(slot)) => {
                    match slot {
                        0 => { if self.new_file() { self.request_redraw(); self.pump(); } }
                        1 => { if self.new_folder() { self.request_redraw(); self.pump(); } }
                        2 => self.collapse_tree(),
                        _ => self.refresh_tree(),
                    }
                    return;
                }
                Some(Hit::ResponseSegment(index)) => {
                    self.response_select(index);
                    return;
                }
                Some(Hit::ToolbarTerminal) => {
                    let _: () = unsafe { msg_send![self, toggleTerminal: None::<&AnyObject>] };
                    return;
                }
                Some(Hit::ToolbarInspector) => {
                    self.toggle_inspector();
                    return;
                }
                Some(Hit::ToolbarMode(surface)) => {
                    self.set_surface(surface);
                    return;
                }
                Some(Hit::TerminalDivider) => {
                    if let Some(mut state) = self.state_mut() {
                        state.drag = Some(Drag::Terminal);
                    }
                    return;
                }
                Some(Hit::TerminalTab(index)) => {
                    // Shown, and held: the press may become a drag to
                    // another place along the strip, or onto a pane.
                    self.terminal_tab_pressed(index, x, y);
                    return;
                }
                Some(Hit::TerminalClose(index)) => {
                    if let Some(mut state) = self.state_mut() {
                        state.terminal.close_tab(index);
                    }
                    self.after_terminal_layout();
                    return;
                }
                Some(Hit::TerminalNew) => {
                    self.spawn_terminal(false);
                    return;
                }
                Some(Hit::TerminalMaximize) => {
                    self.toggle_terminal_maximized();
                    return;
                }
                Some(Hit::TerminalHide)
                    if self
                        .state()
                        .is_some_and(|state| state.surface == Surface::Agents) =>
                {
                    self.set_surface(Surface::Editor);
                    return;
                }
                Some(Hit::TerminalHide) => {
                    if let Some(mut state) = self.state_mut() {
                        state.terminal.open = false;
                        state.terminal.focus = false;
                    }
                    self.after_terminal_layout();
                    return;
                }
                Some(Hit::Terminal) => {
                    // Its find bar stays open with its matches; typing
                    // goes to the terminal again, and filter mode's list,
                    // which only the bar's keys move, goes.
                    if let Some(mut state) = self.state_mut()
                        && let Some(bar) = state.find.as_mut().filter(|b| b.terminal.is_some())
                    {
                        bar.has_keys = false;
                        if let Some(find) = bar.terminal.as_mut() {
                            find.filter = None;
                        }
                    }
                    self.terminal_press(event, x, y);
                    return;
                }
                Some(Hit::ConflictMode(side)) => {
                    self.set_conflict_side(side);
                    return;
                }
                Some(Hit::TableMode(grid)) => {
                    self.set_table_mode(grid);
                    return;
                }
                Some(Hit::TableQuery) => {
                    self.toggle_query_field();
                    return;
                }
                Some(Hit::TableQueryField) => {
                    self.query_field_press(x);
                    return;
                }
                Some(Hit::TableRun) => {
                    self.run_query();
                    return;
                }
                Some(Hit::TableBack) => {
                    self.query_back();
                    return;
                }
                Some(Hit::TableExport) => {
                    self.query_export();
                    return;
                }
                // A click on the grid selects a cell, not a place in the
                // text behind it; two open the cell.
                Some(Hit::TableBody) => {
                    self.table_press(x, y, event.clickCount());
                    return;
                }
                Some(Hit::ConflictStep(forward)) => {
                    self.step_conflict(forward, false);
                    return;
                }
                Some(Hit::ConflictResolve) => {
                    self.mark_conflict_resolved();
                    return;
                }
                Some(Hit::ConflictTake(index, take)) => {
                    self.take_conflict(index, take);
                    return;
                }
                // The columns are a view of the file: a click goes back to
                // the file, at the line clicked.
                Some(Hit::Text) if self.state().is_some_and(|state| side_by_side(&state)) => {
                    let line = {
                        let Some(mut state) = self.state_mut() else {
                            return;
                        };
                        let total = state.docs.active().rope.len_lines();
                        let text = chrome.text;
                        active_conflicts_mut(&mut state).and_then(|view| {
                            crate::platform::conflicts::side_line_at(view, total, text, x, y)
                        })
                    };
                    self.set_conflict_side(false);
                    if let Some(line) = line {
                        self.caret_to_line(line);
                    }
                    return;
                }
                Some(Hit::ReviewAccept) => {
                    self.claude_decide(true);
                    return;
                }
                Some(Hit::ReviewReject) => {
                    self.claude_decide(false);
                    return;
                }
                Some(Hit::IssueStartTask) => {
                    self.issue_start_task();
                    return;
                }
                Some(Hit::IssueOpenGitHub) => {
                    self.issue_open_on_github();
                    return;
                }
                Some(Hit::ScrubOlder) => {
                    self.step_history(scrub::Step::Older);
                    return;
                }
                Some(Hit::ScrubNewer) => {
                    self.step_history(scrub::Step::Newer);
                    return;
                }
                Some(Hit::ScrubClose) => {
                    self.close_history();
                    return;
                }
                Some(Hit::ScrubFilter) => {
                    self.cycle_history_filter();
                    return;
                }
                Some(Hit::ScrubCompare) => {
                    self.toggle_history_compare();
                    return;
                }
                Some(Hit::ScrubRestore) => {
                    self.restore_version();
                    return;
                }
                Some(Hit::ScrubTrack) => {
                    if let Some(mut state) = self.state_mut() {
                        state.drag = Some(Drag::Timeline);
                    }
                    self.scrub_track_at(x);
                    return;
                }
                // A review draws a diff, not its text: there is no caret
                // to place in it.
                Some(Hit::Text) if self.state().is_some_and(|state| active_review(&state).is_some()) => {
                    return;
                }
                Some(Hit::Tab(index)) => {
                    {
                        let Some(mut state) = self.state_mut() else {
                            return;
                        };
                        state.mcp.details = false;
                        state.settings_page.open = false;
                        state.drag = Some(Drag::Tab(index));
                    }
                    self.tab_click(x);
                    return;
                }
                Some(Hit::TabClose(_)) => {
                    if let Some(mut state) = self.state_mut() {
                        state.drag = None;
                    }
                    self.tab_click(x);
                    return;
                }
                Some(Hit::TabStrip) => {
                    if event.clickCount() >= 2 {
                        let Some(mut state) = self.state_mut() else {
                            return;
                        };
                        state.docs.push(Buffer::new());
                        reveal_active_tab(&mut state);
                        drop(state);
                        self.sync_title();
                        self.request_redraw();
                        self.pump();
                    }
                    return;
                }
                Some(Hit::Find) => {
                    let rect = chrome.find.or_else(|| {
                        self.state()
                            .and_then(|state| terminal::find_rect(&state, &chrome))
                    });
                    if let Some(rect) = rect {
                        self.find_click(x, y, rect);
                    }
                    return;
                }
                Some(Hit::FindFilter) => {
                    self.toggle_terminal_filter();
                    return;
                }
                Some(Hit::FindFilterRow(n)) => {
                    let row = self.state().and_then(|state| {
                        let find = state.find.as_ref()?.terminal.as_ref()?;
                        let visible = terminal::filter_visible(&state);
                        let first = crate::platform::terminal::filter_first(
                            find.filter?.scroll,
                            find.rows.len(),
                            visible,
                        );
                        Some(first + n)
                    });
                    self.terminal_filter_pick(row);
                    return;
                }
                // Between its rows, the list keeps the press from the
                // screen under it.
                Some(Hit::FindFilterList) => return,
                Some(Hit::Pane(index)) => {
                    // The click gives the pane the keyboard and then lands
                    // in it as a click in the focused pane would.
                    self.focus_pane(index);
                    let _: () = unsafe { msg_send![self, mouseDown: event] };
                    return;
                }
                Some(Hit::Text) => {
                    // The lightbulb in place of the caret line's number.
                    let on_bulb = {
                        let Some(state) = self.state() else {
                            return;
                        };
                        let (tx, ty) = chrome_of(&state).to_text(x, y);
                        let buffer = state.docs.active();
                        state.lsp.bulb.as_ref().is_some_and(|b| {
                            (b.buffer, b.caret) == (buffer.id(), buffer.cursor()) && b.shows()
                        }) && layout::bulb_at(buffer, &state.renderer.atlas, tx, ty)
                    };
                    if on_bulb {
                        self.quick_fix();
                        return;
                    }
                    // The fold chevron beside a line number.
                    let fold = {
                        let Some(state) = self.state() else {
                            return;
                        };
                        let (tx, ty) = chrome_of(&state).to_text(x, y);
                        layout::fold_chevron_at(state.docs.active(), &state.renderer.atlas, tx, ty)
                    };
                    if let Some(line) = fold {
                        self.toggle_fold(Some(line));
                        return;
                    }
                    // A change's mark at the gutter's left edge.
                    let bar = self
                        .state()
                        .and_then(|state| changes::change_bar_under(&state, event, x, y));
                    if let Some(line) = bar {
                        self.click_change_bar(line);
                        return;
                    }
                    // The blame heat strip beside it: File History at the
                    // commit, for a Command click or where no bar was.
                    let heat = self
                        .state()
                        .and_then(|state| git_menu::heat_under(&state, event, x, y));
                    if let Some(line) = heat {
                        self.click_heat(line);
                        return;
                    }
                }
                Some(Hit::StatusBranch) | Some(Hit::GitBranch) => {
                    self.open_branch_picker(BranchIntent::Switch);
                    return;
                }
                Some(Hit::StatusAction) => {
                    self.status_action();
                    return;
                }
                Some(Hit::GitRepo) => {
                    self.open_repo_picker();
                    return;
                }
                Some(Hit::SidebarRow(_))
                | Some(Hit::Status)
                | Some(Hit::Git(_))
                | Some(Hit::GitRow(_))
                | Some(Hit::GitToggle(_))
                | Some(Hit::Search(_))
                | Some(Hit::SearchRow(_))
                | None => {}
            }

            if chrome.toolbar.contains(x, y) {
                // The top bar stands in for the hidden title bar, so a
                // double-click on it does what the system setting says.
                if event.clickCount() == 2 {
                    if let Some(window) = self.window() {
                        match title_bar_double_click() {
                            TitleBarDoubleClick::Zoom => window.performZoom(None),
                            TitleBarDoubleClick::Minimize => window.performMiniaturize(None),
                            TitleBarDoubleClick::Nothing => {}
                        }
                    }
                    return;
                }
                if x > 120.0 && let Some(window) = self.window() {
                    window.performWindowDragWithEvent(event);
                }
                return;
            }

            if let Some(rect) = chrome.inspector
                && rect.contains(x, y)
            {
                self.inspector_click(event, x, y);
                return;
            }

            // In Flows the list and the page are all there is.
            if self
                .state()
                .is_some_and(|state| state.surface == Surface::Flows)
            {
                self.flows_click(x, y);
                return;
            }

            // A click in the sidebar body is a tree action, not a caret move.
            if let Some(rect) = chrome.sidebar
                && rect.contains(x, y)
            {
                if self
                    .state()
                    .is_some_and(|state| state.surface == Surface::Agents)
                {
                    self.agents_click(event, x, y);
                    return;
                }
                if self.state().is_some_and(|state| state.git_open) {
                    self.git_click(rect, x, y);
                    return;
                }
                if self.state().is_some_and(|state| state.search_open) {
                    if !self.search_click(rect, x, y) {
                        // Off every control: the keys go back to the
                        // document, as a click in it would take them.
                        if let Some(mut state) = self.state_mut() {
                            state.search_focus = None;
                        }
                        self.request_redraw();
                    }
                    return;
                }
                if self.state().is_some_and(|state| state.mcp.open) {
                    self.mcp_click(x, y);
                    return;
                }
                self.tree_press(event, x, y, rect);
                return;
            }

            if chrome.text.contains(x, y) && self.state().is_some_and(|state| diffing(&state)) {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                if let Some(hunk) = state.git.hunk_action_at(chrome.text, x, y) {
                    state.git.stage_hunk(hunk);
                } else if let Some(line) = state.git.diff_line_at(chrome.text, y) {
                    // A row puts the cursor on it; shift-click or a drag
                    // selects the lines between, for Space to stage.
                    let extend = event.modifierFlags().contains(NSEventModifierFlags::Shift);
                    state.git.set_diff_cursor(line, extend);
                    state.git_focus = false;
                    state.drag = Some(Drag::DiffLines);
                }
                drop(state);
                self.request_redraw();
                self.resume_display_link();
                self.pump();
                if let Some(window) = self.window() {
                    window.invalidateCursorRectsForView(self);
                }
                return;
            }

            // Everything that is not text stops here: the find bar, the
            // padding above the first line, the status line. A click on
            // chrome used to fall through and move the caret behind it.
            if !chrome.text.contains(x, y) {
                return;
            }
            {
                let hit = {
                    let Some(state) = self.state() else {
                        return;
                    };
                    (state.docs.is_home() && state.palette.is_none() && !state.git_open)
                        .then(|| state.home_hits.iter().find(|h| h.rect.contains(x, y)).cloned())
                        .flatten()
                };
                if let Some(hit) = hit {
                    match hit.action {
                        layout::HomeAction::OpenFolder => {
                            self.open_folder();
                        }
                        layout::HomeAction::NewFile => {
                            self.new_file();
                        }
                        layout::HomeAction::FindFile => self.open_palette(),
                        layout::HomeAction::OpenProject(path) => {
                            self.load_folder_path(&path.to_string_lossy());
                        }
                        layout::HomeAction::OpenFiles(paths) => {
                            for path in paths {
                                self.run_pick(Pick::File(path));
                            }
                        }
                        layout::HomeAction::ShowRepo(path) => {
                            self.select_repo(&path);
                            self.set_sidebar_view(true);
                        }
                        layout::HomeAction::ShowTerminal(index) => {
                            if let Some(mut state) = self.state_mut() {
                                state.terminal.active = index.min(state.terminal.tabs.len().saturating_sub(1));
                            }
                            self.open_terminal(false);
                        }
                        layout::HomeAction::RunCall(path) => {
                            self.run_pick(Pick::File(path));
                            self.run_mcp_call();
                        }
                        layout::HomeAction::RestartToUpdate => self.restart(true),
                        layout::HomeAction::Restart => self.restart(false),
                    }
                    self.request_redraw();
                    self.pump();
                    return;
                }
            }

            // The find bar stays open with its matches, but typing now goes
            // to the document the press put the caret in.
            if let Some(mut state) = self.state_mut()
                && let Some(bar) = &mut state.find
            {
                bar.has_keys = false;
            }
            self.text_press(event, started);
        }

        #[unsafe(method(mouseDragged:))]
        fn mouse_dragged(&self, event: &NSEvent) {
            let _jank = crate::platform::jank::enter("mouseDragged");
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            layout::set_pointer(Some((point.x as f32, point.y as f32)));
            if self.terminal_mouse_drag(event, point.x as f32, point.y as f32) {
                return;
            }
            // A terminal tab held: along its strip or onto a pane, and
            // nothing else.
            if self.terminal_tab_dragged(point.x as f32, point.y as f32) {
                return;
            }
            // A divider between two terminal panes held: it follows.
            if self.terminal_divider_dragged(point.x as f32, point.y as f32) {
                return;
            }

            if let Some(mut state) = self.state_mut()
                && let Some(drag) = &mut state.agents.drag
            {
                drag.y = point.y as f32;
                drag.active |= (drag.y - drag.start_y).abs() > 4.0;
                drop(state);
                self.request_redraw();
                self.pump();
                return;
            }
            let moved = {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                if let Some(Drag::Tab(from)) = state.drag {
                    let x = point.x as f32;
                    let to = state.tab_hits.iter().find(|h| x >= h.x0 && x < h.x1).map(|h| h.index);
                    if let Some(to) = to && state.docs.move_tab(from, to) {
                        state.drag = Some(Drag::Tab(to));
                        true
                    } else { false }
                } else { false }
            };
            if moved {
                self.request_redraw();
                self.pump();
                return;
            }
            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::Tab(_)))) { return; }
            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::Timeline))) {
                self.scrub_track_at(point.x as f32);
                return;
            }
            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::DiffLines))) {
                let chrome = self.chrome();
                if let Some(mut state) = self.state_mut() {
                    let y = (point.y as f32).clamp(chrome.text.y, chrome.text.y + chrome.text.height - 1.0);
                    if let Some(line) = state.git.diff_line_at(chrome.text, y)
                        && line != state.git.diff_cursor
                    {
                        state.git.set_diff_cursor(line, true);
                    }
                }
                self.request_redraw();
                self.pump();
                return;
            }

            let Some(grab) = self.state().map(|state| match state.drag {
                Some(Drag::Scrollbar(grab)) => Some(grab),
                _ => None,
            }) else {
                return;
            };
            if let Some(grab) = grab {
                let chrome = self.chrome();
                {
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    let m = state.renderer.atlas.metrics;
                    let rows = chrome.text.rows(m.line_height);
                    let line = layout::scrollbar_line_at(
                        state.docs.active(),
                        chrome.text,
                        m.line_height,
                        point.y as f32 - grab,
                    );
                    state.docs.active_mut().scroll_to(line, rows);
                }
                self.request_redraw();
                self.pump();
                return;
            }

            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::Tree(_)))) {
                self.tree_drag_moved(point.x as f32, point.y as f32, event.modifierFlags());
                // Out of the window it is the system's to carry on.
                self.tree_drag_leaves(event, point.x as f32, point.y as f32);
                return;
            }

            if self.state().is_some_and(|state| state.terminal.selecting().is_some()) {
                self.terminal_drag(point.x as f32, point.y as f32);
                return;
            }

            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::Terminal))) {
                let chrome = self.chrome();
                {
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    // From the pointer down to the status line, and never
                    // so tall that the editor loses its tabs and a few lines.
                    // A maximized panel has a height of its own again.
                    let bottom = chrome.status.y;
                    let top = chrome.toolbar.y + chrome.toolbar.height;
                    state.terminal.height = crate::platform::terminal::fit_height(
                        bottom - point.y as f32,
                        bottom - top,
                    );
                    state.terminal.maximized = false;
                }
                self.after_terminal_layout();
                return;
            }

            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::PreviewDivider))) {
                {
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    let chrome = chrome_of(&state);
                    if let Some(page) = chrome.preview {
                        let column = page.x + page.width - chrome.text.x;
                        if column > 0.0 {
                            let text = (point.x as f32 - chrome.text.x) / column;
                            state.preview_share = (1.0 - text).clamp(0.0, 1.0);
                        }
                    }
                }
                self.request_redraw();
                self.pump();
                return;
            }

            if self.state().is_some_and(|state| matches!(state.drag, Some(Drag::Divider))) {
                {
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    state.sidebar_width =
                        (point.x as f32).clamp(SIDEBAR_MIN, SIDEBAR_MAX);
                }
                self.request_redraw();
                self.pump();
                return;
            }

            // Only a drag that began in the text selects. One that began on a
            // tab or a sidebar row and wandered over the editor used to select
            // from the old caret to the pointer, in whatever had just opened.
            if let Some(mut state) = self.state_mut() {
                let Some(Drag::Select { point: at, .. }) = &mut state.drag else {
                    return;
                };
                *at = Some((point.x as f32, point.y as f32));
            }
            self.drag_select();
            self.request_redraw();
            self.pump();
        }

        /// The right and middle buttons go to a program in the terminal
        /// that asked for the mouse; otherwise the right one is the menu,
        /// as NSView makes it.
        #[unsafe(method(rightMouseDown:))]
        fn right_mouse_down(&self, event: &NSEvent) {
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let right = crate::term::mouse::Button::Right;
            if !self.terminal_mouse_press(event, point.x as f32, point.y as f32, right) {
                let _: () = unsafe { msg_send![super(self), rightMouseDown: event] };
            }
        }

        #[unsafe(method(rightMouseDragged:))]
        fn right_mouse_dragged(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            self.terminal_mouse_drag(event, point.x as f32, point.y as f32);
        }

        #[unsafe(method(rightMouseUp:))]
        fn right_mouse_up(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            if !self.terminal_mouse_release(event, point.x as f32, point.y as f32) {
                let _: () = unsafe { msg_send![super(self), rightMouseUp: event] };
            }
        }

        #[unsafe(method(otherMouseDown:))]
        fn other_mouse_down(&self, event: &NSEvent) {
            if self.ivars().testing && event.timestamp() != 0.0 { return; }
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            let middle = crate::term::mouse::Button::Middle;
            if event.buttonNumber() != 2
                || !self.terminal_mouse_press(event, point.x as f32, point.y as f32, middle)
            {
                let _: () = unsafe { msg_send![super(self), otherMouseDown: event] };
            }
        }

        #[unsafe(method(otherMouseDragged:))]
        fn other_mouse_dragged(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            self.terminal_mouse_drag(event, point.x as f32, point.y as f32);
        }

        #[unsafe(method(otherMouseUp:))]
        fn other_mouse_up(&self, event: &NSEvent) {
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            if !self.terminal_mouse_release(event, point.x as f32, point.y as f32) {
                let _: () = unsafe { msg_send![super(self), otherMouseUp: event] };
            }
        }

        /// Builds the right-click menu for wherever the click landed.
        ///
        /// Returning a menu from here is all AppKit needs: it handles the
        /// popup, tracking and dismissal, and the items route through the
        /// same responder chain (and the same validateMenuItem:) as the
        /// main menu bar, so nothing is duplicated.
        #[unsafe(method_id(menuForEvent:))]
        fn menu_for_event(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
            self.context_menu(event)
        }

        #[unsafe(method(mouseUp:))]
        fn mouse_up(&self, _event: &NSEvent) {
            let _jank = crate::platform::jank::enter("mouseUp");
            if self.ivars().testing && _event.timestamp() != 0.0 { return; }
            layout::set_pressed(None);
            self.request_redraw();
            let point = self.convertPoint_fromView(_event.locationInWindow(), None);
            self.terminal_mouse_release(_event, point.x as f32, point.y as f32);
            self.terminal_tab_released(point.x as f32, point.y as f32);
            self.terminal_divider_released();
            if let Some(mut state) = self.state_mut()
                && let Some(drag) = state.agents.drag.take()
                && drag.active
            {
                let before = state.agents.drop_before(&drag.id, drag.y);
                if before.as_deref() != Some(drag.id.as_str()) {
                    state.agents.move_before(&drag.id, before.as_deref());
                }
                // Your move shows now, though the pointer is still over
                // the list (which otherwise holds the order still).
                let state = &mut *state;
                state.agents.arrange();
                return;
            }
            // Option as it is now: held, a drag in the Explorer copies.
            self.tree_drag_flags(_event.modifierFlags());
            let drop = {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                // A press that never moved selects nothing.
                state.terminal.end_selecting();
                state.autoscroll_carry = 0.0;
                match state.drag.take() {
                    // A drag in the Explorer let go, or the click that
                    // a press on one of its rows waited to be.
                    Some(Drag::Tree(drag)) => Some(drag),
                    _ => None,
                }
            };
            if let Some(drag) = drop {
                self.tree_release(drag);
            }
        }

        /// A resize cursor over the divider, so it reads as draggable.
        #[unsafe(method(resetCursorRects))]
        fn reset_cursor_rects(&self) {
            let Some(mut state) = self.state_mut() else { return; };
            let chrome = chrome_of(&state);
            let add = |r: Viewport, cursor: &NSCursor| {
                if r.width > 0.0 && r.height > 0.0 {
                    self.addCursorRect_cursor(ns_rect(r), cursor);
                }
            };
            add(state.viewport, &NSCursor::arrowCursor());
            if state.surface == Surface::Editor && state.docs.is_home() && state.palette.is_none() && !state.git_open {
                for hit in &state.home_hits {
                    add(hit.rect, &NSCursor::pointingHandCursor());
                }
            }
            if state.palette.is_some() {
                let count = state.palette_count;
                let rect = layout::palette_rect(state.viewport, count);
                // The field and esc are shared controls: their hotspots
                // are added below, inside the palette.
                let first = state.palette_scroll.min(layout::palette_max_scroll(count, layout::palette_visible_rows(rect)));
                let rows = count.saturating_sub(first).min(layout::palette_visible_rows(rect));
                add(Viewport { x: rect.x + 8.0, y: rect.y + layout::PALETTE_HEADER, width: rect.width - 16.0, height: rows as f32 * layout::PALETTE_ROW }, &NSCursor::pointingHandCursor());
                self.add_hotspot_rects(&state.hotspots, Some(rect));
                return;
            }
            for (hit, rect) in frame_of(&mut state).regions {
                let pointing = matches!(
                    hit,
                    Hit::ToolbarSidebar
                        | Hit::ToolbarProject
                        | Hit::ToolbarSearch
                        | Hit::Activity(_)
                        | Hit::SidebarAction(_)
                        | Hit::Tab(_)
                        | Hit::TabClose(_)
                        | Hit::ResponseSegment(_)
                        | Hit::ReviewAccept
                        | Hit::ReviewReject
                        | Hit::IssueStartTask
                        | Hit::IssueOpenGitHub
                        | Hit::ScrubOlder
                        | Hit::ScrubNewer
                        | Hit::ScrubClose
                        | Hit::ScrubFilter
                        | Hit::ScrubCompare
                        | Hit::ScrubRestore
                        | Hit::ScrubTrack
                        | Hit::ConflictMode(_)
                        | Hit::ConflictStep(_)
                        | Hit::ConflictResolve
                        | Hit::ConflictTake(..)
                        | Hit::TableMode(_)
                        | Hit::TableQuery
                        | Hit::TableRun
                        | Hit::TableExport
                        | Hit::TableBack
                        | Hit::ToolbarTerminal
                        | Hit::ToolbarInspector
                        | Hit::TerminalTab(_)
                        | Hit::TerminalClose(_)
                        | Hit::TerminalNew
                        | Hit::Breadcrumb(_)
                );
                if pointing {
                    add(rect, &NSCursor::pointingHandCursor());
                }
            }
            // The pages' buttons and rows, and the bulb.
            for target in &state.pointer_targets {
                add(*target, &NSCursor::pointingHandCursor());
            }
            if matches!(column_of(&state), Column::Home | Column::Text) && state.native_preview.is_none() {
                let gutter = layout::gutter_width(state.docs.active(), &state.renderer.atlas);
                add(chrome.text.inset_left(gutter), &NSCursor::IBeamCursor());
            }
            if diffing(&state) {
                for action in state.git.hunk_action_rects(chrome.text) {
                    add(action, &NSCursor::pointingHandCursor());
                }
            }
            // The find bar's fields and buttons are shared controls with
            // hotspots of their own.
            if let Some(rect) = chrome.sidebar {
                if state.git_open || state.surface == Surface::Flows {
                    // Every control of Source Control and of Flows is a shared
                    // one, with its own hotspot: see `add_hotspot_rects`.
                } else {
                let rows = state.tree.len().saturating_sub(state.tree.scroll).min(layout::sidebar_rows(rect));
                add(Viewport { y: rect.y + layout::SIDEBAR_HEADER_HEIGHT, height: rows as f32 * layout::SIDEBAR_ROW_HEIGHT, ..rect }, &NSCursor::pointingHandCursor());
                }
                let divider = Viewport { x: rect.x + rect.width - DIVIDER_GRAB, width: DIVIDER_GRAB * 2.0, ..rect };
                use objc2::ClassType;
                let cursor = if NSCursor::class().class_method(objc2::sel!(columnResizeCursor)).is_some() { NSCursor::columnResizeCursor() } else { #[allow(deprecated)] NSCursor::resizeLeftRightCursor() };
                add(divider, &cursor);
            }
            if let Some(branch) = status_branch_rect(&mut state, chrome.status) {
                add(branch, &NSCursor::pointingHandCursor());
            }
            if let Some(page) = chrome.preview.filter(|_| chrome.text.width > 0.0) {
                use objc2::ClassType;
                let band = Viewport { x: page.x - layout::PANE_GAP, width: layout::PANE_GAP + layout::PREVIEW_GRAB, ..page };
                let cursor = if NSCursor::class().class_method(objc2::sel!(columnResizeCursor)).is_some() { NSCursor::columnResizeCursor() } else { #[allow(deprecated)] NSCursor::resizeLeftRightCursor() };
                add(band, &cursor);
            }
            if let Some(rect) = chrome.terminal {
                use objc2::ClassType;
                let band = Viewport { y: rect.y - DIVIDER_GRAB, height: DIVIDER_GRAB * 2.0, ..rect };
                let cursor = if NSCursor::class().class_method(objc2::sel!(rowResizeCursor)).is_some() { NSCursor::rowResizeCursor() } else { #[allow(deprecated)] NSCursor::resizeUpDownCursor() };
                add(band, &cursor);
                // The dividers between its panes, each the way it is dragged.
                let sideways = if NSCursor::class().class_method(objc2::sel!(columnResizeCursor)).is_some() { NSCursor::columnResizeCursor() } else { #[allow(deprecated)] NSCursor::resizeLeftRightCursor() };
                for (grab, across) in terminal::pane_dividers(&state, &chrome) {
                    add(grab, if across { &sideways } else { &cursor });
                }
            }
            // The shared controls last: they are the most specific, and
            // each is exactly the rectangle that was drawn.
            self.add_hotspot_rects(&state.hotspots, None);

        }

        #[unsafe(method(scrollWheel:))]
        fn scroll_wheel(&self, event: &NSEvent) {
            let _jank = crate::platform::jank::enter("scrollWheel");
            // The palette is modal: the wheel scrolls its list, and never
            // the document or terminal behind it.
            if self.state().is_some_and(|state| state.palette.is_some()) {
                self.palette_wheel(event);
                return;
            }
            // Flows has the window whole; the rest is behind it.
            if self.state().is_some_and(|state| state.surface == Surface::Flows) {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                self.flows_wheel(
                    point.x as f32,
                    point.y as f32,
                    event.scrollingDeltaY(),
                    event.hasPreciseScrollingDeltas(),
                );
                return;
            }
            {
                // So does the Settings page's.
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let over_page = self.state().is_some_and(|state| {
                    column_of(&state) == Column::Settings
                        && state
                            .settings_page
                            .rect
                            .is_some_and(|r| r.contains(point.x as f32, point.y as f32))
                });
                if over_page {
                    let lines = self.wheel_lines(event, WheelTarget::Readme);
                    if lines != 0
                        && let Some(mut state) = self.state_mut()
                    {
                        state
                            .settings_page
                            .scroll_by(lines as f32 * crate::platform::settings_page::ROW);
                    }
                    self.request_redraw();
                    self.pump();
                    return;
                }
            }
            {
                // The MCP page's body scrolls under its header.
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let over_page = self.state().is_some_and(|state| {
                    mcp_details(&state)
                        && state
                            .mcp
                            .page_rect
                            .is_some_and(|r| r.contains(point.x as f32, point.y as f32))
                });
                if over_page {
                    let lines = self.wheel_lines(event, WheelTarget::Readme);
                    if lines != 0
                        && let Some(mut state) = self.state_mut()
                    {
                        state
                            .mcp
                            .scroll_page(lines as f32 * crate::platform::mcp_panel::ROW);
                    }
                    self.request_redraw();
                    self.pump();
                    return;
                }
            }
            {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let panel = self.chrome().terminal;
                if panel.is_some_and(|rect| rect.contains(point.x as f32, point.y as f32)) {
                    // Over its tabs the wheel scrolls the strip.
                    if self.terminal_strip_wheel(event, point.x as f32, point.y as f32) {
                        return;
                    }
                    let lines = self.wheel_lines(event, WheelTarget::Terminal);
                    self.terminal_wheel(point.x as f32, point.y as f32, lines, event.modifierFlags());
                    return;
                }
            }
            {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let text = self.chrome().text;
                let reviewing = text.contains(point.x as f32, point.y as f32) && {
                    let Some(state) = self.state() else {
                        return;
                    };
                    let id = state.docs.active().id();
                    state.claude.as_ref().is_some_and(|c| c.reviews.contains_key(&id))
                };
                if reviewing {
                    let lines = self.wheel_lines(event, WheelTarget::Review);
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    let id = state.docs.active().id();
                    if lines != 0
                        && let Some(review) =
                            state.claude.as_mut().and_then(|c| c.reviews.get_mut(&id))
                    {
                        review.scroll_by(lines, text);
                        drop(state);
                        self.request_redraw();
                        self.pump();
                    }
                    return;
                }
            }
            let (git_open, diff_shown, search_open) = {
                let Some(state) = self.state() else {
                    return;
                };
                (state.git_open, diffing(&state), state.search_open)
            };
            if search_open && !git_open {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let (x, y) = (point.x as f32, point.y as f32);
                let chrome = self.chrome();
                if let Some(rect) = chrome.sidebar.filter(|r| r.contains(x, y)) {
                    let lines = self.wheel_lines(event, WheelTarget::Git);
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    let visible = state.search.geometry(rect).visible_rows();
                    if lines != 0 {
                        state.search.scroll_by(lines, visible);
                    }
                    drop(state);
                    self.request_redraw();
                    if let Some(window) = self.window() {
                        window.invalidateCursorRectsForView(self);
                    }
                    self.pump();
                    return;
                }
            }
            if git_open || diff_shown {
                let point = self.convertPoint_fromView(event.locationInWindow(), None);
                let (x, y) = (point.x as f32, point.y as f32);
                let chrome = self.chrome();
                // The change list and the diff scroll independently, each
                // under the pointer, like the two columns they are. The
                // list only while Source Control is open; the diff while its
                // tab is showing.
                let over_list = git_open && chrome.sidebar.is_some_and(|r| r.contains(x, y));
                let over_diff = diff_shown && chrome.text.contains(x, y);
                if over_list || over_diff {
                    let lines = self.wheel_lines(event, WheelTarget::Git);
                    let Some(mut state) = self.state_mut() else {
                        return;
                    };
                    let g = state.git.sidebar(chrome.sidebar.unwrap_or(chrome.text));
                    if lines != 0 {
                        state.git.scroll(lines, g.list.contains(x, y), g, chrome.text);
                    }
                    drop(state);
                    self.request_redraw();
                    if let Some(window) = self.window() {
                        window.invalidateCursorRectsForView(self);
                    }
                    self.pump();
                    return;
                }
            }
            let point = self.convertPoint_fromView(event.locationInWindow(), None);
            self.scroll_at(
                point.x as f32,
                point.y as f32,
                event.scrollingDeltaX(),
                event.scrollingDeltaY(),
                event.hasPreciseScrollingDeltas(),
            );
        }

        /// Plays the next step of a `CRC_SELFTEST` script. See `selftest.rs`.
        #[unsafe(method(selfTestStep:))]
        fn selftest_step(&self, _sender: Option<&AnyObject>) {
            let Some(step) = self.state_mut().map(|mut state| state.selftest.pop_front()) else {
                return;
            };
            let Some(step) = step else {
                return;
            };
            if let Step::WaitGit(turns) = step
                && turns > 0
                && let Some(mut state) = self.state_mut()
                && state.git.busy()
            {
                state.selftest.push_front(Step::WaitGit(turns - 1));
            }
            self.play(&step);
            // Spaced out, so each event is handled and drawn before the next
            // arrives, as a person's would be.
            let delay = match step {
                Step::Idle(ms) => ms as f64 / 1000.0,
                _ => 0.03,
            };
            let _: () = unsafe {
                msg_send![self, performSelector: sel!(selfTestStep:),
                    withObject: None::<&AnyObject>, afterDelay: delay]
            };
        }

        /// Fires once per display refresh while there is work. Pauses itself
        /// when the buffer is idle.
        #[unsafe(method(onDisplayLink:))]
        fn on_display_link(&self, link: &CADisplayLink) {
            let _jank = crate::platform::jank::enter("displayLink");
            if let Some(size) = self.ivars().deferred_size.take() {
                self.resize(size);
            }
            let (tree, git) = self.ivars().deferred_change.replace((false, false));
            if tree {
                self.project_changed(crate::project::watch::Change::Tree);
            }
            if git {
                self.project_changed(crate::project::watch::Change::Git);
            }
            crate::platform::jank::lap("deferred");
            self.poll_tree_children();
            crate::platform::jank::lap("poll_tree_children");
            let git_changed = self.state_mut().is_some_and(|mut state| {
                let changed = state.git.poll();
                if let Some((note, named)) = state.git.take_announcement() {
                    let said = Said::worded(note);
                    state.tell(if named { said.spelled() } else { said });
                }
                changed
            });
            if git_changed {
                self.sync_branch_session();
                self.request_redraw();
                if let Some(window) = self.window() {
                    window.invalidateCursorRectsForView(self);
                }
            }
            crate::platform::jank::lap("git.poll");
            self.poll_project_index();
            crate::platform::jank::lap("poll_project_index");
            self.poll_file_job();
            crate::platform::jank::lap("poll_file_job");
            self.poll_project_search();
            crate::platform::jank::lap("poll_project_search");
            self.poll_terminal_search();
            crate::platform::jank::lap("poll_terminal_search");
            self.poll_terminal_find();
            crate::platform::jank::lap("poll_terminal_find");
            self.poll_branches();
            crate::platform::jank::lap("poll_branches");
            self.poll_history_reply();
            crate::platform::jank::lap("poll_history_reply");
            self.poll_home();
            crate::platform::jank::lap("poll_home");
            self.poll_mcp();
            crate::platform::jank::lap("poll_mcp");
            self.poll_phone();
            crate::platform::jank::lap("poll_phone");
            self.poll_agents();
            crate::platform::jank::lap("poll_agents");
            self.poll_review();
            crate::platform::jank::lap("poll_review");
            self.poll_reloads();
            crate::platform::jank::lap("poll_reloads");
            self.poll_history();
            crate::platform::jank::lap("poll_history");
            self.poll_syntax();
            crate::platform::jank::lap("poll_syntax");
            if self
                .state_mut().is_some_and(|mut state| state.symbols.poll())
            {
                self.request_redraw();
            }
            crate::platform::jank::lap("symbols.poll");
            self.poll_http();
            crate::platform::jank::lap("poll_http");
            self.sync_data_preview();
            crate::platform::jank::lap("sync_data_preview");
            self.poll_query();
            crate::platform::jank::lap("poll_query");
            self.poll_update();
            crate::platform::jank::lap("poll_update");
            self.poll_ignored();
            crate::platform::jank::lap("poll_ignored");
            self.refresh_after_watch();
            crate::platform::jank::lap("refresh_after_watch");
            self.lsp_flush_changes();
            crate::platform::jank::lap("lsp_flush_changes");
            self.gutter_refresh();
            crate::platform::jank::lap("gutter_refresh");
            self.blame_refresh();
            crate::platform::jank::lap("blame_refresh");
            self.heat_refresh();
            crate::platform::jank::lap("heat_refresh");
            self.poll_scrub();
            crate::platform::jank::lap("poll_scrub");
            self.bulb_refresh();
            crate::platform::jank::lap("bulb_refresh");
            self.sync_html_preview();
            crate::platform::jank::lap("sync_html_preview");
            self.claude_flush_selection();
            crate::platform::jank::lap("claude_flush_selection");
            {
                // The link fires on any run-loop iteration, nested modal
                // loops included. Busy means try again next refresh.
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                // The link knows the real refresh interval, which is not
                // necessarily 120Hz: an external 60Hz display, or ProMotion
                // throttling on battery, both change it.
                let interval = link.targetTimestamp() - link.timestamp();
                if interval > 0.0 && interval < 1.0 {
                    state.frame_interval = Duration::from_secs_f64(interval);
                }
                let (gone, fading) = state.message.as_ref().map_or((false, false), |(text, at)| {
                    let lasts = message_lasts_of(text, state.said.as_ref());
                    let elapsed = at.elapsed();
                    (elapsed >= lasts, elapsed + layout::MESSAGE_FADE >= lasts)
                });
                if gone {
                    state.message = None;
                    self.ivars().needs_redraw.set(true);
                } else if fading {
                    // Its last moment: thinning out, a frame per refresh.
                    self.ivars().needs_redraw.set(true);
                }
                // Spinners and the like move at 30 frames a second; a step's
                // fade in File History, at the display's own pace: every
                // refresh, with slack for one that fires a little early.
                let pace = if state.scrub.as_ref().is_some_and(|s| s.fading()) {
                    state.frame_interval / 2
                } else {
                    Duration::from_millis(33)
                };
                if self.ivars().animating.get()
                    && state.last_draw.is_none_or(|at| at.elapsed() >= pace)
                {
                    self.ivars().needs_redraw.set(true);
                }
                if let Some(session) = state.session_autosave.take_due(Instant::now()) {
                    session.save_in_background();
                }
                if !self.ivars().needs_redraw.get()
                    && !self.ivars().animating.get()
                    && state.idle()
                    && !state.session_autosave.pending()
                {
                    link.setPaused(true);
                    return;
                }
            }
            // A pointer held still past the edge of the text sends no events,
            // so this is what keeps the view moving under it.
            if self.drag_select() || self.terminal_autoscroll() || self.terminal_strip_autoscroll() {
                self.request_redraw();
            }
            // Rows of the Explorer held still: the tree scrolls under them
            // near its edges, and the closed folder they rest on opens.
            if self.tree_drag_tick(None) {
                self.request_redraw();
            }
            if self.ivars().needs_redraw.get() {
                self.draw_now();
            }
        }

        #[unsafe(method(setFrameSize:))]
        fn set_frame_size(&self, size: NSSize) {
            unsafe { msg_send![super(self), setFrameSize: size] }
            self.resize(size);
        }

        /// System Settings switched between light and dark. Followed only
        /// when the settings file says `system`.
        #[unsafe(method(viewDidChangeEffectiveAppearance))]
        fn appearance_changed(&self) {
            unsafe { msg_send![super(self), viewDidChangeEffectiveAppearance] }
            let follows = self.state().is_some_and(|state| {
                state.theme_choice == crate::platform::settings::ThemeChoice::System
            });
            if follows {
                self.apply_theme();
            }
        }

        #[unsafe(method(viewDidChangeBackingProperties))]
        fn backing_changed(&self) {
            unsafe { msg_send![super(self), viewDidChangeBackingProperties] }
            let size = self.frame().size;
            self.resize(size);
        }
    }

    /// Menu actions.
    ///
    /// These have to exist as real selectors. A menu item carrying a key
    /// equivalent is matched by AppKit *before* the event reaches `keyDown:`,
    /// so a Cmd-S item whose action nothing implements does not fall through
    /// to our handler, it just disables itself and swallows the shortcut.
    impl EditorView {
        #[unsafe(method(openDocument:))]
        fn action_open(&self, _sender: Option<&AnyObject>) {
            // No unsaved-changes prompt: opening adds a tab, so nothing is
            // being discarded.
            if self.open_file() {
                self.reparse();
                self.sync_title();
                self.request_redraw();
                self.pump();
            }
        }

        #[unsafe(method(newWorkspace:))]
        fn action_new_workspace(&self, _sender: Option<&AnyObject>) {
            self.new_workspace();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(pickEditorFolder:))]
        fn action_pick_editor_folder(&self, sender: Option<&NSMenuItem>) {
            let Some(path) = sender
                .and_then(|item| item.representedObject())
                .and_then(|object| object.downcast::<NSString>().ok())
            else { return };
            let path = path.to_string();
            let dir = Path::new(&path);
            let Some(mut state) = self.state_mut() else { return };
            if !dir.is_dir() || too_broad_to_adopt(dir) || !state.agents.select_editor_folder(dir) {
                state.say(layout::Feedback::Failure, "This Agents folder cannot be opened");
                drop(state);
                self.request_redraw();
                return;
            }
            if state.tree.root() != Some(dir) {
                drop(state);
                self.load_folder_path(&path);
            }
        }

        #[unsafe(method(openFolder:))]
        fn action_open_folder(&self, _sender: Option<&AnyObject>) {
            if self.open_folder() {
                self.request_redraw();
                self.pump();
            }
        }

        #[unsafe(method(newDocument:))]
        fn action_new_file(&self, _sender: Option<&AnyObject>) {
            if self
                .state()
                .is_some_and(|state| state.surface == Surface::Agents)
            {
                self.new_task_prompt();
                return;
            }
            self.leave_flows();
            if self.new_file() {
                self.request_redraw();
                self.pump();
            }
        }

        #[unsafe(method(newFolder:))]
        fn action_new_folder(&self, _sender: Option<&AnyObject>) {
            if self.new_folder() {
                self.request_redraw();
                self.pump();
            }
        }

        /// Opens or closes the Markdown preview pane. On any other
        /// document it says what the pane is for.
        #[unsafe(method(togglePreview:))]
        fn action_toggle_preview(&self, _sender: Option<&AnyObject>) {
            let (open, markdown) = {
                let Some(state) = self.state() else {
                    return;
                };
                let active = state.docs.active();
                (
                    state.html_preview.as_ref().is_some_and(|p| p.buffer == active.id()),
                    is_markdown(active),
                )
            };
            if open {
                self.close_preview();
            } else if markdown {
                self.open_preview();
            } else if let Some(mut state) = self.state_mut() {
                say_not_markdown(&mut state);
            }
            self.request_redraw();
            self.pump();
        }

        /// The page in the whole tab, or back beside the text; opened in
        /// the whole tab when it was closed.
        #[unsafe(method(togglePreviewOnly:))]
        fn action_toggle_preview_only(&self, _sender: Option<&AnyObject>) {
            let (open, markdown) = {
                let Some(state) = self.state() else {
                    return;
                };
                let active = state.docs.active();
                (
                    state.html_preview.as_ref().is_some_and(|p| p.buffer == active.id()),
                    is_markdown(active),
                )
            };
            if !open {
                if !markdown {
                    if let Some(mut state) = self.state_mut() {
                        say_not_markdown(&mut state);
                    }
                    self.request_redraw();
                    return;
                }
                self.open_preview();
            }
            if let Some(mut state) = self.state_mut()
                && let Some(preview) = state.html_preview.as_mut()
            {
                preview.only = !open || !preview.only;
            }
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(chooseTheme:))]
        fn action_choose_theme(&self, _sender: Option<&AnyObject>) {
            self.open_theme_picker();
        }

        #[unsafe(method(openSettings:))]
        fn action_open_settings(&self, _sender: Option<&AnyObject>) {
            self.open_settings();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(aboutCrc:))]
        fn action_about(&self, _sender: Option<&AnyObject>) {
            let mtm = MainThreadMarker::from(self);
            let alert = NSAlert::new(mtm);
            alert.setMessageText(&NSString::from_str("crc"));
            alert.setInformativeText(&NSString::from_str(&format!(
                "Version {}\nBuilt from {}",
                env!("CARGO_PKG_VERSION"),
                option_env!("CRC_BUILD_REVISION").unwrap_or("unknown")
            )));
            crate::platform::jank::modal(|| alert.runModal());
        }

        #[unsafe(method(selectNextOccurrence:))]
        fn action_select_next(&self, _sender: Option<&AnyObject>) {
            let changed = self
                .ivars()
                .state
                .borrow_mut()
                .docs
                .active_mut()
                .select_next_occurrence();
            if changed {
                self.after_edit();
            }
        }

        #[unsafe(method(goToLine:))]
        fn action_goto_line(&self, _sender: Option<&AnyObject>) {
            self.open_goto();
        }

        #[unsafe(method(replaceAll:))]
        fn action_replace_all(&self, _sender: Option<&AnyObject>) {
            // Only meaningful with the bar open, since that is where the
            // search and replacement text live.
            if self.state().is_some_and(|state| state.find.is_none()) {
                self.open_find();
                return;
            }
            // The terminal's text is not replaced.
            if self
                .state()
                .is_some_and(|state| state.find.as_ref().is_some_and(|bar| bar.terminal.is_some()))
            {
                return;
            }
            self.replace_all();
        }

        #[unsafe(method(toggleComment:))]
        fn action_toggle_comment(&self, _sender: Option<&AnyObject>) {
            let (line, block) = {
                let Some(state) = self.state() else {
                    return;
                };
                let language = state
                    .docs
                    .active()
                    .path
                    .as_deref()
                    .and_then(Language::from_path);
                // Plain text gets `//`. A language with no line comment
                // gets its block comment around each line (HTML, CSS), or
                // nothing (JSON), not a wrong token.
                (
                    language.map_or(Some("//"), |l| l.line_comment()),
                    language.and_then(|l| l.block_comment()),
                )
            };
            if let Some(mut state) = self.state_mut() {
                let buffer = state.docs.active_mut();
                match (line, block) {
                    (Some(token), _) => buffer.toggle_comment(token),
                    (None, Some((open, close))) => buffer.toggle_block_comment(open, close),
                    (None, None) => return,
                }
            }
            self.after_edit();
        }

        #[unsafe(method(duplicateLines:))]
        fn action_duplicate(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut() {
                state.docs.active_mut().duplicate_lines();
            }
            self.after_edit();
        }

        // The Table menu: each on the grid's selected cell, see `table_edit`.
        #[unsafe(method(tableInsertRowAbove:))]
        fn action_table_insert_row_above(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::InsertRecordAbove);
        }

        #[unsafe(method(tableInsertRowBelow:))]
        fn action_table_insert_row_below(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::InsertRecordBelow);
        }

        #[unsafe(method(tableDeleteRow:))]
        fn action_table_delete_row(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::DeleteRecord);
        }

        #[unsafe(method(tableInsertColumnLeft:))]
        fn action_table_insert_column_left(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::InsertColumnLeft);
        }

        #[unsafe(method(tableInsertColumnRight:))]
        fn action_table_insert_column_right(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::InsertColumnRight);
        }

        #[unsafe(method(tableDeleteColumn:))]
        fn action_table_delete_column(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::DeleteColumn);
        }

        #[unsafe(method(tableClearCell:))]
        fn action_table_clear_cell(&self, _sender: Option<&AnyObject>) {
            self.table_edit(crate::platform::table::Op::ClearCell);
        }

        /// The SQL field in the table's strip, open or closed.
        #[unsafe(method(tableQuery:))]
        fn action_table_query(&self, _sender: Option<&AnyObject>) {
            self.toggle_query_field();
        }

        #[unsafe(method(moveLineUp:))]
        fn action_move_line_up(&self, _sender: Option<&AnyObject>) {
            // Its shortcut over a terminal goes to the previous prompt.
            if self.terminal_has_keys() {
                self.terminal_jump_prompt(false);
                return;
            }
            if let Some(mut state) = self.state_mut() {
                state.docs.active_mut().move_lines(false);
            }
            self.after_edit();
        }

        #[unsafe(method(moveLineDown:))]
        fn action_move_line_down(&self, _sender: Option<&AnyObject>) {
            // Its shortcut over a terminal goes to the next prompt.
            if self.terminal_has_keys() {
                self.terminal_jump_prompt(true);
                return;
            }
            if let Some(mut state) = self.state_mut() {
                state.docs.active_mut().move_lines(true);
            }
            self.after_edit();
        }

        #[unsafe(method(openQuickly:))]
        fn action_quick_open(&self, _sender: Option<&AnyObject>) {
            self.open_palette();
        }

        /// The palette on its commands: `>` typed already.
        #[unsafe(method(showCommands:))]
        fn action_show_commands(&self, _sender: Option<&AnyObject>) {
            self.open_palette_with(">");
        }

        #[unsafe(method(switchRepository:))]
        fn action_switch_repository(&self, _sender: Option<&AnyObject>) {
            self.open_repo_picker();
        }

        #[unsafe(method(switchBranch:))]
        fn action_switch_branch(&self, _sender: Option<&AnyObject>) {
            self.open_branch_picker(BranchIntent::Switch);
        }

        #[unsafe(method(renameBranch:))]
        fn action_rename_branch(&self, _sender: Option<&AnyObject>) {
            self.open_branch_picker(BranchIntent::Rename);
        }

        #[unsafe(method(deleteBranch:))]
        fn action_delete_branch(&self, _sender: Option<&AnyObject>) {
            self.open_branch_picker(BranchIntent::Delete);
        }

        #[unsafe(method(gitFetch:))]
        fn action_git_fetch(&self, _sender: Option<&AnyObject>) {
            self.git_remote(crate::project::git::Remote::Fetch);
        }

        #[unsafe(method(gitPull:))]
        fn action_git_pull(&self, _sender: Option<&AnyObject>) {
            self.git_remote(crate::project::git::Remote::Pull);
        }

        #[unsafe(method(gitPullRebase:))]
        fn action_git_pull_rebase(&self, _sender: Option<&AnyObject>) {
            self.git_remote(crate::project::git::Remote::PullRebase);
        }

        #[unsafe(method(gitPullMerge:))]
        fn action_git_pull_merge(&self, _sender: Option<&AnyObject>) {
            self.git_remote(crate::project::git::Remote::PullMerge);
        }

        #[unsafe(method(gitAbort:))]
        fn action_git_abort(&self, _sender: Option<&AnyObject>) {
            self.git_abort();
        }

        #[unsafe(method(gitContinueRebase:))]
        fn action_git_continue_rebase(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut() {
                state.git.continue_rebase();
            }
            self.resume_display_link();
            self.request_redraw();
        }

        #[unsafe(method(gitPush:))]
        fn action_git_push(&self, _sender: Option<&AnyObject>) {
            self.git_remote(crate::project::git::Remote::Push);
        }

        #[unsafe(method(nextConflict:))]
        fn action_next_conflict(&self, _sender: Option<&AnyObject>) {
            self.step_conflict(true, false);
        }

        #[unsafe(method(previousConflict:))]
        fn action_previous_conflict(&self, _sender: Option<&AnyObject>) {
            self.step_conflict(false, false);
        }

        #[unsafe(method(nextChange:))]
        fn action_next_change(&self, _sender: Option<&AnyObject>) {
            self.step_change(true);
        }

        #[unsafe(method(previousChange:))]
        fn action_previous_change(&self, _sender: Option<&AnyObject>) {
            self.step_change(false);
        }

        #[unsafe(method(revertChange:))]
        fn action_revert_change(&self, _sender: Option<&AnyObject>) {
            self.revert_change();
        }

        #[unsafe(method(showChange:))]
        fn action_show_change(&self, _sender: Option<&AnyObject>) {
            self.show_change(None);
        }

        #[unsafe(method(fileHistory:))]
        fn action_file_history(&self, _sender: Option<&AnyObject>) {
            self.open_history();
        }

        #[unsafe(method(recoverDeletedFile:))]
        fn action_recover_deleted_file(&self, _sender: Option<&AnyObject>) {
            self.recover_deleted_file();
        }

        #[unsafe(method(clearFileHistory:))]
        fn action_clear_file_history(&self, _sender: Option<&AnyObject>) {
            self.clear_file_history();
        }

        #[unsafe(method(clearAllHistory:))]
        fn action_clear_all_history(&self, _sender: Option<&AnyObject>) {
            self.clear_all_history();
        }

        #[unsafe(method(toggleBlameHeat:))]
        fn action_toggle_blame_heat(&self, _sender: Option<&AnyObject>) {
            self.toggle_blame_heat();
        }

        #[unsafe(method(olderVersion:))]
        fn action_older_version(&self, _sender: Option<&AnyObject>) {
            self.step_history(scrub::Step::Older);
        }

        #[unsafe(method(newerVersion:))]
        fn action_newer_version(&self, _sender: Option<&AnyObject>) {
            self.step_history(scrub::Step::Newer);
        }

        #[unsafe(method(restoreVersion:))]
        fn action_restore_version(&self, _sender: Option<&AnyObject>) {
            self.restore_version();
        }

        #[unsafe(method(compareWithWorkingTree:))]
        fn action_compare_with_working_tree(&self, _sender: Option<&AnyObject>) {
            self.toggle_history_compare();
        }

        #[unsafe(method(stageChange:))]
        fn action_stage_change(&self, _sender: Option<&AnyObject>) {
            self.stage_change(None);
        }

        #[unsafe(method(acceptCurrent:))]
        fn action_accept_current(&self, _sender: Option<&AnyObject>) {
            self.take_conflict_at_caret(crate::project::conflict::Take::Current);
        }

        #[unsafe(method(acceptIncoming:))]
        fn action_accept_incoming(&self, _sender: Option<&AnyObject>) {
            self.take_conflict_at_caret(crate::project::conflict::Take::Incoming);
        }

        #[unsafe(method(acceptBoth:))]
        fn action_accept_both(&self, _sender: Option<&AnyObject>) {
            self.take_conflict_at_caret(crate::project::conflict::Take::Both);
        }

        #[unsafe(method(acceptBase:))]
        fn action_accept_base(&self, _sender: Option<&AnyObject>) {
            self.take_conflict_at_caret(crate::project::conflict::Take::Base);
        }

        #[unsafe(method(toggleConflictColumns:))]
        fn action_toggle_conflict_columns(&self, _sender: Option<&AnyObject>) {
            let Some(side) = self.state().map(|state| state.conflict_side) else {
                return;
            };
            self.set_conflict_side(!side);
        }

        #[unsafe(method(markResolved:))]
        fn action_mark_resolved(&self, _sender: Option<&AnyObject>) {
            self.mark_conflict_resolved();
        }

        #[unsafe(method(foldBlock:))]
        fn action_fold(&self, _sender: Option<&AnyObject>) {
            self.fold_command(Some(true));
        }

        #[unsafe(method(unfoldBlock:))]
        fn action_unfold(&self, _sender: Option<&AnyObject>) {
            self.fold_command(Some(false));
        }

        #[unsafe(method(foldAll:))]
        fn action_fold_all(&self, _sender: Option<&AnyObject>) {
            self.fold_command(None);
        }

        #[unsafe(method(unfoldAll:))]
        fn action_unfold_all(&self, _sender: Option<&AnyObject>) {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            state.docs.active_mut().folds.clear();
            drop(state);
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(toggleWordWrap:))]
        fn action_toggle_word_wrap(&self, _sender: Option<&AnyObject>) {
            self.toggle_word_wrap();
        }

        #[unsafe(method(findReferences:))]
        fn action_find_references(&self, _sender: Option<&AnyObject>) {
            self.find_references();
        }

        #[unsafe(method(renameSymbol:))]
        fn action_rename_symbol(&self, _sender: Option<&AnyObject>) {
            self.start_rename();
        }

        #[unsafe(method(formatDocument:))]
        fn action_format_document(&self, _sender: Option<&AnyObject>) {
            self.format_document(false);
        }

        #[unsafe(method(openBreadcrumbPath:))]
        fn action_open_breadcrumb_path(&self, sender: Option<&AnyObject>) {
            let tag = sender
                .and_then(|s| s.downcast_ref::<NSMenuItem>())
                .map_or(-1, |item| item.tag());
            let path = usize::try_from(tag)
                .ok()
                .and_then(|i| self.state()?.crumb_paths.get(i).cloned());
            if let Some(path) = path {
                self.open_crumb_path(&path);
            }
        }

        #[unsafe(method(quickFix:))]
        fn action_quick_fix(&self, _sender: Option<&AnyObject>) {
            self.quick_fix();
        }

        #[unsafe(method(organizeImports:))]
        fn action_organize_imports(&self, _sender: Option<&AnyObject>) {
            self.organize_imports(false);
            self.request_redraw();
        }

        #[unsafe(method(goToSymbol:))]
        fn action_go_to_symbol(&self, _sender: Option<&AnyObject>) {
            self.open_palette_with("@");
        }

        #[unsafe(method(goToProjectSymbol:))]
        fn action_go_to_project_symbol(&self, _sender: Option<&AnyObject>) {
            // Cmd-T in Agents mode is a new terminal in the selected
            // workspace, as the tab bar's + is.
            if self
                .state()
                .is_some_and(|state| state.surface == Surface::Agents)
            {
                self.spawn_terminal(false);
                return;
            }
            self.open_palette_with("#");
        }

        #[unsafe(method(performFindPanelAction:))]
        fn action_find(&self, _sender: Option<&AnyObject>) {
            self.open_find();
        }

        #[unsafe(method(findInProject:))]
        fn action_find_project(&self, _sender: Option<&AnyObject>) {
            self.open_search();
        }

        #[unsafe(method(findInTerminals:))]
        fn action_find_terminals(&self, _sender: Option<&AnyObject>) {
            self.open_terminal_search();
        }

        #[unsafe(method(findNext:))]
        fn action_find_next(&self, _sender: Option<&AnyObject>) {
            self.find_step(true);
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(findPrevious:))]
        fn action_find_previous(&self, _sender: Option<&AnyObject>) {
            self.find_step(false);
            self.request_redraw();
            self.pump();
        }

        /// The terminal's tabs while it has the keys, else the editor's.
        #[unsafe(method(selectNextTab:))]
        fn action_next_tab(&self, _sender: Option<&AnyObject>) {
            if self.terminal_has_keys() {
                self.cycle_terminal_tab(1);
            } else {
                self.cycle_tab(1);
            }
        }

        #[unsafe(method(selectPreviousTab:))]
        fn action_prev_tab(&self, _sender: Option<&AnyObject>) {
            if self.terminal_has_keys() {
                self.cycle_terminal_tab(-1);
            } else {
                self.cycle_tab(-1);
            }
        }

        #[unsafe(method(moveTabLeft:))]
        fn action_move_tab_left(&self, _sender: Option<&AnyObject>) {
            self.move_focused_tab(-1);
        }

        #[unsafe(method(moveTabRight:))]
        fn action_move_tab_right(&self, _sender: Option<&AnyObject>) {
            self.move_focused_tab(1);
        }

        #[unsafe(method(copyTerminalDiagnostics:))]
        fn action_copy_terminal_diagnostics(&self, _sender: Option<&AnyObject>) {
            let report = self.state().and_then(|state| {
                let tab = state.terminal.tabs.get(state.terminal.menu_tab_index()?)?;
                Some(tab.session.diagnostics())
            });
            if let Some(report) = report {
                clipboard::write_text(&report);
            }
        }

        #[unsafe(method(closeTerminalTab:))]
        fn action_close_terminal_tab(&self, _sender: Option<&AnyObject>) {
            self.close_menu_terminal_tab();
        }

        #[unsafe(method(closeOtherTerminalTabs:))]
        fn action_close_other_terminal_tabs(&self, _sender: Option<&AnyObject>) {
            self.close_other_terminal_tabs();
        }

        #[unsafe(method(moveTerminalTabLeft:))]
        fn action_move_terminal_tab_left(&self, _sender: Option<&AnyObject>) {
            self.step_terminal_tab(true, -1);
        }

        #[unsafe(method(moveTerminalTabRight:))]
        fn action_move_terminal_tab_right(&self, _sender: Option<&AnyObject>) {
            self.step_terminal_tab(true, 1);
        }

        /// Cmd-W closes the tab. The last one goes back to Home, as its
        /// close button does, and Cmd-W at Home does nothing: closing the
        /// last window quits the app, which a tab shortcut must never do.
        /// The window's close button and Cmd-Q still close it.
        #[unsafe(method(closeTabOrWindow:))]
        fn action_close_tab(&self, _sender: Option<&AnyObject>) {
            // Cmd-W in the terminal closes its session, as in any terminal.
            if self.terminal_has_keys() {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                let active = state.terminal.active;
                // Not another workspace's, behind this one's empty state.
                if !agents::active_hidden(&state) {
                    state.terminal.close_tab(active);
                }
                drop(state);
                self.after_terminal_layout();
                return;
            }
            let (home, active, panes) = {
                let Some(state) = self.state() else {
                    return;
                };
                (state.docs.is_home(), state.docs.active_index(), pane_count(&state))
            };
            // In a split the last tab of a pane closes that pane, which
            // `close_tab` already does.
            if !home || panes > 1 {
                self.close_tab(active);
            }
        }

        #[unsafe(method(closeContextTab:))]
        fn action_close_context_tab(&self, _sender: Option<&AnyObject>) {
            // Copied out first. As an `if let` scrutinee the borrow would
            // live for the whole block, across the unsaved-changes alert in
            // `close_tab`, whose `borrow_mut` then aborts the process.
            let Some(index) = self.state().map(|state| state.context_tab) else {
                return;
            };
            if let Some(index) = index {
                self.close_tab(index);
            }
        }

        #[unsafe(method(moveContextTabLeft:))]
        fn action_move_context_tab_left(&self, _sender: Option<&AnyObject>) {
            self.move_context_tab(-1);
        }

        #[unsafe(method(moveContextTabRight:))]
        fn action_move_context_tab_right(&self, _sender: Option<&AnyObject>) {
            self.move_context_tab(1);
        }

        /// Closes everything except the tab that was right-clicked.
        ///
        /// Back to front, so each close does not shift the indices of the
        /// ones still to go.
        #[unsafe(method(closeOtherTabs:))]
        fn action_close_other_tabs(&self, _sender: Option<&AnyObject>) {
            let Some(keep) = self.state().and_then(|state| state.context_tab) else {
                return;
            };
            let Some(count) = self.state().map(|state| state.docs.len()) else {
                return;
            };
            for index in (0..count).rev() {
                if index != keep {
                    self.close_tab(index);
                }
            }
            self.sync_title();
            self.reparse();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(closeAllTabs:))]
        fn action_close_all_tabs(&self, _sender: Option<&AnyObject>) {
            let Some(count) = self.state().map(|state| state.docs.len()) else {
                return;
            };
            for index in (0..count).rev() {
                self.close_tab(index);
            }
            self.sync_title();
            self.reparse();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(gitOpenContextChange:))]
        fn action_git_open_change(&self, _sender: Option<&AnyObject>) {
            if let Some((_, path)) = self.context_change_paths() {
                self.load_path(&path.to_string_lossy());
            }
        }

        #[unsafe(method(gitDiffContextChange:))]
        fn action_git_diff_change(&self, _sender: Option<&AnyObject>) {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            if let Some((change, group)) = state.context_change {
                state.git.select(change);
                open_diff_tab(&mut state, change, group == crate::platform::git_panel::Group::Staged);
            }
            drop(state);
            self.sync_title();
            self.request_redraw();
            self.resume_display_link();
        }

        #[unsafe(method(gitStageContextChange:))]
        fn action_git_stage_change(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut()
                && let Some((change, _)) = state.context_change
            {
                state.git.stage_index(change, true);
            }
            self.resume_display_link();
        }

        #[unsafe(method(gitUnstageContextChange:))]
        fn action_git_unstage_change(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut()
                && let Some((change, _)) = state.context_change
            {
                state.git.stage_index(change, false);
            }
            self.resume_display_link();
        }

        #[unsafe(method(gitKeepContextAgent:))]
        fn action_git_keep_agent(&self, _sender: Option<&AnyObject>) {
            self.agent_row_action(false);
        }

        #[unsafe(method(gitUndoContextAgent:))]
        fn action_git_undo_agent(&self, _sender: Option<&AnyObject>) {
            self.agent_row_action(true);
        }

        #[unsafe(method(gitStageAll:))]
        fn action_git_stage_all(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut() {
                state.git.stage_group(crate::platform::git_panel::Group::Changes);
            }
            self.resume_display_link();
        }

        #[unsafe(method(gitUnstageAll:))]
        fn action_git_unstage_all(&self, _sender: Option<&AnyObject>) {
            if let Some(mut state) = self.state_mut() {
                state.git.stage_group(crate::platform::git_panel::Group::Staged);
            }
            self.resume_display_link();
        }

        #[unsafe(method(gitCopyContextChangePath:))]
        fn action_git_copy_change_path(&self, _sender: Option<&AnyObject>) {
            if let Some((_, path)) = self.context_change_paths() {
                self.copy_and_say(&path.to_string_lossy());
            }
        }

        #[unsafe(method(gitCopyContextChangeRelativePath:))]
        fn action_git_copy_change_relative(&self, _sender: Option<&AnyObject>) {
            if let Some((relative, _)) = self.context_change_paths() {
                self.copy_and_say(&relative.to_string_lossy());
            }
        }

        #[unsafe(method(gitRevealContextChange:))]
        fn action_git_reveal_change(&self, _sender: Option<&AnyObject>) {
            if let Some((_, path)) = self.context_change_paths() {
                let _ = self.open(true, path.as_os_str());
            }
        }

        #[unsafe(method(mcpContextRun:))]
        fn action_mcp_run(&self, _sender: Option<&AnyObject>) {
            if let Some(action) = self.state().and_then(|state| state.context_mcp.clone()) {
                self.mcp_action(action);
            }
        }

        #[unsafe(method(mcpEdit:))]
        fn action_mcp_edit(&self, _sender: Option<&AnyObject>) {
            self.mcp_action(crate::platform::mcp_panel::Action::Edit);
        }

        #[unsafe(method(mcpReload:))]
        fn action_mcp_reload(&self, _sender: Option<&AnyObject>) {
            self.mcp_action(crate::platform::mcp_panel::Action::Reload);
        }

        #[unsafe(method(clearTerminal:))]
        fn action_clear_terminal(&self, _sender: Option<&AnyObject>) {
            self.clear_terminal();
        }

        #[unsafe(method(closeTabsToRight:))]
        fn action_close_tabs_to_right(&self, _sender: Option<&AnyObject>) {
            let Some(keep) = self.state().and_then(|state| state.context_tab) else {
                return;
            };
            let Some(count) = self.state().map(|state| state.docs.len()) else {
                return;
            };
            for index in ((keep + 1)..count).rev() {
                self.close_tab(index);
            }
            self.sync_title();
            self.reparse();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(closeSavedTabs:))]
        fn action_close_saved_tabs(&self, _sender: Option<&AnyObject>) {
            let Some(clean) = self.state().map(|state| {
                state
                    .docs
                    .iter()
                    .enumerate()
                    .filter(|(_, b)| !b.is_dirty())
                    .map(|(i, _)| i)
                    .collect::<Vec<_>>()
            }) else {
                return;
            };
            for index in clean.into_iter().rev() {
                self.close_tab(index);
            }
            self.sync_title();
            self.reparse();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(copyProjectItemPath:))]
        fn action_copy_item_path(&self, _sender: Option<&AnyObject>) {
            self.copy_selected_paths(false);
        }

        #[unsafe(method(copyProjectItemRelativePath:))]
        fn action_copy_item_relative_path(&self, _sender: Option<&AnyObject>) {
            self.copy_selected_paths(true);
        }

        #[unsafe(method(copyContextTabPath:))]
        fn action_copy_context_path(&self, _sender: Option<&AnyObject>) {
            let Some(path) = self.state().map(|state| context_tab_path(&state)) else {
                return;
            };
            if let Some(path) = path {
                clipboard::write_text(&path.to_string_lossy());
                if let Some(mut state) = self.state_mut() {
                state.message =
                    Some((format!("copied {}", path.display()), Instant::now()));
                }
                self.request_redraw();
                self.pump();
            }
        }

        #[unsafe(method(revealContextTab:))]
        fn action_reveal_context_tab(&self, _sender: Option<&AnyObject>) {
            let Some(path) = self.state().map(|state| context_tab_path(&state)) else {
                return;
            };
            if let Some(path) = path {
                let _ = self.open(true, path.as_os_str());
            }
        }

        #[unsafe(method(revealInFinder:))]
        fn action_reveal(&self, _sender: Option<&AnyObject>) {
            let path = {
                let Some(state) = self.state() else {
                    return;
                };
                state
                    .tree
                    .selected_path()
                    .or_else(|| state.docs.active().path.clone())
            };
            let Some(path) = path else {
                return;
            };
            let _ = self.open(true, path.as_os_str());
        }

        /// Opens a new GitHub issue in the browser with the version, macOS
        /// and the latest crash filled in. Nothing is sent from here: the
        /// person reads the form and submits it, or does not.
        #[unsafe(method(reportProblem:))]
        fn action_report_problem(&self, _sender: Option<&AnyObject>) {
            use crate::platform::report;
            let crash = report::logs_dir().and_then(|dir| report::latest_crash(&dir));
            let body = report::issue_body(&crate::build_label(), &report::macos_version(), crash.as_ref());
            let url = report::issue_url(&body);
            // A test instance must not open a browser; it says what it would open.
            let note = if self.ivars().testing {
                format!("would open {url}")
            } else {
                match self.open(false, url.as_ref()) {
                    Ok(_) => "a new issue is open in your browser; nothing is sent until you submit it".to_string(),
                    Err(e) => format!("could not open the browser: {e}"),
                }
            };
            if let Some(mut state) = self.state_mut() {
                state.message = Some((note, Instant::now()));
            }
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(restartToUpdate:))]
        fn action_restart_to_update(&self, _sender: Option<&AnyObject>) {
            self.restart(true);
        }

        #[unsafe(method(restartApp:))]
        fn action_restart_app(&self, _sender: Option<&AnyObject>) {
            self.restart(false);
        }

        #[unsafe(method(checkForUpdates:))]
        fn action_check_for_updates(&self, _sender: Option<&AnyObject>) {
            self.start_update_check(true);
            if let Some(mut state) = self.state_mut() {
            state.message =
                Some(("checking for updates…".to_string(), Instant::now()));
            }
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(showCrashLogs:))]
        fn action_show_crash_logs(&self, _sender: Option<&AnyObject>) {
            let Some(dir) = crate::platform::report::logs_dir() else {
                return;
            };
            let _ = std::fs::create_dir_all(&dir);
            let _ = self.open(false, dir.as_os_str());
        }

        #[unsafe(method(revealProjectInFinder:))]
        fn action_reveal_project(&self, _sender: Option<&AnyObject>) {
            let Some(root) = self.state().map(|state| state.tree.root().map(Path::to_path_buf)) else {
                return;
            };
            if let Some(root) = root {
                let _ = self.open(true, root.as_os_str());
            }
        }

        #[unsafe(method(renameProjectItem:))]
        fn action_rename_project_item(&self, _sender: Option<&AnyObject>) {
            let path = {
                let Some(state) = self.state() else {
                    return;
                };
                // One name at a time: not with several selected.
                state
                    .tree
                    .selected_path()
                    .filter(|_| state.tree.selection_len() == 1)
            };
            let Some(path) = path else { return };
            self.start_sidebar_edit(SidebarEditKind::Rename(path));
        }

        #[unsafe(method(focusExplorer:))]
        fn action_focus_explorer(&self, _sender: Option<&AnyObject>) {
            self.focus_explorer();
        }

        #[unsafe(method(trashProjectItem:))]
        fn action_trash_project_item(&self, _sender: Option<&AnyObject>) {
            self.trash_selection();
        }

        #[unsafe(method(duplicateProjectItem:))]
        fn action_duplicate_project_item(&self, _sender: Option<&AnyObject>) {
            self.duplicate_tree_items();
        }

        #[unsafe(method(sendRequest:))]
        fn action_send_request(&self, _sender: Option<&AnyObject>) {
            self.send_request();
        }

        #[unsafe(method(splitEditor:))]
        fn action_split_editor(&self, _sender: Option<&AnyObject>) {
            match self.state().map(|state| state.surface) {
                Some(Surface::Agents) => self.split_terminal(layout::split::Edge::Right, false),
                Some(Surface::Editor) => self.split_pane(),
                Some(Surface::Flows) | None => {}
            }
        }

        /// Split Down: the terminal's pane with the keyboard, in Agents
        /// mode, cut in two with the new pane under it.
        #[unsafe(method(splitTerminalDown:))]
        fn action_split_terminal_down(&self, _sender: Option<&AnyObject>) {
            self.split_terminal(layout::split::Edge::Bottom, false);
        }

        /// A terminal tab's own menu, Split Right and Split Down.
        #[unsafe(method(splitTerminalTabRight:))]
        fn action_split_terminal_tab_right(&self, _sender: Option<&AnyObject>) {
            self.split_terminal(layout::split::Edge::Right, true);
        }

        #[unsafe(method(splitTerminalTabDown:))]
        fn action_split_terminal_tab_down(&self, _sender: Option<&AnyObject>) {
            self.split_terminal(layout::split::Edge::Bottom, true);
        }

        #[unsafe(method(focusPaneLeft:))]
        fn action_focus_pane_left(&self, _sender: Option<&AnyObject>) {
            self.focus_terminal_pane(layout::split::Edge::Left);
        }

        #[unsafe(method(focusPaneRight:))]
        fn action_focus_pane_right(&self, _sender: Option<&AnyObject>) {
            self.focus_terminal_pane(layout::split::Edge::Right);
        }

        #[unsafe(method(focusPaneUp:))]
        fn action_focus_pane_up(&self, _sender: Option<&AnyObject>) {
            self.focus_terminal_pane(layout::split::Edge::Top);
        }

        #[unsafe(method(focusPaneDown:))]
        fn action_focus_pane_down(&self, _sender: Option<&AnyObject>) {
            self.focus_terminal_pane(layout::split::Edge::Bottom);
        }

        #[unsafe(method(goToDefinition:))]
        fn action_go_to_definition(&self, _sender: Option<&AnyObject>) {
            self.goto_definition(None);
        }

        #[unsafe(method(showHover:))]
        fn action_show_hover(&self, _sender: Option<&AnyObject>) {
            self.show_hover();
        }

        #[unsafe(method(forgetCompletionHistory:))]
        fn action_forget_completion_history(&self, _sender: Option<&AnyObject>) {
            self.forget_completion_history();
        }

        #[unsafe(method(triggerCompletion:))]
        fn action_trigger_completion(&self, _sender: Option<&AnyObject>) {
            self.request_completion(true);
        }

        #[unsafe(method(closePane:))]
        fn action_close_pane(&self, _sender: Option<&AnyObject>) {
            let Some((surface, focused)) = self
                .state()
                .map(|state| (state.surface, state.focused_pane))
            else {
                return;
            };
            match surface {
                Surface::Agents => self.close_terminal_pane(),
                Surface::Editor => self.close_pane(focused),
                Surface::Flows => {}
            }
        }

        #[unsafe(method(focusNextPane:))]
        fn action_focus_next_pane(&self, _sender: Option<&AnyObject>) {
            match self.state().map(|state| state.surface) {
                Some(Surface::Agents) => self.step_terminal_pane(1),
                Some(Surface::Editor) => self.cycle_pane(1),
                Some(Surface::Flows) | None => {}
            }
        }

        #[unsafe(method(focusPreviousPane:))]
        fn action_focus_previous_pane(&self, _sender: Option<&AnyObject>) {
            match self.state().map(|state| state.surface) {
                Some(Surface::Agents) => self.step_terminal_pane(-1),
                Some(Surface::Editor) => self.cycle_pane(-1),
                Some(Surface::Flows) | None => {}
            }
        }

        #[unsafe(method(openClaude:))]
        fn action_open_claude(&self, _sender: Option<&AnyObject>) {
            self.open_terminal(true);
        }

        /// The toolbar's Editor / Agents switch, from the keyboard.
        #[unsafe(method(toggleAgents:))]
        fn action_toggle_agents(&self, _sender: Option<&AnyObject>) {
            let agents = self
                .state()
                .is_some_and(|state| state.surface == Surface::Agents);
            self.set_surface(if agents {
                Surface::Editor
            } else {
                Surface::Agents
            });
        }

        /// Flows, from the View menu and the palette.
        #[unsafe(method(showAttention:))]
        fn action_show_attention(&self, _sender: Option<&AnyObject>) {
            self.show_attention();
        }

        #[unsafe(method(pickAttention:))]
        fn action_pick_attention(&self, sender: Option<&NSMenuItem>) {
            if let Some(id) = sender
                .and_then(|item| item.representedObject())
                .and_then(|object| object.downcast::<NSString>().ok())
            {
                self.pick_attention(&id.to_string());
            }
        }

        #[unsafe(method(showFlows:))]
        fn action_show_flows(&self, _sender: Option<&AnyObject>) {
            self.set_surface(Surface::Flows);
        }

        #[unsafe(method(flowCopyId:))]
        fn action_flow_copy_id(&self, _sender: Option<&AnyObject>) {
            self.flow_copy_id();
        }

        #[unsafe(method(flowsTick:))]
        fn action_flows_tick(&self, _sender: Option<&AnyObject>) {
            self.flows_tick();
        }

        #[unsafe(method(newTask:))]
        fn action_new_task(&self, _sender: Option<&AnyObject>) {
            self.new_task_prompt();
        }

        #[unsafe(method(startIssueTask:))]
        fn action_start_issue_task(&self, _sender: Option<&AnyObject>) {
            self.issue_start_task();
        }

        #[unsafe(method(openIssueOnGitHub:))]
        fn action_open_issue_on_github(&self, _sender: Option<&AnyObject>) {
            self.issue_open_on_github();
        }

        #[unsafe(method(nextWaitingAgent:))]
        fn action_next_waiting_agent(&self, _sender: Option<&AnyObject>) {
            self.next_waiting_agent();
        }

        #[unsafe(method(agentNewClaude:))]
        fn action_agent_new_claude(&self, _sender: Option<&AnyObject>) {
            self.agent_menu_new_session(true);
        }

        #[unsafe(method(agentSessionNewClaude:))]
        fn action_agent_session_new_claude(&self, _sender: Option<&AnyObject>) {
            self.agent_session_new(true);
        }

        #[unsafe(method(agentSessionNewShell:))]
        fn action_agent_session_new_shell(&self, _sender: Option<&AnyObject>) {
            self.agent_session_new(false);
        }

        #[unsafe(method(agentCloseSession:))]
        fn action_agent_close_session(&self, _sender: Option<&AnyObject>) {
            self.agent_close_session();
        }

        #[unsafe(method(refreshAgents:))]
        fn action_refresh_agents(&self, _sender: Option<&AnyObject>) {
            self.refresh_agents();
        }

        #[unsafe(method(agentRenameWorkspace:))]
        fn action_agent_rename_workspace(&self, _sender: Option<&AnyObject>) {
            self.agent_rename_workspace();
        }

        #[unsafe(method(agentRemoveWorkspace:))]
        fn action_agent_remove_workspace(&self, _sender: Option<&AnyObject>) {
            self.agent_remove_workspace();
        }

        #[unsafe(method(agentNewShell:))]
        fn action_agent_new_shell(&self, _sender: Option<&AnyObject>) {
            self.agent_menu_new_session(false);
        }

        #[unsafe(method(agentOpenInEditor:))]
        fn action_agent_open_in_editor(&self, _sender: Option<&AnyObject>) {
            self.agent_open_in_editor();
        }

        #[unsafe(method(agentMerge:))]
        fn action_agent_merge(&self, _sender: Option<&AnyObject>) {
            self.agent_merge();
        }

        #[unsafe(method(agentCommitAll:))]
        fn action_agent_commit_all(&self, _sender: Option<&AnyObject>) {
            self.agent_commit_prompt();
        }

        #[unsafe(method(agentPull:))]
        fn action_agent_pull(&self, _sender: Option<&AnyObject>) {
            self.agent_remote(crate::project::git::Remote::Pull);
        }

        #[unsafe(method(agentPush:))]
        fn action_agent_push(&self, _sender: Option<&AnyObject>) {
            self.agent_remote(crate::project::git::Remote::Push);
        }

        #[unsafe(method(agentUpdateFromBase:))]
        fn action_agent_update_from_base(&self, _sender: Option<&AnyObject>) {
            self.agent_update_from_base();
        }

        #[unsafe(method(agentCreatePullRequest:))]
        fn action_agent_create_pull_request(&self, _sender: Option<&AnyObject>) {
            self.agent_create_pull_request();
        }

        #[unsafe(method(agentMergeSquash:))]
        fn action_agent_merge_squash(&self, _sender: Option<&AnyObject>) {
            self.agent_merge_pull_request(crate::project::worktree::MergeStrategy::Squash);
        }

        #[unsafe(method(agentMergeCommit:))]
        fn action_agent_merge_commit(&self, _sender: Option<&AnyObject>) {
            self.agent_merge_pull_request(crate::project::worktree::MergeStrategy::Merge);
        }

        #[unsafe(method(agentMergeRebase:))]
        fn action_agent_merge_rebase(&self, _sender: Option<&AnyObject>) {
            self.agent_merge_pull_request(crate::project::worktree::MergeStrategy::Rebase);
        }

        #[unsafe(method(agentTogglePin:))]
        fn action_agent_toggle_pin(&self, _sender: Option<&AnyObject>) {
            if let Some(task) = self.menu_task()
                && let Some(mut state) = self.state_mut()
            {
                state.agents.toggle_pin(&task.id());
                let state = &mut *state;
                state.agents.arrange();
            }
            self.request_redraw();
        }

        #[unsafe(method(agentRenameInPlace:))]
        fn action_agent_rename_in_place(&self, _sender: Option<&AnyObject>) {
            if let Some(task) = self.menu_task() {
                self.start_agents_edit(&task.id());
            }
        }

        #[unsafe(method(toggleInspector:))]
        fn action_toggle_inspector(&self, _sender: Option<&AnyObject>) {
            self.toggle_inspector();
        }

        #[unsafe(method(showRewind:))]
        fn action_show_rewind(&self, _sender: Option<&AnyObject>) {
            self.show_rewind();
        }

        #[unsafe(method(agentsTick:))]
        fn action_agents_tick(&self, _sender: Option<&AnyObject>) {
            self.agents_tick();
        }

        #[unsafe(method(agentsPushedTick:))]
        fn action_agents_pushed_tick(&self, _sender: Option<&AnyObject>) {
            self.pushed_tick();
        }

        #[unsafe(method(sessionsTick:))]
        fn action_sessions_tick(&self, _sender: Option<&AnyObject>) {
            self.sessions_tick();
        }

        #[unsafe(method(autoContinueTick:))]
        fn action_auto_continue_tick(&self, _sender: Option<&AnyObject>) {
            self.auto_continue_tick();
        }

        /// The Return after a reply from a notification, a moment after
        /// its text; see notify.rs.
        #[unsafe(method(notifyReturn:))]
        fn action_notify_return(&self, id: Option<&NSString>) {
            if let Some(id) = id {
                self.reply_return(&id.to_string());
            }
        }

        #[unsafe(method(terminalSettle:))]
        fn action_terminal_settle(&self, _sender: Option<&AnyObject>) {
            self.terminal_settle();
        }

        #[unsafe(method(agentOpenPullRequest:))]
        fn action_agent_open_pull_request(&self, _sender: Option<&AnyObject>) {
            self.agent_open_pull_request();
        }

        #[unsafe(method(agentRemove:))]
        fn action_agent_remove(&self, _sender: Option<&AnyObject>) {
            self.agent_remove();
        }

        #[unsafe(method(agentPrune:))]
        fn action_agent_prune(&self, _sender: Option<&AnyObject>) {
            self.agent_prune();
        }

        #[unsafe(method(agentCleanUpMerged:))]
        fn action_agent_clean_up_merged(&self, _sender: Option<&AnyObject>) {
            self.agent_clean_up_merged();
        }

        /// Shows the terminal with the keyboard, or hides it when it has
        /// the keyboard already. Its sessions keep running while hidden.
        #[unsafe(method(toggleTerminal:))]
        fn action_toggle_terminal(&self, _sender: Option<&AnyObject>) {
            let Some(hide) = self
                .state()
                .map(|state| state.terminal.has_keys(state.surface))
            else {
                return;
            };
            if hide {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                state.terminal.open = false;
                state.terminal.focus = false;
                drop(state);
                self.after_terminal_layout();
            } else {
                self.open_terminal(false);
            }
        }

        #[unsafe(method(zoomIn:))]
        fn action_zoom_in(&self, _sender: Option<&AnyObject>) {
            let Some(size) = self.state().map(|state| state.font_size + 1.0) else {
                return;
            };
            self.set_font_size(size);
        }

        #[unsafe(method(zoomOut:))]
        fn action_zoom_out(&self, _sender: Option<&AnyObject>) {
            let Some(size) = self.state().map(|state| state.font_size - 1.0) else {
                return;
            };
            self.set_font_size(size);
        }

        #[unsafe(method(zoomActual:))]
        fn action_zoom_actual(&self, _sender: Option<&AnyObject>) {
            self.set_font_size(crate::platform::settings::DEFAULT_FONT_SIZE);
        }

        #[unsafe(method(toggleSidebar:))]
        fn action_toggle_sidebar(&self, _sender: Option<&AnyObject>) {
            {
                let Some(mut state) = self.state_mut() else {
                    return;
                };
                state.sidebar = !state.sidebar;
            }
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(showMcp:))]
        fn action_show_mcp(&self, _sender: Option<&AnyObject>) {
            self.open_mcp();
        }

        #[unsafe(method(addMcpServer:))]
        fn action_add_mcp_server(&self, _sender: Option<&AnyObject>) {
            self.open_mcp();
            self.mcp_action(crate::platform::mcp_panel::Action::AddCommand);
        }

        #[unsafe(method(addMcpServerUrl:))]
        fn action_add_mcp_server_url(&self, _sender: Option<&AnyObject>) {
            self.open_mcp();
            self.mcp_action(crate::platform::mcp_panel::Action::AddUrl);
        }

        #[unsafe(method(copyMcpServerCommand:))]
        fn action_copy_mcp_server_command(&self, _sender: Option<&AnyObject>) {
            self.copy_mcp_server_command();
        }

        #[unsafe(method(copyPhonePairingLink:))]
        fn action_copy_phone_pairing_link(&self, _sender: Option<&AnyObject>) {
            self.copy_phone_pairing_link();
        }

        #[unsafe(method(saveMcpCall:))]
        fn action_save_mcp_call(&self, _sender: Option<&AnyObject>) {
            self.save_mcp_call();
        }

        #[unsafe(method(runMcpCall:))]
        fn action_run_mcp_call(&self, _sender: Option<&AnyObject>) {
            self.run_mcp_call();
        }

        #[unsafe(method(showSourceControl:))]
        fn action_source_control(&self, _sender: Option<&AnyObject>) {
            self.open_git();
        }

        /// Quit crc, as the menu item does. A self-test sends menu actions
        /// to the view, so Cmd-Q in a script lands here and goes on to the
        /// app, through `applicationShouldTerminate:` and its questions.
        #[unsafe(method(terminate:))]
        fn action_terminate(&self, _sender: Option<&AnyObject>) {
            NSApplication::sharedApplication(MainThreadMarker::from(self)).terminate(None);
        }

        #[unsafe(method(gitRefresh:))]
        fn action_git_refresh(&self, _sender: Option<&AnyObject>) {
            // Showing the view refreshes it.
            self.set_sidebar_view(true);
        }

        /// Commits what is staged when there is a message, and otherwise
        /// shows the view with the message field taking the keys.
        #[unsafe(method(gitCommit:))]
        fn action_git_commit(&self, _sender: Option<&AnyObject>) {
            let ready = {
                let Some(state) = self.state() else {
                    return;
                };
                state.git_open && state.git.can_commit()
            };
            if ready {
                if let Some(mut state) = self.state_mut() {
                    state.git.commit();
                }
            } else {
                if !self.state().is_some_and(|state| state.git_open) {
                    self.set_sidebar_view(true);
                }
                if let Some(mut state) = self.state_mut() {
                    state.git_focus = true;
                }
            }
            self.request_redraw();
            self.resume_display_link();
            self.pump();
        }

        #[unsafe(method(newTerminal:))]
        fn action_new_terminal(&self, _sender: Option<&AnyObject>) {
            self.leave_flows();
            self.spawn_terminal(false);
        }

        #[unsafe(method(toggleTerminalMaximized:))]
        fn action_toggle_terminal_maximized(&self, _sender: Option<&AnyObject>) {
            self.toggle_terminal_maximized();
        }

        #[unsafe(method(saveDocument:))]
        fn action_save(&self, _sender: Option<&AnyObject>) {
            self.save(false);
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(saveDocumentAs:))]
        fn action_save_as(&self, _sender: Option<&AnyObject>) {
            self.save(true);
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(revertDocumentToSaved:))]
        fn action_revert(&self, _sender: Option<&AnyObject>) {
            self.revert_to_saved();
            self.request_redraw();
            self.pump();
        }

        #[unsafe(method(undo:))]
        fn action_undo(&self, _sender: Option<&AnyObject>) {
            // In the Explorer, the last thing done to the files.
            if self.turn_file_step(false) {
                return;
            }
            let (changed, focus) = self.edit_focused(|b, _| b.undo());
            if changed {
                self.after_focused_edit(focus);
            }
        }

        #[unsafe(method(redo:))]
        fn action_redo(&self, _sender: Option<&AnyObject>) {
            // In the Explorer, the last thing an undo took back.
            if self.turn_file_step(true) {
                return;
            }
            let (changed, focus) = self.edit_focused(|b, _| b.redo());
            if changed {
                self.after_focused_edit(focus);
            }
        }

        #[unsafe(method(selectAll:))]
        fn action_select_all(&self, _sender: Option<&AnyObject>) {
            if self.terminal_has_keys() {
                self.terminal_select_all();
                return;
            }
            // In the Explorer, every row showing.
            if let Some(mut state) = self.state_mut()
                && sidebar::tree_has_keys(&state)
            {
                state.tree.select_all();
                drop(state);
                self.request_redraw();
                self.pump();
                return;
            }
            let ((), focus) = self.edit_focused(|b, _| b.select_all());
            // A selection is not an edit: nothing to search again for.
            match focus {
                Focus::Document => self.after_edit(),
                _ => {
                    self.request_redraw();
                    self.pump();
                }
            }
        }

        #[unsafe(method(copy:))]
        fn action_copy(&self, _sender: Option<&AnyObject>) {
            // In the terminal, its own selection; never the document's.
            if self.terminal_has_keys() {
                if let Some(text) = self.terminal_selected_text(false) {
                    clipboard::write_text(&text);
                }
                return;
            }
            // In the Explorer, the selected items themselves, as files.
            if self.copy_tree_items(false) {
                return;
            }
            let (text, _) = self.edit_focused(|b, _| b.copied_text());
            if let Some(text) = text {
                clipboard::write_text(&text);
            }
        }

        /// The terminal's selection with the line breaks a program put in
        /// to fit its output to the width taken out, so a command it
        /// printed pastes as one.
        #[unsafe(method(copyAsOneLine:))]
        fn action_copy_as_one_line(&self, _sender: Option<&AnyObject>) {
            if self.terminal_has_keys()
                && let Some(text) = self.terminal_selected_text(true)
            {
                clipboard::write_text(&text);
            }
        }

        #[unsafe(method(cut:))]
        fn action_cut(&self, _sender: Option<&AnyObject>) {
            // In the Explorer, the selected items: moved by the paste.
            if self.copy_tree_items(true) {
                return;
            }
            let (text, focus) = self.edit_focused(|b, _| b.cut());
            if let Some(text) = text {
                clipboard::write_text(&text);
                self.after_focused_edit(focus);
            }
        }

        #[unsafe(method(paste:))]
        fn action_paste(&self, _sender: Option<&AnyObject>) {
            // In the Explorer, the clipboard's files, into the cursor's
            // folder; they may have no text beside them.
            if self.paste_tree_items() {
                return;
            }
            let Some(text) = clipboard::read_text() else {
                // An image and no text: into a terminal it goes as a
                // file (or straight to a Claude tab), as in iTerm.
                if self.terminal_has_keys() {
                    self.paste_image_into_terminal();
                }
                return;
            };
            if self.terminal_has_keys() {
                self.terminal_write(&{
                    let Some(state) = self.state() else {
                        return;
                    };
                    let bracketed = state.terminal.active_tab().is_some_and(|tab| {
                        tab.session.term.lock().unwrap_or_else(|e| e.into_inner()).modes.bracketed_paste
                    });
                    crate::term::keys::paste(&text, bracketed)
                });
                return;
            }
            let (pasted, focus) = self.edit_focused(|b, focus| {
                let text = match focus {
                    Focus::Document => text,
                    Focus::Goto => text.chars().filter(char::is_ascii_digit).collect(),
                    Focus::FindQuery | Focus::Field | Focus::Search(_) => single_line(&text),
                    Focus::Message => message_text(&text),
                };
                if !text.is_empty() {
                    // Several cursors may take a line each; a field has one.
                    b.paste(&text);
                }
                !text.is_empty()
            });
            if pasted {
                self.after_focused_edit(focus);
            }
        }

        /// Greys out what cannot be done right now. Without this, Undo and
        /// Paste stay enabled forever and the menu lies about the state of
        /// the document.
        #[unsafe(method(validateMenuItem:))]
        fn validate_menu_item(&self, item: &NSMenuItem) -> Bool {
            let Some(action) = item.action() else {
                return Bool::YES;
            };
            let Some(state) = self.state() else {
                return Bool::NO;
            };
            let terminal = state.terminal.has_keys(state.surface) && !field_has_keys(&state);
            // Undo and Redo are named after the file operation they would
            // take back or do again while the Explorer's tree has the
            // keys, and plainly everywhere else.
            let redo = action == sel!(redo:);
            let in_tree = (redo || action == sel!(undo:))
                .then(|| explorer::edit_item(&state, redo));
            if let Some(in_tree) = &in_tree {
                let title = match in_tree {
                    Some((title, _)) => title.as_str(),
                    None if redo => "Redo",
                    None => "Undo",
                };
                item.setTitle(&NSString::from_str(title));
            }
            let enabled = if !flows::has_item(&state, action) {
                false
            } else if action == sel!(copyAsOneLine:) {
                terminal && state.terminal.selection().is_some()
            } else if terminal && action == sel!(copy:) {
                state.terminal.selection().is_some()
            } else if terminal && (action == sel!(cut:) || action == sel!(undo:) || action == sel!(redo:)) {
                false
            } else if let Some(Some((_, enabled))) = in_tree {
                // The Explorer's tree has the keyboard: these are for what
                // was done to its files, not the document behind it.
                enabled
            } else if sidebar::tree_has_keys(&state)
                && (action == sel!(copy:) || action == sel!(cut:))
            {
                // The selected items, as files.
                state.tree.selection_len() > 0
            } else if sidebar::tree_has_keys(&state) && action == sel!(paste:) {
                // Into the cursor's folder. With no files on the clipboard
                // the paste says so, which a greyed item could not.
                true
            } else if action == sel!(copy:) || action == sel!(cut:) {
                focused_buffer(&state).has_selection()
            } else if action == sel!(undo:) {
                focused_buffer(&state).can_undo()
            } else if action == sel!(redo:) {
                focused_buffer(&state).can_redo()
            } else if action == sel!(saveDocument:) {
                (state.docs.active().is_dirty() || state.docs.active().path.is_none())
                    && !state.docs.active().is_frozen()
            } else if action == sel!(saveDocumentAs:) {
                !state.docs.active().is_frozen()
            } else if action == sel!(showRewind:) {
                // The selected workspace's sessions, in Agents mode.
                state.surface == Surface::Agents && state.agents.selected_index().is_some()
            } else if action == sel!(copyPhonePairingLink:) {
                // Only while the server listens.
                state.phone.is_some()
            } else if action == sel!(fileHistory:) {
                // The key says why when it is not.
                let active = state.docs.active();
                active.path.is_some() && !active.is_preview_file()
            } else if action == sel!(clearFileHistory:) {
                scrub::history_path(&state).is_some()
            } else if action == sel!(olderVersion:) || action == sel!(newerVersion:) {
                scrub::has_keys(&state)
            } else if action == sel!(restoreVersion:) {
                scrub::has_keys(&state)
                    && state.scrub.as_ref().is_some_and(|s| s.restorable().is_ok())
            } else if action == sel!(compareWithWorkingTree:) {
                // Checked while the marks are against the working tree.
                let on: isize = if state.scrub_compare { 1 } else { 0 };
                let _: () = unsafe { msg_send![item, setState: on] };
                scrub::has_keys(&state)
            } else if action == sel!(toggleBlameHeat:) {
                // Checked while it is on; it can always be flipped.
                let on: isize = if state.heat.on { 1 } else { 0 };
                let _: () = unsafe { msg_send![item, setState: on] };
                true
            } else if action == sel!(revertDocumentToSaved:) {
                let active = state.docs.active();
                active.path.is_some()
                    && (active.is_dirty() || active.disk_state() != DiskState::Unchanged)
            } else if action == sel!(restartToUpdate:) {
                state.update_ready.is_some() || crate::platform::update::replaced()
            } else if action == sel!(switchRepository:) {
                state.workspace.has_several()
            } else if action == sel!(findInTerminals:) {
                !state.terminal.tabs.is_empty()
            } else if action == sel!(startIssueTask:) {
                // The issue tab is the editor's: not while Agents hides it.
                state.surface == Surface::Editor && issues::active_issue(&state).is_some()
            } else if action == sel!(openIssueOnGitHub:) {
                state.surface == Surface::Editor
                    && issues::active_issue(&state).is_some_and(|t| issues::on_github(&t.issue.url))
            } else if action == sel!(paste:) {
                clipboard::has_text()
            } else if action == sel!(moveContextTabLeft:) {
                state.context_tab.is_some_and(|index| index > 0)
            } else if action == sel!(moveContextTabRight:) {
                state.context_tab.is_some_and(|index| index + 1 < state.docs.len())
            } else if action == sel!(moveTabLeft:) || action == sel!(moveTabRight:) {
                // The terminal's tab while it has the keys, else the
                // document's, which Agents mode has no strip for.
                let step = if action == sel!(moveTabLeft:) { -1 } else { 1 };
                if terminal {
                    terminal::can_step_terminal_tab(&state, false, step)
                } else {
                    state.surface == Surface::Editor
                        && state
                            .docs
                            .active_index()
                            .checked_add_signed(step)
                            .is_some_and(|to| to < state.docs.len())
                }
            } else if action == sel!(moveTerminalTabLeft:) {
                terminal::can_step_terminal_tab(&state, true, -1)
            } else if action == sel!(moveTerminalTabRight:) {
                terminal::can_step_terminal_tab(&state, true, 1)
            } else if action == sel!(closeTerminalTab:) || action == sel!(copyTerminalDiagnostics:) {
                state.terminal.menu_tab_index().is_some()
            } else if action == sel!(closeOtherTerminalTabs:) {
                state.terminal.menu_tab_index().is_some()
                    && agents::listed_terminals(&state).len() > 1
            } else if action == sel!(focusExplorer:) {
                // The tree of an open folder; Agents has its own sidebar.
                state.tree.root().is_some() && state.surface == Surface::Editor
            } else if action == sel!(trashProjectItem:) || action == sel!(duplicateProjectItem:) {
                // Only while the tree has the keyboard, and never while a
                // field does: Cmd-Delete anywhere else edits text, and must
                // not reach the tree's selection.
                state.tree.selection_len() > 0 && sidebar::tree_has_keys(&state)
            } else if action == sel!(renameProjectItem:) {
                // One name at a time: not with several selected.
                state.tree.selection_len() == 1 && sidebar::tree_has_keys(&state)
            } else if action == sel!(revealProjectInFinder:)
                || action == sel!(gitRefresh:)
                || action == sel!(gitCommit:)
            {
                state.tree.root().is_some()
            } else if action == sel!(saveMcpCall:) {
                is_mcp_call(&state) && !state.mcp_calls.contains_key(&state.docs.active().id())
            } else if action == sel!(runMcpCall:) {
                is_mcp_call(&state)
            } else if action == sel!(sendRequest:) {
                state.http.is_none() && can_send_from(&state)
            } else if action == sel!(closePane:)
                || action == sel!(focusNextPane:)
                || action == sel!(focusPreviousPane:)
            {
                match state.surface {
                    Surface::Agents => terminal::has_panes(&state),
                    Surface::Editor => pane_count(&state) > 1,
                    Surface::Flows => false,
                }
            } else if action == sel!(focusPaneLeft:)
                || action == sel!(focusPaneRight:)
                || action == sel!(focusPaneUp:)
                || action == sel!(focusPaneDown:)
            {
                // The terminal's panes: the editor's are stepped through.
                terminal::has_panes(&state)
            } else if action == sel!(toggleTerminalMaximized:) {
                // Checked while it is. Only the panel under the editor has
                // a height to change, and only while it shows.
                let docked = state.surface == Surface::Editor && state.terminal.open;
                let on: isize = if docked && state.terminal.maximized { 1 } else { 0 };
                let _: () = unsafe { msg_send![item, setState: on] };
                docked
            } else if action == sel!(splitTerminalDown:) {
                terminal::can_split_terminal(&state, false)
            } else if action == sel!(splitTerminalTabRight:)
                || action == sel!(splitTerminalTabDown:)
            {
                terminal::can_split_terminal(&state, true)
            } else if action == sel!(nextConflict:)
                || action == sel!(previousConflict:)
                || action == sel!(acceptCurrent:)
                || action == sel!(acceptIncoming:)
                || action == sel!(acceptBoth:)
            {
                active_conflicts(&state).is_some_and(|v| !v.conflicts.is_empty())
            } else if action == sel!(nextChange:)
                || action == sel!(previousChange:)
                || action == sel!(revertChange:)
                || action == sel!(showChange:)
                || action == sel!(stageChange:)
            {
                changes::active_has_changes(&state)
            } else if action == sel!(acceptBase:) {
                active_conflicts(&state).is_some_and(|v| v.has_base())
            } else if action == sel!(gitFetch:)
                || action == sel!(gitPull:)
                || action == sel!(gitPullRebase:)
                || action == sel!(gitPullMerge:)
                || action == sel!(gitPush:)
            {
                // Busy is answered by the command itself, in words.
                state.git.root().is_some()
            } else if action == sel!(switchBranch:)
                || action == sel!(renameBranch:)
                || action == sel!(deleteBranch:)
            {
                state.git.root().is_some()
            } else if action == sel!(gitStageAll:) {
                state.git.snapshot.as_ref().is_some_and(|s| s.changes.iter().any(|c| c.unstaged())) && !state.git.busy()
            } else if action == sel!(gitUnstageAll:) {
                state.git.staged_count() > 0 && !state.git.busy()
            } else if action == sel!(gitStageContextChange:) {
                state.context_change.is_some_and(|(_, g)| g == crate::platform::git_panel::Group::Changes) && !state.git.busy()
            } else if action == sel!(gitUnstageContextChange:) {
                state.context_change.is_some_and(|(_, g)| g == crate::platform::git_panel::Group::Staged) && !state.git.busy()
            } else if action == sel!(gitKeepContextAgent:) || action == sel!(gitUndoContextAgent:) {
                state.context_agent.is_some_and(|i| i < state.git.agents.len())
            } else if action == sel!(closeOtherTabs:) {
                state.docs.len() > 1
            } else if action == sel!(closeTabsToRight:) {
                state.context_tab.is_some_and(|index| index + 1 < state.docs.len())
            } else if action == sel!(clearTerminal:) {
                // Cmd-K is the document's elsewhere: only with the keys.
                terminal
            } else if action == sel!(copyProjectItemPath:) || action == sel!(copyProjectItemRelativePath:) {
                state.tree.selection_len() > 0
            } else if action == sel!(gitAbort:) {
                state.git.in_progress().is_some()
            } else if action == sel!(gitContinueRebase:) {
                state.git.in_progress() == Some(crate::project::git::InProgress::Rebase)
            } else if action == sel!(toggleConflictColumns:) {
                // Checked while the columns show. `setState:` is behind a
                // feature of the AppKit crate crc does not enable.
                let on: isize = if state.conflict_side { 1 } else { 0 };
                let _: () = unsafe { msg_send![item, setState: on] };
                active_conflicts(&state).is_some_and(|v| !v.conflicts.is_empty())
            } else if action == sel!(markResolved:) {
                active_conflicts(&state).is_some_and(|v| v.can_resolve())
            } else if action == sel!(triggerCompletion:) {
                !field_has_keys(&state)
            } else if action == sel!(tableQuery:) {
                query::can_query(&state)
            } else if action == sel!(tableInsertRowAbove:)
                || action == sel!(tableInsertRowBelow:)
                || action == sel!(tableDeleteRow:)
                || action == sel!(tableInsertColumnLeft:)
                || action == sel!(tableInsertColumnRight:)
                || action == sel!(tableDeleteColumn:)
                || action == sel!(tableClearCell:)
            {
                // The grid, with a cell to act on.
                table_grid(&state) && active_table(&state).is_some_and(|view| view.selected.is_some())
            } else if action == sel!(goToDefinition:)
                || action == sel!(showHover:)
                || action == sel!(quickFix:)
                || action == sel!(organizeImports:)
            {
                !field_has_keys(&state) && lsp_server_for(&state, state.docs.active()).is_some()
            } else {
                true
            };
            Bool::new(enabled)
        }

        /// The question of a drop on the Explorer that found names in use,
        /// asked once the drag that brought it is over: see `explorer.rs`.
        #[unsafe(method(askAboutDrop:))]
        fn ask_about_drop_action(&self, _sender: Option<&AnyObject>) {
            self.ask_about_drop();
        }
    }

    unsafe impl NSObjectProtocol for EditorView {}

    // Files and images dropped on the window: see `dropped`.
    unsafe impl NSDraggingDestination for EditorView {
        #[unsafe(method(draggingEntered:))]
        fn dragging_entered(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            // Another drag: what one before it held over the tree is over.
            self.outside_drag_left();
            let point = self.convertPoint_fromView(sender.draggingLocation(), None);
            self.drag_operation(&sender.draggingPasteboard(), point.x as f32, point.y as f32)
        }

        #[unsafe(method(draggingUpdated:))]
        fn dragging_updated(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> NSDragOperation {
            let point = self.convertPoint_fromView(sender.draggingLocation(), None);
            self.drag_operation(&sender.draggingPasteboard(), point.x as f32, point.y as f32)
        }

        #[unsafe(method(draggingExited:))]
        fn dragging_exited(&self, _sender: Option<&ProtocolObject<dyn NSDraggingInfo>>) {
            self.outside_drag_left();
        }

        // Let go where nothing would be done: no drop comes, only this.
        #[unsafe(method(draggingEnded:))]
        fn dragging_ended(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) {
            self.outside_drag_left();
        }

        #[unsafe(method(prepareForDragOperation:))]
        fn prepare_for_drag_operation(&self, _sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            true
        }

        #[unsafe(method(performDragOperation:))]
        fn perform_drag_operation(&self, sender: &ProtocolObject<dyn NSDraggingInfo>) -> bool {
            let point = self.convertPoint_fromView(sender.draggingLocation(), None);
            self.drop_pasteboard(&sender.draggingPasteboard(), point.x as f32, point.y as f32)
        }
    }

    // Rows of the Explorer dragged out of the window, which the system
    // carries from there: see `tree_drag/out.rs`. The session is taken as
    // any object: nothing is asked of it here.
    unsafe impl NSDraggingSource for EditorView {
        #[unsafe(method(draggingSession:sourceOperationMaskForDraggingContext:))]
        fn dragging_source_mask(&self, _session: &AnyObject, context: NSDraggingContext) -> NSDragOperation {
            tree_drag::source_mask(context)
        }

        // Let go anywhere, taken or not, or called off.
        #[unsafe(method(draggingSession:endedAtPoint:operation:))]
        fn dragging_session_ended(&self, _session: &AnyObject, _point: NSPoint, _operation: NSDragOperation) {
            self.tree_drag_out_ended();
        }
    }

    // Text input. With this the view is a text field as far as macOS is
    // concerned, and everything that types into text fields works: dead
    // keys, the press-and-hold accent menu, input methods for Chinese,
    // Japanese and Korean, the emoji picker, dictation, text replacements.
    //
    // Ranges are UTF-16 units counted from the start of the caret's line.
    // See `Buffer::input_selection` for why not from the start of the file.
    //
    // Every method borrows with `try_borrow`. AppKit calls these whenever it
    // likes, and the honest answer when the state is busy is "nothing".
    unsafe impl NSTextInputClient for EditorView {
        #[unsafe(method(insertText:replacementRange:))]
        fn insert_text(&self, string: &AnyObject, replacement: NSRange) {
            let _jank = crate::platform::jank::enter("insertText");
            let text = text_of(string);
            if let Some(mut state) = self.state_mut() {
                state.marked = None;
            }
            self.commit_text(&text, replacement);
            self.show_input_change();
        }

        /// Key bindings the input system resolved to a command rather than
        /// to text, such as `insertNewline:`. Every one that matters here was
        /// already handled by key code before the event got this far.
        #[unsafe(method(doCommandBySelector:))]
        fn do_command(&self, _selector: Sel) {}

        #[unsafe(method(setMarkedText:selectedRange:replacementRange:))]
        fn set_marked_text(&self, string: &AnyObject, selected: NSRange, replacement: NSRange) {
            let text = text_of(string);
            // Composing over committed text (reconversion, some Korean
            // input methods): that text is selected, so committing the
            // composition replaces it.
            if replacement.location != NSNotFound as usize
                && self.state_mut().is_some()
            {
                self.edit_focused(|buffer, _| {
                    buffer.select_input_range(replacement.location, replacement.length)
                });
            }
            if let Some(mut state) = self.state_mut() {
                // The input method's caret inside the composition, given in
                // UTF-16 units.
                let mut units = 0;
                state.marked_caret = text
                    .chars()
                    .take_while(|c| {
                        units += c.len_utf16();
                        units <= selected.location
                    })
                    .count();
                state.marked = (!text.is_empty()).then_some(text);
            }
            self.request_redraw();
            self.show_input_change();
        }

        /// Commit whatever is being composed, as it stands.
        #[unsafe(method(unmarkText))]
        fn unmark_text(&self) {
            let marked = match self.state_mut() {
                Some(mut state) => state.marked.take(),
                None => None,
            };
            if let Some(text) = marked {
                let nowhere = NSRange::new(NSNotFound as usize, 0);
                self.commit_text(&text, nowhere);
                self.show_input_change();
            }
        }

        #[unsafe(method(selectedRange))]
        fn selected_range(&self) -> NSRange {
            match self.state() {
                Some(state) => {
                    let (location, length) = focused_buffer(&state).input_selection();
                    NSRange::new(location, length)
                }
                None => NSRange::new(NSNotFound as usize, 0),
            }
        }

        #[unsafe(method(markedRange))]
        fn marked_range(&self) -> NSRange {
            let Some(state) = self.state() else {
                return NSRange::new(NSNotFound as usize, 0);
            };
            match &state.marked {
                Some(text) => {
                    let (location, _) = focused_buffer(&state).input_selection();
                    NSRange::new(location, text.encode_utf16().count())
                }
                None => NSRange::new(NSNotFound as usize, 0),
            }
        }

        #[unsafe(method(hasMarkedText))]
        fn has_marked_text(&self) -> bool {
            self.state().is_some_and(|state| state.marked.is_some())
        }

        /// The text around the caret, for input methods that look at context.
        /// Declined: none of the ones this was written for need it, and the
        /// ranges it would be asked for are in a coordinate space the rope
        /// cannot answer cheaply.
        #[unsafe(method_id(attributedSubstringForProposedRange:actualRange:))]
        fn attributed_substring(
            &self,
            _range: NSRange,
            _actual: NSRangePointer,
        ) -> Option<Retained<NSAttributedString>> {
            None
        }

        /// No styling is taken from the input method: marked text is drawn
        /// one way, underlined.
        #[unsafe(method_id(validAttributesForMarkedText))]
        fn valid_attributes(&self) -> Retained<NSArray<NSAttributedStringKey>> {
            NSArray::new()
        }

        /// Where on the screen the caret is, so the accent menu and the
        /// candidate window open beside what is being typed.
        #[unsafe(method(firstRectForCharacterRange:actualRange:))]
        fn first_rect(&self, _range: NSRange, _actual: NSRangePointer) -> NSRect {
            let in_view = match self.state() {
                Some(state) => {
                    let chrome = chrome_of(&state);
                    let text = chrome.text;
                    // Where the keys go: an input method's candidates open
                    // beside the field being typed in, not the document.
                    let field = if !field_has_keys(&state) {
                        None
                    } else if state.goto.is_some() || state.rename.is_some() {
                        Some(chrome.status)
                    } else if state.cell_edit.is_some() {
                        Some(text)
                    } else if state.query.is_some() {
                        chrome.response
                    } else if state.palette.is_some() {
                        let rect = layout::palette_rect(state.viewport, 1);
                        Some(Viewport { height: layout::PALETTE_ROW, ..rect })
                    } else if state.find.is_some() && state.sidebar_edit.is_none() && !state.git_focus {
                        chrome.find
                    } else {
                        chrome.sidebar
                    };
                    let caret = match field {
                        Some(rect) => Viewport { width: 0.0, ..rect },
                        None => layout::caret_rect(
                            state.docs.active(),
                            &state.renderer.atlas,
                            &layout::Markdown::of(state.syntax.markdown(state.docs.active().id())),
                            text,
                        )
                            .unwrap_or(Viewport { width: 0.0, height: 0.0, ..text }),
                    };
                    ns_rect(caret)
                }
                None => NSRect::ZERO,
            };
            let in_window = self.convertRect_toView(in_view, None);
            match self.window() {
                Some(window) => window.convertRectToScreen(in_window),
                None => in_window,
            }
        }

        #[unsafe(method(characterIndexForPoint:))]
        fn character_index(&self, _point: NSPoint) -> NSUInteger {
            NSNotFound as NSUInteger
        }
    }

    unsafe impl NSWindowDelegate for EditorView {
        /// The last line of defence against closing a window with unsaved
        /// changes.
        #[unsafe(method(windowShouldClose:))]
        fn window_should_close(&self, _window: &NSWindow) -> bool {
            self.confirm_discard_all()
        }

        /// Back from another app: anything it wrote to an open file shows
        /// now, not at the next save. Files outside the project have no
        /// watcher, so this is their only trigger.
        #[unsafe(method(windowDidBecomeKey:))]
        fn window_did_become_key(&self, _notification: &NSNotification) {
            self.check_open_files();
            self.say_if_replaced(false);
            if let Some(mut state) = self.state_mut() {
                state.caret_since = Instant::now();
            }
            self.request_redraw();
            self.pump();
        }

        /// Blinking stops with the keyboard gone, and the caret must not be
        /// left in its off half.
        #[unsafe(method(windowDidResignKey:))]
        fn window_did_resign_key(&self, _notification: &NSNotification) {
            self.request_redraw();
            self.pump();
        }

        /// Uncovered: Agents mode reads what came due while it was not
        /// seen.
        #[unsafe(method(windowDidChangeOcclusionState:))]
        fn window_did_change_occlusion(&self, _notification: &NSNotification) {
            self.came_to_front();
        }

    }

    unsafe impl NSMenuDelegate for EditorView {
        /// The menu bar item's menu, made as it opens: see menubar.rs.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            menubar::fill(self, menu);
        }
    }
);

/// A fetched HEAD text arriving from a worker: the buffer it is for, the
/// gutter's epoch when it was asked for, and the text, or none when the
/// file is not in a repository.
type HeadText = (u64, u64, Option<String>);

/// What the gutter knows about one open file.
struct GutterState {
    /// The file as of HEAD, with a file HEAD lacks as the empty string.
    /// `None` means the file is not in a repository, so there are no marks.
    head: Option<std::sync::Arc<String>>,
    marks: Vec<crate::project::git::Mark>,
    /// The runs of changed lines the marks come from.
    changes: Vec<crate::ide::diff::Change>,
    /// The text `changes` describe; the buffer has moved on when it is not
    /// this very rope.
    text: Option<crate::text::rope::Rope>,
}

/// Files past this size get no gutter marks: the diff reads the whole
/// text after every pause in typing.
const GUTTER_MAX_BYTES: usize = 2 * 1024 * 1024;

/// How a question about a file changed behind the editor was answered.
enum Conflict {
    /// Write the buffer over what is on disk.
    Overwrite,
    /// Take what is on disk and drop the buffer's changes.
    Reload,
    Cancel,
}

/// How a question about unsaved changes was answered.
enum Discard {
    /// Nothing to lose: it was clean, or it has just been saved.
    Saved,
    /// Don't Save.
    Dropped,
    /// Cancel, or a save that did not reach disk.
    Cancel,
}

impl EditorView {
    /// The body of `menuForEvent:`, outside the class so it can return early.
    fn context_menu(&self, event: &NSEvent) -> Option<Retained<NSMenu>> {
        let mtm = MainThreadMarker::from(self);
        let point = self.convertPoint_fromView(event.locationInWindow(), None);
        let chrome = self.chrome();
        let sidebar = chrome.sidebar;
        let (x, y) = (point.x as f32, point.y as f32);

        // In Flows nothing else is there to have one.
        if self
            .state()
            .is_some_and(|state| state.surface == Surface::Flows)
        {
            return self.flows_context_menu(x, y);
        }

        let in_sidebar = sidebar.is_some_and(|r| r.contains(x, y));
        // Source Control fills the sidebar while it shows: a right-click
        // there is about Git, never about the file tree hidden behind it.
        let git_showing = self
            .state()
            .is_some_and(|state| state.git_open && !state.mcp.open);
        if in_sidebar && git_showing {
            let rect = sidebar.expect("in_sidebar implies a sidebar rectangle");
            return Some(self.git_context_menu(rect, x, y));
        }
        // Agents mode: the sidebar is the workspace list, with its own.
        if in_sidebar
            && self
                .state()
                .is_some_and(|state| state.surface == Surface::Agents)
        {
            return Some(self.agents_context_menu(x, y));
        }
        // MCP Servers fills it the same way, with its own.
        let mcp = self.state().is_some_and(|state| state.mcp.open);
        if in_sidebar && mcp {
            return Some(self.mcp_context_menu(x, y));
        }
        // The terminal has its own: copy and paste, never the document's
        // Cut or Find.
        if chrome.terminal.is_some_and(|r| r.contains(x, y)) {
            // It takes the keyboard, as a press does: its items act on it.
            if let Some(mut state) = self.state_mut() {
                state.terminal.focus = true;
                state.sidebar_keys = false;
            }
            // A tab of its strip has its own, about that tab.
            if self.terminal_tab_menu_at(x, y) {
                return Some(terminal_tab_menu(mtm));
            }
            return Some(terminal_context_menu(mtm));
        }
        let in_tab_bar = chrome.tabs.contains(x, y);
        let in_project = chrome.toolbar.contains(x, y)
            && self.state_mut().is_some_and(|mut state| {
                let State {
                    tree,
                    renderer,
                    surface,
                    ..
                } = &mut *state;
                *surface == Surface::Editor
                    && layout::toolbar_project(tree, &mut renderer.atlas, chrome.toolbar)
                        .contains(x, y)
            });

        // A right-click in a panel should also select what is under the
        // pointer, so the action applies to what was clicked rather than
        // to whatever happened to be selected before.
        if in_project {
            Some(project_menu(self))
        } else if in_tab_bar {
            let hit = self
                .ivars()
                .state
                .borrow()
                .tab_hits
                .iter()
                .find(|h| x >= h.x0 && x < h.x1)
                .map(|h| h.index);
            if let Some(mut state) = self.state_mut() {
                state.context_tab = hit;
            }
            // The empty strip right of the tabs offers a new one.
            Some(match hit {
                Some(_) => tab_menu(mtm),
                None => tab_strip_menu(mtm),
            })
        } else if in_sidebar {
            let rect = sidebar.expect("in_sidebar implies a sidebar rectangle");
            let index = {
                let state = self.state()?;
                layout::sidebar_row_at(&state.tree, sidebar_field(&state), rect, y)
            };
            if let Some(index) = index {
                let mut state = self.state_mut()?;
                // On one of the selected rows the selection stays, and the
                // menu's commands act on all of it; any other row is
                // selected alone. The tree takes the keyboard, as a press
                // does: the menu's items act on it.
                state.tree.select_for_menu(index);
                sidebar::take_tree_keys(&mut state);
                state.terminal.focus = false;
                let key = self.key_window();
                terminal::report_focus(&mut state, key);
                drop(state);
                self.request_redraw();
                self.pump();
                Some(sidebar_item_menu(mtm))
            } else {
                Some(project_menu(self))
            }
        } else if chrome.text.contains(x, y) && self.state().is_some_and(|state| table_grid(&state))
        {
            // The grid: its commands, on the cell under the pointer.
            self.table_secondary_press(x, y);
            Some(table_context_menu(mtm))
        } else {
            let lsp = self
                .state()
                .map(|state| lsp_server_for(&state, state.docs.active()).is_some())?;
            Some(editor_context_menu(mtm, lsp))
        }
    }

    /// The window's state, or `None` while a caller up the stack holds it:
    /// AppKit re-entered through a menu, a modal panel, a cursor rect or a
    /// redraw. Every path in goes through here or [`Self::state`], so a
    /// re-entry skips its work and asks for a redraw; with `panic = "abort"`
    /// a plain `borrow_mut` there would end the process.
    fn state_mut(&self) -> Option<std::cell::RefMut<'_, State>> {
        let state = self.ivars().state.try_borrow_mut().ok();
        if state.is_none() {
            self.ivars().needs_redraw.set(true);
        }
        state
    }

    /// [`Self::state_mut`] for reading.
    fn state(&self) -> Option<std::cell::Ref<'_, State>> {
        let state = self.ivars().state.try_borrow().ok();
        if state.is_none() {
            self.ivars().needs_redraw.set(true);
        }
        state
    }

    fn new(mtm: MainThreadMarker, state: State, frame: NSRect) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(Ivars {
            testing: std::env::var_os("CRC_SELFTEST").is_some(),
            state: RefCell::new(state),
            needs_redraw: Cell::new(false),
            animating: Cell::new(false),
            in_key_down: Cell::new(false),
            handling_key: Cell::new(false),
            holding_frame: Cell::new(false),
            draws_during_key_handler: Cell::new(0),
            deferred_change: Cell::new((false, false)),
            deferred_size: Cell::new(None),
            display_link: std::cell::OnceCell::new(),
            wheel_rest: Cell::new((None, 0.0)),
        });
        let this: Retained<Self> = unsafe { msg_send![super(this), initWithFrame: frame] };

        // Layer-hosting: hand AppKit our CAMetalLayer rather than letting it
        // make one. Order matters, setLayer must come before setWantsLayer.
        let layer = this.ivars().state.borrow().layer.clone();
        let base: &CALayer = &layer;
        this.setLayer(Some(base));
        this.setWantsLayer(true);
        // Files and images may be dropped anywhere on the window.
        this.registerForDraggedTypes(&NSArray::from_slice(&[
            unsafe { NSPasteboardTypeFileURL },
            unsafe { NSPasteboardTypePNG },
            unsafe { NSPasteboardTypeTIFF },
        ]));
        this.resize(frame.size);
        this
    }

    /// Starts an update check unless one is already out.
    fn start_update_check(&self, manual: bool) {
        {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            match &mut state.update {
                // Asking while a launch check is out makes it an asked one.
                Some((asked, _)) => *asked |= manual,
                None => state.update = Some((manual, crate::platform::update::spawn())),
            }
        }
        self.resume_display_link();
    }

    /// Takes a finished update check's answer. A launch check speaks only
    /// when there is something new; an asked one always answers, and opens
    /// the new release's page.
    fn poll_update(&self) {
        self.poll_update_install();
        self.check_replaced();
        let (manual, outcome) = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some((manual, rx)) = &state.update else {
                return;
            };
            let manual = *manual;
            let outcome = match rx.try_recv() {
                Ok(outcome) => outcome,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("the check stopped".to_owned()),
            };
            state.update = None;
            (manual, outcome)
        };
        let current = env!("CARGO_PKG_VERSION");
        let note = match (outcome, manual) {
            (Ok(Some(release)), false) => Some(format!(
                "crc {} is out: Help > Check for Updates installs it",
                release.version
            )),
            // Asked, and it can be installed here: download and check it.
            (Ok(Some(release)), true)
                if release.dmg.is_some()
                    && release.sums.is_some()
                    && crate::platform::update::running_app().is_some() =>
            {
                let version = release.version.clone();
                if let Some(mut state) = self.state_mut() {
                    state.update_install = Some((
                        version.clone(),
                        crate::platform::update::spawn_install(release),
                    ));
                }
                self.resume_display_link();
                Some(format!("downloading crc {version}…"))
            }
            (Ok(Some(release)), true) => Some(if self.ivars().testing {
                format!("crc {} is out; would open {}", release.version, release.url)
            } else {
                let _ = self.open(false, release.url.as_ref());
                format!(
                    "crc {} is out; its release page is open in your browser",
                    release.version
                )
            }),
            (Ok(None), true) => Some(format!("crc {current} is the latest release")),
            (Err(e), true) => Some(format!("could not check for updates: {e}")),
            (_, false) => None,
        };
        if let Some(note) = note {
            if let Some(mut state) = self.state_mut() {
                state.message = Some((note, Instant::now()));
            }
            self.request_redraw();
            self.pump();
        }
    }

    /// Says that crc was installed again under this running copy, with
    /// the restart that gets its permissions back a button away: once on
    /// focus and every half minute, `again` for each new terminal. Home
    /// offers the same from then on. Returns whether it was.
    pub(super) fn say_if_replaced(&self, again: bool) -> bool {
        if let Some(mut state) = self.state_mut() {
            state.replaced_checked = Instant::now();
        }
        if !crate::platform::update::replaced() {
            return false;
        }
        if let Some(mut state) = self.state_mut()
            && (again || !state.replaced)
        {
            state.replaced = true;
            state.tell(
                Said::new(layout::Feedback::Failure, "crc was updated on disk")
                    .detail(
                        "crc was reinstalled while open: until it is restarted, macOS withholds \
                         its permissions from its terminals, so git commit signing, SSH keys \
                         and the microphone fail",
                    )
                    .action(MessageAction::Restart)
                    .everywhere()
                    .stays(),
            );
        }
        self.request_redraw();
        true
    }

    /// Looks at the app on disk once every half minute of frames: an
    /// install from one of this window's own terminals brings nothing to
    /// the front.
    fn check_replaced(&self) {
        let due = self
            .state()
            .is_some_and(|state| state.replaced_checked.elapsed() >= REPLACED_CHECK_EVERY);
        if due {
            self.say_if_replaced(false);
        }
    }

    /// Quits to open crc again: Restart to Update (`to_update`) installs
    /// the downloaded release first, Restart crc only reopens what is on
    /// disk. The ordinary quit: unsaved documents ask first, and a cancel
    /// there cancels the restart too.
    fn restart(&self, to_update: bool) {
        let planned = self.state_mut().is_some_and(|mut state| {
            state.restart_on_quit = if to_update {
                crate::platform::update::Restart::to_update(
                    state.update_ready.as_ref(),
                    crate::platform::update::replaced(),
                )
            } else {
                Some(crate::platform::update::Restart::Relaunch)
            };
            state.restart_on_quit.is_some()
        });
        if planned {
            NSApplication::sharedApplication(MainThreadMarker::from(self)).terminate(None);
        }
    }

    /// Takes a finished download's answer: ready for Restart to Update, or
    /// why it was refused.
    fn poll_update_install(&self) {
        let said = {
            let Some(mut state) = self.state_mut() else {
                return;
            };
            let Some((version, rx)) = &state.update_install else {
                return;
            };
            let version = version.clone();
            let result = match rx.try_recv() {
                Ok(result) => result,
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => Err("the download stopped".to_owned()),
            };
            state.update_install = None;
            match result {
                Ok(ready) => {
                    let said = format!(
                        "crc {} is ready: Help > Restart to Update installs it",
                        ready.version
                    );
                    state.update_ready = Some(ready);
                    (layout::Feedback::Success, said)
                }
                Err(e) => (
                    layout::Feedback::Failure,
                    format!("could not install crc {version}: {e}"),
                ),
            }
        };
        if let Some(mut state) = self.state_mut() {
            state.say(said.0, said.1);
        }
        self.request_redraw();
        self.pump();
    }

    /// Whether the caret is blinking now: the setting allows it, the window
    /// has the keyboard, and this is not a test instance, whose captures
    /// must not depend on when they were taken.
    fn caret_blinks(&self, state: &State) -> bool {
        state.caret_blink
            && !self.ivars().testing
            // Nothing in Flows has a caret.
            && keys(state) != Keys::Flows
            && self.window().is_some_and(|window| window.isKeyWindow())
    }

    /// Schedules one redraw at the next blink toggle, replacing any already
    /// scheduled. A timer rather than the display link, which would draw
    /// every refresh to change the screen twice a second.
    fn arm_caret_blink(&self) {
        let cancel = || unsafe {
            let _: () = msg_send![
                objc2::class!(NSObject),
                cancelPreviousPerformRequestsWithTarget: self,
                selector: sel!(caretBlink:),
                object: None::<&AnyObject>
            ];
        };
        let Some(state) = self.state() else {
            return;
        };
        if !self.caret_blinks(&state) {
            drop(state);
            cancel();
            return;
        }
        let wait = caret_phase(state.caret_since.elapsed()).1;
        drop(state);
        cancel();
        let _: () = unsafe {
            msg_send![self, performSelector: sel!(caretBlink:),
                withObject: None::<&AnyObject>, afterDelay: wait.as_secs_f64()]
        };
    }

    /// Marks the view as needing a redraw, with no latency implications.
    ///
    /// Most redraws are not responses to a keypress: a resize, a folder
    /// opening, a modal panel closing. Timing those as "input latency" is
    /// how a save dialog left open for three seconds ends up reported as a
    /// three-second keystroke.
    fn request_redraw(&self) {
        if let Some(mut state) = self.state_mut() {
            state.cursor_rects_for = None;
        }
        self.ivars().needs_redraw.set(true);
    }

    /// Draws now if the display is ready for another frame, otherwise arms
    /// the display link to draw at the next refresh.
    ///
    /// This is the whole frame-pacing policy. Drawing straight from the event
    /// handler is the lowest-latency thing to do and is what happens for
    /// ordinary typing, which is far slower than the refresh rate. But
    /// `nextDrawable` blocks when the layer's drawable pool is empty, so
    /// input that outruns the display (key repeat, a trackpad flick, a
    /// resize storm) would stall the main thread inside AppKit's event
    /// dispatch. Deferring those to the next refresh coalesces them into one
    /// frame instead.
    /// Hands `target` to `/usr/bin/open`: a URL to the browser, a folder to
    /// Finder, or with `reveal` a path shown selected in its Finder window.
    /// The documented tools for each, without NSWorkspace. A test instance
    /// opens nothing, so a self-test never raises a window of another app.
    fn open(&self, reveal: bool, target: &std::ffi::OsStr) -> std::io::Result<()> {
        if self.ivars().testing {
            return Ok(());
        }
        let mut command = std::process::Command::new("/usr/bin/open");
        if reveal {
            command.arg("-R");
        }
        crate::platform::spawn_reaped(command.arg(target))
    }

    /// A wake for a worker thread: it queues `work` with this view on the
    /// main thread. The view lives as long as the process, which every
    /// worker's thread is inside of; see `ViewPointer`.
    fn wake(&self, poll: fn(&EditorView)) -> crate::platform::dispatch::Wake {
        let pointer = ViewPointer(self as *const EditorView);
        Box::new(move || {
            let pointer = &pointer;
            let queued = Box::new(QueuedPoll {
                view: pointer.0,
                poll,
            });
            // SAFETY: `poll_on_main` takes the box back and frees it.
            unsafe {
                crate::platform::dispatch::on_main(
                    Box::into_raw(queued) as *mut std::ffi::c_void,
                    poll_on_main,
                )
            };
        })
    }

    fn pump(&self) {
        if self.ivars().handling_key.get() || self.ivars().holding_frame.get() {
            self.request_redraw();
            return;
        }
        self.sync_data_preview();
        self.sync_native_preview();
        self.sync_html_preview();
        self.sync_terminal_search();
        if let Some(state) = self.state() {
            menubar::sync_if_changed(&state, MainThreadMarker::from(self));
        }
        notify::sync_if_changed(self);
        let ready = match self.state() {
            Some(state) => match state.last_draw {
                Some(t) => t.elapsed() >= state.frame_interval,
                None => true,
            },
            // Busy: leave it to the display link.
            None => false,
        };

        if ready {
            self.draw_now();
        } else {
            self.resume_display_link();
        }
    }

    fn sync_native_preview(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let path = state
            .docs
            .active()
            .is_preview_file()
            .then(|| state.docs.active().path.clone())
            .flatten();
        let text = chrome_of(&state).text;
        let frame = ns_rect(text);
        if let Some(current) = &state.native_preview
            && path.as_deref() == Some(current.path.as_path())
        {
            let view = current.view.clone();
            drop(state);
            unsafe {
                let _: () = msg_send![&*view, setFrame: frame];
            }
            return;
        }
        let previous = state.native_preview.take();
        drop(state);
        if let Some(previous) = previous {
            unsafe {
                let _: () = msg_send![&*previous.view, close];
                let _: () = msg_send![&*previous.view, removeFromSuperview];
            }
        }
        if let Some(path) = path
            && let Some(preview) = NativePreview::new(&path, frame)
        {
            unsafe {
                let _: () = msg_send![self, addSubview: &*preview.view];
            }
            if let Some(mut state) = self.state_mut() {
                state.native_preview = Some(preview);
            }
        }
    }

    /// Renders, then records how long the oldest pending input waited.
    fn draw_now(&self) {
        let render_started = Instant::now();
        if self.ivars().handling_key.get() {
            self.ivars()
                .draws_during_key_handler
                .set(self.ivars().draws_during_key_handler.get() + 1);
        }
        let size = self.frame().size;
        if size.width <= 0.0 || size.height <= 0.0 {
            // Nothing to draw into, and retrying every refresh until there is
            // would burn battery for a window nobody can see. The resize
            // that gives it a size asks for a redraw itself.
            self.ivars().needs_redraw.set(false);
            return;
        }
        crate::platform::jank::lap("draw.start");
        let Some(timing) = self.render() else {
            // No drawable, or the state was busy: nothing reached the screen.
            // The request stands, whatever it was for, and the display link
            // retries it at the next refresh. Any pending input keeps its
            // timestamp, so the frame that does appear is timed honestly.
            self.ivars().needs_redraw.set(true);
            self.resume_display_link();
            return;
        };
        self.ivars().needs_redraw.set(false);
        self.ivars().animating.set(layout::take_animating());
        self.arm_caret_blink();
        // Every change to the tabs or the folder is drawn, so the frame is
        // where the session is looked at; it is written a moment later.
        let snapshot = self.session_snapshot();

        let Some(mut state) = self.state_mut() else {
            return;
        };
        if let Some(snapshot) = snapshot
            && state.session_autosave.observe(snapshot, Instant::now())
            && let Some(link) = self.ivars().display_link.get()
        {
            link.setPaused(false);
        }
        if state.renderer.atlas.has_pending_shaping() {
            self.ivars().needs_redraw.set(true);
            if let Some(link) = self.ivars().display_link.get() {
                link.setPaused(false);
            }
        }
        // Another pane's document can send a parse from inside the frame;
        // the link polls for it.
        if state.syntax.busy()
            && let Some(link) = self.ivars().display_link.get()
        {
            link.setPaused(false);
        }
        state.last_draw = Some(Instant::now());

        // Cursor rects are AppKit's copy of the layout, and it only asks for
        // them again when told to. It was never told, so after dragging the
        // divider the resize cursor stayed where the divider used to be.
        let chrome = chrome_of(&state);
        let key = (
            chrome.text.x,
            chrome.text.y,
            chrome.text.width,
            chrome.text.height,
            chrome.sidebar.map(|r| r.width),
        );
        // The conflict buttons move with the text, so their cursor rects
        // are rebuilt when it scrolls or they change.
        let conflict_key = active_conflicts(&state).map(|view| {
            let buffer = state.docs.active();
            (
                buffer.id(),
                buffer.scroll_line,
                // By its bits: a trackpad moves them by parts of a column.
                buffer.scroll_x().to_bits() as usize,
                view.scroll,
                view.conflicts.len(),
                state.conflict_side,
            )
        });
        if state.conflict_cursor_key != conflict_key {
            state.conflict_cursor_key = conflict_key;
            state.cursor_rects_for = None;
        }
        let pointer_targets: Vec<Viewport> = state
            .lsp
            .bulb_rect
            .into_iter()
            .chain(
                state
                    .mcp
                    .hits
                    .iter()
                    .filter(|_| state.mcp.open)
                    .map(|(r, _)| *r),
            )
            .chain(
                state
                    .mcp
                    .page_hits
                    .iter()
                    .filter(|_| mcp_details(&state))
                    .map(|(r, _)| *r),
            )
            .chain(
                state
                    .settings_page
                    .hits
                    .iter()
                    .filter(|_| column_of(&state) == Column::Settings)
                    .map(|(r, _)| *r),
            )
            .collect();
        if state.pointer_targets != pointer_targets {
            state.pointer_targets = pointer_targets;
            state.cursor_rects_for = None;
        }
        let hotspots = layout::hotspots();
        if state.hotspots != hotspots {
            state.hotspots = hotspots;
            state.cursor_rects_for = None;
        }
        if state.cursor_rects_for != Some(key) {
            state.cursor_rects_for = Some(key);
            if let Some(window) = self.window() {
                // Queued, not called: AppKit rebuilds them on its next pass
                // through the run loop, after this borrow is long gone.
                window.invalidateCursorRectsForView(self);
            }
        }

        if let Some(input_at) = state.pending_input.take() {
            let total = input_at.elapsed();
            state.latency.record(total);
            if state.worst.is_none_or(|(w, _)| total > w) {
                state.worst = Some((total, timing));
            }
            // The pre-render wait includes input handling and frame pacing;
            // Metal's phases alone cannot explain those delays.
            if total > Duration::from_micros(8333) {
                eprintln!(
                    "slow frame #{}: {:.2}ms total, {:.2}ms until render = acquire {:.2} + encode {:.2} + commit {:.2}  ({} quads)",
                    state.latency.count(),
                    total.as_secs_f64() * 1e3,
                    render_started
                        .saturating_duration_since(input_at)
                        .as_secs_f64()
                        * 1e3,
                    timing.acquire.as_secs_f64() * 1e3,
                    timing.encode.as_secs_f64() * 1e3,
                    timing.commit.as_secs_f64() * 1e3,
                    state.glyphs.len(),
                );
            }
        }
        // AppKit's setTitle can take several milliseconds. Let the content
        // frame reach Metal before asking AppKit to update the window chrome.
        let sync_title = std::mem::take(&mut state.title_sync_pending);
        drop(state);
        if sync_title {
            self.sync_title();
        }
        self.claude_after_frame();
        self.terminal_after_frame();
        self.history_after_frame();
        self.scrub_after_frame();
        self.activity_after_frame();
    }

    /// The session as the autosave sees it after a frame: what would be
    /// written, or nothing for a window whose session is not kept. A test
    /// instance keeps one only when its scenario asks (`CRC_SELFTEST_SESSION`):
    /// the scenarios launch on folders of their own and share a home, and
    /// a later one launched on nothing must not find their tabs.
    fn session_snapshot(&self) -> Option<Session> {
        static IN_TESTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if self.state()?.ephemeral_session {
            return None;
        }
        if self.ivars().testing
            && !IN_TESTS.get_or_init(|| std::env::var_os("CRC_SELFTEST_SESSION").is_some())
        {
            return None;
        }
        self.capture_session()
    }

    /// Creates the display link on first use and unpauses it.
    ///
    /// Created lazily because `displayLinkWithTarget:selector:` binds to the
    /// display the view is currently on, which is only known once the view is
    /// in a window.
    fn resume_display_link(&self) {
        if let Some(link) = self.ivars().display_link.get() {
            link.setPaused(false);
            return;
        }

        // CADisplayLink retains its target, so this view and its link hold
        // each other. The view lives for the process lifetime, so that is a
        // cycle by design rather than a leak; it would need breaking if
        // views ever became closable.
        let link =
            unsafe { self.displayLinkWithTarget_selector(self, objc2::sel!(onDisplayLink:)) };
        // Common modes, not the default mode. During a trackpad scroll or a
        // live window resize AppKit switches the run loop into event-tracking
        // mode, and a link registered only on the default mode goes silent
        // for exactly the gestures that most need paced frames.
        unsafe {
            link.addToRunLoop_forMode(&NSRunLoop::currentRunLoop(), NSRunLoopCommonModes);
        }
        link.setPaused(false);
        let _ = self.ivars().display_link.set(link);
    }

    /// Opens `path` in a tab, or switches to its tab when it is already open.
    ///
    /// Shared by the open panel, the sidebar, the palette and the Apple Event
    /// that Finder and `open -a` send, so every route reports failures the
    /// same way and none of them can replace a document somebody is editing.
    pub fn load_path(&self, path: &str) -> bool {
        if std::path::Path::new(path).is_dir() {
            self.load_folder_path(path);
            return true;
        }
        // A file is for the editor: Cmd-click on a path an agent printed
        // goes there.
        if self
            .state()
            .is_some_and(|state| state.surface != Surface::Editor)
        {
            self.set_surface(Surface::Editor);
        }
        // And it has the keyboard, not the Explorer's tree: Space in the
        // tree, which opens files through here too, takes it back.
        if let Some(mut state) = self.state_mut() {
            state.sidebar_keys = false;
        }
        // Finder and `open -a` deliver documents after launch, by which
        // point the argv path has already decided there is no project. Adopt
        // the file's own directory so the sidebar is useful either way.
        let mut adopted_folder = false;
        {
            let Some(mut state) = self.state_mut() else {
                return false;
            };
            if state.tree.root().is_none()
                && let Some(dir) = std::path::Path::new(path).parent()
                && dir.is_dir()
                && !too_broad_to_adopt(dir)
            {
                set_project_root(&mut state, dir);
                adopted_folder = true;
            }
        }
        if adopted_folder {
            self.watch_project();
            self.resume_display_link();
        }

        // A document lives in one pane. Open elsewhere, it comes to the
        // front there rather than opening a second copy that could diverge.
        let elsewhere = {
            let Some(state) = self.state() else {
                return false;
            };
            pane_holding(&state, std::path::Path::new(path))
        };
        if let Some((pane, tab)) = elsewhere {
            self.focus_pane(pane);
            if !self.activate_tab(tab)
                && let Some(mut state) = self.state_mut()
            {
                // Already the front tab there: nothing switched, but a
                // page may still be over it.
                uncover_column(&mut state);
            }
            return true;
        }

        let existing_data = self.state().and_then(|state| {
            state.docs.iter().position(|buffer| {
                state
                    .queries
                    .get(&buffer.id())
                    .is_some_and(|view| view.preview && same_file(&view.source, Path::new(path)))
            })
        });
        if let Some(index) = existing_data {
            self.activate_tab(index);
            return true;
        }
        let Some(mut state) = self.state_mut() else {
            return false;
        };
        match state.docs.open(path) {
            Ok(()) => {
                uncover_column(&mut state);
                reveal_active_tab(&mut state);
                let format = state.docs.active().disk_format();
                let name = state.name_for(Path::new(path));
                let note = if state.docs.active().is_read_only() {
                    format!(
                        "opened {name} read-only: it is over {}",
                        crate::text::buffer::human_size(crate::text::buffer::read_only_limit())
                    )
                } else if format.encoding == crate::text::file_format::Encoding::Windows1252 {
                    format!("opened {name} as Windows-1252; unsupported characters cannot be saved")
                } else if format.line_ending_label() == "mixed endings" {
                    format!("opened {name} with mixed line endings")
                } else {
                    format!("opened {name}")
                };
                state.tell(
                    Said::new(layout::Feedback::Info, note).detail(shown_path(Path::new(path))),
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::FileTooLarge => {
                state.message = Some((format!("not opened: {e}"), Instant::now()));
                drop(state);
                // A test instance cannot answer a modal; the status says it.
                if !self.ivars().testing {
                    ask(
                        MainThreadMarker::from(self),
                        "File too large to open",
                        &e.to_string(),
                        &["OK"],
                    );
                }
                return true;
            }
            Err(e) => {
                state.message = Some((format!("open failed: {e}"), Instant::now()));
            }
        }
        drop(state);
        self.lsp_sync_open();
        true
    }

    /// Brings the active document's parse tree up to date.
    ///
    /// Called after anything that changes the text or which document is
    /// showing. The rules, which trees belong to which document and when an
    /// incremental parse is allowed, live in [`SyntaxStore::update_async`],
    /// where they can be tested without a window. Files past
    /// [`reparse_budget`] parse on the syntax worker rather than stall the
    /// editor, and [`EditorView::poll_syntax`] takes the result in.
    fn reparse(&self) {
        let Some(mut state) = self.state_mut() else {
            return;
        };
        let State {
            docs,
            syntax,
            spans,
            responses,
            queries,
            data_preview_attempts,
            panes,
            ..
        } = &mut *state;
        syntax.update_async(docs.active_mut(), reparse_budget(), first_parse_budget());
        // Closed tabs take their trees with them.
        let open = |id: u64| {
            docs.iter().any(|b| b.id() == id)
                || panes.iter().any(|p| p.docs.iter().any(|b| b.id() == id))
        };
        syntax.retain(open);
        responses.retain(|id, _| open(*id));
        queries.retain(|id, _| open(*id));
        data_preview_attempts.retain(|id| open(*id));
        if !syntax.has(docs.active().id()) {
            spans.clear();
        }
        let busy = syntax.busy();
        drop(state);
        // The link polls for the parse; a paused one would never see it.
        if busy {
            self.resume_display_link();
        }
    }

    /// Takes in parses the syntax worker has finished, and redraws for them.
    fn poll_syntax(&self) {
        if self
            .state_mut()
            .is_some_and(|mut state| state.syntax.poll())
        {
            self.request_redraw();
        }
    }

    /// Mirrors the filename and dirty state into the title bar, including the
    /// dot in the close button that macOS users read as "unsaved".
    fn sync_title(&self) {
        let Some(window) = self.window() else {
            return;
        };
        let Some(state) = self.state() else {
            return;
        };
        // With nothing open the window is the app, not a document.
        let title = if state.docs.is_home() {
            "crc".to_string()
        } else {
            state.docs.title(state.docs.active_index())
        };
        let dirty = state.docs.active().is_dirty();
        drop(state);

        window.setTitle(&NSString::from_str(&title));
        window.setDocumentEdited(dirty);
    }

    /// Records which tab the pointer is over, redrawing only when it changes.
    ///
    /// `mouseMoved:` fires on every pixel of movement; redrawing each time
    /// would spend a frame on nothing. A non-finite point means the pointer
    /// left the window.
    fn note_hover(&self, x: f32, y: f32) {
        layout::set_pointer(Some((x, y)));
        let hot_changed = self.state_mut().is_some_and(|mut state| {
            let hot = if x.is_finite() {
                layout::hotspot_at(&state.hotspots, x, y)
            } else {
                None
            };
            let changed = state.hot != hot;
            state.hot = hot;
            changed
        });
        if hot_changed {
            self.request_redraw();
            self.pump();
        }
        let chrome = self.chrome();
        let over = (x.is_finite() && chrome.tabs.contains(x, y))
            .then(|| {
                let state = self.state()?;
                state
                    .tab_hits
                    .iter()
                    .find(|hit| x >= hit.x0 && x < hit.x1)
                    .map(|hit| hit.index)
            })
            .flatten();
        let Some(mut state) = self.state_mut() else {
            return;
        };
        if state.hovered_tab == over {
            return;
        }
        state.hovered_tab = over;
        drop(state);
        self.invalidate_tab_cursors();
        self.request_redraw();
        self.pump();
    }

    /// Cursor rectangles and tooltips for the frame's shared controls,
    /// only those inside `within` when a modal panel covers the rest.
    fn add_hotspot_rects(&self, spots: &[layout::Hotspot], within: Option<Viewport>) {
        self.removeAllToolTips();
        let inside = |r: Viewport| {
            within.is_none_or(|w| {
                r.x >= w.x
                    && r.y >= w.y
                    && r.x + r.width <= w.x + w.width
                    && r.y + r.height <= w.y + w.height
            })
        };
        for spot in spots.iter().filter(|s| inside(s.rect)) {
            let rect = ns_rect(spot.rect);
            match spot.cursor {
                layout::Cursor::Pointing => {
                    self.addCursorRect_cursor(rect, &NSCursor::pointingHandCursor())
                }
                layout::Cursor::Text => self.addCursorRect_cursor(rect, &NSCursor::IBeamCursor()),
                layout::Cursor::Arrow => self.addCursorRect_cursor(rect, &NSCursor::arrowCursor()),
            }
            if spot.tip.is_some() {
                // Asked back through `view:stringForToolTip:point:userData:`,
                // which finds the control by the point.
                unsafe {
                    self.addToolTipRect_owner_userData(rect, self, std::ptr::null_mut());
                }
            }
        }
    }

    /// The close button appears and disappears with hover, so its pointer
    /// rectangle has to be rebuilt when it does.
    fn invalidate_tab_cursors(&self) {
        if let Some(window) = self.window() {
            window.invalidateCursorRectsForView(self);
        }
    }

    /// Where everything in the window is, right now. The only place that is
    /// worked out: drawing, hit-testing and scrolling all read this.
    fn chrome(&self) -> Chrome {
        // Also re-entrant: AppKit calls resetCursorRects during tracking,
        // which can land mid-edit. An empty layout for one call is invisible;
        // panicking is not.
        let Some(state) = self.state() else {
            return Chrome::new(Viewport::new(0.0, 0.0), None, 0);
        };
        chrome_of(&state)
    }

    /// Text area size in whole rows and columns, which is what the buffer
    /// needs to keep the cursor on screen in both axes.
    fn grid(&self) -> (usize, usize) {
        let chrome = self.chrome();
        let Some(state) = self.state() else {
            return (24, 80);
        };
        let m = state.renderer.atlas.metrics;
        let gutter = layout::gutter_width(state.docs.active(), &state.renderer.atlas);
        (
            chrome.text.rows(m.line_height),
            chrome.text.columns(m.advance, gutter),
        )
    }
}

/// Holds the view so the delegate can route opened documents to it.
pub struct DelegateIvars {
    view: Retained<EditorView>,
    /// Agents mode once launching is done, unless a document opens first.
    agents_at_launch: Cell<bool>,
}

define_class!(
    // SAFETY:
    // - NSObject has no subclassing requirements.
    // - AppDelegate does not implement Drop.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "CrcAppDelegate"]
    #[ivars = DelegateIvars]
    struct AppDelegate;

    unsafe impl NSObjectProtocol for AppDelegate {}

    unsafe impl NSApplicationDelegate for AppDelegate {
        /// Finder double-clicks and `open -a crc <file>` arrive here as
        /// an Apple Event, not as argv. Without this the bundle would launch
        /// but silently ignore the file it was asked to open.
        #[unsafe(method(application:openFile:))]
        fn open_file(&self, _app: &NSApplication, filename: &NSString) -> bool {
            // A launch to open a document shows it in the editor.
            self.ivars().agents_at_launch.set(false);
            let view = &self.ivars().view;
            let opened = view.load_path(&filename.to_string());
            if let Some(mut state) = view.state_mut()
                && let Some(note) = state.launch_note.take()
            {
                state.say(layout::Feedback::Failure, note);
            }
            // Without this the window keeps whatever title it had, which for
            // a freshly launched app is "Untitled" over somebody's file.
            view.sync_title();
            view.reparse();
            view.request_redraw();
            view.pump();
            opened
        }

        /// A plain launch opens on Agents mode, as the switch does. Called
        /// after `application:openFile:` for a document the app was
        /// launched to open, which keeps the editor.
        #[unsafe(method(applicationDidFinishLaunching:))]
        fn did_finish_launching(&self, _notification: &NSNotification) {
            if self.ivars().agents_at_launch.take() {
                let view = &self.ivars().view;
                view.set_surface(Surface::Agents);
                view.request_redraw();
            }
        }

        /// Back from another app: Agents mode reads what came due while
        /// crc was behind it.
        #[unsafe(method(applicationDidBecomeActive:))]
        fn did_become_active(&self, _notification: &NSNotification) {
            self.ivars().view.came_to_front();
        }

        /// One window, and closing it means you are done.
        #[unsafe(method(applicationShouldTerminateAfterLastWindowClosed:))]
        fn should_terminate_after_close(&self, _app: &NSApplication) -> bool {
            true
        }

        /// Cmd-Q is the other way to lose unsaved work, so it asks too.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _app: &NSApplication) -> NSApplicationTerminateReply {
            let view = &self.ivars().view;
            if !view.confirm_discard_all() {
                if let Some(mut state) = view.state_mut() {
                    state.quit.cancel();
                    state.restart_on_quit = None;
                }
                return NSApplicationTerminateReply::TerminateCancel;
            }
            // A restart: the new app (Restart to Update) goes where this
            // one is now, before anything is saved or shut down, so a
            // failure keeps this one running with nothing lost; then this
            // one is opened again once it has gone.
            let restart = view
                .state_mut()
                .and_then(|mut state| state.restart_on_quit.take());
            if let Some(restart) = restart
                && let Err(e) = restart.perform(crate::platform::update::running_app().as_deref())
            {
                if let Some(mut state) = view.state_mut() {
                    // Not quitting after all: the next attempt asks again.
                    state.quit.cancel();
                    state.say(layout::Feedback::Failure, e);
                }
                view.request_redraw();
                return NSApplicationTerminateReply::TerminateCancel;
            }
            // The Agents panel's arrangement goes to disk on a worker; a
            // fold or a toggle just before this still has to land.
            if let Some(state) = view.state() {
                state.agents.flush_arrangement();
            }
            // Written only once quitting is certain: recording a session for
            // a quit the user then cancelled would overwrite the real one.
            // Busy: quit without the session rather than abort.
            let (session, ephemeral) = view.state_mut().map_or((None, true), |mut state| {
                (state.quit.take_session(), state.ephemeral_session)
            });
            if let Some(session) = session {
                if let Some((root, branch)) = view.state().and_then(|s| s.branch_session.clone()) {
                    session.save_branch(&root, &branch);
                }
                if !ephemeral {
                    session.save();
                }
            }
            // Sessions a helper holds outlive this window when the session
            // is kept, each with what the next window needs to show it;
            // otherwise they end with it, as the others do.
            if let Some(mut state) = view.state_mut() {
                let active = state.terminal.active;
                let dir = crate::term::hold::dir();
                for (index, tab) in state.terminal.tabs.iter_mut().enumerate() {
                    let Some(id) = &tab.held else {
                        continue;
                    };
                    match &dir {
                        Some(dir) if !ephemeral => {
                            crate::term::hold::leave(
                                dir,
                                id,
                                &crate::term::hold::Left {
                                    events_read: tab.events_read,
                                    active: index == active,
                                    agent: tab.claude
                                        || tab.status.as_ref().is_some_and(|s| {
                                            s.app.as_deref().is_some_and(|a| a.contains("claude"))
                                        }),
                                    workspace: tab.workspace.clone().unwrap_or_default(),
                                    // Where it is among the tabs, as a
                                    // drag may have put it.
                                    order: Some(index),
                                },
                            );
                            tab.session.detach();
                        }
                        _ => tab.session.end(),
                    }
                }
            }
            if let Some(mut state) = view.state_mut() {
                for server in state.lsp.servers.values_mut() {
                    server.shutdown();
                }
                // A moment, shared by all of them, to answer and exit.
                let until = Instant::now() + Duration::from_millis(300);
                for server in state.lsp.servers.values_mut() {
                    server.finish_shutdown(until);
                }
            }
            // A copy still running stops here: nothing half copied is left.
            view.finish_file_job();
            view.claude_shutdown();
            view.history_finish();
            // The window's state is never dropped: the tunnel's ssh is
            // ended here, or it would go on without crc.
            let tunnel = view
                .state_mut()
                .and_then(|mut state| state.phone_tunnel.take());
            drop(tunnel);
            NSApplicationTerminateReply::TerminateNow
        }
    }
);

/// Largest file whose keystrokes parse on the main thread. Past it, up to
/// [`crate::syntax::PARSE_CAP_BYTES`], they parse on the syntax worker;
/// a file's first parse follows [`first_parse_budget`] instead.
///
/// Set from measurement, not taste. On the main thread a keystroke costs its
/// incremental parse, several times more when keystrokes come a frame apart,
/// as typing does, than back to back: the core has cooled in between. Handed
/// to the worker it costs moving the tree on screen and a copy of it, and
/// the colours near the edit catch up a few milliseconds later
/// (examples/syntax_latency.rs, keystrokes a frame apart, M2 Pro):
///
/// ```text
///             here, mean (max)    on the worker, mean (max)   caught up
///   128 KiB    1.29 ms (2.09)      0.057 ms (0.43)              4.6 ms
///   256 KiB    2.50 ms (4.29)      0.053 ms (0.29)              4.3 ms
///   512 KiB    3.51 ms (7.18)      0.028 ms (0.06)              7.1 ms
///     1 MiB    6.88 ms (9.94)      0.019 ms (0.04)             10.6 ms
///     4 MiB   11.2 ms (13.7)       0.012 ms (0.04)             13.5 ms
/// ```
///
/// Under 64 KiB a parse is about a millisecond at worst and the colours are
/// exact on the frame that shows the keystroke.
fn reparse_budget() -> usize {
    64 * 1024
}

/// Largest file whose first parse runs on the main thread, so it opens
/// coloured. Past this it opens plain and takes its colour when the worker's
/// parse lands. Linear in size: ~47 ms at 512 KiB, paid once on opening.
fn first_parse_budget() -> usize {
    512 * 1024
}

/// Whether a document indents with spaces, and how wide a level is, from
/// its first indented lines. Spaces and four when nothing says otherwise.
fn indent_style(rope: &crate::text::rope::Rope) -> (bool, u32) {
    let lines = rope.len_lines().min(400);
    let mut widths = Vec::new();
    for line in 0..lines {
        let start = rope.line_to_byte(line);
        let end = rope.len_bytes().min(start + 64);
        let head = rope.slice_to_string(start..end);
        if head.starts_with('\t') {
            return (false, 4);
        }
        let n = head.chars().take_while(|c| *c == ' ').count();
        if n > 0 && head.chars().nth(n).is_some_and(|c| !c.is_whitespace()) {
            widths.push(n);
        }
    }
    let unit = widths.iter().copied().min().unwrap_or(4);
    (true, if unit == 2 { 2 } else { 4 })
}

/// Sets whether `buffer` wraps, and at what width, for a text area `cols`
/// columns wide. One column is left for the caret at the end of a row.
fn apply_wrap(buffer: &mut Buffer, setting: crate::platform::settings::WordWrap, cols: usize) {
    use crate::platform::settings::WordWrap;
    let on = buffer.wrap_choice.unwrap_or(match setting {
        WordWrap::On => true,
        WordWrap::Off => false,
        WordWrap::Auto => wraps_by_default(buffer),
    });
    let wrap = on.then(|| cols.saturating_sub(1).max(crate::text::wrap::MIN_COLUMNS));
    if buffer.wrap != wrap {
        buffer.wrap = wrap;
        buffer.scroll_row = 0;
    }
}

/// Prose wraps unless told otherwise; code does not.
fn wraps_by_default(buffer: &Buffer) -> bool {
    matches!(
        buffer.extension().as_deref(),
        Some("md" | "markdown" | "mdx" | "txt" | "text" | "rst" | "adoc" | "org")
    )
}

/// The language a buffer's server speaks, from its extension.
/// Times a language server is started again after stopping, per session.
const LSP_MAX_RESTARTS: u32 = 3;
/// A server that stopped sooner than this after starting is not restarted.
const LSP_RESTART_AFTER: Duration = Duration::from_secs(30);

/// How often a running window looks at whether the app on disk was
/// replaced under it, beyond each time it comes to the front.
const REPLACED_CHECK_EVERY: Duration = Duration::from_secs(30);

/// Documents past this are not given to a language server: every pause in
/// typing would send the whole text again (full sync), and servers choke on
/// generated files that size anyway.
const LSP_MAX_BYTES: usize = 8 * 1024 * 1024;

fn lsp_language(buffer: &Buffer) -> Option<Language> {
    buffer
        .extension()
        .and_then(|e| Language::from_extension(&e))
        .filter(|_| buffer.path.is_some() && buffer.rope.len_bytes() <= LSP_MAX_BYTES)
}

/// The server that knows `buffer`, when there is one and it is ready.
/// The chip icon for a suggestion: what it is when that is known,
/// otherwise where it came from.
fn completion_icon(
    candidate: &crate::complete::Candidate,
    items: &[crate::lsp::Completion],
) -> char {
    use crate::complete::Source;
    use crate::project::icons;
    match candidate.source {
        Source::Server => candidate
            .server
            .and_then(|i| items.get(i))
            .map_or(icons::SYMBOL_VARIABLE, |item| {
                icons::for_lsp_kind(item.kind)
            }),
        Source::Dictionary => icons::SYMBOL_FIELD,
        Source::Symbol => icons::for_kind(candidate.why.split(' ').next().unwrap_or("")),
        Source::History => icons::HISTORY,
        Source::Word => icons::SYMBOL_TEXT,
        Source::Path if candidate.insert.ends_with('/') => icons::FOLDER_OUTLINE,
        Source::Path => icons::FILE,
    }
}

/// While a `.gitignore` is being edited: what the line at the caret would
/// ignore, with the picked suggestion in place of what is typed, so the
/// Explorer shows the effect before the file is saved.
fn ignore_preview(
    buffer: &Buffer,
    completion: Option<&CompletionPopup>,
    tree: &crate::project::tree::Tree,
) -> std::collections::HashSet<std::path::PathBuf> {
    let mut found = std::collections::HashSet::new();
    let Some(file) = buffer
        .path
        .as_deref()
        .filter(|f| crate::complete::is_ignore_file(f))
    else {
        return found;
    };
    let open = completion.is_some_and(|c| c.buffer == buffer.id() && c.path);
    if !buffer.is_dirty() && !open {
        return found;
    }
    let caret = buffer.cursor();
    let line = buffer.rope.byte_to_line(caret);
    let start = buffer.rope.line_to_byte(line);
    let mut text = buffer.rope.line(line);
    if let Some(popup) = completion.filter(|c| c.buffer == buffer.id() && c.path)
        && let Some(picked) = popup.shown.get(popup.selected)
        && popup.anchor >= start
    {
        text = format!(
            "{}{}",
            buffer.rope.slice_to_string(start..popup.anchor),
            picked.insert
        );
    }
    let Some(pattern) = crate::complete::glob::parse(&text) else {
        return found;
    };
    let base = if file.ends_with(".git/info/exclude") {
        file.parent().and_then(Path::parent).and_then(Path::parent)
    } else {
        file.parent()
    };
    let Some(base) = base else {
        return found;
    };
    for row in tree.rows() {
        let Ok(relative) = row.path.strip_prefix(base) else {
            continue;
        };
        if pattern.matches(&relative.to_string_lossy(), row.is_dir) {
            found.insert(row.path.clone());
        }
    }
    found
}

/// When the text before the caret is a path, where it points.
fn completion_path_query(state: &State) -> Option<crate::complete::PathQuery> {
    let buffer = state.docs.active();
    let caret = buffer.cursor();
    let line_start = buffer.rope.line_to_byte(buffer.rope.byte_to_line(caret));
    let before = buffer.rope.slice_to_string(line_start..caret);
    crate::complete::path_query(&before, buffer.path.as_deref(), state.tree.root())
}

/// When the caret is where one of the HTML or CSS lists applies: how many
/// bytes of the name are typed, and whether the list opens before any are.
fn completion_dictionary(buffer: &Buffer) -> Option<(usize, bool)> {
    let language = buffer
        .extension()
        .and_then(|e| Language::from_extension(&e))?;
    crate::complete::dictionary::typed_at(language, &buffer.rope, buffer.cursor())
}

/// What completion history and the index are kept per: the project, or the
/// file's folder when there is none.
fn project_key(state: &State) -> Option<std::path::PathBuf> {
    state.tree.root().map(Path::to_path_buf).or_else(|| {
        state
            .docs
            .active()
            .path
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
    })
}

/// The history's language key: the extension, or the name of a file that
/// has none (`.gitignore`, `Makefile`).
fn completion_language(buffer: &Buffer) -> String {
    buffer
        .extension()
        .map(|e| e.to_string())
        .unwrap_or_else(|| {
            buffer
                .path
                .as_deref()
                .and_then(Path::file_name)
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
        })
}

/// Where a page's details draw: the focused pane's whole column, tabs
/// and breadcrumbs included, since those name a document the details are
/// not. Close, Escape or the strip gives the column back.
fn details_rect(chrome: &Chrome) -> Viewport {
    let top = chrome.tabs.y;
    Viewport {
        y: top,
        height: chrome.text.y + chrome.text.height - top,
        ..chrome.text
    }
}

fn lsp_server_for<'a>(state: &'a State, buffer: &Buffer) -> Option<&'a crate::lsp::client::Server> {
    let language = lsp_language(buffer)?;
    state
        .lsp
        .servers
        .get(&crate::lsp::servers::server_key(language))
        .filter(|s| s.is_ready())
}

/// The server for `key` (a `server_key`), when it has finished starting.
fn ready_server(
    lsp: &mut HashMap<Language, crate::lsp::client::Server>,
    key: Language,
) -> Option<&mut crate::lsp::client::Server> {
    lsp.get_mut(&key).filter(|s| s.is_ready())
}

/// Brings the active document's merge conflicts up to date with its text
/// and with Git's status. Cheap when nothing changed.
fn sync_conflicts(state: &mut State) {
    let State {
        docs,
        conflict_scans,
        git,
        ..
    } = state;
    let generation = git.generation();
    crate::platform::conflicts::sync(conflict_scans, docs.active(), generation, |path| {
        git.is_conflicted(path)
    });
    let open: Vec<u64> = docs.iter().map(|b| b.id()).collect();
    crate::platform::conflicts::prune(conflict_scans, &open);
}

/// The active document's conflicts, when it has any or Git has it
/// unmerged, and nothing else has the editor column.
fn active_conflicts(state: &State) -> Option<&crate::platform::conflicts::View> {
    if diffing(state) || active_review(state).is_some() {
        return None;
    }
    state
        .conflict_scans
        .get(&state.docs.active().id())?
        .view
        .as_ref()
}

fn active_conflicts_mut(state: &mut State) -> Option<&mut crate::platform::conflicts::View> {
    if diffing(state) || active_review(state).is_some() {
        return None;
    }
    let id = state.docs.active().id();
    state.conflict_scans.get_mut(&id)?.view.as_mut()
}

/// The columns are showing: side-by-side mode, on a document that has
/// conflicts.
fn side_by_side(state: &State) -> bool {
    state.conflict_side && active_conflicts(state).is_some_and(|v| !v.conflicts.is_empty())
}

/// The review in the active tab, when it is one.
/// Shows change `change` of Source Control in the diff tab: the one
/// already open, renamed for this change, or a new one. A diff tab left in
/// another pane moves to this one.
/// A change's file on disk.
fn change_path(state: &State, change: usize) -> Option<std::path::PathBuf> {
    let snapshot = state.git.snapshot.as_ref()?;
    Some(snapshot.root.join(&snapshot.changes.get(change)?.path))
}

fn open_diff_tab(state: &mut State, change: usize, staged: bool) {
    let Some(path) = state
        .git
        .snapshot
        .as_ref()
        .and_then(|s| s.changes.get(change))
        .map(|c| c.path.clone())
    else {
        return;
    };
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let label = format!(
        "{name} ({})",
        if staged { "Staged" } else { "Working tree" }
    );
    let existing = state
        .diff_tab
        .and_then(|id| state.docs.iter().position(|b| b.id() == id));
    match existing {
        Some(index) => {
            state.docs.switch(index);
            state.docs.active_mut().label = Some(label);
        }
        None => {
            if let Some(id) = state.diff_tab {
                for pane in &mut state.panes {
                    let index = pane.docs.iter().position(|b| b.id() == id);
                    if let Some(index) = index {
                        pane.docs.close(index);
                    }
                }
            }
            let mut tab = Buffer::generated(&label, "txt", "");
            tab.set_view_only(true);
            state.diff_tab = Some(tab.id());
            state.docs.push(tab);
        }
    }
    state.completion = None;
    reveal_active_tab(state);
}

/// Drops what was kept about a closed document: its HEAD text for the
/// gutter (up to 2 MB each), and the timers that would work on it.
fn forget_document(state: &mut State, id: u64) {
    if all_docs(state).any(|d| d.iter().any(|b| b.id() == id)) {
        return;
    }
    state.gutter.docs.remove(&id);
    state.gutter.dirty.remove(&id);
    state.gutter.pending.remove(&id);
    state.gutter.stale.remove(&id);
    state.heat.docs.remove(&id);
    state.heat.dirty.remove(&id);
    state.heat.pending.remove(&id);
    state.lsp.dirty.remove(&id);
    state.conflict_scans.remove(&id);
    state.tables.remove(&id);
    state.issue_tabs.remove(&id);
    // Either side of the file history gone: stepping stops. A version
    // left open stays a read-only tab.
    if state.scrub.as_ref().is_some_and(|s| s.involves(id)) {
        state.scrub = None;
    }
}

/// What has the editor column.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Column {
    /// The MCP page.
    Mcp,
    /// The Settings page.
    Settings,
    /// A Source Control change, in its tab.
    GitDiff,
    /// A document's merge conflicts as columns.
    ConflictColumns,
    /// A CSV or TSV document as a grid.
    Table,
    /// Claude's proposed change, in its tab.
    Review,
    /// Nothing open.
    Home,
    /// The active document, with a preview beside it when one is open.
    Text,
}

/// Which mode draws the editor column. Drawing, hit testing, cursor rects
/// and the preview all ask this, in this one order.
fn column_of(state: &State) -> Column {
    if mcp_details(state) {
        Column::Mcp
    } else if state.settings_page.open {
        Column::Settings
    } else if diffing(state) {
        Column::GitDiff
    } else if side_by_side(state) {
        Column::ConflictColumns
    } else if active_review(state).is_some() {
        Column::Review
    } else if table_grid(state) {
        Column::Table
    } else if state.docs.is_home() {
        Column::Home
    } else {
        Column::Text
    }
}

/// Gives the editor column back to the focused pane's tabs: the pages that
/// cover it whole (MCP, Settings) close, as Escape
/// closes them. Every route that opens or switches to a document calls
/// this, so the tab it just made active is on screen rather than behind a
/// page while the status line says it opened.
fn uncover_column(state: &mut State) {
    state.mcp.details = false;
    state.settings_page.open = false;
}

/// Whether the Source Control diff has the editor column: its tab is the
/// active one.
fn diffing(state: &State) -> bool {
    state.diff_tab == Some(state.docs.active().id())
}

fn active_review(state: &State) -> Option<&crate::platform::claude::Review> {
    state
        .claude
        .as_ref()?
        .reviews
        .get(&state.docs.active().id())
}

/// The active document's selection as Claude is told it: the caret as an
/// empty selection, nothing for a document without a file. Very long
/// selections are cut at 1 MiB; the range still says where they end.
fn claude_selection(state: &State) -> Option<crate::ide::mcp::Selection> {
    const MAX_TEXT: usize = 1024 * 1024;
    let buffer = state.docs.active();
    if active_review(state).is_some() {
        return None;
    }
    let path = buffer.path.clone()?;
    let range = buffer
        .selection()
        .unwrap_or(buffer.cursor()..buffer.cursor());
    let mut end = range.end.min(range.start + MAX_TEXT);
    let text = loop {
        // A cut inside a character moves back to its start.
        let text = buffer.rope.slice_to_string(range.start..end);
        if end == range.end || !text.ends_with(char::REPLACEMENT_CHARACTER) {
            break text;
        }
        end -= 1;
    };
    Some(crate::ide::mcp::Selection {
        path,
        text,
        start: crate::lsp::position_of(&buffer.rope, range.start),
        end: crate::lsp::position_of(&buffer.rope, range.end),
    })
}

/// A file read for a reload, by buffer id.
type ReloadRead = (u64, std::io::Result<crate::text::buffer::DiskRead>);
/// Gutter marks worked out on a worker: buffer id, the text and the HEAD
/// text they are for, the marks.
type GutterMarks = (
    u64,
    crate::text::rope::Rope,
    Arc<String>,
    Vec<crate::ide::diff::Change>,
);

/// Files changed on disk up to this size are reloaded at once; larger ones
/// are read on a worker so the window stays responsive.
const RELOAD_INLINE_BYTES: u64 = 4 * 1024 * 1024;

/// Opens, edits and saves each of `paths` that is not open, on up to eight
/// threads at once: most of a save is waiting on the disk, and a rename
/// across a few hundred files would otherwise wait on each in turn. `edit`
/// answers how many changes it made, or `None` when it could not. Results
/// come back in the order of `paths`. Each file written leaves the text
/// it had in local history.
fn edit_on_disk<F>(
    paths: &[std::path::PathBuf],
    edit: F,
    history: &mut crate::history::recorder::Recorder,
) -> Vec<Option<usize>>
where
    F: Fn(&Path, &mut Buffer) -> Option<usize> + Sync,
{
    let run = |path: &std::path::PathBuf| {
        Buffer::open(path.clone()).ok().and_then(|mut buffer| {
            let before = buffer.rope.clone();
            let n = edit(path, &mut buffer)?;
            if n > 0 {
                buffer.save(None).ok()?;
            }
            Some((n, (n > 0).then(|| (buffer.path.clone(), before))))
        })
    };
    let done: Vec<_> = if paths.len() < 4 {
        paths.iter().map(run).collect()
    } else {
        let chunk = paths.len().div_ceil(8);
        std::thread::scope(|scope| {
            let workers: Vec<_> = paths
                .chunks(chunk)
                .map(|part| scope.spawn(|| part.iter().map(run).collect::<Vec<_>>()))
                .collect();
            workers
                .into_iter()
                .flat_map(|w| w.join().unwrap_or_default())
                .collect()
        })
    };
    done.into_iter()
        .map(|done| {
            let (n, written) = done?;
            if let Some((Some(path), before)) = written {
                history.edited_on_disk(&path, &before);
            }
            Some(n)
        })
        .collect()
}

/// The open document for `path`, found by one canonical key: open
/// documents keep canonical paths, so only `path` needs resolving.
fn open_doc_index(docs: &[&Documents], path: &Path) -> Option<(usize, usize)> {
    let key = crate::platform::canonical(path);
    docs.iter().enumerate().find_map(|(d, docs)| {
        docs.iter()
            .position(|b| {
                b.path
                    .as_deref()
                    .is_some_and(|p| is_open_path(p, path, &key))
            })
            .map(|i| (d, i))
    })
}

/// Whether an open document's path `open` is `path`, whose canonical form
/// is `key`: open documents keep canonical paths, so no lookup per
/// document. Resolve the key once, then call this for each.
fn is_open_path(open: &Path, path: &Path, key: &Path) -> bool {
    open == key || open == path
}

/// Whether `a` and `b` name the same file, by path or by what it resolves
/// to. Two lookups: for paths that are not both open documents.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || crate::platform::canonical(a) == crate::platform::canonical(b)
}

/// The window, as the tools Claude calls see it. Every method borrows the
/// state only for itself, since some of them call back into the view.
struct ClaudeHost<'a>(&'a EditorView);

impl crate::ide::mcp::Host for ClaudeHost<'_> {
    fn diagnostics(
        &self,
        path: Option<&Path>,
    ) -> Vec<(std::path::PathBuf, Vec<crate::lsp::Diagnostic>)> {
        let Some(state) = self.0.state() else {
            return Vec::new();
        };
        let mut out: Vec<_> = state
            .lsp
            .servers
            .values()
            .flat_map(|server| server.diagnostics.iter())
            .filter(|(file, list)| match path {
                Some(path) => same_file(path, file),
                None => !list.is_empty(),
            })
            .map(|(file, list)| (file.clone(), list.clone()))
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    fn open_editors(&self) -> Vec<crate::ide::mcp::Editor> {
        let Some(state) = self.0.state() else {
            return Vec::new();
        };
        let active = state.docs.active().id();
        let reviews = state.claude.as_ref().map(|c| &c.reviews);
        all_docs(&state)
            .flat_map(|docs| docs.iter())
            .filter(|b| reviews.is_none_or(|r| !r.contains_key(&b.id())))
            .map(|b| crate::ide::mcp::Editor {
                path: b.path.clone(),
                label: b.display_name(),
                language_id: lsp_language(b)
                    .map(crate::lsp::servers::language_id)
                    .unwrap_or("plaintext")
                    .to_owned(),
                active: b.id() == active,
                dirty: b.is_dirty(),
            })
            .collect()
    }

    fn workspace_folders(&self) -> Vec<std::path::PathBuf> {
        let Some(state) = self.0.state() else {
            return Vec::new();
        };
        state
            .claude
            .as_ref()
            .map(|c| vec![c.root().to_path_buf()])
            .unwrap_or_default()
    }

    fn selection(&self) -> Option<crate::ide::mcp::Selection> {
        self.0.state().and_then(|state| claude_selection(&state))
    }

    fn document_state(&self, path: &Path) -> Option<(bool, bool)> {
        let state = self.0.state()?;
        let key = crate::platform::canonical(path);
        all_docs(&state)
            .flat_map(|docs| docs.iter())
            .find(|b| {
                b.path
                    .as_deref()
                    .is_some_and(|p| is_open_path(p, path, &key))
            })
            .map(|b| (b.is_dirty(), false))
    }

    fn save(&mut self, path: &Path) -> Result<bool, String> {
        let saved = {
            let Some(mut state) = self.0.state_mut() else {
                return Err("the editor is busy".into());
            };
            let key = crate::platform::canonical(path);
            let result = all_docs_mut(&mut state)
                .into_iter()
                .flat_map(|docs| docs.iter_mut())
                .find(|b| {
                    b.path
                        .as_deref()
                        .is_some_and(|p| is_open_path(p, path, &key))
                })
                .map(|b| b.save(None).map(|()| b.path.clone()));
            match result {
                None => return Ok(false),
                Some(Err(e)) => return Err(e.to_string()),
                Some(Ok(saved)) => {
                    note_files_written(&mut state);
                    saved
                }
            }
        };
        if let Some(path) = saved {
            self.0.lsp_flush_changes();
            if let Some(mut state) = self.0.state_mut() {
                for server in state.lsp.servers.values_mut() {
                    server.did_save(&path);
                }
            }
        }
        self.0.sync_title();
        self.0.request_redraw();
        self.0.pump();
        Ok(true)
    }

    fn open_file(
        &mut self,
        path: &Path,
        start_text: Option<&str>,
        end_text: Option<&str>,
    ) -> Result<(), String> {
        if path.is_dir() || !self.0.load_path(&path.to_string_lossy()) {
            return Err(format!("cannot open {}", path.display()));
        }
        if let Some(start_text) = start_text.filter(|s| !s.is_empty()) {
            let (rows, cols) = self.0.grid();
            let Some(mut state) = self.0.state_mut() else {
                return Err("the editor is busy".into());
            };
            let buffer = state.docs.active_mut();
            let text = buffer.rope.to_string();
            if let Some(start) = text.find(start_text) {
                let end = end_text
                    .filter(|e| !e.is_empty())
                    .and_then(|e| text[start..].find(e).map(|i| start + i + e.len()))
                    .unwrap_or(start + start_text.len());
                buffer.select_range(start, end);
                buffer.scroll_to_cursor(rows, cols);
            }
        }
        self.0.sync_title();
        self.0.reparse();
        self.0.request_redraw();
        self.0.pump();
        Ok(())
    }

    fn open_diff(
        &mut self,
        request: crate::json::Value,
        diff: crate::ide::mcp::DiffRequest,
    ) -> Result<(), String> {
        let old = match std::fs::read_to_string(&diff.old_path) {
            Ok(text) => text,
            // A new file: everything is an addition.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(format!("cannot read {}: {e}", diff.old_path.display())),
        };
        let review = crate::platform::claude::Review {
            request,
            tab_name: diff.tab_name.clone(),
            path: diff.new_path.clone(),
            diff: crate::ide::diff::diff(&old, &diff.new_contents),
            proposed: diff.new_contents.clone(),
            decided: None,
            scroll: 0,
        };
        let name = diff
            .new_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| diff.tab_name.clone());
        {
            let Some(mut state) = self.0.state_mut() else {
                return Err("the editor is busy".into());
            };
            let Some(bridge) = state.claude.as_mut() else {
                return Err("not connected".into());
            };
            // A second proposal under the same name takes over the tab of
            // the first, which is answered as rejected.
            let earlier = bridge.buffer_for_tab(&diff.tab_name);
            if let Some(id) = earlier {
                bridge.decide(id, false);
                bridge.reviews.remove(&id);
            }
            let reuse = earlier.and_then(|id| state.docs.iter().position(|b| b.id() == id));
            match reuse {
                Some(index) => {
                    state.docs.switch(index);
                    state.docs.active_mut().regenerate(&diff.new_contents);
                }
                None => state.docs.push(Buffer::generated(
                    &format!("✻ {name}"),
                    "txt",
                    &diff.new_contents,
                )),
            }
            let id = state.docs.active().id();
            if let Some(bridge) = state.claude.as_mut() {
                bridge.reviews.insert(id, review);
            }
            // The review takes the editor column, so nothing may cover it.
            state.completion = None;
            state.message = Some((
                format!("Claude proposes a change to {name}"),
                Instant::now(),
            ));
            reveal_active_tab(&mut state);
        }
        self.0.sync_title();
        if let Some(window) = self.0.window() {
            window.invalidateCursorRectsForView(self.0);
        }
        self.0.request_redraw();
        self.0.pump();
        self.0.resume_display_link();
        Ok(())
    }

    fn close_tab(&mut self, tab_name: &str) -> bool {
        let id = self
            .0
            .ivars()
            .state
            .borrow()
            .claude
            .as_ref()
            .and_then(|c| c.buffer_for_tab(tab_name));
        match id {
            Some(id) => {
                self.0.claude_close_review(id);
                true
            }
            None => false,
        }
    }

    fn close_all_diffs(&mut self) -> usize {
        let ids: Vec<u64> = self
            .0
            .ivars()
            .state
            .borrow()
            .claude
            .as_ref()
            .map(|c| c.reviews.keys().copied().collect())
            .unwrap_or_default();
        for &id in &ids {
            self.0.claude_close_review(id);
        }
        ids.len()
    }
}

/// Closes every one-line field that takes the keyboard ahead of the
/// document, so the one about to open is the one that gets the keys: the
/// order they are checked in is not the order they were opened in. The find
/// bar stays; the others sit ahead of it.
fn close_fields(state: &mut State) {
    state.search_focus = None;
    state.sidebar_edit = None;
    state.agents_edit = None;
    state.rename = None;
    state.cell_edit = None;
    query::close_query_field(state);
    state.palette = None;
    state.theme_picker = None;
    state.term_search = None;
    state.goto = None;
    state.git_focus = false;
}

/// The sidebar's rename field for `name`, its stem selected as Finder does:
/// typing replaces the name and keeps the extension. A folder's whole name.
fn rename_field(name: &str, is_dir: bool) -> Buffer {
    let mut field = Buffer::from_text(name);
    let stem = if is_dir {
        name.len()
    } else {
        Path::new(name).file_stem().map_or(name.len(), |s| s.len())
    };
    field.select_range(0, stem);
    field
}

/// The file of the tab the tab-strip context menu was opened on.
fn context_tab_path(state: &State) -> Option<std::path::PathBuf> {
    state
        .context_tab
        .and_then(|i| state.docs.iter().nth(i))
        .and_then(|b| b.path.clone())
}

/// The editing keys every one-line field takes, as a text field does:
/// Left and Right (by word with Option), Home and End, Delete and Forward
/// Delete (by word with Option), Shift extending the selection. Whether
/// `code` was one of them.
fn field_key(field: &mut Buffer, code: u16, flags: NSEventModifierFlags) -> bool {
    let option = flags.contains(NSEventModifierFlags::Option);
    let motion = if flags.contains(NSEventModifierFlags::Shift) {
        Motion::Extend
    } else {
        Motion::Move
    };
    match code {
        key::LEFT if option => field.move_word_left(motion),
        key::RIGHT if option => field.move_word_right(motion),
        key::LEFT => field.move_left(motion),
        key::RIGHT => field.move_right(motion),
        key::HOME => field.move_line_start(motion),
        key::END => field.move_line_end(motion),
        key::DELETE if option => field.delete_word_backward(),
        key::DELETE => field.backspace(),
        key::FORWARD_DELETE if option => field.delete_word_forward(),
        key::FORWARD_DELETE => field.delete_forward(),
        _ => return false,
    }
    true
}

/// The find and replace fields' text inset inside their boxes.
const FIND_FIELD_PAD: f32 = 10.0;

/// Puts the caret of a one-line UI field where a click at `x`, measured
/// from the start of its text, lands, as `layout::push_ui_field` drew it.
fn place_field_caret(atlas: &mut crate::render::font::Atlas, field: &mut Buffer, x: f32) {
    let text = field.rope.to_string();
    let (shown, start) = layout::ui_input_window(&text, field.cursor());
    if let Some(line) = atlas.shape_ui(&shown) {
        field.place_cursor(start + line.byte_at_x(x), Motion::Move);
    }
}

/// What has the keyboard. Typing, the Edit menu, the key handlers and
/// the menu's enabled state all ask [`keys`], so they cannot disagree.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Keys {
    SidebarEdit,
    AgentsEdit,
    Rename,
    /// A cell of a CSV or TSV grid.
    Cell,
    /// The SQL field in a table's strip.
    Query,
    /// The commit message, once it has been clicked.
    GitMessage,
    /// A field of the Search view, once clicked or opened.
    Search(crate::platform::search_panel::Field),
    Goto,
    Palette,
    FindQuery,
    FindReplace,
    /// The list of runs. Nothing is typed there.
    Flows,
    /// A field of Flows, once clicked or tabbed to: why a gate is turned
    /// down, or a new flow's task or check.
    FlowReason,
    Document,
}

/// Which field has the keyboard, in the one order they are offered it.
/// Opening a field closes the others ahead of the find bar
/// ([`close_fields`]), so normally at most one of them and the find bar
/// are open, and this order only settles that pair.
fn keys(state: &State) -> Keys {
    if state.surface == Surface::Flows {
        // The fields of the other modes are out of sight; the palette opens
        // over any.
        return if state.palette.is_some() {
            Keys::Palette
        } else if state.flows.typing() {
            Keys::FlowReason
        } else {
            Keys::Flows
        };
    }
    if state.sidebar_edit.is_some() {
        Keys::SidebarEdit
    } else if state.agents_edit.is_some() {
        Keys::AgentsEdit
    } else if state.rename.is_some() {
        Keys::Rename
    } else if state.cell_edit.is_some() {
        Keys::Cell
    } else if state.query.is_some() {
        Keys::Query
    } else if state.git_open && state.git_focus {
        Keys::GitMessage
    } else if let Some(field) = state.search_focus.filter(|_| state.search_open) {
        Keys::Search(field)
    } else if state.goto.is_some() {
        Keys::Goto
    } else if state.palette.is_some() {
        Keys::Palette
    } else if let Some(bar) = state.find.as_ref().filter(|bar| bar.has_keys) {
        if bar.replacing {
            Keys::FindReplace
        } else {
            Keys::FindQuery
        }
    } else {
        Keys::Document
    }
}

/// Whether the active document's page has the whole tab, its text hidden.
fn preview_only(state: &State) -> bool {
    let active = state.docs.active().id();
    state
        .html_preview
        .as_ref()
        .is_some_and(|p| p.only && p.buffer == active)
        && !preview_displaced(state)
}

/// Whether typing goes to a field (palette, find, go to line, a sidebar
/// name, the commit message) rather than to the document.
fn field_has_keys(state: &State) -> bool {
    keys(state) != Keys::Document
}

/// The field that receives text input and editing menu commands.
fn focused_buffer(state: &State) -> &Buffer {
    let field = match keys(state) {
        Keys::SidebarEdit => state.sidebar_edit.as_ref().map(|edit| &edit.field),
        Keys::AgentsEdit => state.agents_edit.as_ref().map(|(_, field)| field),
        Keys::Rename => state.rename.as_ref().map(|rename| &rename.field),
        Keys::Cell => state.cell_edit.as_ref().map(|edit| &edit.field),
        Keys::Query => state.query.as_ref().map(|field| &field.field),
        Keys::GitMessage => Some(&state.git.message),
        Keys::Search(field) => Some(match field {
            crate::platform::search_panel::Field::Query => &state.search.query,
            crate::platform::search_panel::Field::Replace => &state.search.replacement,
            crate::platform::search_panel::Field::Include => &state.search.include,
            crate::platform::search_panel::Field::Exclude => &state.search.exclude,
        }),
        Keys::Goto => state.goto.as_ref(),
        Keys::Palette => state.palette.as_ref().map(|(query, _)| query),
        Keys::FindQuery => state.find.as_ref().map(|bar| &bar.query),
        Keys::FindReplace => state.find.as_ref().map(|bar| &bar.replacement),
        Keys::FlowReason => state.flows.field(),
        Keys::Document | Keys::Flows => None,
    };
    field.unwrap_or_else(|| state.docs.active())
}

/// Draws a pane that does not have the keyboard: its tab bar, breadcrumbs
/// and document, with highlighting but without caret, find or overlays.
#[allow(clippy::too_many_arguments)]
fn draw_other_pane(
    store: &mut PaneStore,
    rects: &layout::PaneChrome,
    tree: &Tree,
    syntax: &mut SyntaxStore,
    responses: &HashMap<u64, crate::http::view::View>,
    marks: &HashMap<u64, GutterState>,
    heat: &mut Heat,
    renderer: &mut Renderer,
    theme: &Theme,
    glyphs: &mut Vec<GlyphInstance>,
    word_wrap: crate::platform::settings::WordWrap,
) {
    let m = renderer.atlas.metrics;
    let gutter = layout::gutter_width(store.docs.active(), &renderer.atlas);
    let (rows, cols) = (
        rects.text.rows(m.line_height),
        rects.text.columns(m.advance, gutter),
    );
    apply_wrap(store.docs.active_mut(), word_wrap, cols);
    store.docs.active_mut().clamp_scroll(rows, cols);
    // A document here can change without the focus (regenerated, reloaded
    // from disk): its tree follows before it is drawn, or colours land on
    // the neighbouring tokens.
    if store.docs.active().has_pending_edits() {
        syntax.update_async(
            store.docs.active_mut(),
            reparse_budget(),
            first_parse_budget(),
        );
    }
    layout::build_tab_bar_in(
        &store.docs,
        store.tab_scroll,
        None,
        false,
        &mut renderer.atlas,
        rects.tabs,
        theme,
        glyphs,
        &mut store.tab_hits,
    );
    let buffer = store.docs.active();
    layout::build_breadcrumbs(
        buffer,
        tree,
        store.docs.is_home(),
        &mut renderer.atlas,
        rects.breadcrumbs,
        theme,
        glyphs,
    );
    let mut text = rects.text;
    if let Some(view) = responses.get(&buffer.id()) {
        let (strip, rest) = rects.text.split_top(layout::RESPONSE_STRIP_HEIGHT);
        layout::build_response_strip(view, &mut renderer.atlas, strip, theme, glyphs);
        text = rest;
    }
    if store.docs.is_home() {
        let mut hits = Vec::new();
        layout::build_home(
            glyphs,
            &mut renderer.atlas,
            text,
            theme,
            tree.root(),
            &[],
            None,
            &[],
            None,
            false,
            &mut hits,
        );
        return;
    }
    let mut spans = Vec::new();
    let rows = layout::screen_rows(buffer, text, renderer.atlas.metrics.line_height);
    if syntax.has(buffer.id())
        && let Some(std::ops::Range {
            start: first,
            end: last,
        }) = layout::lines_of(&rows)
    {
        let total = buffer.rope.len_lines();
        let from = buffer.rope.line_to_byte(first);
        let to = if last < total {
            buffer.rope.line_to_byte(last)
        } else {
            buffer.rope.len_bytes()
        };
        spans.extend(syntax.spans_with(buffer.id(), from..to, |r| buffer.rope.slice_to_string(r)));
    }
    layout::build_text_appending(
        buffer,
        &mut renderer.atlas,
        text,
        &rows,
        theme,
        "",
        None,
        &spans,
        &layout::Markdown::of(syntax.markdown(buffer.id())),
        false,
        false,
        glyphs,
    );
    if let Some(entry) = marks.get(&buffer.id()) {
        layout::push_gutter_marks(glyphs, &renderer.atlas, text, &rows, theme, &entry.marks);
    }
    if heat.on
        && let Some(doc) = heat.follow(buffer.id(), &buffer.rope)
    {
        layout::push_blame_heat(glyphs, &renderer.atlas, text, &rows, theme, &doc.strip());
    }
}

/// Every rectangle the pointer can land on this frame, from the same
/// functions that draw them, in hit-testing order. Mouse handling, cursor
/// shapes and scripted clicks all read this; none of them measures anything
/// on its own.
fn frame_of(state: &mut State) -> Frame {
    sync_conflicts(state);
    sync_tables(state);
    let chrome = chrome_of(state);
    let terminal_find = terminal::find_rect(state, &chrome);
    let column = column_of(state);
    let side = column == Column::ConflictColumns;
    let conflict_hits = {
        let text_rect = chrome.text;
        let State {
            docs,
            renderer,
            conflict_scans,
            ..
        } = &mut *state;
        // Not under a diff, a review or a page, which draw
        // over the text the controls belong to.
        let shown = matches!(column, Column::ConflictColumns | Column::Text);
        let buffer = docs.active();
        match conflict_scans
            .get_mut(&buffer.id())
            .and_then(|s| s.view.as_mut())
        {
            Some(view) if shown => {
                let mut hits = match chrome.response {
                    Some(strip) => {
                        crate::platform::conflicts::strip_hits(view, &mut renderer.atlas, strip)
                    }
                    None => Vec::new(),
                };
                if side {
                    hits.extend(crate::platform::conflicts::side_hits(
                        view,
                        buffer.rope.len_lines(),
                        &mut renderer.atlas,
                        text_rect,
                    ));
                } else {
                    let rows =
                        layout::screen_rows(buffer, text_rect, renderer.atlas.metrics.line_height);
                    hits.extend(crate::platform::conflicts::inline_hits(
                        view,
                        buffer,
                        &rows,
                        &mut renderer.atlas,
                        text_rect,
                    ));
                }
                hits
            }
            _ => Vec::new(),
        }
    };
    // The table's strip, under the same rules as the conflicts', which
    // wins when a table document has conflicts; and the grid as one
    // region, so a click on it is not a click in the text.
    let table_hits = {
        let shown = matches!(column, Column::Table | Column::Text) && active_table(state).is_some();
        let scrubbing = scrub::strip_scrub(state).is_some();
        let State {
            renderer,
            docs,
            tables,
            query,
            query_job,
            queries,
            ..
        } = &mut *state;
        let mut hits = match chrome.response {
            Some(strip) if shown && !scrubbing => {
                let query =
                    query::query_strip(docs.active().id(), tables, query, query_job, queries);
                crate::platform::table::strip_hits(&mut renderer.atlas, strip, &query)
            }
            _ => Vec::new(),
        };
        if column == Column::Table {
            hits.push((Hit::TableBody, chrome.text));
        }
        hits
    };
    let scrub_hits = match (chrome.response, scrub::strip_scrub(state).is_some()) {
        (Some(strip), true) => {
            let State {
                scrub, renderer, ..
            } = &mut *state;
            scrub.as_ref().map_or_else(Vec::new, |s| {
                scrub::strip_hits(s, &mut renderer.atlas, strip)
            })
        }
        _ => Vec::new(),
    };
    // Filter mode's rows showing, then its list around them.
    let mut filter_hits = Vec::new();
    if let Some(list) = terminal::filter_rect(state, &chrome)
        && let Some(find) = state.find.as_ref().and_then(|bar| bar.terminal.as_ref())
    {
        let atlas = &state.renderer.atlas;
        let visible = crate::platform::terminal::filter_visible(list, atlas);
        let first = crate::platform::terminal::filter_first(
            find.filter.map_or(0, |f| f.scroll),
            find.rows.len(),
            visible,
        );
        for n in 0..visible.min(find.rows.len() - first) {
            filter_hits.push((
                Hit::FindFilterRow(n),
                crate::platform::terminal::filter_row_rect(list, n, atlas),
            ));
        }
        filter_hits.push((Hit::FindFilterList, list));
    }
    let mut frame = Frame::default();
    let State {
        tree,
        renderer,
        docs,
        responses,
        claude,
        terminal,
        git_open,
        git,
        mcp,
        tab_hits,
        sidebar_edit,
        diff_tab,
        issue_tabs,
        surface,
        search,
        search_open,
        ..
    } = state;
    let surface = *surface;
    for (index, item) in layout::activity_items(chrome.activity)
        .into_iter()
        .enumerate()
        .filter(|_| chrome.activity.width > 0.0)
    {
        if item.y + item.height <= chrome.activity.y + chrome.activity.height {
            frame.push(Hit::Activity(index), item);
        }
    }
    frame.push(Hit::ToolbarSidebar, layout::toolbar_sidebar(chrome.toolbar));
    if surface == Surface::Editor {
        frame.push(
            Hit::ToolbarProject,
            layout::toolbar_project(tree, &mut renderer.atlas, chrome.toolbar),
        );
    }
    frame.push(Hit::ToolbarSearch, layout::toolbar_search(chrome.toolbar));
    if layout::toolbar_mode(chrome.toolbar).width > 0.0 {
        for (mode, cell) in layout::toolbar_mode_segments(chrome.toolbar) {
            frame.push(Hit::ToolbarMode(mode), cell);
        }
    }
    let terminal_button = layout::toolbar_terminal(chrome.toolbar);
    if terminal_button.width > 0.0 && surface == Surface::Editor {
        frame.push(Hit::ToolbarTerminal, terminal_button);
    }
    if terminal_button.width > 0.0 && surface == Surface::Agents {
        frame.push(Hit::ToolbarInspector, terminal_button);
    }
    // Before the editor's regions, which the band overlaps by half. In
    // Agents mode the terminal has the column and nothing to drag.
    if let Some(rect) = chrome.terminal.filter(|_| surface == Surface::Editor) {
        frame.push(
            Hit::TerminalDivider,
            Viewport {
                y: rect.y - DIVIDER_GRAB,
                height: DIVIDER_GRAB * 2.0,
                ..rect
            },
        );
    }
    if let Some(page) = chrome.preview.filter(|_| chrome.text.width > 0.0) {
        frame.push(
            Hit::PreviewDivider,
            Viewport {
                x: page.x - layout::PANE_GAP,
                width: layout::PANE_GAP + layout::PREVIEW_GRAB,
                ..page
            },
        );
    }
    if let Some(rect) = chrome.sidebar {
        frame.push(
            Hit::SidebarDivider,
            Viewport {
                x: rect.x + rect.width - DIVIDER_GRAB,
                y: rect.y,
                width: DIVIDER_GRAB * 2.0,
                height: rect.height,
            },
        );
        if *git_open && surface == Surface::Editor {
            let g = git.sidebar(rect);
            frame.push(Hit::GitBranch, g.branch);
            if git.repo.is_some() {
                frame.push(Hit::GitRepo, g.repo);
            }
            for (name, rect) in [
                ("refresh", g.refresh),
                ("more", g.more),
                ("pull", g.pull),
                ("push", g.push),
                ("message", g.message),
                ("commit", g.commit),
                ("amend", g.amend),
            ] {
                frame.push(Hit::Git(name), rect);
            }
            let rows = git.rows(g);
            for (i, (entry, rect)) in rows.iter().enumerate() {
                if matches!(entry, crate::platform::git_panel::Entry::File { .. }) {
                    frame.push(Hit::GitToggle(i), g.toggle(*rect));
                }
            }
            for (i, (_, rect)) in rows.into_iter().enumerate() {
                frame.push(Hit::GitRow(i), rect);
            }
        }
        if *search_open && !*git_open && !mcp.open && surface == Surface::Editor {
            let g = search.geometry(rect);
            for (name, rect) in [
                ("collapse", g.actions[0]),
                ("clear", g.actions[1]),
                ("filters", g.actions[2]),
                ("toggle", g.toggle),
                ("query", g.query),
                ("case", g.chips[0]),
                ("word", g.chips[1]),
                ("regex", g.chips[2]),
                ("replace", g.replace),
                ("replace-all", g.replace_all),
                ("include", g.include),
                ("exclude", g.exclude),
            ] {
                if rect.height > 0.0 && rect.width > 0.0 {
                    frame.push(Hit::Search(name), rect);
                }
            }
            for (index, rect) in search.visible(g) {
                frame.push(Hit::SearchRow(index), rect);
            }
        }
        if !*search_open && !*git_open && !mcp.open && surface == Surface::Editor {
            let (_, actions) = layout::sidebar_actions(rect);
            for (index, action) in actions.into_iter().enumerate() {
                frame.push(Hit::SidebarAction(index), action);
            }
            // Rows as drawn: an inserted name field shifts the rows under
            // it, and is not itself a tree row.
            let field = sidebar_edit.as_ref().map(SidebarEdit::field);
            let total = tree.len() + usize::from(field.is_some_and(|f| f.inserted));
            let visible_rows = layout::sidebar_rows(rect);
            let first = tree.scroll.min(total.saturating_sub(1));
            for visible in first..(first + visible_rows).min(total) {
                let Some(index) = layout::tree_row_at(visible, field) else {
                    continue;
                };
                frame.push(
                    Hit::SidebarRow(index),
                    layout::sidebar_row_rect(rect, visible - first),
                );
            }
        }
    }
    for (index, pane) in &chrome.others {
        frame.push(Hit::Pane(*index), pane.whole());
    }
    let covered = matches!(column, Column::Mcp | Column::Settings);
    for hit in tab_hits.iter().filter(|_| !covered) {
        if hit.index == docs.active_index() {
            frame.push(
                Hit::TabClose(hit.index),
                Viewport {
                    x: hit.close_x0,
                    width: hit.close_x1 - hit.close_x0,
                    ..chrome.tabs
                },
            );
        }
        frame.push(
            Hit::Tab(hit.index),
            Viewport {
                x: hit.x0,
                width: hit.x1 - hit.x0,
                ..chrome.tabs
            },
        );
    }
    frame.push(Hit::TabStrip, chrome.tabs);
    if !covered && !docs.is_home() && *diff_tab != Some(docs.active().id()) {
        let crumbs = layout::breadcrumb_segments(
            docs.active(),
            tree,
            &mut renderer.atlas,
            chrome.breadcrumbs,
        );
        for (index, crumb) in crumbs.into_iter().enumerate() {
            frame.push(Hit::Breadcrumb(index), crumb.rect);
        }
    }
    if let Some(strip) = chrome.response
        && let Some(view) = responses.get(&docs.active().id())
    {
        let headers = format!("Headers {}", view.header_count());
        let segments =
            layout::response_segments(&mut renderer.atlas, strip, ["Body", &headers, "Request"]);
        for (index, segment) in segments.into_iter().enumerate() {
            frame.push(Hit::ResponseSegment(index), segment);
        }
    }
    if let Some(strip) = chrome.response
        && claude
            .as_ref()
            .and_then(|c| c.reviews.get(&docs.active().id()))
            .is_some_and(|review| review.decided.is_none())
    {
        let [accept, reject] = crate::platform::claude::review_buttons(&mut renderer.atlas, strip);
        frame.push(Hit::ReviewAccept, accept);
        frame.push(Hit::ReviewReject, reject);
    }
    if let Some(strip) = chrome.response
        && let Some(tab) = issue_tabs.get(&docs.active().id())
    {
        let [start, github] = issues::strip_buttons(&mut renderer.atlas, strip);
        frame.push(Hit::IssueStartTask, start);
        if issues::on_github(&tab.issue.url) {
            frame.push(Hit::IssueOpenGitHub, github);
        }
    }
    for (hit, rect) in scrub_hits {
        frame.push(hit, rect);
    }
    // A review or response owns the strip; conflicts only draw there when
    // neither does.
    if claude
        .as_ref()
        .and_then(|c| c.reviews.get(&docs.active().id()))
        .is_none()
        && !responses.contains_key(&docs.active().id())
    {
        for (hit, rect) in conflict_hits {
            frame.push(hit, rect);
        }
        for (hit, rect) in table_hits {
            frame.push(hit, rect);
        }
    }
    // Before the terminal: the terminal's bar is over its screen, and so
    // is filter mode's list.
    if let Some(bar) = terminal_find.filter(|_| chrome.find.is_none()) {
        let g = layout::FindGeometry::panel(bar, render::find_chips(true), false);
        frame.push(Hit::FindFilter, g.options[3]);
    }
    if let Some(find) = chrome.find.or(terminal_find) {
        frame.push(Hit::Find, find);
    }
    for (hit, rect) in filter_hits {
        frame.push(hit, rect);
    }
    if let Some(rect) = chrome.terminal {
        let (header, _) = crate::platform::terminal::split(rect);
        // As the frame has it: a press may come before the next is drawn.
        terminal.docked = surface == Surface::Editor;
        let (tabs, new) =
            crate::platform::terminal::header_hits(terminal, &mut renderer.atlas, header);
        for (index, (tab, close)) in tabs.into_iter().enumerate() {
            frame.push(Hit::TerminalClose(index), close);
            frame.push(Hit::TerminalTab(index), tab);
        }
        frame.push(Hit::TerminalNew, new);
        if let Some(maximize) = crate::platform::terminal::header_maximize(terminal, header) {
            frame.push(Hit::TerminalMaximize, maximize);
        }
        frame.push(
            Hit::TerminalHide,
            crate::platform::terminal::header_hide(header),
        );
        // The empty screen's one button, when the workspace has no session.
        let screen = crate::platform::terminal::split(rect).1;
        if let Some(button) =
            crate::platform::terminal::empty_hit(terminal, &mut renderer.atlas, screen)
        {
            frame.push(Hit::TerminalNew, button);
        }
        // The screen first, so a script's offsets land on rows and columns;
        // the padding around it is the terminal too.
        frame.push(Hit::Terminal, crate::platform::terminal::split(rect).1);
        frame.push(Hit::Terminal, rect);
    }
    frame.push(Hit::Text, chrome.text);
    if let Some(branch) = status_branch_rect(state, chrome.status) {
        frame.push(Hit::StatusBranch, branch);
    }
    if let Some(button) = state.status_action {
        frame.push(Hit::StatusAction, button);
    }
    frame.push(Hit::Status, chrome.status);
    frame
}

/// The most of the status line its right side may take, where the
/// branch, counts and the caret's position are written: the larger share,
/// from the line's right inset. The note on the left has the rest, and
/// all the right side does not use.
fn status_detail_rect(status: Viewport) -> Viewport {
    const SHARE: f32 = 0.7;
    let inner = (status.width - layout::UI_INSET * 2.0).max(0.0);
    let width = (inner * SHARE).floor();
    Viewport {
        x: status.x + status.width - layout::UI_INSET - width,
        width,
        ..status
    }
}

/// Where the status line wrote the branch in the last frame: the run it
/// was drawn in, cut or whole, so a click lands on what is shown.
fn status_branch_rect(state: &mut State, status: Viewport) -> Option<Viewport> {
    if state.git.branch_status().is_empty() {
        return None;
    }
    let drawn = state.status_branch?;
    Some(Viewport {
        x: drawn.x,
        width: drawn.width,
        ..status
    })
}

/// A layout rectangle as AppKit takes it. The view is flipped, so the two
/// share an origin at the top left.
fn ns_rect(r: Viewport) -> NSRect {
    NSRect::new(
        NSPoint::new(r.x as f64, r.y as f64),
        NSSize::new(r.width as f64, r.height as f64),
    )
}

/// Shared layout for rendering and interaction.
fn chrome_of(state: &State) -> Chrome {
    if state.surface == Surface::Agents {
        let sidebar = state.sidebar.then(|| {
            state
                .renderer
                .atlas
                .metrics
                .snap(state.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX))
        });
        let inspector = (!state.agents.inspector.hidden).then(|| {
            state
                .renderer
                .atlas
                .metrics
                .snap(crate::platform::inspector::WIDTH)
        });
        return Chrome::with_panes(state.viewport, sidebar, 0, false, 1, 0, None)
            .terminal_only(inspector, crate::platform::inspector::TERMINAL_MIN);
    }
    if state.surface == Surface::Flows {
        let width = state.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        let sidebar = state
            .sidebar
            .then(|| state.renderer.atlas.metrics.snap(width));
        return Chrome::with_panes(state.viewport, sidebar, 0, false, 1, 0, None).page_only();
    }
    // On a whole device pixel. The divider is dragged to wherever the pointer
    // is, and everything right of it is positioned from it, so a width of
    // 240.37 would put every glyph in the editor between two pixels.
    let sidebar = state.sidebar.then(|| {
        state
            .renderer
            .atlas
            .metrics
            .snap(state.sidebar_width.clamp(SIDEBAR_MIN, SIDEBAR_MAX))
    });
    // The panel over the text: find, and replace under it when shown.
    // The terminal's is placed by the terminal.
    let find_rows = state
        .find
        .as_ref()
        .filter(|bar| bar.terminal.is_none())
        .map_or(0, |bar| if bar.show_replace { 2 } else { 1 });
    let response = state.responses.contains_key(&state.docs.active().id())
        || active_review(state).is_some()
        || active_conflicts(state).is_some()
        || active_table(state).is_some()
        || issues::active_issue(state).is_some()
        || scrub::strip_scrub(state).is_some();
    let mut chrome = Chrome::with_panes(
        state.viewport,
        sidebar,
        find_rows,
        response,
        pane_count(state),
        state.focused_pane,
        state
            .terminal
            .asked_height()
            .filter(|_| state.surface == Surface::Editor),
    );
    if state
        .html_preview
        .as_ref()
        .is_some_and(|p| p.buffer == state.docs.active().id())
        && !preview_displaced(state)
    {
        let only = state.html_preview.as_ref().is_some_and(|p| p.only);
        chrome.split_preview(1.0 - state.preview_share, only);
    }
    chrome
}

/// `recent` with `root`, if any, moved to the front, deduplicated by
/// canonical path and cut to the session's limit.
fn with_recent(
    mut recent: Vec<std::path::PathBuf>,
    root: Option<&Path>,
) -> Vec<std::path::PathBuf> {
    if let Some(root) = root {
        let root = crate::platform::canonical(root);
        recent.retain(|p| crate::platform::canonical(p) != root);
        recent.insert(0, root);
    }
    recent.truncate(crate::platform::session::RECENT_LIMIT);
    recent
}

/// Whether the window opens on Agents mode rather than the editor. A plain
/// launch does; one given a file or folder opens the editor on it, and so
/// does one that brought back unsaved work from a crash, so it is in view.
/// A test instance keeps the editor its scenarios expect unless it asks.
fn launches_in_agents(target: bool, recovered: bool, testing: bool, test_asks: bool) -> bool {
    !target && !recovered && (!testing || test_asks)
}

/// Asks whether to bring back documents written out by the panic hook.
fn ask_to_restore(mtm: MainThreadMarker, documents: &[recovery::Recovered]) -> bool {
    let text = restore_summary(documents);
    // A test instance cannot answer a modal: it says what it would have
    // asked, and takes the answer from the environment.
    if std::env::var_os("CRC_SELFTEST").is_some() {
        eprintln!("crc: restore prompt: {text}");
        return std::env::var("CRC_RESTORE_ANSWER").map_or(true, |a| a != "discard");
    }
    ask(
        mtm,
        "crc quit unexpectedly.",
        &text,
        &["Restore", "Discard"],
    ) == 0
}

/// A warning with `message`, `detail` and `buttons`, the first the
/// default. Answers which button was clicked, from 0.
fn ask(mtm: MainThreadMarker, message: &str, detail: &str, buttons: &[&str]) -> usize {
    // NSAlertFirstButtonReturn; the ones after it count up.
    const FIRST: isize = 1000;
    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(message));
    alert.setInformativeText(&NSString::from_str(detail));
    for button in buttons {
        alert.addButtonWithTitle(&NSString::from_str(button));
    }
    (crate::platform::jank::modal(|| alert.runModal()) - FIRST).max(0) as usize
}

/// The restore prompt's text: which documents came back, by name and
/// folder, so the choice is about something you can recognise.
fn restore_summary(documents: &[recovery::Recovered]) -> String {
    const LISTED: usize = 8;
    let names: Vec<String> = documents
        .iter()
        .take(LISTED)
        .map(|d| match &d.path {
            Some(path) => {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let name = match path.parent().and_then(|p| p.file_name()) {
                    Some(folder) => format!("{name} (in {})", folder.to_string_lossy()),
                    None => name,
                };
                if d.changed_on_disk() {
                    format!("{name}, changed on disk since")
                } else {
                    name
                }
            }
            None => "Untitled".to_string(),
        })
        .collect();
    let mut list = names.join(", ");
    if documents.len() > LISTED {
        list.push_str(&format!(" and {} more", documents.len() - LISTED));
    }
    let what = if documents.len() == 1 {
        "Unsaved changes to 1 document were".to_string()
    } else {
        format!("Unsaved changes to {} documents were", documents.len())
    };
    format!(
        "{what} written to disk as the app went down: {list}. Restoring opens \
         the recovered text as unsaved changes; nothing on disk is overwritten \
         until you save. Discarding deletes the recovered copies."
    )
}

/// What the branch list is open for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BranchIntent {
    /// Switch to one, or create one by typing a new name.
    Switch,
    /// Pick one to rename.
    Rename,
    /// Type the new name for this one.
    RenameTo(String),
    /// Pick one to delete; not the current one.
    Delete,
}

/// The branch list in the palette.
struct BranchPick {
    branches: Vec<crate::project::git::Branch>,
    intent: BranchIntent,
    /// Branches whose commits HEAD does not have, read for a delete.
    unmerged: Vec<String>,
}

/// What choosing a palette row does.
enum Pick {
    File(std::path::PathBuf),
    /// A menu item's action.
    Command(Sel),
    Theme(ThemeChoice),
    /// A definition: in another file, or in the active document (`None`),
    /// and its zero-based line.
    Symbol(Option<std::path::PathBuf>, u32),
    Branch(String),
    NewBranch(String),
    /// A branch to delete, and whether it has commits HEAD does not.
    DeleteBranch(String, bool),
    RenameBranch(String),
    RenameBranchTo(String, String),
    /// A repository of the workspace, for Source Control.
    Repo(std::path::PathBuf),
    /// A deleted file to open again from local history.
    Recover(std::path::PathBuf),
    /// A code action, and the server that offered it.
    Action(Language, crate::lsp::CodeAction),
    /// A Streamable HTTP MCP server to add, by its URL.
    McpUrl(String),
    /// A task to start on a new branch, by what was typed.
    NewTask(String),
    /// A folder workspace to make on the default folder (or rename to), by
    /// what was typed.
    NewWorkspace(String),
    /// A folder workspace to make on a folder chosen in a panel.
    NewWorkspaceChosen(String),
    /// A workspace to make without a folder, by name alone.
    NewWorkspaceFolderless(String),
    /// A remote workspace to make: a host and a folder on it.
    NewRemoteWorkspace(String, String),
    /// Commit everything in the workspace being asked about, with this
    /// message.
    CommitAll(String),
    /// A session to show, by its [`crate::platform::terminal::Tab::id`].
    Session(std::path::PathBuf),
    /// A workspace with no session to select, by its id.
    Workspace(String),
    /// A match of Find in Terminals: its session's terminal's address,
    /// where it starts, and the query it matched, for the find bar.
    TerminalHit {
        term: usize,
        start: (u64, usize),
        query: String,
    },
}

/// The New Workspace prompt's rows: a folder workspace on `folder` (or,
/// while renaming one, its new name), and in a repository a task on a
/// new branch.
/// A new task's repository as the palette names it: a folder of this Mac
/// as [`shown_path`] has it, one on a host as `host:path`.
pub(crate) fn shown_repo(host: Option<String>, repo: &Path) -> String {
    match host {
        Some(host) => format!("{host}:{}", repo.display()),
        None => shown_path(repo),
    }
}

fn task_rows(
    query: &str,
    folder: Option<&Path>,
    repo: Option<&str>,
    renaming: Option<&str>,
) -> Vec<(layout::PaletteRow, Pick)> {
    let name = query.trim();
    if name.is_empty() {
        return Vec::new();
    }
    let in_folder = folder.map_or_else(|| "the open folder".to_owned(), shown_path);
    if let Some(old) = renaming {
        return vec![(
            layout::PaletteRow {
                icon: Some(crate::project::icons::FOLDER),
                title: format!("Rename \u{201c}{old}\u{201d} to \u{201c}{name}\u{201d}"),
                detail: "its sessions keep running".into(),
                shortcut: String::new(),
            },
            Pick::NewWorkspace(name.to_owned()),
        )];
    }
    // `host:/path` or `host:~/path`: a folder on that host, over ssh. A
    // host ssh will likely not find is said, the config's offered; it can
    // still be made.
    if let Some((host, path)) = crate::platform::remote::workspace_target(name) {
        let detail =
            crate::platform::remote::unknown_host(&host, &crate::platform::remote::known_hosts())
                .unwrap_or_else(|| "terminals, worktrees and Git there over ssh".into());
        return vec![(
            layout::PaletteRow {
                icon: Some(crate::project::icons::SERVER),
                title: format!("New remote workspace on {host}:{path}"),
                detail,
                shortcut: String::new(),
            },
            Pick::NewRemoteWorkspace(host, path),
        )];
    }
    let mut rows = vec![(
        layout::PaletteRow {
            icon: Some(crate::project::icons::FOLDER),
            title: format!("New workspace \u{201c}{name}\u{201d} in a folder\u{2026}"),
            detail: "choose its folder, then a terminal there".into(),
            shortcut: String::new(),
        },
        Pick::NewWorkspaceChosen(name.to_owned()),
    )];
    if folder.is_some() {
        rows.push((
            layout::PaletteRow {
                icon: Some(crate::project::icons::FOLDER),
                title: format!("New workspace \u{201c}{name}\u{201d}"),
                detail: format!("in {in_folder}, with a terminal"),
                shortcut: String::new(),
            },
            Pick::NewWorkspace(name.to_owned()),
        ));
    }
    let branch = crate::project::worktree::branch_name(query);
    if let Some(repo) = repo
        && !branch.is_empty()
    {
        rows.push((
            layout::PaletteRow {
                icon: Some(crate::project::icons::GIT_BRANCH),
                title: format!("Start \u{201c}{branch}\u{201d} on a new branch"),
                detail: format!("from HEAD of {repo}, in its own worktree, with a terminal"),
                shortcut: String::new(),
            },
            Pick::NewTask(name.to_owned()),
        ));
    }
    rows.push((
        layout::PaletteRow {
            icon: Some(crate::project::icons::TERMINAL),
            title: format!("New workspace \u{201c}{name}\u{201d} without a folder"),
            detail: "its terminals start in your home folder".into(),
            shortcut: String::new(),
        },
        Pick::NewWorkspaceFolderless(name.to_owned()),
    ));
    rows
}

/// A folder as the palette shows it: the home folder as `~`, under it as
/// `~/...`, and `/tmp` and the like without the `/private` they resolve to.
pub(crate) fn shown_path(path: &Path) -> String {
    shown_in(path, &homes())
}

/// A folder as the Agents status line shows it: as [`shown_path`], and
/// outside home cut to its last two folders when it is deeper than three.
pub(super) fn short_path(path: &Path) -> String {
    short_in(path, &homes())
}

/// The home folder as `HOME` names it and as it resolves, which differ
/// when it is a symlink.
fn homes() -> Vec<std::path::PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) else {
        return Vec::new();
    };
    let real = crate::platform::canonical(&home);
    if real == home {
        vec![home]
    } else {
        vec![home, real]
    }
}

fn shown_in(path: &Path, homes: &[std::path::PathBuf]) -> String {
    match outside_home(path, homes) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(path) => path.display().to_string(),
    }
}

fn short_in(path: &Path, homes: &[std::path::PathBuf]) -> String {
    let Err(path) = outside_home(path, homes) else {
        return shown_in(path, homes);
    };
    let names: Vec<_> = path
        .components()
        .filter(|c| matches!(c, std::path::Component::Normal(_)))
        .collect();
    if names.len() <= 3 {
        return path.display().to_string();
    }
    let last: std::path::PathBuf = names[names.len() - 2..].iter().collect();
    format!("\u{2026}/{}", last.display())
}

/// `Ok` with the part under home, else `Err` with the path, `/private`
/// taken off the folders macOS links there.
fn outside_home(
    path: &Path,
    homes: &[std::path::PathBuf],
) -> Result<std::path::PathBuf, std::path::PathBuf> {
    if let Some(rest) = homes.iter().find_map(|h| path.strip_prefix(h).ok()) {
        return Ok(rest.to_path_buf());
    }
    match path.strip_prefix("/private") {
        Ok(rest) if ["tmp", "var", "etc"].iter().any(|d| rest.starts_with(d)) => {
            Err(Path::new("/").join(rest))
        }
        _ => Err(path.to_path_buf()),
    }
}

/// The code action picker's rows: the actions whose titles match, in the
/// order given.
fn action_rows(
    server: Language,
    actions: &[crate::lsp::CodeAction],
    query: &str,
) -> Vec<(layout::PaletteRow, Pick)> {
    crate::project::finder::ranked(actions, query, |a| &a.title)
        .into_iter()
        .map(|i| {
            let action = &actions[i];
            let kind = action.kind.split('.').next().unwrap_or("");
            let detail = match (&action.disabled, action.preferred) {
                (Some(reason), _) => reason.clone(),
                (None, true) => "preferred".into(),
                (None, false) => match kind {
                    "quickfix" => "quick fix",
                    "refactor" => "refactor",
                    "source" => "source",
                    _ => "",
                }
                .into(),
            };
            (
                layout::PaletteRow {
                    icon: (kind == "quickfix").then_some(crate::project::icons::LIGHTBULB),
                    title: action.title.clone(),
                    detail,
                    shortcut: String::new(),
                },
                Pick::Action(server, action.clone()),
            )
        })
        .collect()
}

/// A repository in the palette: its label, its folder, and whether
/// Source Control shows it now.
#[derive(Clone, Debug)]
struct RepoRow {
    label: String,
    path: std::path::PathBuf,
    current: bool,
}

/// The workspace's repositories as palette rows, the current one marked.
fn repo_rows(repos: &[RepoRow], query: &str) -> Vec<(layout::PaletteRow, Pick)> {
    crate::project::finder::ranked(repos, query, |r| &r.label)
        .into_iter()
        .map(|i| {
            let repo = &repos[i];
            (
                layout::PaletteRow {
                    icon: Some(crate::project::icons::FOLDER_OUTLINE),
                    title: repo.label.clone(),
                    detail: if repo.current {
                        "shown".into()
                    } else {
                        String::new()
                    },
                    shortcut: String::new(),
                },
                Pick::Repo(repo.path.clone()),
            )
        })
        .collect()
}

/// The previous visit to the workspace at `root`, recording this one on a
/// worker: the write ends in an fsync, and this runs on a click. The lock
/// keeps two quick visits from writing the same temporary file at once.
fn visit_workspace(root: &Path) -> Option<u64> {
    static WRITING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let before = crate::project::workspace::last_seen(root);
    let root = root.to_path_buf();
    let now = crate::platform::unix_seconds();
    std::thread::spawn(move || {
        let _writing = WRITING.lock().unwrap_or_else(|e| e.into_inner());
        crate::project::workspace::mark_seen(&root, now);
    });
    before
}

/// Reads what Home shows on a worker; the answer replaces the last one.
fn spawn_home_summary(
    workspace: crate::project::workspace::Workspace,
    since: Option<u64>,
) -> mpsc::Receiver<crate::project::workspace::Summary> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(workspace.summary(since));
    });
    rx
}

/// Reads Home's workspace sections again, when a project is open.
fn start_home_summary(state: &mut State) {
    if state.tree.root().is_some() {
        state.home_rx = Some(spawn_home_summary(
            state.workspace.clone(),
            state.home_since,
        ));
    }
}

/// Opens the last session's files into `docs` and brings back the one that
/// was showing. By path, not by the saved index: a file that cannot be
/// opened now is skipped, and the index would then land on its neighbour.
fn restore_session_files(docs: &mut Documents, files: &[std::path::PathBuf], active: usize) {
    let showing = files.get(active).cloned();
    for path in files {
        let _ = docs.open(path);
    }
    if let Some(index) = showing.and_then(|path| docs.index_of(&path)) {
        docs.switch(index);
    }
}

/// Source Control with no project open: no repository to read. Not the
/// process's own directory, as it was: `crc` run from a terminal inside a
/// checkout put that checkout's branch in the status line with nothing
/// open. The root is a folder Git never finds a repository in.
fn git_panel_unopened() -> crate::platform::git_panel::Panel {
    crate::platform::git_panel::Panel::new(std::path::PathBuf::from("/"))
}

/// Source Control for the workspace's selected repository, named in its
/// header when there are several to choose from.
fn git_panel_for(
    workspace: &crate::project::workspace::Workspace,
) -> crate::platform::git_panel::Panel {
    let mut panel = crate::platform::git_panel::Panel::new(workspace.git_dir().to_path_buf());
    panel.repo = workspace.selected_label();
    panel.guard = workspace.guard();
    panel
}

/// The branch list's rows for what it is open for.
fn branch_rows(pick: &BranchPick, query: &str) -> Vec<(layout::PaletteRow, Pick)> {
    let branches = &pick.branches;
    let row = |title: String, detail: String, pick: Pick| {
        (
            layout::PaletteRow {
                icon: None,
                title,
                detail,
                shortcut: String::new(),
            },
            pick,
        )
    };
    match &pick.intent {
        BranchIntent::Switch => switch_rows(branches, query),
        BranchIntent::Rename => crate::project::finder::ranked(branches, query, |b| &b.name)
            .into_iter()
            .map(|i| {
                let b = &branches[i];
                let detail = if b.current { "current branch" } else { "" };
                row(
                    b.name.clone(),
                    detail.into(),
                    Pick::RenameBranch(b.name.clone()),
                )
            })
            .collect(),
        BranchIntent::RenameTo(old) => {
            let name = query.trim();
            if name.is_empty() || name == old || branches.iter().any(|b| b.name == name) {
                return Vec::new();
            }
            vec![row(
                format!("Rename \u{201c}{old}\u{201d} to \u{201c}{name}\u{201d}"),
                "keeps its upstream and history".into(),
                Pick::RenameBranchTo(old.clone(), name.to_owned()),
            )]
        }
        BranchIntent::Delete => crate::project::finder::ranked(branches, query, |b| &b.name)
            .into_iter()
            .filter(|&i| !branches[i].current)
            .map(|i| {
                let name = branches[i].name.clone();
                let unmerged = pick.unmerged.contains(&name);
                let detail = if unmerged {
                    "has commits not on this branch: asks first"
                } else {
                    "merged"
                };
                row(
                    name.clone(),
                    detail.into(),
                    Pick::DeleteBranch(name, unmerged),
                )
            })
            .collect(),
    }
}

/// Switch Branch's rows: branches matching the query, then a row to create
/// one named by the query when no branch has that name.
fn switch_rows(
    branches: &[crate::project::git::Branch],
    query: &str,
) -> Vec<(layout::PaletteRow, Pick)> {
    let mut rows: Vec<(layout::PaletteRow, Pick)> =
        crate::project::finder::ranked(branches, query, |b| &b.name)
            .into_iter()
            .map(|i| {
                let b = &branches[i];
                (
                    layout::PaletteRow {
                        icon: None,
                        title: b.name.clone(),
                        detail: match (&b.upstream, b.current) {
                            (_, true) => "current branch".into(),
                            (Some(up), false) => format!("tracks {up}"),
                            (None, false) => "local only".into(),
                        },
                        shortcut: String::new(),
                    },
                    Pick::Branch(b.name.clone()),
                )
            })
            .collect();
    let name = query.trim();
    if !name.is_empty() && !branches.iter().any(|b| b.name == name) {
        rows.push((
            layout::PaletteRow {
                icon: None,
                title: format!("Create branch \u{201c}{name}\u{201d}"),
                detail: "from here, keeping your changes".into(),
                shortcut: String::new(),
            },
            Pick::NewBranch(name.to_owned()),
        ));
    }
    rows
}

/// What the palette lists from.
struct PaletteSources<'a> {
    theme_picker: Option<palette::ThemePicker>,
    finder: &'a Finder,
    commands: &'a [Command],
    symbols: &'a symbols::Symbols,
    root: Option<&'a Path>,
    /// The project index is being rebuilt on a worker: an empty finder
    /// is not yet the answer.
    indexing: bool,
    /// Set while picking a branch.
    branches: Option<&'a BranchPick>,
    /// Set while picking a code action.
    actions: Option<&'a (Language, Vec<crate::lsp::CodeAction>)>,
    /// Set while picking a repository.
    repos: Option<&'a [RepoRow]>,
    /// Set while picking a deleted file to recover.
    deleted: Option<&'a [local_history::DeletedRow]>,
    /// Set while taking a URL for a new MCP server.
    mcp_url: bool,
    /// Set while taking a new workspace's name.
    task: bool,
    /// The folder a new workspace is made on unless you choose one, and
    /// the repository a task on a new branch is made in, when there is one.
    task_folder: Option<std::path::PathBuf>,
    /// As the palette shows it: `host:path` for one on a host.
    task_repo: Option<String>,
    /// The folder workspace being renamed, by name.
    task_rename: Option<&'a str>,
    /// Set while taking a commit message, the workspace's name.
    commit: Option<&'a str>,
    /// Set in Agents mode: the sessions an unprefixed query switches to.
    switch: Option<switcher::Sources>,
    /// Set while finding in every terminal.
    terminals: Option<&'a crate::platform::terminal::SearchAll>,
}

/// The rows of the open palette for its query; none when it is closed.
fn open_palette_rows(state: &State) -> Vec<(layout::PaletteRow, Pick)> {
    state.palette.as_ref().map_or_else(Vec::new, |(query, _)| {
        palette_rows(&palette_sources(state), &query.rope.to_string())
    })
}

fn palette_sources(state: &State) -> PaletteSources<'_> {
    PaletteSources {
        theme_picker: state.theme_picker,
        finder: &state.finder,
        commands: &state.commands,
        symbols: &state.symbols,
        root: state.tree.root(),
        indexing: state.watch.index_rx.is_some(),
        branches: state.branch_list.as_ref(),
        actions: state.lsp.action_list.as_ref(),
        repos: state.repo_list.as_deref(),
        deleted: state.deleted_list.as_deref(),
        mcp_url: state.mcp_url_prompt,
        task: state.task_prompt,
        task_folder: state.agents.new_folder(state.tree.root()),
        task_repo: state
            .agents
            .task_repo()
            .map(|(host, repo)| shown_repo(host, &repo)),
        task_rename: state.agents.renaming_name(),
        commit: state.commit_prompt.as_deref(),
        switch: switch_sources(state.surface, &state.agents, &state.terminal),
        terminals: state.term_search.as_ref(),
    }
}

/// What Cmd-P switches between in Agents mode; `None` outside it.
fn switch_sources(
    surface: Surface,
    agents: &crate::platform::agents::Panel,
    terminal: &crate::platform::terminal::Panel,
) -> Option<switcher::Sources> {
    if surface != Surface::Agents {
        return None;
    }
    let tasks = &agents.tasks;
    let spaces = tasks
        .iter()
        .map(|task| switcher::Space {
            id: task.id(),
            name: task.name(),
            branch: task.branch.clone(),
            place: match &task.host {
                Some(host) => host.clone(),
                None if task.folderless() => String::new(),
                None => shown_path(&task.path),
            },
            folder: task
                .path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default(),
        })
        .collect();
    let sessions = terminal
        .tabs
        .iter()
        .filter_map(|tab| {
            Some(switcher::Session {
                id: tab.id(),
                title: tab.name(),
                space: crate::platform::agents::task_of(tasks, tab)?,
                state: tab.activity().label(),
            })
        })
        .collect();
    Some(switcher::Sources {
        spaces,
        sessions,
        focus: agents.focus.clone(),
        current: focus_key(agents, terminal),
    })
}

/// What Agents mode shows, as the switcher remembers it: the session at
/// the front when it is the selected workspace's, else that workspace.
fn focus_key(
    agents: &crate::platform::agents::Panel,
    terminal: &crate::platform::terminal::Panel,
) -> Option<String> {
    let selected = agents.selected_index();
    match terminal.active_tab() {
        Some(tab) if crate::platform::agents::task_of(&agents.tasks, tab) == selected => {
            Some(switcher::session_key(&tab.id()))
        }
        _ => selected.map(|i| switcher::workspace_key(&agents.tasks[i].id())),
    }
}

/// Puts what Agents mode shows now at the front of the switcher's list.
fn note_focus(state: &mut State) {
    if state.surface != Surface::Agents {
        return;
    }
    if let Some(key) = focus_key(&state.agents, &state.terminal) {
        switcher::touch(&mut state.agents.focus, &key);
    }
}

/// Which list the palette is picking from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PaletteMode {
    Theme,
    /// Files, and commands and symbols by prefix.
    Open,
    Branch,
    Action,
    Repo,
    /// A deleted file to recover.
    Deleted,
    /// A URL for a new MCP server.
    McpUrl,
    /// A new task's name.
    TaskName,
    /// A commit message.
    CommitMessage,
    /// Text in every terminal's output.
    Terminals,
}

impl PaletteMode {
    fn of(sources: &PaletteSources<'_>) -> PaletteMode {
        if sources.theme_picker.is_some() {
            PaletteMode::Theme
        } else if sources.commit.is_some() {
            PaletteMode::CommitMessage
        } else if sources.mcp_url {
            PaletteMode::McpUrl
        } else if sources.task {
            PaletteMode::TaskName
        } else if sources.repos.is_some() {
            PaletteMode::Repo
        } else if sources.deleted.is_some() {
            PaletteMode::Deleted
        } else if sources.branches.is_some() {
            PaletteMode::Branch
        } else if sources.actions.is_some() {
            PaletteMode::Action
        } else if sources.terminals.is_some() {
            PaletteMode::Terminals
        } else {
            PaletteMode::Open
        }
    }
}

/// What the palette says around its rows.
struct PaletteWords {
    /// The heading over the list: "Project files", "Commands"...
    heading: &'static str,
    /// What an empty list says, once nothing is on its way.
    empty: &'static str,
    /// The list is empty only because its source is not ready: the
    /// outline still being parsed, a `#` scan running, the project index
    /// being rebuilt. Rows are sketched instead of "No matching...".
    loading: bool,
}

/// The palette's heading, what it says when nothing matches, and whether
/// an empty list is still on its way, by mode.
fn palette_words(sources: &PaletteSources<'_>, query: &str, mode: PaletteMode) -> PaletteWords {
    let switching = sources.switch.as_ref().map(|_| switcher::query(query));
    let (heading, mut empty) =
        palette_heading(query, mode, sources.branches.map(|b| &b.intent), switching);
    if sources.terminals.is_some_and(|s| s.error.is_some()) {
        empty = "Not a valid regular expression";
    }
    let loading = match mode {
        PaletteMode::Terminals => sources.terminals.is_some_and(|s| s.loading()),
        PaletteMode::Open => match (switching, symbols::query(query)) {
            (Some(switcher::Query::Switch(_)), _) => false,
            (Some(switcher::Query::Files(_)), _) => sources.indexing && sources.finder.is_empty(),
            (_, Some((symbols::Scope::Project, ""))) => false,
            (_, Some((scope, _))) => sources.symbols.loading(scope),
            (_, None) if commands::query(query).is_some() => false,
            (_, None) => sources.indexing && sources.finder.is_empty(),
        },
        _ => false,
    };
    PaletteWords {
        heading,
        empty,
        loading,
    }
}

/// The palette's heading and what it says when nothing matches, by mode,
/// and in Agents mode by what the query asks of the switcher.
fn palette_heading(
    query: &str,
    mode: PaletteMode,
    intent: Option<&BranchIntent>,
    switching: Option<switcher::Query<'_>>,
) -> (&'static str, &'static str) {
    match mode {
        PaletteMode::Theme => return ("Color Theme", "No matching themes"),
        PaletteMode::Branch => {
            return match intent {
                Some(BranchIntent::Rename) => ("Rename which branch?", "No branches"),
                Some(BranchIntent::RenameTo(_)) => {
                    ("Type the new name", "Type a name no branch has")
                }
                Some(BranchIntent::Delete) => ("Delete which branch?", "No other branches"),
                _ => ("Switch branch, or type a new name", "No branches"),
            };
        }
        PaletteMode::Action => return ("Code actions", "No matching actions"),
        PaletteMode::Repo => return ("Show which repository?", "No matching repositories"),
        PaletteMode::Deleted => {
            return (
                "Recover which deleted file? Its latest version opens unsaved",
                "No matching files",
            );
        }
        PaletteMode::McpUrl => {
            return (
                "Add an MCP server by URL",
                "Type the server's http:// or https:// address",
            );
        }
        PaletteMode::TaskName => {
            return (
                "New workspace: on the folder, or on a branch in a worktree of its own",
                "Type a name with a letter or digit in it",
            );
        }
        PaletteMode::CommitMessage => {
            return (
                "Commit every change in the workspace: type the message",
                "Type a commit message",
            );
        }
        PaletteMode::Terminals if query.is_empty() => {
            return ("Find in terminals", "Type to search every open terminal");
        }
        PaletteMode::Terminals => return ("Find in terminals", "No matches in open terminals"),
        PaletteMode::Open => {}
    }
    match switching {
        Some(switcher::Query::Switch(_)) => return ("Switch to a session", "No matching sessions"),
        Some(switcher::Query::Files(_)) => return ("Project files", "No matching files"),
        _ => {}
    }
    match symbols::query(query) {
        Some((symbols::Scope::Document, _)) => ("Symbols in this file", "No matching symbols"),
        Some((symbols::Scope::Project, "")) => ("Symbols in the project", "Type a name"),
        Some((symbols::Scope::Project, _)) => ("Symbols in the project", "No matching symbols"),
        None if commands::query(query).is_some() => ("Commands", "No matching commands"),
        None => ("Project files", "No matching files"),
    }
}

/// The palette's rows for `query`: menu commands after a leading `>`,
/// project files otherwise; in Agents mode sessions, and files after a
/// leading `/`.
fn palette_rows(sources: &PaletteSources<'_>, query: &str) -> Vec<(layout::PaletteRow, Pick)> {
    let PaletteSources {
        theme_picker,
        finder,
        commands: command_list,
        symbols: symbol_list,
        root,
        branches,
        actions,
        repos,
        deleted,
        mcp_url,
        task,
        task_folder,
        task_repo,
        task_rename,
        commit,
        switch,
        terminals,
        indexing: _,
    } = sources;
    if let Some(picker) = theme_picker {
        return picker.rows(query);
    }
    let (mcp_url, task) = (*mcp_url, *task);
    if let Some(workspace) = commit {
        let message = query.trim();
        if message.is_empty() {
            return Vec::new();
        }
        return vec![(
            layout::PaletteRow {
                icon: Some(crate::project::icons::GIT_COMMIT),
                title: format!("Commit \u{201c}{message}\u{201d}"),
                detail: format!("every change in {workspace}, new files too"),
                shortcut: String::new(),
            },
            Pick::CommitAll(message.to_owned()),
        )];
    }
    if mcp_url {
        return mcp_url_rows(query);
    }
    if task {
        return task_rows(
            query,
            task_folder.as_deref(),
            task_repo.as_deref(),
            *task_rename,
        );
    }
    if let Some(repos) = repos {
        return repo_rows(repos, query);
    }
    if let Some(deleted) = deleted {
        return local_history::deleted_rows(deleted, query);
    }
    if let Some(branches) = branches {
        return branch_rows(branches, query);
    }
    if let Some((server, actions)) = actions {
        return action_rows(*server, actions, query);
    }
    // Ahead of the switcher: in Agents mode too, the query is the text.
    if let Some(search) = terminals {
        return search
            .hits
            .iter()
            .map(|hit| {
                (
                    layout::PaletteRow {
                        icon: Some(crate::project::icons::TERMINAL),
                        title: hit.snippet.clone(),
                        detail: hit.detail.clone(),
                        shortcut: String::new(),
                    },
                    Pick::TerminalHit {
                        term: hit.term,
                        start: hit.start,
                        query: search.query.clone(),
                    },
                )
            })
            .collect();
    }
    if let Some(switch) = switch {
        match switcher::query(query) {
            switcher::Query::Switch(needle) => {
                return switcher::rows(switch, needle)
                    .into_iter()
                    .map(|(row, target)| {
                        let pick = match target {
                            switcher::Target::Session(id) => Pick::Session(id),
                            switcher::Target::Workspace(id) => Pick::Workspace(id),
                        };
                        (row, pick)
                    })
                    .collect();
            }
            switcher::Query::Files(needle) => return file_rows(finder, needle),
            switcher::Query::Other => {}
        }
    }
    if let Some((scope, needle)) = symbols::query(query) {
        return symbol_list
            .search(scope, needle)
            .into_iter()
            .map(|hit| {
                (
                    layout::PaletteRow {
                        icon: Some(crate::project::icons::for_kind(&hit.kind)),
                        title: hit.name.clone(),
                        detail: symbols::detail(&hit, *root),
                        shortcut: String::new(),
                    },
                    Pick::Symbol(hit.path, hit.line),
                )
            })
            .collect();
    }
    if let Some(query) = commands::query(query) {
        return commands::search(command_list, query)
            .into_iter()
            .take(layout::PALETTE_RESULTS)
            .map(|index| {
                let command = &command_list[index];
                (
                    layout::PaletteRow {
                        icon: None,
                        title: command.title.clone(),
                        detail: command.group.clone(),
                        shortcut: command.shortcut.clone(),
                    },
                    Pick::Command(command.action),
                )
            })
            .collect();
    }
    file_rows(finder, query)
}

/// The project's files matching `query`.
fn file_rows(finder: &Finder, query: &str) -> Vec<(layout::PaletteRow, Pick)> {
    finder
        .search(query, layout::PALETTE_RESULTS)
        .iter()
        .filter_map(|hit| {
            let row = layout::palette_file_row(finder, hit)?;
            let path = finder.entry(hit.index)?.path.clone();
            Some((row, Pick::File(path)))
        })
        .collect()
}

/// Right-click menu for a tab.
fn tab_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let add = |title: &str, action: Sel| menu.addItem(&menu_item(mtm, title, action));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Close Tab",
        sel!(closeContextTab:),
        "w",
        NSEventModifierFlags::Command,
    ));
    add("Close Other Tabs", sel!(closeOtherTabs:));
    add("Close Tabs to the Right", sel!(closeTabsToRight:));
    add("Close Saved Tabs", sel!(closeSavedTabs:));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add("Move Tab Left", sel!(moveContextTabLeft:));
    add("Move Tab Right", sel!(moveContextTabRight:));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    add("Copy Path", sel!(copyContextTabPath:));
    add("Reveal in Finder", sel!(revealContextTab:));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // Everything, last and apart, so it is not hit by a slip from Close.
    add("Close All Tabs", sel!(closeAllTabs:));
    menu
}

fn menu_item(mtm: MainThreadMarker, title: &str, action: Sel) -> Retained<NSMenuItem> {
    keyed_menu_item(mtm, title, action, "")
}

/// A context-menu item that shows the shortcut the same command has in the
/// menu bar. The key works from the menu bar either way; showing it here
/// is how a right-click teaches it.
fn hinted_menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
    mods: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    let item = keyed_menu_item(mtm, title, action, key);
    item.setKeyEquivalentModifierMask(mods);
    item
}

/// A context menu with no AutoFill or Services items: see project_menu.
fn context_menu_new(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    menu.setAllowsContextMenuPlugIns(false);
    menu
}

/// Source Control's "more" menu and the empty part of its column: every
/// Git command, grouped the way the work goes.
fn git_actions_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let add = |title: &str, action: Sel| menu.addItem(&menu_item(mtm, title, action));
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    add("Fetch", sel!(gitFetch:));
    add("Pull", sel!(gitPull:));
    add("Pull with Rebase", sel!(gitPullRebase:));
    add("Pull with Merge", sel!(gitPullMerge:));
    add("Push", sel!(gitPush:));
    line();
    add("Stage All Changes", sel!(gitStageAll:));
    add("Unstage All Changes", sel!(gitUnstageAll:));
    line();
    add("Switch or Create Branch\u{2026}", sel!(switchBranch:));
    add("Rename Branch\u{2026}", sel!(renameBranch:));
    add("Delete Branch\u{2026}", sel!(deleteBranch:));
    add("Switch Repository\u{2026}", sel!(switchRepository:));
    line();
    add("Abort Merge, Rebase or Cherry-Pick", sel!(gitAbort:));
    add("Continue Rebase", sel!(gitContinueRebase:));
    line();
    add("Refresh", sel!(gitRefresh:));
    menu
}

/// A changed file in Source Control: open it or its diff, stage it, find
/// it. `staged` says which section the row is in.
fn git_change_menu(mtm: MainThreadMarker, staged: bool, conflicted: bool) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let add = |title: &str, action: Sel| menu.addItem(&menu_item(mtm, title, action));
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    add("Open File", sel!(gitOpenContextChange:));
    if !conflicted {
        add("Open Changes", sel!(gitDiffContextChange:));
        line();
        if staged {
            add("Unstage Changes", sel!(gitUnstageContextChange:));
        } else {
            add("Stage Changes", sel!(gitStageContextChange:));
        }
    }
    line();
    add("Copy Path", sel!(gitCopyContextChangePath:));
    add(
        "Copy Relative Path",
        sel!(gitCopyContextChangeRelativePath:),
    );
    add("Reveal in Finder", sel!(gitRevealContextChange:));
    menu
}

/// A file under "Changed by agents" in Source Control: open it, keep the
/// agent's change, or put the file back as it was before the agent.
fn git_agent_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let add = |title: &str, action: Sel| menu.addItem(&menu_item(mtm, title, action));
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    add("Open File", sel!(gitOpenContextChange:));
    line();
    add("Keep", sel!(gitKeepContextAgent:));
    add("Undo agent change", sel!(gitUndoContextAgent:));
    line();
    add("Copy Path", sel!(gitCopyContextChangePath:));
    add(
        "Copy Relative Path",
        sel!(gitCopyContextChangeRelativePath:),
    );
    add("Reveal in Finder", sel!(gitRevealContextChange:));
    menu
}

/// A section heading in Source Control.
fn git_section_menu(mtm: MainThreadMarker, staged: bool) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    if staged {
        menu.addItem(&menu_item(mtm, "Unstage All Changes", sel!(gitUnstageAll:)));
    } else {
        menu.addItem(&menu_item(mtm, "Stage All Changes", sel!(gitStageAll:)));
    }
    menu
}

/// The terminal's own: what a terminal does with text.
fn terminal_context_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let cmd = NSEventModifierFlags::Command;
    menu.addItem(&hinted_menu_item(mtm, "Copy", sel!(copy:), "c", cmd));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Copy as One Line",
        sel!(copyAsOneLine:),
        "c",
        cmd | NSEventModifierFlags::Option,
    ));
    menu.addItem(&hinted_menu_item(mtm, "Paste", sel!(paste:), "v", cmd));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Select All",
        sel!(selectAll:),
        "a",
        cmd,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Clear",
        sel!(clearTerminal:),
        "k",
        cmd,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&hinted_menu_item(
        mtm,
        "New Terminal",
        sel!(newTerminal:),
        "`",
        NSEventModifierFlags::Control | NSEventModifierFlags::Shift,
    ));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Hide Terminal",
        sel!(toggleTerminal:),
        "`",
        NSEventModifierFlags::Control,
    ));
    menu
}

/// Right-click menu for a tab of the terminal's strip: the session it is,
/// and its place among its workspace's tabs.
fn terminal_tab_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let cmd = NSEventModifierFlags::Command;
    menu.addItem(&menu_item(mtm, "Close Terminal", sel!(closeTerminalTab:)));
    menu.addItem(&menu_item(
        mtm,
        "Close Other Terminals",
        sel!(closeOtherTerminalTabs:),
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // The keys are the menu bar's, which move the tab showing.
    menu.addItem(&hinted_menu_item(
        mtm,
        "Move Tab Left",
        sel!(moveTerminalTabLeft:),
        "{",
        cmd,
    ));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Move Tab Right",
        sel!(moveTerminalTabRight:),
        "}",
        cmd,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    // This tab in a pane of its own beside the one with the keyboard.
    menu.addItem(&menu_item(mtm, "Split Right", sel!(splitTerminalTabRight:)));
    menu.addItem(&menu_item(mtm, "Split Down", sel!(splitTerminalTabDown:)));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(
        mtm,
        "Copy Terminal Diagnostics",
        sel!(copyTerminalDiagnostics:),
    ));
    menu
}

/// The empty tab strip, right of the last tab.
fn tab_strip_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let cmd = NSEventModifierFlags::Command;
    menu.addItem(&hinted_menu_item(
        mtm,
        "New File\u{2026}",
        sel!(newDocument:),
        "n",
        cmd,
    ));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Open\u{2026}",
        sel!(openDocument:),
        "o",
        cmd,
    ));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Go to File\u{2026}",
        sel!(openQuickly:),
        "p",
        cmd,
    ));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(mtm, "Close Saved Tabs", sel!(closeSavedTabs:)));
    menu
}

/// A menu item whose Command-`key` shortcut sends `action`.
fn keyed_menu_item(
    mtm: MainThreadMarker,
    title: &str,
    action: Sel,
    key: &str,
) -> Retained<NSMenuItem> {
    let item = NSMenuItem::alloc(mtm);
    unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            item,
            &NSString::from_str(title),
            Some(action),
            &NSString::from_str(key),
        )
    }
}

/// The toolbar title is a project switcher, so its menu deals with the
/// project as a whole rather than the last selected tree row.
fn project_menu(view: &EditorView) -> Retained<NSMenu> {
    let mtm = MainThreadMarker::from(view);
    let menu = NSMenu::new(mtm);
    // AppKit appends its own services to a context menu unless the menu opts
    // out, which is how an "AutoFill" item ended up under Reveal Project in
    // Finder. This menu's items are the only ones it should have.
    menu.setAllowsContextMenuPlugIns(false);
    if let Some(mut state) = view.state_mut() {
        let State { tree, agents, .. } = &mut *state;
        let folders = agents.editor_folders();
        if !folders.is_empty() {
            menu.addItem(&NSMenuItem::sectionHeaderWithTitle(
                &NSString::from_str("Agents"),
                mtm,
            ));
            for (name, dir) in folders {
                let item = menu_item(mtm, &name, sel!(pickEditorFolder:));
                let path = NSString::from_str(&dir.to_string_lossy());
                unsafe { item.setRepresentedObject(Some(&path)) };
                item.setToolTip(Some(&path));
                if tree.root() == Some(dir) {
                    let _: () = unsafe { msg_send![&*item, setState: 1isize] };
                }
                menu.addItem(&item);
            }
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
    }
    // Creating things was only ever offered on the menu of a file that
    // already existed, so an untouched project had no way to make one.
    menu.addItem(&menu_item(mtm, "New File…", sel!(newDocument:)));
    menu.addItem(&menu_item(mtm, "New Folder…", sel!(newFolder:)));
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&menu_item(mtm, "Open Folder…", sel!(openFolder:)));
    menu.addItem(&menu_item(
        mtm,
        "Reveal Project in Finder",
        sel!(revealProjectInFinder:),
    ));
    menu
}

/// What is in `folder`, for a breadcrumb: folders first, then files, by
/// name. A file opens; a folder is a submenu of its own, `depth` levels
/// down, and below that shows the folder in the Explorer. Each item's tag
/// indexes `paths`.
fn crumb_folder_menu(
    mtm: MainThreadMarker,
    folder: &Path,
    current: Option<&Path>,
    depth: usize,
    paths: &mut Vec<std::path::PathBuf>,
) -> Retained<NSMenu> {
    const LIMIT: usize = 200;
    let menu = NSMenu::new(mtm);
    menu.setAllowsContextMenuPlugIns(false);
    let add = |menu: &NSMenu, title: &str, path: &Path, paths: &mut Vec<std::path::PathBuf>| {
        let item = menu_item(mtm, title, sel!(openBreadcrumbPath:));
        item.setTag(paths.len() as isize);
        paths.push(path.to_path_buf());
        menu.addItem(&item);
        item
    };
    add(&menu, "Reveal in Sidebar", folder, paths);
    menu.addItem(&NSMenuItem::separatorItem(mtm));
    let mut entries: Vec<(bool, String, std::path::PathBuf)> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" || name == ".DS_Store" {
                return None;
            }
            let dir = entry.file_type().ok()?.is_dir();
            Some((dir, name, entry.path()))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    let total = entries.len();
    for (dir, name, path) in entries.into_iter().take(LIMIT) {
        if dir && depth > 0 {
            let holder = menu_item(mtm, &name, sel!(openBreadcrumbPath:));
            holder.setTag(paths.len() as isize);
            paths.push(path.clone());
            let sub = crumb_folder_menu(mtm, &path, current, depth - 1, paths);
            holder.setSubmenu(Some(&sub));
            menu.addItem(&holder);
        } else {
            let item = add(&menu, &name, &path, paths);
            if current == Some(path.as_path()) {
                let _: () = unsafe { msg_send![&*item, setState: 1isize] };
            }
        }
    }
    if total > LIMIT {
        let more = menu_item(
            mtm,
            &format!("{} more\u{2026}", total - LIMIT),
            sel!(openBreadcrumbPath:),
        );
        more.setTag(paths.len() as isize);
        paths.push(folder.to_path_buf());
        menu.addItem(&more);
    }
    menu
}

fn sidebar_item_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    menu.addItem(&hinted_menu_item(
        mtm,
        "New File\u{2026}",
        sel!(newDocument:),
        "n",
        NSEventModifierFlags::Command,
    ));
    menu.addItem(&menu_item(mtm, "New Folder\u{2026}", sel!(newFolder:)));
    line();
    // The items themselves, as files: to another folder, or the Finder.
    let cmd = NSEventModifierFlags::Command;
    menu.addItem(&hinted_menu_item(mtm, "Cut", sel!(cut:), "x", cmd));
    menu.addItem(&hinted_menu_item(mtm, "Copy", sel!(copy:), "c", cmd));
    menu.addItem(&hinted_menu_item(mtm, "Paste", sel!(paste:), "v", cmd));
    menu.addItem(&menu_item(mtm, "Duplicate", sel!(duplicateProjectItem:)));
    line();
    menu.addItem(&menu_item(mtm, "Copy Path", sel!(copyProjectItemPath:)));
    menu.addItem(&menu_item(
        mtm,
        "Copy Relative Path",
        sel!(copyProjectItemRelativePath:),
    ));
    menu.addItem(&menu_item(mtm, "Reveal in Finder", sel!(revealInFinder:)));
    line();
    menu.addItem(&menu_item(mtm, "Rename\u{2026}", sel!(renameProjectItem:)));
    line();
    // Apart from Rename, the one that throws something away.
    menu.addItem(&hinted_menu_item(
        mtm,
        "Move to Trash",
        sel!(trashProjectItem:),
        "\u{8}",
        NSEventModifierFlags::Command,
    ));
    menu
}

fn editor_context_menu(mtm: MainThreadMarker, lsp: bool) -> Retained<NSMenu> {
    let menu = NSMenu::new(mtm);
    let cmd = NSEventModifierFlags::Command;
    let line = || menu.addItem(&NSMenuItem::separatorItem(mtm));
    if lsp {
        // What a language server knows about the code under the pointer.
        menu.addItem(&hinted_menu_item(
            mtm,
            "Go to Definition",
            sel!(goToDefinition:),
            "\u{F70F}",
            NSEventModifierFlags::empty(),
        ));
        menu.addItem(&menu_item(mtm, "Find References", sel!(findReferences:)));
        menu.addItem(&menu_item(
            mtm,
            "Rename Symbol\u{2026}",
            sel!(renameSymbol:),
        ));
        menu.addItem(&menu_item(mtm, "Quick Fix\u{2026}", sel!(quickFix:)));
        line();
    }
    menu.addItem(&hinted_menu_item(mtm, "Cut", sel!(cut:), "x", cmd));
    menu.addItem(&hinted_menu_item(mtm, "Copy", sel!(copy:), "c", cmd));
    menu.addItem(&hinted_menu_item(mtm, "Paste", sel!(paste:), "v", cmd));
    line();
    menu.addItem(&hinted_menu_item(
        mtm,
        "Select All",
        sel!(selectAll:),
        "a",
        cmd,
    ));
    menu.addItem(&hinted_menu_item(
        mtm,
        "Toggle Comment",
        sel!(toggleComment:),
        "/",
        cmd,
    ));
    line();
    menu.addItem(&hinted_menu_item(
        mtm,
        "Find\u{2026}",
        sel!(performFindPanelAction:),
        "f",
        cmd,
    ));
    menu
}

/// The Table menu's commands in menu order: the title and the action the
/// editor handles it by. Shared by the menu bar and the grid's context menu.
fn table_commands() -> [(&'static str, Sel); 7] {
    [
        ("Insert Row Above", sel!(tableInsertRowAbove:)),
        ("Insert Row Below", sel!(tableInsertRowBelow:)),
        ("Delete Row", sel!(tableDeleteRow:)),
        ("Insert Column Left", sel!(tableInsertColumnLeft:)),
        ("Insert Column Right", sel!(tableInsertColumnRight:)),
        ("Delete Column", sel!(tableDeleteColumn:)),
        ("Clear Cell", sel!(tableClearCell:)),
    ]
}

/// Right-click menu on the grid: the Table menu's commands, on the cell
/// under the pointer, which the press selected.
fn table_context_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
    let menu = context_menu_new(mtm);
    for (title, action) in table_commands() {
        menu.addItem(&menu_item(mtm, title, action));
        if title == "Delete Row" || title == "Delete Column" {
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
    }
    menu
}

/// Builds the menu bar.
///
/// Not decoration: an app with no main menu has no Cmd-Q, and the only way
/// out is to kill the process. Every item here maps to a selector AppKit
/// already implements on the responder chain, so they all genuinely work.
/// Items that would need editor features we do not have yet (Select All,
/// Copy, Paste) are deliberately absent rather than present and dead.
fn install_menu(mtm: MainThreadMarker, app: &NSApplication) {
    let menubar = NSMenu::new(mtm);

    // Target is left nil so the item travels the responder chain and lands on
    // the first responder, which is the editor view. That is how a native app
    // wires menus, and it is what lets validateMenuItem: grey things out.
    let item = |title: &str, action: objc2::runtime::Sel, key: &str, shift: bool| {
        let item = keyed_menu_item(mtm, title, action, key);
        if shift {
            item.setKeyEquivalentModifierMask(
                NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
            );
        }
        item
    };
    let submenu = |title: &str| {
        let holder = NSMenuItem::new(mtm);
        let menu = NSMenu::new(mtm);
        menu.setTitle(&NSString::from_str(title));
        (holder, menu)
    };

    // macOS treats the first top-level item's submenu as the application
    // menu, whatever its title.
    let (app_item, app_menu) = submenu("crc");
    app_menu.addItem(&item("About crc", sel!(aboutCrc:), "", false));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&item("Settings\u{2026}", sel!(openSettings:), ",", false));
    app_menu.addItem(&item("Color Theme\u{2026}", sel!(chooseTheme:), "", false));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&item("Hide crc", sel!(hide:), "h", false));
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    app_menu.addItem(&item("Quit crc", sel!(terminate:), "q", false));
    app_item.setSubmenu(Some(&app_menu));
    menubar.addItem(&app_item);

    let (file_item, file_menu) = submenu("File");
    file_menu.addItem(&item("New File\u{2026}", sel!(newDocument:), "n", false));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    file_menu.addItem(&item("Open\u{2026}", sel!(openDocument:), "o", false));
    file_menu.addItem(&item("Open Folder\u{2026}", sel!(openFolder:), "o", true));
    file_menu.addItem(&item(
        "New Workspace\u{2026}",
        sel!(newWorkspace:),
        "",
        false,
    ));
    file_menu.addItem(&item(
        "Open Quickly\u{2026}",
        sel!(openQuickly:),
        "p",
        false,
    ));
    file_menu.addItem(&item(
        "Command Palette\u{2026}",
        sel!(showCommands:),
        "P",
        false,
    ));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    file_menu.addItem(&item("Save", sel!(saveDocument:), "s", false));
    file_menu.addItem(&item("Save As\u{2026}", sel!(saveDocumentAs:), "s", true));
    file_menu.addItem(&item(
        "Revert to Saved",
        sel!(revertDocumentToSaved:),
        "",
        false,
    ));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    // Cmd-Delete on the sidebar selection, the Finder binding. The action
    // already existed with its unsaved-tab guard, but only in the context
    // menu, so there was no way to reach it from the keyboard.
    // `validateMenuItem` greys it out when nothing in the tree is selected.
    // A copy beside each item selected in the Explorer. No key: Cmd-D is
    // the document's.
    file_menu.addItem(&item("Duplicate", sel!(duplicateProjectItem:), "", false));
    file_menu.addItem(&item(
        "Move to Trash",
        sel!(trashProjectItem:),
        "\u{8}",
        false,
    ));
    file_menu.addItem(&NSMenuItem::separatorItem(mtm));
    file_menu.addItem(&item("Close Tab", sel!(closeTabOrWindow:), "w", false));
    file_item.setSubmenu(Some(&file_menu));
    menubar.addItem(&file_item);

    let (edit_item, edit_menu) = submenu("Edit");
    edit_menu.addItem(&item("Undo", sel!(undo:), "z", false));
    edit_menu.addItem(&item("Redo", sel!(redo:), "z", true));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item("Cut", sel!(cut:), "x", false));
    edit_menu.addItem(&item("Copy", sel!(copy:), "c", false));
    let one_line = item("Copy as One Line", sel!(copyAsOneLine:), "c", false);
    one_line
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    edit_menu.addItem(&one_line);
    edit_menu.addItem(&item("Paste", sel!(paste:), "v", false));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item("Select All", sel!(selectAll:), "a", false));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item(
        "Find\u{2026}",
        sel!(performFindPanelAction:),
        "f",
        false,
    ));
    edit_menu.addItem(&item("Find Next", sel!(findNext:), "g", false));
    edit_menu.addItem(&item("Find Previous", sel!(findPrevious:), "g", true));
    edit_menu.addItem(&item(
        "Find in Project\u{2026}",
        sel!(findInProject:),
        "f",
        true,
    ));
    let in_terminals = item(
        "Find in Terminals\u{2026}",
        sel!(findInTerminals:),
        "f",
        false,
    );
    in_terminals
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    edit_menu.addItem(&in_terminals);
    edit_menu.addItem(&item("Replace All", sel!(replaceAll:), "", false));
    edit_menu.addItem(&item("Go to Line\u{2026}", sel!(goToLine:), "l", false));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item(
        "Select Next Occurrence",
        sel!(selectNextOccurrence:),
        "d",
        false,
    ));
    edit_menu.addItem(&NSMenuItem::separatorItem(mtm));
    edit_menu.addItem(&item("Toggle Comment", sel!(toggleComment:), "/", false));
    edit_menu.addItem(&item("Duplicate Line", sel!(duplicateLines:), "d", true));
    edit_menu.addItem(&item("Move Line Up", sel!(moveLineUp:), "\u{f700}", true));
    edit_menu.addItem(&item(
        "Move Line Down",
        sel!(moveLineDown:),
        "\u{f701}",
        true,
    ));
    edit_item.setSubmenu(Some(&edit_menu));
    menubar.addItem(&edit_item);

    // The grid's commands, on its selected cell. Greyed out everywhere
    // else, and in the palette as "Table" commands.
    let (table_item, table_menu) = submenu("Table");
    for (title, action) in table_commands() {
        table_menu.addItem(&item(title, action, "", false));
        if title == "Delete Row" || title == "Delete Column" {
            table_menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
    }
    // SQL over the file. Not Shift-Cmd-Q: the Apple menu's Log Out has it.
    table_menu.addItem(&NSMenuItem::separatorItem(mtm));
    table_menu.addItem(&item("Query\u{2026}", sel!(tableQuery:), "u", true));
    table_item.setSubmenu(Some(&table_menu));
    menubar.addItem(&table_item);

    let (view_item, view_menu) = submenu("View");
    view_menu.addItem(&item("Toggle Sidebar", sel!(toggleSidebar:), "b", false));
    // The keyboard into the tree, on the active file's row. A click on a
    // file opens it and leaves the keys with the file.
    view_menu.addItem(&item("Focus Explorer", sel!(focusExplorer:), "", false));
    view_menu.addItem(&item(
        "Toggle Markdown Preview",
        sel!(togglePreview:),
        "e",
        false,
    ));
    view_menu.addItem(&item(
        "Markdown Preview Only",
        sel!(togglePreviewOnly:),
        "E",
        false,
    ));
    let fold = item("Fold", sel!(foldBlock:), "\u{f702}", false);
    fold.setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&fold);
    let unfold = item("Unfold", sel!(unfoldBlock:), "\u{f703}", false);
    unfold
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&unfold);
    view_menu.addItem(&item("Fold All", sel!(foldAll:), "", false));
    view_menu.addItem(&item("Unfold All", sel!(unfoldAll:), "", false));
    let wrap = item("Word Wrap", sel!(toggleWordWrap:), "z", false);
    wrap.setKeyEquivalentModifierMask(NSEventModifierFlags::Option);
    view_menu.addItem(&wrap);
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&item("Zoom In", sel!(zoomIn:), "=", false));
    view_menu.addItem(&item("Zoom Out", sel!(zoomOut:), "-", false));
    view_menu.addItem(&item("Actual Size", sel!(zoomActual:), "0", false));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&item("Split Editor Right", sel!(splitEditor:), "\\", false));
    // The terminal's panes, in Agents mode: the bar typed with Shift.
    view_menu.addItem(&item("Split Down", sel!(splitTerminalDown:), "|", false));
    let close_pane = item("Close Pane", sel!(closePane:), "w", false);
    close_pane
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&close_pane);
    let next_pane = item("Focus Next Pane", sel!(focusNextPane:), "]", false);
    next_pane
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&next_pane);
    let previous_pane = item("Focus Previous Pane", sel!(focusPreviousPane:), "[", false);
    previous_pane
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&previous_pane);
    // No keys: Command-Option with the arrows folds and unfolds.
    view_menu.addItem(&item("Focus Pane Left", sel!(focusPaneLeft:), "", false));
    view_menu.addItem(&item("Focus Pane Right", sel!(focusPaneRight:), "", false));
    view_menu.addItem(&item("Focus Pane Up", sel!(focusPaneUp:), "", false));
    view_menu.addItem(&item("Focus Pane Down", sel!(focusPaneDown:), "", false));
    view_menu.addItem(&NSMenuItem::separatorItem(mtm));
    view_menu.addItem(&item("Agents", sel!(toggleAgents:), "a", true));
    view_menu.addItem(&item("Flows", sel!(showFlows:), "", false));
    view_menu.addItem(&item("Attention Inbox", sel!(showAttention:), "", false));
    view_menu.addItem(&item("New Workspace\u{2026}", sel!(newTask:), "n", true));
    let inspector = item("Workspace Inspector", sel!(toggleInspector:), "i", false);
    inspector
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    view_menu.addItem(&inspector);
    view_menu.addItem(&item("Show Rewind", sel!(showRewind:), "", false));
    view_menu.addItem(&item(
        "Next Waiting Agent",
        sel!(nextWaitingAgent:),
        "u",
        true,
    ));
    view_menu.addItem(&item(
        "Copy Phone Pairing Link",
        sel!(copyPhonePairingLink:),
        "",
        false,
    ));
    view_menu.addItem(&item("Claude Code", sel!(openClaude:), "c", true));
    let terminal = item("Terminal", sel!(toggleTerminal:), "`", false);
    terminal.setKeyEquivalentModifierMask(NSEventModifierFlags::Control);
    view_menu.addItem(&terminal);
    let new_terminal = item("New Terminal", sel!(newTerminal:), "`", false);
    new_terminal
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Control | NSEventModifierFlags::Shift);
    view_menu.addItem(&new_terminal);
    view_menu.addItem(&item("Toggle Panel", sel!(toggleTerminal:), "j", false));
    view_menu.addItem(&item(
        "Maximize Panel",
        sel!(toggleTerminalMaximized:),
        "",
        false,
    ));
    view_menu.addItem(&item("Clear Terminal", sel!(clearTerminal:), "k", false));
    view_item.setSubmenu(Some(&view_menu));
    menubar.addItem(&view_item);

    let (git_item, git_menu) = submenu("Git");
    let source_control = item("Source Control", sel!(showSourceControl:), "g", false);
    let mcp_servers = item("MCP Servers", sel!(showMcp:), "", false);
    source_control
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    git_menu.addItem(&source_control);
    git_menu.addItem(&item(
        "Start Task for Issue",
        sel!(startIssueTask:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Open Issue on GitHub",
        sel!(openIssueOnGitHub:),
        "",
        false,
    ));
    git_menu.addItem(&mcp_servers);
    git_menu.addItem(&item(
        "Add MCP Server\u{2026}",
        sel!(addMcpServer:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Add MCP Server by URL\u{2026}",
        sel!(addMcpServerUrl:),
        "",
        false,
    ));
    git_menu.addItem(&item("Refresh", sel!(gitRefresh:), "", false));
    git_menu.addItem(&item("Commit\u{2026}", sel!(gitCommit:), "", false));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    git_menu.addItem(&item(
        "Switch Repository\u{2026}",
        sel!(switchRepository:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Switch Branch\u{2026}",
        sel!(switchBranch:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Rename Branch\u{2026}",
        sel!(renameBranch:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Delete Branch\u{2026}",
        sel!(deleteBranch:),
        "",
        false,
    ));
    git_menu.addItem(&item("Fetch", sel!(gitFetch:), "", false));
    git_menu.addItem(&item("Pull", sel!(gitPull:), "", false));
    git_menu.addItem(&item("Pull with Rebase", sel!(gitPullRebase:), "", false));
    git_menu.addItem(&item("Pull with Merge", sel!(gitPullMerge:), "", false));
    git_menu.addItem(&item("Push", sel!(gitPush:), "", false));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    git_menu.addItem(&item("Abort Merge or Rebase", sel!(gitAbort:), "", false));
    git_menu.addItem(&item(
        "Continue Rebase",
        sel!(gitContinueRebase:),
        "",
        false,
    ));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    // Option-F5, as the editors that step through changes bind it.
    let next_change = item("Next Change", sel!(nextChange:), "\u{F708}", false);
    next_change.setKeyEquivalentModifierMask(NSEventModifierFlags::Option);
    git_menu.addItem(&next_change);
    let previous_change = item("Previous Change", sel!(previousChange:), "\u{F708}", false);
    previous_change
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Shift | NSEventModifierFlags::Option);
    git_menu.addItem(&previous_change);
    git_menu.addItem(&item("Show Change", sel!(showChange:), "", false));
    git_menu.addItem(&item("Revert Change", sel!(revertChange:), "", false));
    git_menu.addItem(&item("Stage Change", sel!(stageChange:), "", false));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    // Fold and Unfold keep Cmd-Option-Left and Right; the steps are the
    // bare arrows while the history's tab is in front.
    let history = item("File History", sel!(fileHistory:), "y", false);
    history
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Command | NSEventModifierFlags::Option);
    git_menu.addItem(&history);
    git_menu.addItem(&item("Older Version", sel!(olderVersion:), "", false));
    git_menu.addItem(&item("Newer Version", sel!(newerVersion:), "", false));
    git_menu.addItem(&item(
        "Restore This Version",
        sel!(restoreVersion:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Compare with Working Tree",
        sel!(compareWithWorkingTree:),
        "",
        false,
    ));
    git_menu.addItem(&item("Blame Heat", sel!(toggleBlameHeat:), "", false));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    git_menu.addItem(&item(
        "Recover Deleted File\u{2026}",
        sel!(recoverDeletedFile:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Clear History for This File\u{2026}",
        sel!(clearFileHistory:),
        "",
        false,
    ));
    git_menu.addItem(&item(
        "Clear All Local History\u{2026}",
        sel!(clearAllHistory:),
        "",
        false,
    ));
    git_menu.addItem(&NSMenuItem::separatorItem(mtm));
    git_menu.addItem(&item("Next Conflict", sel!(nextConflict:), "", false));
    git_menu.addItem(&item(
        "Previous Conflict",
        sel!(previousConflict:),
        "",
        false,
    ));
    git_menu.addItem(&item("Accept Current", sel!(acceptCurrent:), "", false));
    git_menu.addItem(&item("Accept Incoming", sel!(acceptIncoming:), "", false));
    git_menu.addItem(&item("Accept Both", sel!(acceptBoth:), "", false));
    git_menu.addItem(&item("Accept Base", sel!(acceptBase:), "", false));
    git_menu.addItem(&item(
        "Conflicts Side by Side",
        sel!(toggleConflictColumns:),
        "",
        false,
    ));
    git_menu.addItem(&item("Mark Resolved", sel!(markResolved:), "", false));
    git_item.setSubmenu(Some(&git_menu));
    menubar.addItem(&git_item);

    let (go_item, go_menu) = submenu("Go");
    // F12, F1 and Control-Space, the bindings every editor shares. The
    // function keys are AppKit's private-use characters.
    go_menu.addItem(&item(
        "Go to Definition",
        sel!(goToDefinition:),
        "\u{F70F}",
        false,
    ));
    go_menu.addItem(&item("Show Hover", sel!(showHover:), "\u{F704}", false));
    go_menu.addItem(&item(
        "Find References",
        sel!(findReferences:),
        "\u{F70F}",
        true,
    ));
    let rename = item(
        "Rename Symbol\u{2026}",
        sel!(renameSymbol:),
        "\u{F705}",
        false,
    );
    rename.setKeyEquivalentModifierMask(NSEventModifierFlags::empty());
    go_menu.addItem(&rename);
    let format = item("Format Document", sel!(formatDocument:), "f", false);
    format.setKeyEquivalentModifierMask(NSEventModifierFlags::Shift | NSEventModifierFlags::Option);
    go_menu.addItem(&format);
    go_menu.addItem(&item("Quick Fix\u{2026}", sel!(quickFix:), ".", false));
    let organize = item("Organize Imports", sel!(organizeImports:), "o", false);
    organize
        .setKeyEquivalentModifierMask(NSEventModifierFlags::Shift | NSEventModifierFlags::Option);
    go_menu.addItem(&organize);
    go_menu.addItem(&NSMenuItem::separatorItem(mtm));
    go_menu.addItem(&item("Go to Symbol\u{2026}", sel!(goToSymbol:), "r", false));
    go_menu.addItem(&item(
        "Go to Symbol in Project\u{2026}",
        sel!(goToProjectSymbol:),
        "t",
        false,
    ));
    go_menu.addItem(&NSMenuItem::separatorItem(mtm));
    let complete = item("Trigger Completion", sel!(triggerCompletion:), " ", false);
    complete.setKeyEquivalentModifierMask(NSEventModifierFlags::Control);
    go_menu.addItem(&complete);
    go_menu.addItem(&item(
        "Forget Completion History",
        sel!(forgetCompletionHistory:),
        "",
        false,
    ));
    go_item.setSubmenu(Some(&go_menu));
    menubar.addItem(&go_item);

    let (run_item, run_menu) = submenu("Run");
    // Cmd-Return. Greyed out unless the active document is a `.http` file,
    // so it never eats the key anywhere else.
    run_menu.addItem(&item("Send Request", sel!(sendRequest:), "\r", false));
    run_menu.addItem(&item("Run MCP Call", sel!(runMcpCall:), "", false));
    run_menu.addItem(&item(
        "Copy crc MCP Server Command",
        sel!(copyMcpServerCommand:),
        "",
        false,
    ));
    run_menu.addItem(&item(
        "Save MCP Call to Workspace",
        sel!(saveMcpCall:),
        "",
        false,
    ));
    run_item.setSubmenu(Some(&run_menu));
    menubar.addItem(&run_item);

    let (window_item, window_menu) = submenu("Window");
    window_menu.addItem(&item("Show Next Tab", sel!(selectNextTab:), "]", false));
    window_menu.addItem(&item(
        "Show Previous Tab",
        sel!(selectPreviousTab:),
        "[",
        false,
    ));
    // With Shift, as "{" and "}": the tab itself goes that way.
    window_menu.addItem(&item("Move Tab Left", sel!(moveTabLeft:), "{", false));
    window_menu.addItem(&item("Move Tab Right", sel!(moveTabRight:), "}", false));
    window_menu.addItem(&NSMenuItem::separatorItem(mtm));
    window_menu.addItem(&item("Minimize", sel!(performMiniaturize:), "m", false));
    window_item.setSubmenu(Some(&window_menu));
    menubar.addItem(&window_item);

    let (help_item, help_menu) = submenu("Help");
    help_menu.addItem(&item(
        "Check for Updates…",
        sel!(checkForUpdates:),
        "",
        false,
    ));
    help_menu.addItem(&item(
        "Restart to Update",
        sel!(restartToUpdate:),
        "",
        false,
    ));
    help_menu.addItem(&item("Restart crc", sel!(restartApp:), "", false));
    help_menu.addItem(&item("Report a Problem…", sel!(reportProblem:), "", false));
    help_menu.addItem(&item("Show Crash Logs", sel!(showCrashLogs:), "", false));
    help_item.setSubmenu(Some(&help_menu));
    menubar.addItem(&help_item);
    app.setHelpMenu(Some(&help_menu));

    app.setMainMenu(Some(&menubar));
}

/// Whether writing `path` can change what Git ignores.
fn changes_ignore_rules(path: &Path) -> bool {
    path.file_name().is_some_and(|n| n == ".gitignore") || path.ends_with(".git/info/exclude")
}

/// Reads what Git ignores under `root` on a worker. Not a repository, or
/// Git failing, is an empty set: nothing is drawn as ignored.
fn spawn_ignored(
    root: std::path::PathBuf,
) -> mpsc::Receiver<(
    std::path::PathBuf,
    std::collections::HashSet<std::path::PathBuf>,
)> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let ignored = crate::project::git::ignored(&root).unwrap_or_default();
        let _ = tx.send((root, ignored));
    });
    rx
}

/// Opens the window and runs until the user quits. Does not return.
pub fn run(buffer: Buffer, folder: Option<std::path::PathBuf>, font: &str, size_pt: f32) -> ! {
    let mtm = MainThreadMarker::new().expect("run() must be called on the main thread");
    let app = NSApplication::sharedApplication(mtm);
    // A test instance stays out of the way of the person at the machine:
    // no Dock icon, never activated, its window see-through and deaf to the
    // pointer. The script drives the view directly, so none of that matters
    // to it. CRC_SELFTEST_VISIBLE shows it, for capturing the live window.
    // Prohibited, not Accessory: macOS activates an accessory binary started
    // from a terminal, so every launch took the keyboard from whatever the
    // person was typing in. Its window still orders front and draws.
    let hidden_test = std::env::var_os("CRC_SELFTEST").is_some()
        && std::env::var_os("CRC_SELFTEST_VISIBLE").is_none();
    app.setActivationPolicy(if hidden_test {
        NSApplicationActivationPolicy::Prohibited
    } else {
        NSApplicationActivationPolicy::Regular
    });
    install_menu(mtm, &app);
    prefer_key_repeat();

    let device = MTLCreateSystemDefaultDevice().expect("this machine has no Metal device");

    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |s| s.backingScaleFactor()) as f32;
    let atlas = Atlas::build(font, size_pt, scale);

    let layer = CAMetalLayer::new();
    layer.setDevice(Some(&device));
    layer.setPixelFormat(DRAWABLE_FORMAT);
    // Only we ever draw into it, so let Metal skip preserving contents.
    layer.setFramebufferOnly(true);

    let renderer = Renderer::new(device, atlas);

    // A file named on the command line wins; otherwise pick up where the
    // last session left off.
    let launched_with_file = buffer.path.is_some();
    let launched_with_target = launched_with_file || folder.is_some();
    let mut session = Session::load();
    session.prune();

    let frame = match session.frame.filter(|_| !launched_with_target) {
        Some((x, y, w, h)) => NSRect::new(NSPoint::new(x, y), NSSize::new(w, h)),
        None => NSRect::new(NSPoint::new(120.0, 120.0), NSSize::new(1100.0, 760.0)),
    };
    let window = {
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let w = NSWindow::alloc(mtm);
        unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                w,
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            )
        }
    };
    window.setTitle(&NSString::from_str("crc"));
    window.setTitlebarAppearsTransparent(true);
    window.setTitleVisibility(NSWindowTitleVisibility::Hidden);

    let mut docs = Documents::new(buffer);
    let mut tree = Tree::new();
    let (tree_children_tx, tree_children_rx) = mpsc::channel();
    let finder = Finder::new();
    let mut project_index_rx = None;
    let mut sidebar = true;

    if let Some(folder) = &folder {
        tree.set_root(folder);
        project_index_rx = Some(spawn_project_index(folder.clone()));
    } else if launched_with_file {
        // Open the file's own directory as the project, so the sidebar is
        // useful immediately rather than empty until you find a menu.
        if let Some(dir) = docs.active().path.as_ref().and_then(|p| p.parent()) {
            tree.set_root(dir);
            project_index_rx = Some(spawn_project_index(dir.to_path_buf()));
        }
    } else {
        if let Some(folder) = &session.folder {
            tree.set_root(folder);
            project_index_rx = Some(spawn_project_index(folder.clone()));
        }
        restore_session_files(&mut docs, &session.files, session.active);
        if let Some(path) = docs.active().path.clone() {
            tree.reveal(&path);
        }
        sidebar = session.sidebar;
    }

    // Work that outlived a crash, offered back before anything else happens.
    let mut recovered = false;
    if let Some(dir) = recovery::default_dir() {
        let mut found = recovery::pending(&dir);
        if !found.documents.is_empty() {
            if ask_to_restore(mtm, &found.documents) {
                recovered = true;
                for document in std::mem::take(&mut found.documents) {
                    docs.restore(Buffer::recovered(
                        document.path,
                        &document.text,
                        document.stamp,
                    ));
                }
                // Back under the hook's protection before the files go.
                recovery::publish(docs.iter());
            }
            found.clear();
        }
    }

    let workspace = match tree.root() {
        Some(root) => crate::project::workspace::Workspace::open(root),
        None => crate::project::workspace::Workspace::unopened(
            &std::env::current_dir().unwrap_or_default(),
        ),
    };
    let mut git = match tree.root() {
        Some(_) => git_panel_for(&workspace),
        None => git_panel_unopened(),
    };
    let home_since = tree.root().and_then(visit_workspace);
    let home_rx = tree
        .root()
        .map(|_| spawn_home_summary(workspace.clone(), home_since));
    let recent_projects = with_recent(session.recent.clone(), tree.root());
    // Read once: each field below used to parse config.toml again. A line
    // it could not use is said once the window is up.
    let (settings, mut settings_problems) = crate::platform::settings::Settings::load_checked();
    // Phone access, when the settings ask for it. What kept it from
    // starting is said with the lines that could not be used, first.
    let phone = match phone::start(&settings) {
        Some(Ok(server)) => Some(server),
        Some(Err(said)) => {
            settings_problems.insert(0, said);
            None
        }
        None => None,
    };
    // The tunnel to it, when one is asked for and the server listens.
    let phone_tunnel = match phone
        .as_ref()
        .and_then(|server| phone::start_tunnel(&settings, server))
    {
        Some(Ok(tunnel)) => Some(tunnel),
        Some(Err(said)) => {
            settings_problems.insert(0, said);
            None
        }
        None => None,
    };
    let settings_said = crate::platform::settings::Settings::describe_problems(&settings_problems);
    // Commits sign through the same agent fetch, pull and push use.
    git.ssh_auth_sock = settings.ssh_auth_sock.clone();
    let state = State {
        surface: Surface::default(),
        docs,
        native_preview: None,
        html_preview: None,
        preview_share: 0.5,
        git,
        git_open: false,
        diff_tab: None,
        issue_tabs: HashMap::new(),
        scrub: None,
        scrub_filter: scrub::Filter::default(),
        scrub_compare: false,
        git_focus: false,
        hovered_tab: None,
        tree,
        tree_version: 0,
        find: None,
        find_cache: None,
        last_find: None,
        search: Default::default(),
        search_open: false,
        search_focus: None,
        sidebar,
        sidebar_width: session.sidebar_width,
        drag: None,
        tree_out: None,
        autoscroll_carry: 0.0,
        marked: None,
        marked_caret: 0,
        selftest: std::collections::VecDeque::new(),
        project_menu_requested: false,
        crumb_menu_requested: None,
        crumb_paths: Vec::new(),
        last_selftest_click_ms: 0.0,
        selftest_pointer: (0.0, 0.0),
        cursor_rects_for: None,
        scroll_carry: (0.0, 0.0),
        renderer,
        glyphs: Vec::with_capacity(8192),
        theme: Theme::default(),
        latency: Latency::new(512),
        layer,
        viewport: Viewport::new(frame.size.width as f32, frame.size.height as f32),
        drew_once: false,
        worst: None,
        message: None,
        said: None,
        launch_note: None,
        tab_hits: Vec::new(),
        tab_scroll: 0,
        tab_scroll_carry: 0.0,
        context_tab: None,
        context_change: None,
        context_agent: None,
        context_mcp: None,
        ephemeral_session: launched_with_file,
        quit: Default::default(),
        session_autosave: Default::default(),
        home_hits: Vec::new(),
        home_view: layout::HomeView::default(),
        recent_projects,
        syntax: SyntaxStore::new(),
        spans: Vec::new(),
        finder,
        project_search: ProjectSearch {
            rx: None,
            references: false,
            cancel: None,
        },
        term_search: None,
        http: None,
        responses: HashMap::new(),
        claude: None,
        claude_tried: None,
        phone,
        phone_tunnel,
        sidebar_keys: false,
        explorer: explorer::Files::default(),
        terminal: crate::platform::terminal::Panel::default(),
        agents: crate::platform::agents::Panel::default(),
        flows: crate::platform::flows::Panel::default(),
        editor_to_follow: false,
        sidebar_edit: None,
        agents_edit: None,
        rename: None,
        cell_edit: None,
        query: None,
        query_job: None,
        data_preview_attempts: HashSet::new(),
        queries: HashMap::new(),
        format_on_save: settings.format_on_save,
        saving_formatted: false,
        word_wrap: settings.word_wrap,
        ssh_auth_sock: settings.ssh_auth_sock.clone(),
        branch_list: None,
        repo_list: None,
        deleted_list: None,
        history_rx: None,
        mcp_url_prompt: false,
        task_prompt: false,
        commit_prompt: None,
        workspace,
        home: None,
        home_rx,
        home_since,
        mcp: Default::default(),
        settings_page: Default::default(),
        review_scan: None,
        review: Default::default(),
        mcp_calls: HashMap::new(),
        branch_rx: None,
        branch_session: None,
        branch_restore_initial: !launched_with_file,
        organize_on_save: settings.organize_imports_on_save,
        conflict_scans: HashMap::new(),
        tables: HashMap::new(),
        conflict_side: settings.conflict_side_by_side,
        agent_review: settings.agent_review,
        auto_continue: settings.auto_continue,
        notify_waiting: settings.notify_waiting,
        conflict_cursor_key: None,
        pointer_targets: Vec::new(),
        hotspots: Vec::new(),
        hot: None,
        status_branch: None,
        status_action: None,
        font: font.to_owned(),
        font_size: size_pt,
        theme_choice: settings.theme,
        theme_picker: None,
        caret_blink: settings.caret_blink,
        caret_since: Instant::now(),
        unshaped_on_screen: false,
        completer: None,
        completion_generation: 0,
        completion_chips: Vec::new(),
        update: None,
        update_install: None,
        update_ready: None,
        restart_on_quit: None,
        replaced: false,
        replaced_checked: Instant::now(),
        restore_note: None,
        held_lock: None,
        reloads: Reloads {
            channel: mpsc::channel(),
            pending: HashSet::new(),
        },
        completion: None,
        peek: None,
        panes: Vec::new(),
        focused_pane: 0,
        palette: None,
        commands: Vec::new(),
        symbols: symbols::Symbols::default(),
        palette_scroll: 0,
        palette_count: 0,
        palette_scroll_carry: 0.0,
        goto: None,
        last_draw: None,
        pending_input: None,
        title_sync_pending: false,
        frame_interval: Duration::from_secs_f64(1.0 / 120.0),
        gutter: Gutter {
            docs: HashMap::new(),
            dirty: HashMap::new(),
            pending: HashSet::new(),
            stale: HashSet::new(),
            epoch: 0,
            heads: mpsc::channel(),
            computed: mpsc::channel(),
            diffing: HashSet::new(),
        },
        blame: Blame {
            shown: None,
            want: None,
            rx: None,
        },
        heat: Heat {
            on: settings.blame_heat,
            docs: HashMap::new(),
            dirty: HashMap::new(),
            pending: HashSet::new(),
            generation: 0,
            channel: mpsc::channel(),
            checks: HashMap::new(),
            checking: HashSet::new(),
            checked: mpsc::channel(),
        },
        history: crate::history::recorder::Recorder::new(
            crate::history::store::default_path(),
            settings.local_history,
            &settings.local_history_exclude,
            local_history::timing(),
        ),
        lsp: Lsp {
            servers: HashMap::new(),
            unavailable: HashMap::new(),
            restarts: HashMap::new(),
            dirty: HashMap::new(),
            signature: None,
            formatting: None,
            action_list: None,
            quick_fix_request: None,
            organizing: None,
            resolving: None,
            bulb: None,
            bulb_want: None,
            bulb_request: None,
            bulb_rect: None,
        },
        watch: Watch {
            watcher: None,
            indexer: None,
            tree_changed_at: None,
            git_changed_at: None,
            ignored_rx: None,
            index_rx: project_index_rx,
            children_tx: tree_children_tx,
            children_rx: tree_children_rx,
            children_pending: HashSet::new(),
        },
    };

    let content = NSRect::new(NSPoint::new(0.0, 0.0), frame.size);
    let view = EditorView::new(mtm, state, content);
    view.watch_project();
    view.restore_terminal_height(session.terminal_height);
    view.reattach_held(session.terminal_open);
    view.phone_listen();
    view.apply_theme();
    view.lsp_sync_open();
    menubar::install(&view);
    notify::install(&view);
    view.flows_launched();
    // The delegate must outlive this function; NSApplication only holds a
    // weak reference to it, so it is leaked deliberately rather than dropped
    // at the end of `run` while AppKit still calls into it.
    let agents_at_launch = launches_in_agents(
        launched_with_target,
        recovered,
        std::env::var_os("CRC_SELFTEST").is_some(),
        std::env::var_os("CRC_SELFTEST_PLAIN_LAUNCH").is_some(),
    );
    let delegate = AppDelegate::alloc(mtm).set_ivars(DelegateIvars {
        view: view.clone(),
        agents_at_launch: Cell::new(agents_at_launch),
    });
    let delegate: Retained<AppDelegate> = unsafe { msg_send![super(delegate), init] };
    app.setDelegate(Some(ProtocolObject::from_ref(&*delegate)));
    std::mem::forget(delegate);

    window.setContentView(Some(&view));
    window.setDelegate(Some(ProtocolObject::from_ref(&*view)));
    window.makeFirstResponder(Some(&view));

    if let Some(script) = std::env::var_os("CRC_SELFTEST") {
        let steps = std::fs::read_to_string(&script)
            .map_err(|e| e.to_string())
            .and_then(|text| selftest::parse(&text));
        match steps {
            Ok(steps) => {
                view.ivars().state.borrow_mut().selftest = steps.into();
                // After the run loop is up and the first frame has drawn.
                let _: () = unsafe {
                    msg_send![&*view, performSelector: sel!(selfTestStep:),
                        withObject: None::<&AnyObject>, afterDelay: 0.6f64]
                };
            }
            Err(e) => {
                eprintln!("crc: CRC_SELFTEST: {e}");
                std::process::exit(2);
            }
        }
    }
    view.sync_title();
    view.reparse();
    if session.frame.is_none() || launched_with_file {
        window.center();
    }
    let testing = std::env::var_os("CRC_SELFTEST").is_some();
    if testing {
        // Scripted events target this window directly. Keep the user's
        // keyboard focus in their app while the real test window renders.
        // A hidden one still has to be on screen, or nothing draws. It is
        // see-through, deaf to the pointer, and joins whatever Space is
        // showing, full-screen ones too, so macOS never switches Spaces to
        // show it.
        if hidden_test {
            window.setAlphaValue(0.0);
            window.setIgnoresMouseEvents(true);
            window.setCollectionBehavior(
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::Stationary
                    | NSWindowCollectionBehavior::IgnoresCycle,
            );
        }
        window.orderFront(None);
    } else {
        window.makeKeyAndOrderFront(None);
    }
    let wake = view.history_wake();
    if let Some(mut state) = view.state_mut() {
        state.history.set_wake(wake);
    }
    if view.ivars().state.borrow().watch.index_rx.is_some()
        || view.ivars().state.borrow().git.busy()
    {
        view.resume_display_link();
    }

    if !testing && settings.update_check && crate::platform::update::launch_check_due() {
        view.start_update_check(false);
    }

    // Last, so nothing opened above says something else over it; the file
    // AppKit opens once `run` is going says it again after itself.
    if let Some(said) = settings_said
        && let Some(mut state) = view.state_mut()
    {
        state.launch_note = Some(said.clone());
        state.say(layout::Feedback::Failure, said);
    }

    if !testing {
        app.activate();
    }
    crate::platform::hang::watch();
    app.run();
    unreachable!("NSApplication::run does not return");
}

#[cfg(test)]
mod tests {
    use super::{
        caret_phase, inserted_text, message_text, rename_field, single_line, spawn_project_index,
        spawn_project_refresh, typed_text,
    };
    use std::time::Duration;

    /// Regression: a double-click on the top bar did nothing; it follows
    /// the system's title bar setting, Zoom when unset.
    #[test]
    fn title_bar_double_click_follows_the_system_setting() {
        use super::{TitleBarDoubleClick as A, title_bar_double_click_from as from};
        assert_eq!(from(None, false), A::Zoom);
        assert_eq!(from(None, true), A::Minimize);
        assert_eq!(from(Some("Maximize"), true), A::Zoom);
        assert_eq!(from(Some("Fill"), false), A::Zoom);
        assert_eq!(from(Some("Minimize"), false), A::Minimize);
        assert_eq!(from(Some("None"), false), A::Nothing);
    }

    /// Regression: the files were opened skipping the missing ones and the
    /// saved index then switched to the wrong neighbour.
    #[test]
    fn session_restore_keeps_the_active_file_when_one_is_missing() {
        use super::restore_session_files;
        use crate::text::buffer::Buffer;
        use crate::text::documents::Documents;
        let dir = std::env::temp_dir().join(format!("crc-restore-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (b, c) = (dir.join("b.txt"), dir.join("c.txt"));
        std::fs::write(&b, "b").unwrap();
        std::fs::write(&c, "c").unwrap();
        let files = [dir.join("missing.txt"), b.clone(), c];
        let mut docs = Documents::new(Buffer::new());
        restore_session_files(&mut docs, &files, 1);
        assert_eq!(docs.len(), 2);
        assert_eq!(
            docs.active().path.as_deref(),
            Some(crate::platform::canonical(&b).as_path()),
            "b was showing, not c"
        );
        // The showing file itself gone: whatever opened last is fine.
        let mut docs = Documents::new(Buffer::new());
        restore_session_files(&mut docs, &files, 0);
        assert_eq!(docs.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_plain_launch_opens_on_agents() {
        use super::launches_in_agents;
        // Nothing named: Agents.
        assert!(launches_in_agents(false, false, false, false));
        // A file or folder named: the editor on it.
        assert!(!launches_in_agents(true, false, false, false));
        // Unsaved work brought back from a crash: the editor, showing it.
        assert!(!launches_in_agents(false, true, false, false));
        // A test instance only when its scenario asks.
        assert!(!launches_in_agents(false, false, true, false));
        assert!(launches_in_agents(false, false, true, true));
        assert!(!launches_in_agents(true, false, true, true));
    }

    #[test]
    fn one_line_fields_share_the_editing_keys() {
        use super::{field_key, key};
        use crate::text::buffer::Buffer;
        use objc2_app_kit::NSEventModifierFlags as F;
        let mut field = Buffer::from_text("alpha beta gamma");
        assert!(field_key(&mut field, key::END, F::empty()));
        assert_eq!(field.cursor(), 16);
        assert!(field_key(&mut field, key::LEFT, F::Option));
        assert_eq!(field.cursor(), 11, "a word back");
        assert!(field_key(&mut field, key::FORWARD_DELETE, F::Option));
        assert_eq!(field.rope.to_string(), "alpha beta ");
        assert!(field_key(&mut field, key::HOME, F::Shift));
        assert_eq!(field.selected_text().as_deref(), Some("alpha beta "));
        assert!(
            !field_key(&mut field, key::RETURN, F::empty()),
            "not an editing key"
        );
    }

    #[test]
    fn rename_selects_the_stem_in_bytes() {
        let field = rename_field("caf\u{e9}.txt", false);
        assert_eq!(field.selected_text().as_deref(), Some("caf\u{e9}"));
        let field = rename_field("notes.d", true);
        assert_eq!(field.selected_text().as_deref(), Some("notes.d"));
        let field = rename_field(".profile", false);
        assert_eq!(field.selected_text().as_deref(), Some(".profile"));
    }

    #[test]
    fn the_restore_prompt_names_what_came_back() {
        use crate::platform::recovery::Recovered;
        let one = [Recovered {
            path: Some("/work/garden-log/src/main.rs".into()),
            text: String::new(),
            stamp: None,
        }];
        let text = super::restore_summary(&one);
        assert!(
            text.starts_with("Unsaved changes to 1 document were"),
            "{text}"
        );
        assert!(text.contains(": main.rs (in src)."), "{text}");

        let many: Vec<Recovered> = (0..10)
            .map(|n| Recovered {
                path: (n > 0).then(|| format!("/notes/{n}.md").into()),
                text: String::new(),
                stamp: None,
            })
            .collect();
        let text = super::restore_summary(&many);
        assert!(text.contains("10 documents"), "{text}");
        assert!(text.contains(": Untitled, 1.md (in notes),"), "{text}");
        assert!(text.contains("7.md (in notes) and 2 more."), "{text}");
    }

    #[test]
    fn the_caret_is_solid_after_input_then_blinks() {
        let ms = Duration::from_millis;
        assert_eq!(caret_phase(ms(0)), (true, ms(530)));
        assert_eq!(caret_phase(ms(529)), (true, ms(1)));
        assert_eq!(caret_phase(ms(530)), (false, ms(530)));
        assert_eq!(caret_phase(ms(1100)), (true, ms(490)));
    }

    #[test]
    fn project_index_worker_builds_tree_and_finder() {
        let root = std::env::temp_dir().join(format!(
            "caio-project-index-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("probe.txt"), "hello").unwrap();
        let indexed = spawn_project_index(root.clone()).recv().unwrap();
        assert_eq!(indexed.root, root);
        assert_eq!(indexed.tree.rows()[0].name, "probe.txt");
        assert_eq!(indexed.finder.entry(0).unwrap().relative, "probe.txt");
        std::fs::write(root.join("new.txt"), "new").unwrap();
        let refreshed = spawn_project_refresh(indexed.tree, 1).recv().unwrap();
        assert_eq!(refreshed.tree_version, 1);
        assert!(refreshed.tree.rows().iter().any(|e| e.name == "new.txt"));
        assert_eq!(refreshed.finder.len(), 2);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn keys_without_a_character_type_nothing() {
        // F5, Help, Insert, keypad Clear: AppKit's private-use code points.
        for key in ['\u{f708}', '\u{f746}', '\u{f727}', '\u{f739}'] {
            assert_eq!(typed_text(&key.to_string()), "", "{key:?}");
        }
        // Control characters, keypad Enter's U+0003 among them.
        assert_eq!(typed_text("\u{3}\r\t\u{1b}"), "");
        // Everything that is text stays, including what sits near that block.
        assert_eq!(
            typed_text("a\u{e9}\u{65e5}\u{1f600}"),
            "a\u{e9}\u{65e5}\u{1f600}"
        );
        assert_eq!(typed_text("\u{f6ff}\u{f900}"), "\u{f6ff}\u{f900}");
    }

    #[test]
    fn the_status_line_path_is_short() {
        use std::path::{Path, PathBuf};
        // HOME a symlink: both what it names and where it resolves count.
        let homes = [
            PathBuf::from("/Users/me"),
            PathBuf::from("/Volumes/Home/me"),
        ];
        let short = |p: &str| super::short_in(Path::new(p), &homes);
        assert_eq!(short("/Users/me"), "~");
        assert_eq!(short("/Volumes/Home/me"), "~");
        assert_eq!(short("/Users/me/a"), "~/a");
        assert_eq!(short("/Volumes/Home/me/a/b/c/d"), "~/a/b/c/d");
        assert_eq!(short("/private/tmp/x"), "/tmp/x");
        assert_eq!(short("/private/other/x"), "/private/other/x");
        assert_eq!(short("/opt/homebrew/bin"), "/opt/homebrew/bin");
        assert_eq!(short("/Volumes/Work/clients/acme/api"), "\u{2026}/acme/api");
        assert_eq!(short("/"), "/");
        // The palette keeps a long path whole.
        assert_eq!(
            super::shown_in(Path::new("/Volumes/Work/clients/acme/api"), &homes),
            "/Volumes/Work/clients/acme/api"
        );
        assert_eq!(super::shown_in(Path::new("/Users/me"), &homes), "~");
    }

    #[test]
    fn home_and_its_big_folders_are_never_adopted() {
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(super::too_broad_to_adopt(&home));
        assert!(super::too_broad_to_adopt(std::path::Path::new("/")));
        assert!(super::too_broad_to_adopt(&home.join("Downloads")));
        let project = std::env::temp_dir().join(format!("caio-adopt-{}", std::process::id()));
        std::fs::create_dir_all(&project).unwrap();
        assert!(!super::too_broad_to_adopt(&project));
        std::fs::remove_dir_all(project).unwrap();
    }

    #[test]
    fn dictated_line_breaks_are_text() {
        assert_eq!(inserted_text("one\ntwo\tthree"), "one\ntwo\tthree");
        assert_eq!(inserted_text("\r"), "", "a lone Return is a key");
        assert_eq!(inserted_text("\u{3}"), "");
        assert_eq!(inserted_text("a\u{1b}b"), "ab");
    }

    #[test]
    fn a_paste_into_a_field_keeps_its_first_line() {
        assert_eq!(single_line("needle\nand the rest"), "needle");
        assert_eq!(single_line("tab\there\r\n"), "tabhere");
        assert_eq!(single_line(""), "");
        assert_eq!(single_line("\nsecond"), "");
        assert_eq!(message_text("\n"), "\n");
        assert_eq!(
            message_text("feat: x\r\n\nbody\tline"),
            "feat: x\n\nbodyline"
        );
        assert_eq!(message_text("plain"), "plain");
    }

    /// A borrow written as the scrutinee of `if let`, `while let` or `match`
    /// lives until the end of the block, not the end of the expression. With
    /// the state in a `RefCell` and AppKit free to call back into the view
    /// from inside an alert, a panel or a menu, that is how the context
    /// menu's Close Tab came to abort the process: the block called
    /// `close_tab`, which asked about unsaved changes, which borrowed again.
    ///
    /// Nothing in this file can be driven from a unit test, so the rule is
    /// checked against the source instead. Copy the value out first, or bind
    /// the borrow to a name so its scope is visible.
    #[test]
    fn no_state_borrow_is_held_as_a_scrutinee() {
        let source = include_str!("window.rs");
        let offenders: Vec<String> = source
            .lines()
            .enumerate()
            .filter(|(_, line)| {
                let line = line.trim_start();
                let scrutinee = line.starts_with("if let ")
                    || line.starts_with("while let ")
                    || line.starts_with("match ")
                    || line.starts_with("} else if let ");
                scrutinee && line.contains(".state.borrow") && line.ends_with('{')
            })
            .map(|(n, line)| format!("{}: {}", n + 1, line.trim()))
            .collect();
        assert!(
            offenders.is_empty(),
            "borrow held across a block:\n{}",
            offenders.join("\n")
        );
    }
}
