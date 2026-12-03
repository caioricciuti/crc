//! An editable buffer: a rope, a selection, undo history, and a scroll
//! position.
//!
//! Positions are byte offsets into the rope, always on character boundaries.
//! Byte offsets rather than (line, column) pairs because that is what the
//! rope indexes natively and what a syntax tree will want later; line and
//! column are derived when something needs to display them.
//!
//! Undo is a stack of whole-buffer snapshots. That sounds extravagant until
//! you remember [`Rope::clone`] is O(1) and shares structure, so a snapshot
//! costs one pointer bump and a refcount. It is the payoff for having written
//! the rope as a persistent tree.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, Instant};

use crate::text::file_format::{self, DiskFormat};
use crate::text::rope::Rope;
use crate::text::undo_journal::{Cursors, Journal, Step};
use crate::text::wrap;

mod cursors;
mod disk;
mod lines;
pub(crate) mod markup;
mod view;
pub use cursors::BoxCorner;
pub use disk::*;

/// Fold All reads every line; past this many it is refused.
pub const FOLD_ALL_MAX_LINES: usize = 100_000;
/// Consecutive edits closer together than this fold into one undo step, so
/// undo steps back over a word rather than a character.
const COALESCE_WINDOW: Duration = Duration::from_millis(600);
/// Undo steps kept per document. Past this the oldest are dropped, so a
/// long session does not hold every version of the text it ever had.
const UNDO_LIMIT: usize = 1000;
/// True for a UTF-8 continuation byte, the trailing bytes of a multi-byte
/// character.
fn is_continuation(b: u8) -> bool {
    b & 0xC0 == 0x80
}
/// Bytes `a` and `b` share at the start, up to `limit`, compared a window
/// at a time.
/// Whether two ropes hold the same text: by tree identity when they share
/// it, else byte by byte.
fn same_text(a: &Rope, b: &Rope) -> bool {
    a.same_as(b)
        || (a.len_bytes() == b.len_bytes() && common_prefix(a, b, a.len_bytes()) == a.len_bytes())
}
fn common_prefix(a: &Rope, b: &Rope, limit: usize) -> usize {
    const WINDOW: usize = 64 * 1024;
    let mut at = 0;
    while at < limit {
        let end = (at + WINDOW).min(limit);
        let (x, y) = (window(a, at..end), window(b, at..end));
        match x.iter().zip(&y).position(|(p, q)| p != q) {
            Some(i) => return at + i,
            None => at = end,
        }
    }
    limit
}
/// Bytes `a` and `b` share at the end, up to `limit`.
fn common_suffix(a: &Rope, b: &Rope, limit: usize) -> usize {
    const WINDOW: usize = 64 * 1024;
    let (la, lb) = (a.len_bytes(), b.len_bytes());
    let mut same = 0;
    while same < limit {
        let step = WINDOW.min(limit - same);
        let x = window(a, la - same - step..la - same);
        let y = window(b, lb - same - step..lb - same);
        match x.iter().rev().zip(y.iter().rev()).position(|(p, q)| p != q) {
            Some(i) => return same + i,
            None => same += step,
        }
    }
    limit
}
/// Whether `rope` over `range` holds `text`, compared a chunk at a time.
fn rope_holds(rope: &Rope, range: std::ops::Range<usize>, text: &str) -> bool {
    if range.len() != text.len() {
        return false;
    }
    let mut rest = text.as_bytes();
    for chunk in rope.bytes_in(range) {
        match rest.split_at_checked(chunk.len()) {
            Some((head, tail)) if head == chunk => rest = tail,
            _ => return false,
        }
    }
    rest.is_empty()
}
fn window(rope: &Rope, range: std::ops::Range<usize>) -> Vec<u8> {
    let mut out = Vec::with_capacity(range.len());
    for chunk in rope.bytes_in(range) {
        out.extend_from_slice(chunk);
    }
    out
}
/// The file behind a buffer, compared with what the buffer last saw of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskState {
    /// Same size and modification time as at the last read or write, or the
    /// buffer has no file to compare against.
    Unchanged,
    /// Something else wrote the file since the buffer last read or wrote it.
    Changed,
    /// The file is gone, or is no longer a regular file.
    Missing,
}
/// How a character counts for word motions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Word,
    Punctuation,
    Whitespace,
}
/// Underscores and digits count as word characters, so `foo_bar2` is one
/// word rather than three. Identifiers are what people navigate in code.
fn class_of(c: char) -> CharClass {
    if crate::complete::is_word_char(c) {
        CharClass::Word
    } else if c.is_whitespace() {
        CharClass::Whitespace
    } else {
        CharClass::Punctuation
    }
}
/// Whether a movement collapses the selection or extends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Motion {
    /// Plain movement: the selection collapses to the new position.
    Move,
    /// Shift-movement: the anchor stays put and the selection grows.
    Extend,
}
/// What produced the most recent edit, for undo coalescing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditKind {
    Insert,
    Delete,
}
/// A single change to the text, in the shape an incremental parser needs.
///
/// Byte offsets alone are not enough: tree-sitter also wants row/column for
/// each end, and the *old* end has to be measured before the edit lands while
/// the *new* end can only be measured after. Recording them here, at the
/// point of the edit, is the only place both are available.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Edit {
    pub start_byte: usize,
    pub old_end_byte: usize,
    pub new_end_byte: usize,
    /// (row, byte column within the row), matching tree-sitter's TSPoint.
    pub start_point: (usize, usize),
    pub old_end_point: (usize, usize),
    pub new_end_point: (usize, usize),
}
/// A restorable point in the buffer's history.
#[derive(Clone)]
struct Snapshot {
    rope: Rope,
    cursor: usize,
    anchor: usize,
    /// The extra cursors belong to the text they were placed in. Restoring a
    /// rope without them leaves offsets that point past the end of it.
    extra: Vec<(usize, usize)>,
}
/// Where a position exactly at an insertion ends up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum AtInsert {
    Before,
    After,
}
/// What a bare cursor consumes around itself in a multi-cursor edit. A cursor
/// with a selection always consumes exactly its selection.
#[derive(Clone, Copy)]
enum Reach {
    Nothing,
    /// The character before it: backspace.
    Back,
    /// The characters either side of it: backspace inside an empty pair.
    Both,
}
/// How the syntax layer catches up with the text: by the edits since it
/// last drained them, so a re-parse is incremental, or from scratch when
/// the text was replaced wholesale (undo, redo, reload), where no edits
/// lead from the old text to the new.
enum SyntaxSync {
    Edits(Vec<Edit>),
    Invalidated,
}
pub struct Buffer {
    pub rope: Rope,
    /// The moving end of the selection, and where text is inserted.
    cursor: usize,
    /// The fixed end. Equal to `cursor` when there is no selection.
    anchor: usize,
    /// Additional cursors as (anchor, head) pairs, beyond the primary one.
    ///
    /// Kept as a side list rather than making the primary one element of a
    /// `Vec` so that the overwhelmingly common single-cursor path stays
    /// exactly as it was, with no allocation and no sorting. Multi-cursor
    /// editing is a branch taken only when this is non-empty.
    extra: Vec<(usize, usize)>,
    /// Opened too big to edit: every edit is refused, as for a preview.
    read_only: bool,
    /// First visible line.
    pub scroll_line: usize,
    /// How much of `scroll_line` is scrolled off the top, from 0 up to but
    /// not including 1. A trackpad moves the view in points, not lines.
    pub scroll_fraction: f32,
    /// First visible column, in characters. Long lines otherwise vanish off
    /// the right edge with no way to reach them. Always 0 while wrapping.
    pub scroll_column: usize,
    /// How much of `scroll_column` is scrolled off the left, from 0 up to
    /// but not including 1: a trackpad moves the view sideways in points.
    pub scroll_x_fraction: f32,
    /// Soft wrap width in columns, or `None` to scroll long lines sideways.
    /// The window sets it from the text area's width before each frame.
    pub wrap: Option<usize>,
    /// Rows of `scroll_line` above the view, while wrapping.
    pub scroll_row: usize,
    /// View > Word Wrap for this document: `None` follows the setting.
    pub wrap_choice: Option<bool>,
    /// Folded lines: inclusive ranges of hidden lines, sorted, apart.
    pub folds: Vec<(usize, usize)>,
    /// How this document indents, from `.editorconfig` or its own text.
    /// `None` when neither says: the surrounding line decides.
    pub indent_style: Option<crate::text::indent::Style>,
    /// Column the cursor tries to return to during vertical movement,
    /// measured in characters. Without this, moving down through a short line
    /// would permanently lose the original column.
    goal_column: Option<usize>,
    /// The same for each of `extra`, in its order. Only the motions write
    /// it; anything else that adds, drops or moves cursors clears it, and
    /// a length that differs from `extra`'s means no cursor has a goal.
    extra_goals: Vec<Option<usize>>,

    /// Oldest first, at most [`UNDO_LIMIT`]. Redo needs no cap of its own:
    /// it only fills from undo.
    undo_stack: std::collections::VecDeque<Snapshot>,
    redo_stack: Vec<Snapshot>,
    /// Moves with every change to either stack, so local history can tell
    /// a journal that is out of date with one compare.
    undo_rev: u64,
    last_edit: Option<(EditKind, Instant)>,

    /// What the syntax layer needs to catch up with the text.
    syntax_sync: SyntaxSync,

    /// Where this buffer came from, if anywhere.
    pub path: Option<std::path::PathBuf>,
    /// A tab title for a document with no path: a request's response.
    /// Documents with a path are titled by their file name.
    pub label: Option<String>,
    /// The extension a pathless document should be treated as having, for
    /// highlighting and preview. `md` makes a response tab open rendered.
    pub display_ext: Option<&'static str>,
    /// Read-only file shown by the native Quick Look view.
    preview_file: bool,
    /// The empty document behind the Home page. Home is a page, not a
    /// document: nothing typed there may turn it into an "Untitled" one.
    home_page: bool,
    /// A tab that shows something else in the editor column (a Source
    /// Control diff) and has no text of its own to edit.
    view_only: bool,
    /// Text shown to be read, never edited or saved: a version of a file
    /// from its history. Drawn like any other text, unlike `view_only`.
    frozen: bool,
    /// Whether there are unsaved changes.
    dirty: bool,
    /// Last contents read from or written to disk, shared with the rope.
    saved: Option<Rope>,
    /// Size and modification time of the file as of the last read or write,
    /// so "did anyone else touch it" is one `stat` and not a full compare.
    stamp: Option<DiskStamp>,
    /// What last passed between this buffer and its file, and a count that
    /// moves with each: how local history tells a save from a reload.
    disk_event: (u64, DiskEvent),
    /// The window has already told the user this tab disagrees with disk,
    /// so the next watcher batch does not say it again.
    pub conflict_noticed: bool,
    /// Text brought back for a file (crash recovery, Recover Deleted
    /// File): its first save makes the folder it was in, when that is
    /// gone too.
    makes_folder: bool,
    format: DiskFormat,
    /// Identity of this document for as long as it is open. Anything kept
    /// beside a buffer rather than inside it, a parse tree above all, is
    /// keyed by this: a tab index moves when a tab closes, and a path changes
    /// on Save As and is absent for an untitled buffer.
    id: u64,
}
/// Source of [`Buffer::id`]. Never reused within a run.
static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

impl Buffer {
    pub fn new() -> Self {
        Buffer::from_rope(Rope::new())
    }
    pub fn from_text(text: &str) -> Self {
        Buffer::from_rope(Rope::from_text(text))
    }
    /// A document that exists only in the editor: generated text under a
    /// title, treated as `ext` for highlighting. Clean until it is typed
    /// in, so closing it never asks about unsaved changes.
    pub fn generated(label: &str, ext: &'static str, text: &str) -> Self {
        let mut buffer = Buffer::from_text(text);
        buffer.label = Some(label.to_owned());
        buffer.display_ext = Some(ext);
        buffer
    }
    /// Replaces the whole text of a generated document with a new version,
    /// keeping the tab, its identity and the caret near where it was.
    pub fn regenerate(&mut self, text: &str) {
        self.rope = Rope::from_text(&normalize_newlines(text));
        self.extra.clear();
        self.clamp_positions();
        // The whole rope was replaced: queued edits no longer describe the
        // way from the old text to the new, so the parser starts over.
        self.invalidate_edits();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.undo_rev += 1;
        self.dirty = false;
    }
    /// Shows `text` in place of the whole document, as stepping through a
    /// file's versions does, with one caret at `line` and `column`, both
    /// clamped. Unlike [`Buffer::regenerate`], the change is described as
    /// edits over what differs, so the parser goes on incrementally.
    /// `changes`, the line diff from the text shown to `text`, when known
    /// and true of the two texts, is made in place, an edit per change: a
    /// step that changes a few places far apart costs those places, in the
    /// text and in the parser, not the whole file. Otherwise the text is
    /// replaced, as one edit from where the two first differ to where they
    /// last do. A frozen document takes it all the same: this is how its
    /// text moves. Nothing is left to undo, and nothing is unsaved.
    pub fn show_text(
        &mut self,
        text: &str,
        changes: Option<&[crate::ide::diff::Change]>,
        line: usize,
        column: usize,
    ) {
        let text = normalize_newlines(text);
        let made = changes.is_some_and(|changes| self.make_changes(&text, changes));
        if !made {
            let before = std::mem::replace(&mut self.rope, Rope::from_text(&text));
            self.record_replacement(&before);
        }
        self.extra.clear();
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.cursor = self.byte_at(line, column);
        self.anchor = self.cursor;
        self.goal_column = None;
        self.last_edit = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.undo_rev += 1;
        self.scroll_line = self
            .scroll_line
            .min(self.rope.len_lines().saturating_sub(1));
        self.dirty = false;
    }
    /// Replaces the whole text with `text`, a version from the file's
    /// history, as one undoable edit: undo brings back the text it had. The
    /// caret goes to `line` and `column`, both clamped. Nothing is written,
    /// and the document is unsaved unless `text` is what the file holds.
    /// Returns false, and changes nothing, when edits are refused or the
    /// text is `text` already.
    pub fn restore_text(&mut self, text: &str, line: usize, column: usize) -> bool {
        if self.is_locked() {
            return false;
        }
        let text = normalize_newlines(text);
        if rope_holds(&self.rope, 0..self.rope.len_bytes(), &text) {
            return false;
        }
        // Its own step, never folded into the typing before it.
        self.last_edit = None;
        self.checkpoint(EditKind::Insert);
        let before = std::mem::replace(&mut self.rope, Rope::from_text(&text));
        self.record_replacement(&before);
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.cursor = self.byte_at(line, column);
        self.anchor = self.cursor;
        self.goal_column = None;
        self.last_edit = None;
        self.dirty = !self.matches_saved();
        true
    }
    /// The lowercase file extension, from the path or the display hint.
    pub fn extension(&self) -> Option<String> {
        self.path
            .as_deref()
            .and_then(|p| p.extension())
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .or_else(|| self.display_ext.map(str::to_owned))
    }
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn cursor(&self) -> usize {
        self.cursor
    }
    /// What the document is called: its file name, else its label (a
    /// response tab), else "Untitled".
    pub fn display_name(&self) -> String {
        self.path
            .as_deref()
            .and_then(std::path::Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .or_else(|| self.label.clone())
            .unwrap_or_else(|| "Untitled".to_string())
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }
    pub fn disk_format(&self) -> &DiskFormat {
        &self.format
    }
    /// The selected byte range, or `None` when the selection is empty.
    pub fn selection(&self) -> Option<std::ops::Range<usize>> {
        if self.anchor == self.cursor {
            None
        } else {
            Some(self.anchor.min(self.cursor)..self.anchor.max(self.cursor))
        }
    }
    pub fn selected_text(&self) -> Option<String> {
        self.selection().map(|r| self.rope.slice_to_string(r))
    }
    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.cursor = self.rope.len_bytes();
        self.goal_column = None;
    }
    /// Cursor position as (line, column in characters).
    pub fn cursor_position(&self) -> (usize, usize) {
        self.position_of(self.cursor)
    }
    pub fn position_of(&self, byte: usize) -> (usize, usize) {
        let line = self.rope.byte_to_line(byte);
        let line_start = self.rope.line_to_byte(line);
        let column = self.rope.byte_to_char(byte) - self.rope.byte_to_char(line_start);
        (line, column)
    }
    /// Byte offset for a (line, column) pair, clamped into the buffer. Used
    /// by mouse hit-testing.
    pub fn offset_at(&self, line: usize, column: usize) -> usize {
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.byte_at(line, column)
    }
    /// Moves the cursor, optionally dragging the selection with it.
    pub fn place_cursor(&mut self, byte: usize, motion: Motion) {
        self.cursor = self.char_floor(byte);
        self.goal_column = None;
        // A plain click is a plain movement: back to one cursor, and the end
        // of the current undo run.
        self.after_move(motion);
    }
    /// Sets the selection outright, as one cursor. For the mouse, which
    /// knows both ends at once.
    pub fn select_range(&mut self, anchor: usize, cursor: usize) {
        let len = self.rope.len_bytes();
        self.anchor = anchor.min(len);
        self.cursor = cursor.min(len);
        self.clamp_positions();
        self.after_move(Motion::Extend);
        self.extra.clear();
    }
    /// The selection as the system's text input machinery wants it: UTF-16
    /// units, as (location, length).
    ///
    /// Measured from the start of the caret's line, not of the document. An
    /// input method only ever looks at the text around the caret, and a
    /// document-wide UTF-16 offset would mean counting through the whole
    /// file, a hundred megabytes of it, on every keystroke.
    pub fn input_selection(&self) -> (usize, usize) {
        let range = self.selection().unwrap_or(self.cursor..self.cursor);
        let line_start = self.rope.line_to_byte(self.rope.byte_to_line(range.start));
        let units =
            |from: usize, to: usize| self.rope.byte_to_utf16(to) - self.rope.byte_to_utf16(from);
        (
            units(line_start, range.start),
            units(range.start, range.end),
        )
    }
    /// Selects a range given in the coordinates of [`Buffer::input_selection`],
    /// clamped to the caret's line. This is how the press-and-hold accent
    /// menu says "replace the `e` you just typed".
    pub fn select_input_range(&mut self, location: usize, length: usize) {
        let line = self.rope.byte_to_line(self.cursor);
        let line_start = self.rope.line_to_byte(line);
        let line_end = self.line_end(line);
        let base = self.rope.byte_to_utf16(line_start);
        let at = |units: usize| {
            self.rope
                .utf16_to_byte(base + units)
                .clamp(line_start, line_end)
        };
        let start = at(location);
        let end = at(location + length).max(start);
        self.select_range(start, end);
    }
    /// The run of like characters around `at`: a word, a run of punctuation,
    /// or a run of spaces, whichever `at` is in. This is what a double click
    /// selects. It never crosses a line end.
    pub fn word_range_at(&self, at: usize) -> std::ops::Range<usize> {
        let at = at.min(self.rope.len_bytes());
        // At the end of a line the character to the left is the one meant.
        let probe = match self.char_at(at) {
            Some(c) if c != '\n' && c != '\r' => Some(c),
            _ => self.char_before(at).filter(|c| *c != '\n' && *c != '\r'),
        };
        let Some(class) = probe.map(class_of) else {
            return at..at;
        };
        let same = |c: char| c != '\n' && c != '\r' && class_of(c) == class;

        let mut start = at;
        while let Some(c) = self.char_before(start).filter(|c| same(*c)) {
            start -= c.len_utf8();
        }
        let mut end = at;
        while let Some(c) = self.char_at(end).filter(|c| same(*c)) {
            end += c.len_utf8();
        }
        start..end
    }
    /// The whole line containing `at`, with its line ending, which is what a
    /// triple click selects: deleting it then takes the line away, not just
    /// its text.
    pub fn line_range_at(&self, at: usize) -> std::ops::Range<usize> {
        let line = self.rope.byte_to_line(at.min(self.rope.len_bytes()));
        self.rope.line_range(line)
    }

    // ---- editing ---------------------------------------------------------
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            rope: self.rope.clone(),
            cursor: self.cursor,
            anchor: self.anchor,
            extra: self.extra.clone(),
        }
    }
    fn restore(&mut self, snapshot: Snapshot) {
        self.folds.clear();
        self.rope = snapshot.rope;
        self.cursor = snapshot.cursor;
        self.anchor = snapshot.anchor;
        self.extra = snapshot.extra;
        self.extra_goals.clear();
    }
    /// Checkpoint for an edit that is not made at the cursors. Typing, the
    /// deletes, Return, Tab and the line commands edit at every cursor
    /// instead; what still comes through here is replace all and replace
    /// ranges, which edit the whole document, and the single-cursor paths,
    /// which have no others to drop.
    ///
    /// Such an edit shifts the text under the other cursors without moving
    /// them, so they are dropped here, after the snapshot has recorded them.
    /// Keeping them was a crash on the next keystroke, or an edit in the
    /// middle of somebody else's character.
    fn checkpoint(&mut self, kind: EditKind) {
        self.checkpoint_keeping_cursors(kind);
        self.extra.clear();
    }
    /// Captures a snapshot unless this edit should fold into the previous
    /// one. Must be called before mutating the rope.
    fn checkpoint_keeping_cursors(&mut self, kind: EditKind) {
        let now = Instant::now();
        let coalesce = matches!(
            self.last_edit,
            Some((prev, at)) if prev == kind && now.duration_since(at) < COALESCE_WINDOW
        );
        if !coalesce {
            self.push_undo(self.snapshot());
        }
        self.last_edit = Some((kind, now));
        self.redo_stack.clear();
        self.undo_rev += 1;
        self.dirty = true;
    }
    /// Pushes an undo step, dropping the oldest past [`UNDO_LIMIT`].
    fn push_undo(&mut self, snapshot: Snapshot) {
        self.undo_rev += 1;
        self.undo_stack.push_back(snapshot);
        if self.undo_stack.len() > UNDO_LIMIT {
            self.undo_stack.pop_front();
        }
    }
    pub fn insert(&mut self, text: &str) {
        let text = normalize_newlines(text);
        let mut chars = text.chars();
        let typed = matches!((chars.next(), chars.next()), (Some(c), None) if c != '\n');
        self.insert_as(&text, typed);
    }
    /// Inserts `text`, `typed` when it is one keystroke's worth: those
    /// coalesce into a run, which a new word breaks. Anything else, a paste,
    /// a line break, an input method's commit, is an undo step of its own.
    fn insert_as(&mut self, text: &str, typed: bool) {
        if self.is_locked() {
            return;
        }
        let start = self.selection().map_or(self.cursor, |r| r.start);
        let new_word = text
            .chars()
            .next()
            .is_some_and(|c| class_of(c) == CharClass::Word)
            && self
                .char_before(start)
                .is_none_or(|c| class_of(c) != CharClass::Word);
        if !typed || new_word {
            self.last_edit = None;
        }
        if !self.extra.is_empty() {
            self.checkpoint_keeping_cursors(EditKind::Insert);
            self.edit_at_all_cursors(text, Reach::Nothing);
        } else {
            self.checkpoint(EditKind::Insert);
            self.insert_at_cursor(text);
        }
        if !typed {
            self.last_edit = None;
        }
    }
    /// The single-cursor half of [`Buffer::insert_as`], after the checkpoint.
    fn insert_at_cursor(&mut self, text: &str) {
        // A selection being replaced is one edit from its start to its end,
        // not a delete followed by an insert.
        let selection = self.selection();
        let start = selection.as_ref().map_or(self.cursor, |r| r.start);
        let old_end = selection.as_ref().map_or(self.cursor, |r| r.end);
        let old_end_point = self.point_of(old_end);

        self.delete_selection_inner();
        self.rope.insert(self.cursor, text);
        self.cursor += text.len();
        self.anchor = self.cursor;
        self.goal_column = None;

        self.record_edit(start, old_end, old_end_point, self.cursor);
    }
    /// Deletes the selection if there is one, otherwise the character before
    /// the cursor.
    pub fn backspace(&mut self) {
        if self.is_locked() {
            return;
        }
        if !self.extra.is_empty() {
            self.checkpoint_keeping_cursors(EditKind::Delete);
            // One character back at each bare cursor; a selection consumes
            // itself instead.
            self.edit_at_all_cursors("", Reach::Back);
            return;
        }
        if let Some(range) = self.selection() {
            self.checkpoint(EditKind::Delete);
            self.delete_range_recorded(range);
            return;
        }
        if self.cursor == 0 {
            return;
        }
        self.checkpoint(EditKind::Delete);
        let prev = self.prev_boundary(self.cursor);
        let old_end_point = self.point_of(self.cursor);
        let old_end = self.cursor;
        self.rope.delete(prev..self.cursor);
        self.cursor = prev;
        self.anchor = prev;
        self.goal_column = None;
        self.record_edit(prev, old_end, old_end_point, prev);
    }
    /// Deletes the selection if there is one, otherwise the character at the
    /// cursor.
    pub fn delete_forward(&mut self) {
        self.delete_at_each_cursor(|b, at| b.next_boundary(at));
    }
    /// Deletes at every cursor: its selection, or from its caret to where
    /// `to` says, in either direction. One undo step for all of them.
    fn delete_at_each_cursor(&mut self, to: impl Fn(&Self, usize) -> usize) {
        if self.is_locked() {
            return;
        }
        self.edit_each_cursor(EditKind::Delete, |b, start, end| {
            let range = if end > start {
                start..end
            } else {
                let to = to(b, start);
                to.min(start)..to.max(start)
            };
            Some((range, String::new(), 0))
        });
    }
    /// Removes the selected range. Assumes a checkpoint has been taken.
    fn delete_selection_inner(&mut self) {
        if let Some(range) = self.selection() {
            self.rope.delete(range.clone());
            self.cursor = range.start;
            self.anchor = range.start;
        }
    }
    /// Deletes `range` at the one cursor, recording the edit. Used by the
    /// single-cursor backspaces, which all have the same shape.
    fn delete_range_recorded(&mut self, range: std::ops::Range<usize>) {
        let (start, old_end) = (range.start, range.end);
        let old_end_point = self.point_of(old_end);
        self.rope.delete(range);
        self.cursor = start;
        self.anchor = start;
        self.goal_column = None;
        self.record_edit(start, old_end, old_end_point, start);
    }
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }
    pub fn undo(&mut self) -> bool {
        self.step_history(true)
    }
    /// Undo or redo: the top of one stack becomes the text, and the text as
    /// it was goes on the other.
    fn step_history(&mut self, undo: bool) -> bool {
        if self.is_locked() {
            return false;
        }
        let taken = if undo {
            self.undo_stack.pop_back()
        } else {
            self.redo_stack.pop()
        };
        let Some(snapshot) = taken else {
            return false;
        };
        self.undo_rev += 1;
        let now = self.snapshot();
        if undo {
            self.redo_stack.push(now);
        } else {
            self.push_undo(now);
        }
        let before = self.rope.clone();
        self.restore(snapshot);
        // The whole rope was replaced; described as one edit over what
        // differs, the parser can still work incrementally.
        self.record_replacement(&before);
        // Break coalescing, so the next keystroke starts a fresh undo step
        // instead of folding into the one just reverted.
        self.last_edit = None;
        self.goal_column = None;
        self.dirty = !self.matches_saved();
        true
    }
    /// Whether the text is the one last read or written: back there by
    /// undo or redo, a document has nothing unsaved.
    fn matches_saved(&self) -> bool {
        self.saved
            .as_ref()
            .is_some_and(|saved| same_text(saved, &self.rope))
    }
    pub fn redo(&mut self) -> bool {
        self.step_history(false)
    }
    /// Steps on the undo stack.
    pub fn undo_len(&self) -> usize {
        self.undo_stack.len()
    }
    /// Steps on the redo stack.
    pub fn redo_len(&self) -> usize {
        self.redo_stack.len()
    }
    /// A count that moves whenever either stack changes.
    pub fn undo_rev(&self) -> u64 {
        self.undo_rev
    }
    /// Both stacks as journal steps: undo oldest first, redo with its top
    /// last. Rope clones, so this costs a pointer per step.
    pub fn undo_steps(&self) -> (Vec<Step>, Vec<Step>) {
        let step = |s: &Snapshot| Step {
            rope: s.rope.clone(),
            cursors: Cursors {
                cursor: s.cursor,
                anchor: s.anchor,
                extra: s.extra.clone(),
            },
        };
        (
            self.undo_stack.iter().map(step).collect(),
            self.redo_stack.iter().map(step).collect(),
        )
    }
    /// Takes `journal`, decoded against `base`, as this document's undo and
    /// redo stacks. Only for a document nothing has happened to: no
    /// unsaved changes, nothing to undo or redo, its text `base`'s. The
    /// text, the saved state and the caret stay as they are. Returns
    /// whether it took it.
    pub fn adopt_undo(&mut self, journal: Journal, base: &Rope) -> bool {
        if self.dirty
            || self.is_locked()
            || !self.undo_stack.is_empty()
            || !self.redo_stack.is_empty()
            || !same_text(&self.rope, base)
        {
            return false;
        }
        let snapshot = |step: Step| Snapshot {
            rope: step.rope,
            cursor: step.cursors.cursor,
            anchor: step.cursors.anchor,
            extra: step.cursors.extra,
        };
        let Journal { undo, redo } = journal;
        let skip = undo.len().saturating_sub(UNDO_LIMIT);
        self.undo_stack = undo.into_iter().skip(skip).map(snapshot).collect();
        self.redo_stack = redo.into_iter().map(snapshot).collect();
        self.undo_rev += 1;
        self.last_edit = None;
        true
    }

    // ---- multiple cursors ------------------------------------------------
    /// `at` clamped into the buffer and back onto a char boundary.
    fn char_floor(&self, at: usize) -> usize {
        let mut at = at.min(self.rope.len_bytes());
        while at > 0 && self.rope.byte_at(at).is_some_and(is_continuation) {
            at -= 1;
        }
        at
    }
    /// Clamps cursor and anchor into the buffer and onto char boundaries.
    fn clamp_positions(&mut self) {
        self.cursor = self.char_floor(self.cursor);
        self.anchor = self.char_floor(self.anchor);
        // The extra cursors too: they are dereferenced by the renderer on
        // the very next frame, and an offset past the end asserts there.
        let extra: Vec<_> = self
            .extra
            .iter()
            .map(|&(a, b)| (self.char_floor(a), self.char_floor(b)))
            .collect();
        self.extra = extra;
        self.goal_column = None;
        self.extra_goals.clear();
    }

    // ---- change tracking -------------------------------------------------
    /// tree-sitter's point for a byte offset: row, plus the byte column
    /// within that row.
    fn point_of(&self, byte: usize) -> (usize, usize) {
        let row = self.rope.byte_to_line(byte);
        (row, byte - self.rope.line_to_byte(row))
    }
    /// Records a replacement of `start..old_end` by `new_len` bytes.
    ///
    /// Must be called with `old_end_point` captured before the rope changed
    /// and `new_end` measured after, which is why each edit site calls this
    /// rather than deriving edits afterwards.
    fn record_edit(
        &mut self,
        start: usize,
        old_end: usize,
        old_end_point: (usize, usize),
        new_end: usize,
    ) {
        let start_point = self.point_of(start);
        let new_end_point = self.point_of(new_end);
        if !self.folds.is_empty() {
            // Folds below the edit move with it; one the edit reaches into
            // opens, since what it hid has changed.
            let (first, old_last, new_last) = (start_point.0, old_end_point.0, new_end_point.0);
            let delta = new_last as isize - old_last as isize;
            self.folds.retain_mut(|(a, b)| {
                if *b < first {
                    true
                } else if *a > old_last {
                    *a = (*a as isize + delta) as usize;
                    *b = (*b as isize + delta) as usize;
                    true
                } else {
                    false
                }
            });
        }
        if let SyntaxSync::Edits(edits) = &mut self.syntax_sync {
            edits.push(Edit {
                start_byte: start,
                old_end_byte: old_end,
                new_end_byte: new_end,
                start_point,
                old_end_point,
                new_end_point,
            });
        }
    }
    /// Records the change from `before` to the current text as one edit:
    /// from where they first differ to where they last do. Queued edits
    /// stay valid, since this one follows them.
    fn record_replacement(&mut self, before: &Rope) {
        let (old_len, new_len) = (before.len_bytes(), self.rope.len_bytes());
        let shorter = old_len.min(new_len);
        let mut prefix = common_prefix(before, &self.rope, shorter);
        let mut suffix = common_suffix(before, &self.rope, shorter - prefix);
        // Whole characters on both sides.
        while prefix > 0 && self.rope.byte_at(prefix).is_some_and(is_continuation) {
            prefix -= 1;
        }
        while suffix > 0
            && (self
                .rope
                .byte_at(new_len - suffix)
                .is_some_and(is_continuation)
                || before
                    .byte_at(old_len - suffix)
                    .is_some_and(is_continuation))
        {
            suffix -= 1;
        }
        let old_end = old_len - suffix;
        let new_end = new_len - suffix;
        if prefix == old_end && prefix == new_end {
            return;
        }
        let old_row = before.byte_to_line(old_end);
        let old_end_point = (old_row, old_end - before.line_to_byte(old_row));
        self.record_edit(prefix, old_end, old_end_point, new_end);
    }
    /// Turns the text into `text` through `changes`, a line diff from the
    /// text to it, an edit per change, top to bottom. Nothing is touched,
    /// and it returns false, unless the lines between the changes are the
    /// same in both texts: a diff of some other pair is never replayed.
    fn make_changes(&mut self, text: &str, changes: &[crate::ide::diff::Change]) -> bool {
        // Where line `line` of `text` starts, for lines asked in order:
        // `len_lines` is the end, as for a rope.
        let mut scan = (0, 0);
        let mut start_of = |line: usize| -> Option<usize> {
            let (mut at_line, mut at) = scan;
            if line < at_line {
                return None;
            }
            while at_line < line {
                let next = text.as_bytes()[at..].iter().position(|&b| b == b'\n');
                at = match next {
                    Some(i) => at + i + 1,
                    None if at_line + 1 == line => text.len(),
                    None => return None,
                };
                at_line += 1;
            }
            scan = (at_line, at);
            Some(at)
        };
        let rope = &self.rope;
        let old_line = |line: usize| (line <= rope.len_lines()).then(|| rope.line_to_byte(line));
        // Each change as (old start, old end, new start, new end) bytes.
        let mut plan = Vec::with_capacity(changes.len());
        let (mut old_at, mut new_at) = (0, 0);
        for change in changes {
            let (Some(old_start), Some(old_end)) =
                (old_line(change.old_start), old_line(change.old_end))
            else {
                return false;
            };
            let (Some(new_start), Some(new_end)) =
                (start_of(change.new_start), start_of(change.new_end))
            else {
                return false;
            };
            if old_start < old_at
                || old_end < old_start
                || !rope_holds(rope, old_at..old_start, &text[new_at..new_start])
            {
                return false;
            }
            plan.push((old_start, old_end, new_start, new_end));
            (old_at, new_at) = (old_end, new_end);
        }
        if !rope_holds(rope, old_at..rope.len_bytes(), &text[new_at..]) {
            return false;
        }
        // Each change where the ones above it left it: the text above is
        // the new one, so it starts where it starts in `text`.
        for (old_start, old_end, new_start, new_end) in plan {
            let old_end = new_start + (old_end - old_start);
            let old_end_point = self.point_of(old_end);
            self.rope.delete(new_start..old_end);
            self.rope.insert(new_start, &text[new_start..new_end]);
            self.record_edit(new_start, old_end, old_end_point, new_end);
        }
        true
    }
    /// After the whole rope was replaced: queued edits no longer lead from
    /// the old text to the new, so they go and the parser starts over.
    /// Folds cannot follow such a change either, so they open.
    fn invalidate_edits(&mut self) {
        self.syntax_sync = SyntaxSync::Invalidated;
        self.folds.clear();
        self.last_edit = None;
    }
    /// Whether the text changed since the last [`Buffer::drain_edits`].
    pub fn has_pending_edits(&self) -> bool {
        !matches!(&self.syntax_sync, SyntaxSync::Edits(edits) if edits.is_empty())
    }
    /// Hands over the edits since the last drain.
    ///
    /// Returns `None` when the text changed in a way edits cannot describe
    /// (undo, redo, a reload), meaning the caller must re-parse in full.
    pub fn drain_edits(&mut self) -> Option<Vec<Edit>> {
        match std::mem::replace(&mut self.syntax_sync, SyntaxSync::Edits(Vec::new())) {
            SyntaxSync::Edits(edits) => Some(edits),
            SyntaxSync::Invalidated => None,
        }
    }

    // ---- words -----------------------------------------------------------
    /// The character immediately before `at`, if any.
    fn char_before(&self, at: usize) -> Option<char> {
        if at == 0 {
            return None;
        }
        let start = self.prev_boundary(at);
        self.rope.slice_to_string(start..at).chars().next()
    }
    /// The character starting at `at`, if any.
    fn char_at(&self, at: usize) -> Option<char> {
        if at >= self.rope.len_bytes() {
            return None;
        }
        let end = self.next_boundary(at);
        self.rope.slice_to_string(at..end).chars().next()
    }
    /// Start of the word before `at`.
    ///
    /// Follows the macOS convention: skip any whitespace first, then consume
    /// one run of like characters. So from `"foo bar|"` you land before
    /// `bar`, and from `"foo bar |"` you also land before `bar` rather than
    /// stopping on the space.
    pub fn prev_word_boundary(&self, at: usize) -> usize {
        let mut i = at;
        while i > 0 {
            match self.char_before(i) {
                Some(c) if c.is_whitespace() && c != '\n' => i = self.prev_boundary(i),
                _ => break,
            }
        }
        let Some(first) = self.char_before(i) else {
            return i;
        };
        // A newline is its own boundary; stepping over it would merge lines
        // in a way nobody expects from a word motion.
        if first == '\n' {
            return self.prev_boundary(i);
        }
        let class = class_of(first);
        while i > 0 {
            match self.char_before(i) {
                Some(c) if c != '\n' && class_of(c) == class => i = self.prev_boundary(i),
                _ => break,
            }
        }
        i
    }
    /// End of the word after `at`.
    pub fn next_word_boundary(&self, at: usize) -> usize {
        let len = self.rope.len_bytes();
        let mut i = at;
        while i < len {
            match self.char_at(i) {
                Some(c) if c.is_whitespace() && c != '\n' => i = self.next_boundary(i),
                _ => break,
            }
        }
        let Some(first) = self.char_at(i) else {
            return i;
        };
        if first == '\n' {
            return self.next_boundary(i);
        }
        let class = class_of(first);
        while i < len {
            match self.char_at(i) {
                Some(c) if c != '\n' && class_of(c) == class => i = self.next_boundary(i),
                _ => break,
            }
        }
        i
    }
    pub fn move_word_left(&mut self, motion: Motion) {
        self.move_all(motion, |b, (_, head), _| (b.prev_word_boundary(head), None));
    }
    pub fn move_word_right(&mut self, motion: Motion) {
        self.move_all(motion, |b, (_, head), _| (b.next_word_boundary(head), None));
    }
    /// Option-Backspace: delete the word before the cursor.
    pub fn delete_word_backward(&mut self) {
        self.delete_at_each_cursor(|b, at| b.prev_word_boundary(at));
    }
    /// Option-Delete: delete the word after the cursor.
    pub fn delete_word_forward(&mut self) {
        self.delete_at_each_cursor(|b, at| b.next_word_boundary(at));
    }
    /// Cmd-Backspace: delete from the cursor back to the start of the line.
    pub fn delete_to_line_start(&mut self) {
        self.delete_at_each_cursor(|b, at| b.rope.line_to_byte(b.rope.byte_to_line(at)));
    }
    /// Cmd-Delete: delete from the cursor to the end of the line.
    pub fn delete_to_line_end(&mut self) {
        self.delete_at_each_cursor(|b, at| b.line_end(b.rope.byte_to_line(at)));
    }

    // ---- movement --------------------------------------------------------
    /// Byte offset of `column` characters into `line`, clamped to the line's
    /// end so a short line cannot push the cursor onto the next one.
    fn byte_at(&self, line: usize, column: usize) -> usize {
        let start = self.rope.line_to_byte(line);
        let end = self.line_end(line);
        self.rope
            .char_to_byte(self.rope.byte_to_char(start).saturating_add(column))
            .min(end)
    }
    /// Byte offset of the end of `line`, excluding its newline.
    fn line_end(&self, line: usize) -> usize {
        wrap::line_end(&self.rope, line)
    }
    /// Previous user-perceived character boundary, preserving native grapheme rules.
    fn prev_boundary(&self, at: usize) -> usize {
        if at == 0 {
            return 0;
        }
        // Raw CRLF inserted through the buffer API stays one editing unit.
        if at >= 2
            && self.rope.byte_at(at - 2) == Some(b'\r')
            && self.rope.byte_at(at - 1) == Some(b'\n')
        {
            return at - 2;
        }
        if self.rope.byte_at(at - 1).is_some_and(|b| b.is_ascii())
            && (at == 1 || self.rope.byte_at(at - 2).is_some_and(|b| b.is_ascii()))
        {
            return at - 1;
        }
        let units = self.rope.byte_to_utf16(at);
        let range = super::grapheme::range(&self.rope, units - 1);
        self.rope.utf16_to_byte(range.start)
    }
    fn next_boundary(&self, at: usize) -> usize {
        let len = self.rope.len_bytes();
        if at >= len {
            return len;
        }
        if self.rope.byte_at(at) == Some(b'\r') && self.rope.byte_at(at + 1) == Some(b'\n') {
            return at + 2;
        }
        if self.rope.byte_at(at).is_some_and(|b| b.is_ascii())
            && self.rope.byte_at(at + 1).is_none_or(|b| b.is_ascii())
        {
            return at + 1;
        }
        let range = super::grapheme::range(&self.rope, self.rope.byte_to_utf16(at));
        self.rope.utf16_to_byte(range.end)
    }
}

impl Default for Buffer {
    fn default() -> Self {
        Buffer::new()
    }
}

#[cfg(test)]
mod tests {
    use super::Motion::{Extend, Move};
    use super::*;

    #[test]
    fn motion_and_deletion_match_native_graphemes_at_every_scalar_boundary() {
        use objc2_foundation::NSString;
        let text = format!("{}\u{600}a\r\ne\u{301}🇪🇸👩‍💻क्‍ष\r\n", "é漢 ".repeat(300));
        let mut b = Buffer::from_text(&text);
        let native = NSString::from_str(&text);
        for byte in text.char_indices().map(|(i, _)| i).chain([text.len()]) {
            let utf16 = text[..byte].encode_utf16().count();
            if byte > 0 {
                let range = native.rangeOfComposedCharacterSequenceAtIndex(utf16 - 1);
                let expected = if text[..byte].ends_with("\r\n") {
                    byte - 2
                } else {
                    b.rope.utf16_to_byte(range.location)
                };
                assert_eq!(b.prev_boundary(byte), expected, "prev at {byte}");
            }
            if byte < text.len() {
                let range = native.rangeOfComposedCharacterSequenceAtIndex(utf16);
                let expected = if text[byte..].starts_with("\r\n") {
                    byte + 2
                } else {
                    b.rope.utf16_to_byte(range.location + range.length)
                };
                assert_eq!(b.next_boundary(byte), expected, "next at {byte}");
            }
        }
        b.place_cursor(text.len(), Move);
        b.backspace();
        assert_eq!(b.rope.to_string(), text.trim_end_matches("\r\n"));
        b.undo();
        assert_eq!(b.rope.to_string(), text);
        b.move_left(Move);
        assert_eq!(b.cursor(), text.len() - 2);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), text.trim_end_matches("\r\n"));
    }

    #[test]
    fn long_line_positions_cross_rope_chunks_without_copying_the_line() {
        let text = format!("{}é\t界", "a".repeat(100_000));
        let mut buffer = Buffer::from_text(&text);
        let accent = 100_000;
        assert_eq!(buffer.position_of(accent + "é".len()), (0, 100_001));
        assert_eq!(buffer.offset_at(0, 100_001), accent + "é".len());
        buffer.place_cursor(accent + "é".len(), Move);
        assert_eq!(buffer.input_selection(), (100_001, 0));
        buffer.scroll_columns_by(100_000, 1);
        assert_eq!(buffer.scroll_column, 100_000);
    }

    #[test]
    fn media_files_open_as_read_only_previews() {
        let root = std::env::temp_dir().join(format!("caio-preview-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        for name in ["picture.PNG", "scan.jpeg", "drawing.svgz", "invoice.pdf"] {
            let path = root.join(name);
            std::fs::write(&path, b"preview bytes").unwrap();
            let mut buffer = Buffer::open(&path).unwrap();
            assert!(buffer.is_preview_file(), "{name}");
            assert!(!buffer.is_dirty());
            buffer.insert("cannot edit");
            assert_eq!(buffer.rope.len_bytes(), 0);
            assert!(!buffer.is_dirty());
            assert!(buffer.save(None).is_err());
        }
        // SVG is XML: text to edit, not a picture to look at.
        let svg = root.join("icon.svg");
        std::fs::write(&svg, "<svg/>").unwrap();
        assert!(!Buffer::open(&svg).unwrap().is_preview_file());
        let binary = root.join("unknown.bin");
        std::fs::write(&binary, [0, 0xff]).unwrap();
        assert!(Buffer::open(&binary).unwrap().is_preview_file());
        let text = root.join("notes.txt");
        std::fs::write(&text, b"editable").unwrap();
        assert!(!Buffer::open(&text).unwrap().is_preview_file());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn typing_advances_the_cursor() {
        let mut b = Buffer::new();
        b.insert("hello");
        assert_eq!(b.cursor(), 5);
        assert_eq!(b.rope.to_string(), "hello");
        assert_eq!(b.cursor_position(), (0, 5));
    }

    #[test]
    fn backspace_removes_whole_characters() {
        let mut b = Buffer::new();
        b.insert("café");
        assert_eq!(b.rope.len_bytes(), 5, "é is two bytes");
        b.backspace();
        assert_eq!(b.rope.to_string(), "caf", "backspace split a character");
        assert_eq!(b.cursor(), 3);
    }

    #[test]
    fn movement_and_delete_use_composed_characters() {
        for cluster in ["e\u{301}", "👍🏽", "👩‍👩‍👧‍👦", "🇪🇸"] {
            let mut b = Buffer::from_text(&format!("a{cluster}b"));
            b.move_right(Move);
            b.move_right(Move);
            assert_eq!(b.cursor(), 1 + cluster.len(), "{cluster}");
            b.backspace();
            assert_eq!(b.rope.to_string(), "ab", "{cluster}");
            assert_eq!(b.cursor(), 1);
        }
    }

    #[test]
    fn horizontal_movement_steps_by_character_not_byte() {
        let mut b = Buffer::from_text("a🌍b");
        b.move_right(Move);
        assert_eq!(b.cursor(), 1);
        b.move_right(Move);
        assert_eq!(
            b.cursor(),
            5,
            "should step over all four bytes of the emoji"
        );
        b.move_left(Move);
        assert_eq!(b.cursor(), 1);
    }

    #[test]
    fn vertical_movement_remembers_the_goal_column() {
        let mut b = Buffer::from_text("long line here\nshort\nlong line again");
        for _ in 0..12 {
            b.move_right(Move);
        }
        assert_eq!(b.cursor_position(), (0, 12));
        b.move_down(Move);
        assert_eq!(
            b.cursor_position(),
            (1, 5),
            "should clamp to the short line"
        );
        b.move_down(Move);
        assert_eq!(b.cursor_position(), (2, 12), "goal column was lost");
    }

    /// Regression: walking boundaries by slicing a fixed 4-byte window panics
    /// whenever the window edge lands inside a character. Forward movement
    /// broke on "a🌍b" and backward movement on "é€".
    #[test]
    fn boundary_walking_survives_adjacent_multibyte_characters() {
        let mut b = Buffer::from_text("a🌍b");
        b.move_right(Move);
        b.move_right(Move);
        b.move_right(Move);
        assert_eq!(b.cursor(), 6);

        let mut b = Buffer::from_text("é€");
        b.move_right(Move);
        b.move_right(Move);
        assert_eq!(b.cursor(), 5);
        b.move_left(Move);
        assert_eq!(b.cursor(), 2, "backward walk landed mid-character");
    }

    #[test]
    fn cursor_cannot_leave_the_buffer() {
        let mut b = Buffer::from_text("ab");
        b.move_left(Move);
        assert_eq!(b.cursor(), 0);
        b.backspace();
        assert_eq!(b.rope.to_string(), "ab");
        for _ in 0..10 {
            b.move_right(Move);
        }
        assert_eq!(b.cursor(), 2);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), "ab");
    }

    // ---- selection -------------------------------------------------------

    #[test]
    fn plain_movement_has_no_selection() {
        let mut b = Buffer::from_text("hello");
        b.move_right(Move);
        b.move_right(Move);
        assert_eq!(b.selection(), None);
        assert_eq!(b.selected_text(), None);
    }

    #[test]
    fn shift_movement_extends_from_the_anchor() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        assert_eq!(b.selection(), Some(0..5));
        assert_eq!(b.selected_text().as_deref(), Some("hello"));
    }

    #[test]
    fn extending_back_to_the_anchor_empties_the_selection() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        // Walking back to (and past, since it clamps at 0) the anchor leaves
        // nothing selected rather than a reversed range.
        for _ in 0..8 {
            b.move_left(Extend);
        }
        assert_eq!(b.cursor(), 0);
        assert_eq!(b.selection(), None);
    }

    #[test]
    fn extending_past_the_anchor_flips_the_range() {
        //            h0 e1 l2 l3 o4 _5 w6 o7 r8 l9 d10
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Move);
        }
        assert_eq!(
            b.selection(),
            None,
            "plain movement leaves the anchor with the cursor"
        );

        for _ in 0..3 {
            b.move_right(Extend);
        }
        assert_eq!(b.selected_text().as_deref(), Some(" wo"));

        // Cross back over the anchor: the range should invert, not collapse.
        for _ in 0..6 {
            b.move_left(Extend);
        }
        assert_eq!(b.selection(), Some(2..5));
        assert_eq!(b.selected_text().as_deref(), Some("llo"));
    }

    #[test]
    fn select_all_covers_the_buffer() {
        let mut b = Buffer::from_text("one\ntwo\nthree");
        b.select_all();
        assert_eq!(b.selection(), Some(0..13));
        assert_eq!(b.selected_text().as_deref(), Some("one\ntwo\nthree"));
    }

    #[test]
    fn typing_replaces_the_selection() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        b.insert("goodbye");
        assert_eq!(b.rope.to_string(), "goodbye world");
        assert_eq!(
            b.selection(),
            None,
            "selection should collapse after typing"
        );
    }

    #[test]
    fn backspace_deletes_the_selection_not_one_character() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        b.backspace();
        assert_eq!(b.rope.to_string(), " world");
        assert_eq!(b.cursor(), 0);
    }

    #[test]
    fn plain_arrow_collapses_a_selection_to_its_edge() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        b.move_left(Move);
        assert_eq!(b.cursor(), 0, "left should collapse to the selection start");

        b.select_all();
        b.move_right(Move);
        assert_eq!(b.cursor(), 11, "right should collapse to the selection end");
    }

    // ---- word motions ----------------------------------------------------

    #[test]
    fn option_backspace_deletes_a_word() {
        let mut b = Buffer::from_text("let counts = HashMap::new");
        b.move_buffer_end(Move);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "let counts = HashMap::");
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "let counts = HashMap");
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "let counts = ");
    }

    #[test]
    fn option_backspace_skips_trailing_whitespace() {
        let mut b = Buffer::from_text("foo bar   ");
        b.move_buffer_end(Move);
        b.delete_word_backward();
        assert_eq!(
            b.rope.to_string(),
            "foo ",
            "should eat the spaces and bar together"
        );
    }

    #[test]
    fn word_motions_treat_identifiers_as_one_word() {
        let b = Buffer::from_text("foo_bar2 baz");
        // From the end of the identifier, back one word reaches its start.
        assert_eq!(b.prev_word_boundary(8), 0);
        assert_eq!(b.next_word_boundary(0), 8);
    }

    #[test]
    fn word_motions_stop_at_line_ends() {
        let mut b = Buffer::from_text("first line\nsecond");
        b.move_buffer_end(Move);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "first line\n");
        // The next one consumes the newline itself rather than jumping lines.
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "first line");
    }

    #[test]
    fn cmd_backspace_clears_to_the_line_start() {
        let mut b = Buffer::from_text("keep\n    indented code here");
        b.move_buffer_end(Move);
        b.delete_to_line_start();
        assert_eq!(b.rope.to_string(), "keep\n");
    }

    #[test]
    fn cmd_delete_clears_to_the_line_end() {
        let mut b = Buffer::from_text("abcdef\nnext");
        for _ in 0..3 {
            b.move_right(Move);
        }
        b.delete_to_line_end();
        assert_eq!(
            b.rope.to_string(),
            "abc\nnext",
            "should not eat the newline"
        );
    }

    #[test]
    fn word_deletions_remove_a_selection_when_there_is_one() {
        let mut b = Buffer::from_text("hello world");
        for _ in 0..5 {
            b.move_right(Extend);
        }
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), " world");
    }

    #[test]
    fn word_deletions_at_the_edges_do_nothing() {
        let mut b = Buffer::from_text("word");
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "word");
        b.move_buffer_end(Move);
        b.delete_word_forward();
        assert_eq!(b.rope.to_string(), "word");
    }

    #[test]
    fn word_motion_handles_multibyte() {
        let mut b = Buffer::from_text("café naïve");
        b.move_buffer_end(Move);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "café ");
    }

    // ---- multiple cursors ------------------------------------------------

    #[test]
    fn a_fresh_buffer_has_one_cursor() {
        let b = Buffer::from_text("x");
        assert_eq!(b.cursor_count(), 1);
    }

    #[test]
    fn typing_inserts_at_every_cursor() {
        let mut b = Buffer::from_text("aa\nbb\ncc\n");
        b.add_cursor(3, 3);
        b.add_cursor(6, 6);
        assert_eq!(b.cursor_count(), 3);
        b.insert("X");
        assert_eq!(b.rope.to_string(), "Xaa\nXbb\nXcc\n");
    }

    #[test]
    fn cursors_stay_correct_as_earlier_edits_shift_later_ones() {
        let mut b = Buffer::from_text("a\na\na\n");
        b.add_cursor(2, 2);
        b.add_cursor(4, 4);
        b.insert("long");
        assert_eq!(b.rope.to_string(), "longa\nlonga\nlonga\n");
        // And each cursor must have landed after its own insertion.
        b.insert("!");
        assert_eq!(b.rope.to_string(), "long!a\nlong!a\nlong!a\n");
    }

    #[test]
    fn backspace_applies_at_every_cursor() {
        let mut b = Buffer::from_text("xa\nxb\nxc\n");
        b.place_cursor(1, Move);
        b.add_cursor(4, 4);
        b.add_cursor(7, 7);
        b.backspace();
        assert_eq!(b.rope.to_string(), "a\nb\nc\n");
    }

    #[test]
    fn overlapping_cursors_are_merged_not_applied_twice() {
        let mut b = Buffer::from_text("abcdef");
        // Two selections that overlap.
        b.anchor = 0;
        b.cursor = 4;
        b.add_cursor(2, 6);
        b.insert("X");
        assert_eq!(
            b.rope.to_string(),
            "X",
            "overlapping selections must collapse into one edit"
        );
    }

    #[test]
    fn a_duplicate_cursor_is_ignored() {
        let mut b = Buffer::from_text("abc");
        b.add_cursor(1, 1);
        b.add_cursor(1, 1);
        assert_eq!(b.cursor_count(), 2);
    }

    #[test]
    fn plain_movement_keeps_every_cursor() {
        let mut b = Buffer::from_text("aa\nbb\n");
        b.add_cursor(3, 3);
        assert_eq!(b.cursor_count(), 2);
        b.move_right(Move);
        assert_eq!(b.caret_positions(), vec![1, 4]);
    }

    #[test]
    fn escape_collapses_cursors() {
        let mut b = Buffer::from_text("aa\nbb\n");
        b.add_cursor(3, 3);
        assert!(b.collapse_cursors());
        assert_eq!(b.cursor_count(), 1);
        assert!(!b.collapse_cursors(), "nothing left to collapse");
    }

    #[test]
    fn select_next_occurrence_selects_the_word_first() {
        let mut b = Buffer::from_text("total + total");
        b.place_cursor(2, Move);
        assert!(b.select_next_occurrence());
        assert_eq!(b.selected_text().as_deref(), Some("total"));
        assert_eq!(b.cursor_count(), 1, "the first press only selects");
    }

    #[test]
    fn select_next_occurrence_then_adds_cursors() {
        let mut b = Buffer::from_text("total + total + total");
        b.place_cursor(2, Move);
        b.select_next_occurrence(); // selects the first "total"
        assert!(b.select_next_occurrence());
        assert_eq!(b.cursor_count(), 2);
        assert!(b.select_next_occurrence());
        assert_eq!(b.cursor_count(), 3);
        // A fourth press has nowhere left to go.
        assert!(!b.select_next_occurrence());

        b.insert("sum");
        assert_eq!(b.rope.to_string(), "sum + sum + sum");
    }

    // Each of these was a way to leave an extra cursor pointing at text that
    // had moved or gone. The renderer dereferences every cursor on the next
    // frame and the next keystroke edits at it, so each was an abort.

    #[test]
    fn undo_brings_back_the_cursors_that_made_the_edit() {
        let mut b = Buffer::from_text("a\nb");
        b.place_cursor(1, Move);
        b.add_cursor(3, 3);
        b.insert("XXXX");
        assert_eq!(b.rope.to_string(), "aXXXX\nbXXXX");

        b.undo();
        assert_eq!(b.rope.to_string(), "a\nb");
        assert_eq!(b.caret_positions(), vec![1, 3]);
        b.insert("y");
        assert_eq!(b.rope.to_string(), "ay\nby");

        b.undo();
        b.redo();
        assert_eq!(b.rope.to_string(), "ay\nby");
        assert!(b.caret_positions().iter().all(|&c| c <= b.rope.len_bytes()));
    }

    #[test]
    fn backspace_measures_the_character_at_each_cursor() {
        // One byte before the first cursor, two before the second.
        let mut b = Buffer::from_text("a \u{e9}");
        b.place_cursor(1, Move);
        b.add_cursor(4, 4);
        b.backspace();
        assert_eq!(b.rope.to_string(), " ");

        // A primary at offset 0 has nothing to delete. The others still do.
        let mut b = Buffer::from_text("ab");
        b.place_cursor(0, Move);
        b.add_cursor(2, 2);
        b.backspace();
        assert_eq!(b.rope.to_string(), "a");
    }

    #[test]
    fn backspace_deletes_selections_and_characters_together() {
        let mut b = Buffer::from_text("one two");
        b.place_cursor(0, Move);
        b.place_cursor(3, Extend);
        b.add_cursor(7, 7);
        b.backspace();
        assert_eq!(b.rope.to_string(), " tw");
    }

    #[test]
    fn a_document_wide_edit_drops_the_other_cursors() {
        type Op = fn(&mut Buffer);
        let ops: [(&str, Op); 2] = [
            ("replace_all", |b| {
                b.replace_all("ab", "a");
            }),
            ("replace_ranges", |b| {
                b.replace_ranges(&[(0..2, "a".into()), (6..8, "a".into())]);
            }),
        ];
        for (name, op) in ops {
            let mut b = Buffer::from_text("ab cd\nab cd");
            b.place_cursor(2, Move);
            b.add_cursor(11, 11);
            op(&mut b);
            assert_eq!(b.cursor_count(), 1, "{name} left a cursor behind");
            // The keystroke that used to abort.
            b.insert("z");
            b.undo();
            b.undo();
            assert_eq!(b.rope.to_string(), "ab cd\nab cd", "{name}");
            assert_eq!(b.cursor_count(), 2, "{name}: undo restores both cursors");
        }
    }

    #[test]
    fn line_commands_keep_every_cursor() {
        type Op = fn(&mut Buffer);
        let ops: [(&str, Op); 6] = [
            ("indent", |b| b.indent()),
            ("outdent", |b| b.outdent()),
            ("toggle_comment", |b| b.toggle_comment("//")),
            ("duplicate_lines", |b| b.duplicate_lines()),
            ("move_lines down", |b| b.move_lines(true)),
            ("move_lines up", |b| b.move_lines(false)),
        ];
        for (name, op) in ops {
            let text = "x\n    ab cd\ny\n    ab cd\nz";
            let mut b = Buffer::from_text(text);
            b.place_cursor(8, Move);
            b.add_cursor(20, 20);
            op(&mut b);
            assert_eq!(b.cursor_count(), 2, "{name} dropped a cursor");
            // Each caret is still in its `ab cd`, after the `ab`.
            let at: Vec<String> = b
                .caret_positions()
                .iter()
                .map(|&c| b.rope.slice_to_string(c - 2..c))
                .collect();
            assert_eq!(at, ["ab", "ab"], "{name}");
            b.insert("Q");
            assert_eq!(b.rope.to_string().matches("abQ").count(), 2, "{name}");
            b.undo();
            b.undo();
            assert_eq!(b.rope.to_string(), text, "{name}: one undo step");
            assert_eq!(b.caret_positions(), vec![8, 20], "{name}");
        }
    }

    #[test]
    fn a_pair_opens_and_closes_at_every_cursor() {
        let mut b = Buffer::from_text("\n");
        b.place_cursor(0, Move);
        b.add_cursor(1, 1);
        b.insert_char_paired('(');
        b.insert("x");
        assert_eq!(b.rope.to_string(), "(x)\n(x)");

        // Typing the closer steps over it everywhere, keeping both cursors.
        b.insert_char_paired(')');
        assert_eq!(b.rope.to_string(), "(x)\n(x)");
        assert_eq!(b.caret_positions(), vec![3, 7]);

        // And backspace inside empty pairs removes both halves everywhere.
        let mut b = Buffer::from_text("\n");
        b.place_cursor(0, Move);
        b.add_cursor(1, 1);
        b.insert_char_paired('[');
        b.backspace_paired();
        assert_eq!(b.rope.to_string(), "\n");
        b.backspace_paired();
        b.insert("q");
    }

    #[test]
    fn touching_selections_stay_separate() {
        let mut b = Buffer::from_text("abab");
        b.place_cursor(0, Move);
        b.place_cursor(2, Extend);
        assert!(b.select_next_occurrence());
        assert_eq!(b.selections(), vec![(0, 2), (2, 4)]);
        b.insert("x");
        assert_eq!(b.rope.to_string(), "xx");
    }

    #[test]
    fn select_next_occurrence_reaches_everything_after_wrapping() {
        let mut b = Buffer::from_text("x x x");
        b.place_cursor(4, Move);
        b.place_cursor(5, Extend);
        assert!(b.select_next_occurrence(), "wraps to the first");
        assert!(b.select_next_occurrence(), "then takes the middle one");
        assert_eq!(b.selections(), vec![(0, 1), (2, 3), (4, 5)]);
        assert!(!b.select_next_occurrence(), "and then there are none left");
    }

    #[test]
    fn select_next_occurrence_at_the_end_of_a_word_takes_the_word() {
        for text in ["foo\nfoo", "foo(bar)", "foo"] {
            let mut b = Buffer::from_text(text);
            b.place_cursor(3, Move);
            assert!(b.select_next_occurrence());
            assert_eq!(b.selected_text().as_deref(), Some("foo"), "{text:?}");
        }
    }

    #[test]
    fn collapsing_selections_keeps_cursors_and_clicking_returns_to_one() {
        let mut b = Buffer::from_text("foo foo");
        b.place_cursor(0, Move);
        b.place_cursor(3, Extend);
        b.select_next_occurrence();
        b.move_left(Move);
        assert_eq!(b.caret_positions(), vec![0, 4], "each to its own start");

        let mut b = Buffer::from_text("abc abc");
        b.add_cursor(4, 4);
        b.place_cursor(2, Move);
        assert_eq!(b.cursor_count(), 1);
    }

    #[test]
    fn multi_cursor_edits_are_recorded_and_keep_folds() {
        let mut b = Buffer::from_text("fn a() {\n    1\n}\nb\nb\n");
        assert!(b.fold(0));
        b.drain_edits();
        let first_b = "fn a() {\n    1\n}\n".len();
        b.place_cursor(first_b, Move);
        b.add_cursor(first_b + 2, first_b + 2);
        b.insert("x");
        let edits = b.drain_edits().expect("one edit per cursor, replayable");
        assert_eq!(edits.len(), 2);
        assert_eq!(b.rope.to_string(), "fn a() {\n    1\n}\nxb\nxb\n");
        assert_eq!(b.folds, [(1, 1)], "an edit below a fold leaves it alone");
        assert_eq!(b.cursor(), first_b + 1, "the primary cursor stays primary");
        assert_eq!(b.cursor_count(), 2);
    }

    #[test]
    fn multi_cursor_edits_undo_as_one_step() {
        let mut b = Buffer::from_text("a\na\na\n");
        b.add_cursor(2, 2);
        b.add_cursor(4, 4);
        b.insert("X");
        assert_eq!(b.rope.to_string(), "Xa\nXa\nXa\n");
        b.undo();
        assert_eq!(b.rope.to_string(), "a\na\na\n");
    }

    /// A buffer with the primary caret at the first offset and one more
    /// caret at each of the rest.
    fn with_carets(text: &str, at: &[usize]) -> Buffer {
        let mut b = Buffer::from_text(text);
        b.place_cursor(at[0], Move);
        for &caret in &at[1..] {
            b.add_cursor(caret, caret);
        }
        b
    }

    #[test]
    fn delete_forward_applies_at_every_cursor() {
        let mut b = with_carets("xa\nxb\nxc\n", &[0, 3, 6]);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), "a\nb\nc\n");
        assert_eq!(b.caret_positions(), vec![0, 2, 4]);
        assert_eq!(b.cursor_count(), 3);

        // A selection consumes itself; a caret at the end has nothing to
        // take and stays where it is.
        let mut b = with_carets("one two", &[7]);
        b.add_cursor(0, 3);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), " two");
        assert_eq!(b.caret_positions(), vec![0, 4]);
    }

    #[test]
    fn word_deletes_apply_at_every_cursor() {
        let mut b = with_carets("foo bar\nbaz qux\n", &[7, 15]);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "foo \nbaz \n");
        assert_eq!(b.caret_positions(), vec![4, 9]);

        let mut b = with_carets("ab cd\nef gh", &[0, 6]);
        b.delete_word_forward();
        assert_eq!(b.rope.to_string(), " cd\n gh");
        assert_eq!(b.caret_positions(), vec![0, 4]);
    }

    #[test]
    fn word_deletes_at_line_edges_apply_at_every_cursor() {
        // Backward from a line start joins it to the line above; at the
        // start of the text there is nothing to take.
        let mut b = with_carets("ab\ncd\nef", &[0, 3, 6]);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "abcdef");
        assert_eq!(b.caret_positions(), vec![0, 2, 4]);

        // Forward from a line end joins the next line; at the end of the
        // text there is nothing to take.
        let mut b = with_carets("ab\ncd", &[2, 5]);
        b.delete_word_forward();
        assert_eq!(b.rope.to_string(), "abcd");
        assert_eq!(b.caret_positions(), vec![2, 4]);
    }

    #[test]
    fn line_deletes_apply_at_every_cursor() {
        let mut b = with_carets("one two\nthree four\n", &[4, 14]);
        b.delete_to_line_start();
        assert_eq!(b.rope.to_string(), "two\nfour\n");
        assert_eq!(b.caret_positions(), vec![0, 4]);

        let mut b = with_carets("one two\nthree four\n", &[3, 13]);
        b.delete_to_line_end();
        assert_eq!(b.rope.to_string(), "one\nthree\n");
        assert_eq!(b.caret_positions(), vec![3, 9]);
    }

    #[test]
    fn overlapping_deletes_merge_into_one() {
        // Both carets reach back to the same line start.
        let mut b = with_carets("abcdef\nx", &[2, 4]);
        b.delete_to_line_start();
        assert_eq!(b.rope.to_string(), "ef\nx");
        assert_eq!(b.cursor_count(), 1);

        // Both carets reach back into the same word.
        let mut b = with_carets("hello world", &[8, 11]);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "hello ");
        assert_eq!(b.cursor_count(), 1);
        b.insert("z");
        assert_eq!(b.rope.to_string(), "hello z");
    }

    #[test]
    fn multi_cursor_deletes_measure_each_cursors_own_characters() {
        // A combining accent and a joined emoji are one character each.
        let mut b = with_carets("e\u{301}x\n\u{1f469}\u{200d}\u{1f4bb}y", &[0, 5]);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), "x\ny");
        assert_eq!(b.caret_positions(), vec![0, 2]);

        let mut b = with_carets("caf\u{e9} na\u{ef}ve\nna\u{ef}ve caf\u{e9}", &[12, 25]);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "caf\u{e9} \nna\u{ef}ve ");
    }

    #[test]
    fn multi_cursor_deletes_keep_crlf_whole() {
        // A raw CRLF is one character to delete, and a line end stops
        // before it.
        let mut b = with_carets("ab\r\ncd\r\nef", &[2, 6]);
        b.delete_forward();
        assert_eq!(b.rope.to_string(), "abcdef");
        assert_eq!(b.caret_positions(), vec![2, 4]);

        let mut b = with_carets("ab\r\ncd\r\nef", &[0, 4]);
        b.delete_to_line_end();
        assert_eq!(b.rope.to_string(), "\r\n\r\nef");
        assert_eq!(b.caret_positions(), vec![0, 2]);
    }

    #[test]
    fn one_undo_restores_every_cursors_delete() {
        let mut b = with_carets("foo bar\nbaz qux\nzip zap", &[7, 15, 23]);
        b.delete_word_backward();
        assert_eq!(b.rope.to_string(), "foo \nbaz \nzip ");
        b.undo();
        assert_eq!(b.rope.to_string(), "foo bar\nbaz qux\nzip zap");
        assert_eq!(b.caret_positions(), vec![7, 15, 23]);
        assert_eq!(b.cursor_count(), 3);
        b.redo();
        assert_eq!(b.rope.to_string(), "foo \nbaz \nzip ");
    }

    #[test]
    fn newline_keeps_each_cursors_own_indent() {
        let mut b = with_carets("a\n    b\n\tc", &[1, 7, 10]);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "a\n\n    b\n    \n\tc\n\t");
        let carets: Vec<_> = b
            .caret_positions()
            .into_iter()
            .map(|at| b.position_of(at))
            .collect();
        assert_eq!(carets, vec![(1, 0), (3, 4), (5, 1)]);

        b.undo();
        assert_eq!(b.rope.to_string(), "a\n    b\n\tc");
        assert_eq!(b.caret_positions(), vec![1, 7, 10]);
    }

    #[test]
    fn newline_between_brackets_at_every_cursor() {
        let mut b = with_carets("f {}\n    g {}", &[3, 12]);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "f {\n    \n}\n    g {\n        \n    }");
        let carets: Vec<_> = b
            .caret_positions()
            .into_iter()
            .map(|at| b.position_of(at))
            .collect();
        assert_eq!(carets, vec![(1, 4), (4, 8)], "each on its own blank line");
        b.undo();
        assert_eq!(b.rope.to_string(), "f {}\n    g {}");
        assert!(!b.can_undo(), "one step for every cursor");
    }

    #[test]
    fn a_newline_at_several_cursors_is_its_own_undo_step() {
        let mut b = with_carets("a\nb", &[1, 3]);
        b.insert("x");
        b.insert_newline_indented();
        b.insert("y");
        assert_eq!(b.rope.to_string(), "ax\ny\nbx\ny");
        b.undo();
        assert_eq!(b.rope.to_string(), "ax\n\nbx\n");
        b.undo();
        assert_eq!(b.rope.to_string(), "ax\nbx", "Return undoes on its own");
        assert_eq!(b.cursor_count(), 2);
    }

    #[test]
    fn soft_tab_reaches_the_next_stop_at_every_cursor() {
        let mut b = with_carets("a\nabc\n\u{e9}", &[1, 5, 8]);
        b.indent_style = Some(crate::text::indent::Style {
            tabs: false,
            width: 4,
        });
        b.insert_tab();
        assert_eq!(b.rope.to_string(), "a   \nabc \n\u{e9}   ");
        assert_eq!(b.caret_positions(), vec![4, 9, 15]);
        b.undo();
        assert_eq!(b.rope.to_string(), "a\nabc\n\u{e9}");
        assert_eq!(b.cursor_count(), 3);

        // With no style, the unit Return would use: four spaces here, a
        // tab on a line that is indented with one.
        let mut b = with_carets("a\nabc", &[1, 5]);
        b.insert_tab();
        assert_eq!(b.rope.to_string(), "a   \nabc ");
        let mut b = with_carets("\ta\n\tabc", &[2, 8]);
        b.insert_tab();
        assert_eq!(b.rope.to_string(), "\ta\t\n\tabc\t");
    }

    /// Where `motion` takes a lone caret at `at`: what every caret of a
    /// multi-cursor motion has to agree with.
    fn alone(text: &str, wrap: Option<usize>, at: usize, motion: fn(&mut Buffer)) -> usize {
        let mut b = Buffer::from_text(text);
        b.wrap = wrap;
        b.place_cursor(at, Move);
        motion(&mut b);
        b.cursor()
    }

    /// Every caret of `at` moved by `motion` together lands where it would
    /// alone, and none of them is lost.
    fn moves_like_alone(text: &str, wrap: Option<usize>, at: &[usize], motion: fn(&mut Buffer)) {
        let mut b = with_carets(text, at);
        b.wrap = wrap;
        motion(&mut b);
        let mut expected: Vec<_> = at.iter().map(|&c| alone(text, wrap, c, motion)).collect();
        expected.sort_unstable();
        assert_eq!(b.caret_positions(), expected, "{text:?} from {at:?}");
        assert_eq!(b.cursor_count(), at.len(), "{text:?} from {at:?}");
    }

    type MoveFn = fn(&mut Buffer);
    const MOTIONS: [(&str, MoveFn); 8] = [
        ("left", |b| b.move_left(Move)),
        ("right", |b| b.move_right(Move)),
        ("word left", |b| b.move_word_left(Move)),
        ("word right", |b| b.move_word_right(Move)),
        ("line start", |b| b.move_line_start(Move)),
        ("line end", |b| b.move_line_end(Move)),
        ("up", |b| b.move_up(Move)),
        ("down", |b| b.move_down(Move)),
    ];

    #[test]
    fn motion_keeps_all_cursors() {
        let text = "one two\nthree four\nfive six\nseven";
        for (name, motion) in MOTIONS {
            let mut b = with_carets(text, &[5, 14, 24]);
            motion(&mut b);
            assert_eq!(b.cursor_count(), 3, "{name} dropped a cursor");
            moves_like_alone(text, None, &[5, 14, 24], motion);
        }
        // Up from the first line and down from the last go to their ends,
        // as they do for one caret, and the others still move by a line.
        let mut b = with_carets("abc\nabc\nabc", &[1, 9]);
        b.move_up(Move);
        assert_eq!(b.caret_positions(), vec![0, 5]);
        let mut b = with_carets("abc\nabc\nabc", &[1, 9]);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![5, 11]);
    }

    #[test]
    fn plain_left_and_right_collapse_each_selection_to_its_edge() {
        let mut b = Buffer::from_text("foo foo foo");
        b.place_cursor(1, Move);
        b.select_next_occurrence();
        b.select_next_occurrence();
        b.select_next_occurrence();
        b.move_right(Move);
        assert_eq!(b.caret_positions(), vec![3, 7, 11]);
        assert_eq!(b.selections(), vec![(3, 3), (7, 7), (11, 11)]);

        let mut b = Buffer::from_text("foo foo foo");
        b.place_cursor(1, Move);
        for _ in 0..3 {
            b.select_next_occurrence();
        }
        b.move_left(Move);
        assert_eq!(b.caret_positions(), vec![0, 4, 8]);
        b.insert("x");
        assert_eq!(b.rope.to_string(), "xfoo xfoo xfoo");
    }

    #[test]
    fn shift_extends_at_every_cursor() {
        let mut b = with_carets("abc\nabc\nabc", &[0, 4, 8]);
        b.move_right(Extend);
        b.move_right(Extend);
        assert_eq!(b.selections(), vec![(0, 2), (4, 6), (8, 10)]);
        b.move_line_end(Extend);
        assert_eq!(b.selections(), vec![(0, 3), (4, 7), (8, 11)]);
        b.move_word_left(Extend);
        assert_eq!(b.selections(), vec![(0, 0), (4, 4), (8, 8)]);
        assert_eq!(b.cursor_count(), 3);

        // Down with Shift grows each selection over a line of its own.
        let mut b = with_carets("ab\ncd\nef\ngh", &[1, 7]);
        b.move_down(Extend);
        assert_eq!(b.selections(), vec![(1, 4), (7, 10)]);
        b.insert("-");
        assert_eq!(b.rope.to_string(), "a-d\ne-h");
    }

    #[test]
    fn up_and_down_keep_each_cursors_goal_column() {
        // Two carets at different columns, each crossing a short line.
        let text = "abcdef\nab\nabcdef\nab\nabcdef";
        let mut b = with_carets(text, &[5, 14]);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![9, 19], "both clamp to `ab`");
        b.move_down(Move);
        assert_eq!(
            b.caret_positions(),
            vec![15, 24],
            "and each comes back to its own column"
        );
        b.move_up(Move);
        b.move_up(Move);
        assert_eq!(b.caret_positions(), vec![5, 14]);

        // A horizontal motion forgets the goals, as for one caret.
        let mut b = with_carets(text, &[5, 14]);
        b.move_down(Move);
        b.move_left(Move);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![11, 21]);
    }

    #[test]
    fn up_and_down_move_every_cursor_by_a_screen_row_when_wrapping() {
        // Thirty letters a line, wrapped at twenty: two rows each.
        let line = "abcdefghijklmnopqrstuvwxyzABCD";
        let text = format!("{line}\n{line}\nab");
        for (_, motion) in MOTIONS {
            moves_like_alone(&text, Some(20), &[1, 32], motion);
        }
        let mut b = with_carets(&text, &[1, 32]);
        b.wrap = Some(20);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![21, 52], "one row, not one line");
        b.move_up(Move);
        assert_eq!(b.caret_positions(), vec![1, 32]);
    }

    #[test]
    fn cursors_that_meet_merge() {
        let mut b = with_carets("abc", &[1, 2]);
        b.move_left(Move);
        assert_eq!(b.cursor_count(), 2);
        b.move_left(Move);
        assert_eq!(b.cursor_count(), 1, "both at the start of the text");
        assert_eq!(b.cursor(), 0);

        let mut b = with_carets("one two\nx", &[1, 5]);
        b.move_line_start(Move);
        assert_eq!(b.cursor_count(), 1, "same line, same start");

        // Selections that grow into each other become one, kept by the
        // primary; ones that only touch stay apart.
        let mut b = with_carets("abcdef", &[1, 3]);
        b.move_right(Extend);
        b.move_right(Extend);
        assert_eq!(b.selections(), vec![(1, 3), (3, 5)]);
        assert_eq!(b.cursor_count(), 2);
        b.move_right(Extend);
        assert_eq!(b.cursor_count(), 1);
        assert_eq!(b.selected_text().as_deref(), Some("bcdef"));
        b.move_left(Extend);
        assert_eq!(b.selected_text().as_deref(), Some("bcde"));
    }

    #[test]
    fn escape_and_a_click_still_collapse_after_moving() {
        let mut b = with_carets("abc\nabc", &[0, 4]);
        b.move_right(Move);
        assert!(b.collapse_cursors());
        assert_eq!(b.caret_positions(), vec![1]);

        let mut b = with_carets("abc\nabc", &[0, 4]);
        b.move_down(Move);
        b.place_cursor(2, Move);
        assert_eq!(b.cursor_count(), 1);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![6]);
    }

    #[test]
    fn multi_cursor_motions_step_over_whole_characters() {
        // A precomposed accent, then a joined emoji: two bytes, then eleven.
        let text = "\u{e9}a\n\u{1f469}\u{200d}\u{1f4bb}b";
        for (_, motion) in MOTIONS {
            moves_like_alone(text, None, &[2, 15], motion);
        }
        let mut b = with_carets(text, &[0, 4]);
        b.move_right(Move);
        assert_eq!(b.caret_positions(), vec![2, 15]);

        let text = "caf\u{e9} na\u{ef}ve\nna\u{ef}ve caf\u{e9}";
        for (_, motion) in MOTIONS {
            moves_like_alone(text, None, &[3, 15], motion);
        }
        let mut b = with_carets(text, &[0, 13]);
        b.move_word_right(Move);
        b.move_word_right(Move);
        assert_eq!(b.caret_positions(), vec![12, 25]);
        b.move_word_left(Move);
        assert_eq!(b.caret_positions(), vec![6, 20]);
    }

    #[test]
    fn multi_cursor_motions_keep_crlf_whole() {
        let text = "ab\r\ncd\r\nef";
        for (_, motion) in MOTIONS {
            moves_like_alone(text, None, &[1, 5], motion);
        }
        let mut b = with_carets(text, &[2, 6]);
        b.move_right(Move);
        assert_eq!(b.caret_positions(), vec![4, 8], "over the CRLF in one step");
        b.move_left(Move);
        assert_eq!(b.caret_positions(), vec![2, 6]);
        let mut b = with_carets(text, &[0, 4]);
        b.move_line_end(Move);
        assert_eq!(b.caret_positions(), vec![2, 6], "line ends stop before CR");
    }

    #[test]
    fn copy_joins_every_selection_with_newlines() {
        let mut b = Buffer::from_text("foo bar foo baz foo");
        b.place_cursor(0, Move);
        for _ in 0..3 {
            b.select_next_occurrence();
        }
        assert_eq!(b.copied_text().as_deref(), Some("foo\nfoo\nfoo"));

        // A bare caret has nothing to give.
        let mut b = with_carets("one two", &[7]);
        b.add_cursor(0, 3);
        assert_eq!(b.copied_text().as_deref(), Some("one"));
        let b = with_carets("one two", &[1, 5]);
        assert_eq!(b.copied_text(), None);
    }

    #[test]
    fn cut_takes_every_selection_and_only_selections() {
        let mut b = Buffer::from_text("foo bar foo");
        b.place_cursor(0, Move);
        b.select_next_occurrence();
        b.select_next_occurrence();
        assert_eq!(b.cut().as_deref(), Some("foo\nfoo"));
        assert_eq!(b.rope.to_string(), " bar ");
        b.paste("foo\nfoo");
        assert_eq!(b.rope.to_string(), "foo bar foo", "one line back at each");
        b.undo();
        assert_eq!(b.rope.to_string(), " bar ");
        b.undo();
        assert_eq!(b.rope.to_string(), "foo bar foo");

        // A bare caret has nothing to cut and deletes nothing.
        let mut b = with_carets("one two", &[5]);
        b.add_cursor(0, 3);
        assert_eq!(b.cut().as_deref(), Some("one"));
        assert_eq!(b.rope.to_string(), " two");
    }

    #[test]
    fn paste_distributes_lines_when_the_counts_match() {
        let mut b = with_carets("x\nx\nx", &[1, 3, 5]);
        b.paste("1\n2\n3");
        assert_eq!(b.rope.to_string(), "x1\nx2\nx3");
        assert_eq!(b.caret_positions(), vec![2, 5, 8]);
        b.undo();
        assert_eq!(b.rope.to_string(), "x\nx\nx", "one undo step");

        // A trailing line break does not count as a line of its own.
        let mut b = with_carets("x\nx", &[1, 3]);
        b.paste("a\r\nb\r\n");
        assert_eq!(b.rope.to_string(), "xa\nxb");

        // Otherwise the whole text goes in at every cursor.
        let mut b = with_carets("a\nb", &[1, 3]);
        b.paste("p\nq\nr");
        assert_eq!(b.rope.to_string(), "ap\nq\nr\nbp\nq\nr");

        // One cursor: a paste is a paste.
        let mut b = with_carets("a", &[1]);
        b.paste("1\n2");
        assert_eq!(b.rope.to_string(), "a1\n2");
    }

    #[test]
    fn undo_after_moving_leaves_no_stale_goal_columns() {
        let text = "abcdef\nab\nabcdef\nab\nabcdef";
        let mut b = with_carets(text, &[5, 14]);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![9, 19]);
        b.insert("Z");
        b.undo();
        assert_eq!(b.caret_positions(), vec![9, 19]);
        // The goals went with the edit: each caret goes down from where
        // it stands, not from the column it had before.
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![12, 22]);

        // A cursor added after a vertical move starts with no goal of its
        // own, and never borrows another's.
        let mut b = with_carets(text, &[5]);
        b.move_down(Move);
        b.add_cursor(17, 17);
        b.move_down(Move);
        assert_eq!(b.caret_positions(), vec![15, 20]);
    }

    // ---- box selection ---------------------------------------------------

    fn corner(line: usize, column: usize) -> BoxCorner {
        BoxCorner {
            line,
            row: 0,
            column,
        }
    }

    #[test]
    fn a_box_selects_the_same_columns_on_every_row() {
        let b = Buffer::from_text("abcdef\nabcdef\nabcdef");
        assert_eq!(
            b.box_cursors(corner(0, 1), corner(2, 4)),
            [(1, 4), (8, 11), (15, 18)]
        );
        // Dragged up and to the left: the press row comes first, every
        // anchor at the press column, every head at the pointer's.
        assert_eq!(
            b.box_cursors(corner(2, 4), corner(0, 1)),
            [(18, 15), (11, 8), (4, 1)]
        );
        // Without moving across: a caret per row.
        assert_eq!(b.box_cursors(corner(0, 2), corner(1, 2)), [(2, 2), (9, 9)]);
    }

    #[test]
    fn box_columns_are_display_columns() {
        // A tab reaches column 4, so columns 4 to 6 are `ab` after it and
        // `ef` on a line with no tab.
        let b = Buffer::from_text("\tabc\nabcdefgh");
        assert_eq!(b.box_cursors(corner(0, 4), corner(1, 6)), [(1, 3), (9, 11)]);
        // Wide characters are two columns: 2 to 4 is the second of them.
        let b = Buffer::from_text("\u{65e5}\u{672c}\u{8a9e}x\nabcdefg");
        assert_eq!(
            b.box_cursors(corner(0, 2), corner(1, 4)),
            [(3, 6), (13, 15)]
        );
        // A column inside a wide character rounds to its nearer edge, the
        // same rule as a click.
        assert_eq!(b.box_cursors(corner(0, 1), corner(0, 3)), [(3, 6)]);
    }

    #[test]
    fn a_box_skips_rows_that_end_before_it() {
        // `ab` ends before column 3: no cursor there.
        let b = Buffer::from_text("abcdef\nab\nabcdef");
        assert_eq!(
            b.box_cursors(corner(0, 3), corner(2, 5)),
            [(3, 5), (13, 15)]
        );
        // A row that ends at the left edge gets a caret at its end.
        let b = Buffer::from_text("abcdef\nabc\nabcdef");
        assert_eq!(
            b.box_cursors(corner(0, 3), corner(2, 5)),
            [(3, 5), (10, 10), (14, 16)]
        );
        // Past the end of every row, a caret at the end of each.
        let b = Buffer::from_text("a\nbc\n\nd");
        assert_eq!(
            b.box_cursors(corner(0, 6), corner(3, 9)),
            [(1, 1), (4, 4), (5, 5), (7, 7)]
        );
    }

    #[test]
    fn a_box_follows_screen_rows_while_wrapping() {
        // Rows: "the quick brown fox " | "jumps over the lazy " | "dog", "end".
        let b = wrapped("the quick brown fox jumps over the lazy dog\nend");
        let from = BoxCorner {
            line: 0,
            row: 1,
            column: 0,
        };
        assert_eq!(b.box_corner_of(23), BoxCorner { column: 3, ..from });
        assert_eq!(
            b.box_cursors(from, corner(1, 3)),
            [(20, 23), (40, 43), (44, 47)]
        );
        // Past the end of a row that continues, the box stops before its
        // last character, where a caret on that row can be.
        let from = BoxCorner {
            line: 0,
            row: 0,
            column: 18,
        };
        assert_eq!(
            b.box_cursors(
                from,
                BoxCorner {
                    row: 1,
                    column: 30,
                    ..from
                }
            ),
            [(18, 19), (38, 39)]
        );
    }

    #[test]
    fn select_box_makes_the_pointer_row_primary_and_types_at_every_row() {
        let mut b = with_carets("abcdef\nabcdef\nabcdef", &[0]);
        b.add_cursor(3, 3);
        b.select_box(corner(2, 4), corner(0, 1));
        assert_eq!(b.cursor_count(), 3);
        assert_eq!(b.selection(), Some(1..4));
        assert_eq!(b.cursor(), 1);
        assert_eq!(b.copied_text().as_deref(), Some("bcd\nbcd\nbcd"));
        b.insert("X");
        assert_eq!(b.rope.to_string(), "aXef\naXef\naXef");
        b.undo();
        assert_eq!(b.rope.to_string(), "abcdef\nabcdef\nabcdef");
        assert_eq!(b.cursor_count(), 3);
    }

    // ---- line commands at every cursor ------------------------------------

    #[test]
    fn indent_and_outdent_take_every_cursors_lines_once() {
        // Two carets on line 1, one on line 3: line 1 gets one level, not two.
        let mut b = with_carets("a\nb\nc\nd", &[2, 3, 6]);
        b.indent();
        assert_eq!(b.rope.to_string(), "a\n    b\nc\n    d");
        assert_eq!(b.caret_positions(), vec![6, 7, 14]);
        assert_eq!(b.cursor_count(), 3);
        b.outdent();
        assert_eq!(b.rope.to_string(), "a\nb\nc\nd");
        assert_eq!(b.caret_positions(), vec![2, 3, 6]);
        b.undo();
        assert_eq!(b.rope.to_string(), "a\n    b\nc\n    d");
        b.undo();
        assert_eq!(b.rope.to_string(), "a\nb\nc\nd", "one undo step each");
        assert_eq!(b.caret_positions(), vec![2, 3, 6]);

        // Two carets inside the same removed indent land together, as one.
        let mut b = with_carets("        a", &[2, 5]);
        b.outdent();
        assert_eq!(b.rope.to_string(), "    a");
        assert_eq!(b.caret_positions(), vec![0, 1]);
    }

    #[test]
    fn comment_toggles_the_lines_of_every_cursor_as_one_block() {
        let mut b = with_carets("a\nb\nc", &[0, 1, 4]);
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "// a\nb\n// c");
        assert_eq!(b.cursor_count(), 3);
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "a\nb\nc");
        assert_eq!(b.caret_positions(), vec![0, 1, 4]);
        b.undo();
        assert_eq!(b.rope.to_string(), "// a\nb\n// c", "one undo step");

        // A partly commented set is commented whole.
        let mut b = with_carets("// a\nb", &[0, 5]);
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "// // a\n// b");
        assert_eq!(b.cursor_count(), 2);
    }

    #[test]
    fn duplicate_copies_each_run_of_cursor_lines() {
        // Two carets on line 0 and one on line 2: two copies, each caret on
        // the copy of its own line.
        let mut b = with_carets("a\nb\nc\n", &[0, 1, 4]);
        b.duplicate_lines();
        assert_eq!(b.rope.to_string(), "a\na\nb\nc\nc\n");
        assert_eq!(b.caret_positions(), vec![2, 3, 8]);
        b.undo();
        assert_eq!(b.rope.to_string(), "a\nb\nc\n", "one undo step");
        assert_eq!(b.caret_positions(), vec![0, 1, 4]);

        // Adjacent lines from different cursors are one block.
        let mut b = with_carets("a\nb\nc", &[0, 2]);
        b.duplicate_lines();
        assert_eq!(b.rope.to_string(), "a\nb\na\nb\nc");
        assert_eq!(b.caret_positions(), vec![4, 6]);

        // The last line without a newline still gets one between.
        let mut b = with_carets("a\nx\nb", &[0, 4]);
        b.duplicate_lines();
        assert_eq!(b.rope.to_string(), "a\na\nx\nb\nb");
        assert_eq!(b.caret_positions(), vec![2, 8]);
    }

    #[test]
    fn move_lines_moves_every_cursors_lines() {
        let mut b = with_carets("a\nb\nc\nd\ne", &[0, 1, 4]);
        b.move_lines(true);
        assert_eq!(b.rope.to_string(), "b\na\nd\nc\ne");
        assert_eq!(b.caret_positions(), vec![2, 3, 6]);
        b.move_lines(false);
        assert_eq!(b.rope.to_string(), "a\nb\nc\nd\ne");
        assert_eq!(b.caret_positions(), vec![0, 1, 4]);
        b.move_lines(true);
        b.undo();
        assert_eq!(b.rope.to_string(), "a\nb\nc\nd\ne", "one undo step");
        assert_eq!(b.caret_positions(), vec![0, 1, 4]);

        // Adjacent lines move as one block.
        let mut b = with_carets("a\nb\nc", &[0, 2]);
        b.move_lines(true);
        assert_eq!(b.rope.to_string(), "c\na\nb");
        assert_eq!(b.caret_positions(), vec![2, 4]);

        // One block at the edge holds them all back.
        let mut b = with_carets("a\nb\nc", &[0, 4]);
        b.move_lines(true);
        assert_eq!(b.rope.to_string(), "a\nb\nc");
        assert_eq!(b.caret_positions(), vec![0, 4]);
        assert!(!b.can_undo());
    }

    // ---- brackets and replace --------------------------------------------

    #[test]
    fn typing_an_opener_inserts_the_pair() {
        let mut b = Buffer::new();
        b.insert_char_paired('(');
        assert_eq!(b.rope.to_string(), "()");
        assert_eq!(b.cursor(), 1, "caret should sit between them");
    }

    #[test]
    fn typing_a_closer_steps_over_it() {
        let mut b = Buffer::new();
        b.insert_char_paired('(');
        b.insert_char_paired(')');
        assert_eq!(
            b.rope.to_string(),
            "()",
            "should not insert a second closer"
        );
        assert_eq!(b.cursor(), 2);
    }

    #[test]
    fn an_opener_wraps_a_selection() {
        let mut b = Buffer::from_text("wrapped");
        b.select_all();
        b.insert_char_paired('(');
        assert_eq!(b.rope.to_string(), "(wrapped)");
        assert_eq!(
            b.selected_text().as_deref(),
            Some("wrapped"),
            "the text should stay selected so it can be wrapped again"
        );
    }

    #[test]
    fn no_auto_close_before_a_word() {
        let mut b = Buffer::from_text("value");
        b.move_buffer_start(Move);
        b.insert_char_paired('(');
        assert_eq!(
            b.rope.to_string(),
            "(value",
            "typing ( before a word usually means calling it"
        );
    }

    #[test]
    fn no_auto_close_for_an_apostrophe_after_a_word() {
        let mut b = Buffer::from_text("dont");
        b.move_buffer_end(Move);
        b.insert_char_paired('\'');
        assert_eq!(
            b.rope.to_string(),
            "dont'",
            "that is an apostrophe, not a string"
        );
    }

    #[test]
    fn backspace_removes_an_empty_pair() {
        let mut b = Buffer::new();
        b.insert_char_paired('{');
        assert_eq!(b.rope.to_string(), "{}");
        b.backspace_paired();
        assert_eq!(b.rope.to_string(), "", "both halves should go");
    }

    #[test]
    fn backspace_leaves_a_non_empty_pair_alone() {
        let mut b = Buffer::from_text("{x}");
        for _ in 0..2 {
            b.move_right(Move);
        }
        b.backspace_paired();
        assert_eq!(b.rope.to_string(), "{}", "only the character should go");
    }

    // ---- typing in markup ------------------------------------------------

    /// `text` typed a key at a time into an empty document treated as
    /// having the extension `ext`.
    fn typed_into(ext: &'static str, text: &str) -> Buffer {
        let mut b = Buffer::new();
        b.display_ext = Some(ext);
        for c in text.chars() {
            b.insert_char_paired(c);
        }
        b
    }

    /// `text` as a document with the extension `ext`, carets at `at`.
    fn markup_with_carets(ext: &'static str, text: &str, at: &[usize]) -> Buffer {
        let mut b = with_carets(text, at);
        b.display_ext = Some(ext);
        b
    }

    #[test]
    fn a_bracket_that_completes_an_opening_tag_closes_it() {
        for ext in ["html", "svelte", "vue"] {
            let b = typed_into(ext, "<div>");
            assert_eq!(b.rope.to_string(), "<div></div>", "{ext}");
            assert_eq!(b.cursor(), 5, "the caret stays between the tags");
        }
        let b = typed_into("html", "<a href=\"/notes\">");
        assert_eq!(b.rope.to_string(), "<a href=\"/notes\"></a>");
        assert_eq!(b.cursor(), 17);
        // Tags in script, where the grammar has them.
        assert_eq!(
            typed_into("jsx", "return <b>").rope.to_string(),
            "return <b></b>"
        );
        assert_eq!(
            typed_into("tsx", "return <Row>").rope.to_string(),
            "return <Row></Row>"
        );
    }

    #[test]
    fn no_closing_tag_where_none_belongs() {
        for text in [
            // Void elements, in either case.
            "<br>",
            "<META charset=utf-8>",
            // Self-closing.
            "<path d=m0 />",
            // A closing tag with nothing open, a comment, a doctype, an
            // instruction.
            "</p>",
            "<!-- a note -->",
            "<!doctype html>",
            "<?xml version=1?>",
            // Not a tag at all.
            "1 < 2 > 1",
        ] {
            assert_eq!(typed_into("html", text).rope.to_string(), text);
        }
        // Inside an attribute's quotes, which closed themselves.
        assert_eq!(
            typed_into("html", "<a title=\"a >").rope.to_string(),
            "<a title=\"a >\""
        );
        // An arrow inside an expression is not the tag's end.
        assert_eq!(
            typed_into("svelte", "<b on:click={() =>").rope.to_string(),
            "<b on:click={() =>}"
        );
    }

    #[test]
    fn no_closing_tag_outside_markup() {
        // Generics, in languages without tags and in the one with both.
        assert_eq!(typed_into("rs", "Vec<T>").rope.to_string(), "Vec<T>");
        assert_eq!(
            typed_into("ts", "let a: Array<string>").rope.to_string(),
            "let a: Array<string>"
        );
        assert_eq!(
            typed_into("tsx", "useState<string>").rope.to_string(),
            "useState<string>"
        );
        assert_eq!(typed_into("js", "i<n>").rope.to_string(), "i<n>");
        // Markdown and plain text are not markup here.
        assert_eq!(typed_into("md", "<div>").rope.to_string(), "<div>");
        assert_eq!(typed_into("txt", "<div>").rope.to_string(), "<div>");
        let mut b = Buffer::new();
        for c in "<div></".chars() {
            b.insert_char_paired(c);
        }
        assert_eq!(b.rope.to_string(), "<div></");
    }

    #[test]
    fn no_second_closing_tag_when_one_follows_the_caret() {
        let mut b = markup_with_carets("html", "<p</p>", &[2]);
        b.insert_char_paired('>');
        assert_eq!(b.rope.to_string(), "<p></p>");
        assert_eq!(b.cursor(), 3);
        // Another tag's closer is not this one's.
        let mut b = markup_with_carets("html", "<div><p</div>", &[7]);
        b.insert_char_paired('>');
        assert_eq!(b.rope.to_string(), "<div><p></p></div>");
    }

    #[test]
    fn a_slash_after_a_bracket_ends_the_nearest_open_tag() {
        let text = "<body>\n  <p>one</p>\n  <br>\n<";
        let mut b = markup_with_carets("html", text, &[text.len()]);
        b.insert_char_paired('/');
        assert_eq!(b.rope.to_string(), "<body>\n  <p>one</p>\n  <br>\n</body>");
        assert_eq!(b.cursor(), b.rope.len_bytes(), "the caret ends after it");

        // A `>` already there is not typed again.
        let mut b = markup_with_carets("html", "<ul><li>a<>", &[10]);
        b.insert_char_paired('/');
        assert_eq!(b.rope.to_string(), "<ul><li>a</li>");
        assert_eq!(b.cursor(), 13);

        // The closer the `>` brought is typed over, not doubled.
        let mut b = markup_with_carets("html", "<div><p>one<</p></div>", &[12]);
        b.insert_char_paired('/');
        assert_eq!(b.rope.to_string(), "<div><p>one</p></div>");
        assert_eq!(b.cursor(), 15);
        b.undo();
        assert_eq!(b.rope.to_string(), "<div><p>one<</p></div>");

        // Nothing open, or no bracket before it: a slash.
        assert_eq!(typed_into("html", "</").rope.to_string(), "</");
        assert_eq!(typed_into("html", "a / b").rope.to_string(), "a / b");
        let mut b = markup_with_carets("html", "<p>done</p><", &[12]);
        b.insert_char_paired('/');
        assert_eq!(b.rope.to_string(), "<p>done</p></");
    }

    #[test]
    fn tags_close_at_every_cursor_that_completes_one() {
        let mut b = markup_with_carets("html", "<li\n<li", &[3, 7]);
        b.insert_char_paired('>');
        assert_eq!(b.rope.to_string(), "<li></li>\n<li></li>");
        assert_eq!(b.caret_positions(), vec![4, 14]);
        b.insert("x");
        assert_eq!(b.rope.to_string(), "<li>x</li>\n<li>x</li>");

        // Each caret by its own tag: a void element gets only the bracket.
        let mut b = markup_with_carets("html", "<em\n<br\n<", &[3, 7, 9]);
        b.insert_char_paired('>');
        assert_eq!(b.rope.to_string(), "<em></em>\n<br>\n<>");
        assert_eq!(b.caret_positions(), vec![4, 14, 17]);

        let mut b = markup_with_carets("html", "<ul><li>a<\n<ol><li>b<", &[10, 21]);
        b.insert_char_paired('/');
        assert_eq!(b.rope.to_string(), "<ul><li>a</li>\n<ol><li>b</li>");
        assert_eq!(b.cursor_count(), 2);
    }

    #[test]
    fn a_closing_tag_undoes_with_the_typing_that_brought_it() {
        let mut b = typed_into("html", "<p>");
        assert_eq!(b.rope.to_string(), "<p></p>");
        b.insert_char_paired('x');
        b.undo();
        assert_eq!(b.rope.to_string(), "<p></p>", "x starts a word");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "<",
            "the name, its bracket and the closing tag are one run"
        );
        b.undo();
        assert_eq!(b.rope.to_string(), "");
        assert!(!b.can_undo());

        let mut b = markup_with_carets("html", "<li\n<li", &[3, 7]);
        b.insert_char_paired('>');
        b.undo();
        assert_eq!(b.rope.to_string(), "<li\n<li");
        assert_eq!(b.cursor_count(), 2);
        assert!(!b.can_undo(), "one step for every cursor");

        let mut b = markup_with_carets("html", "<ul><li>a<", &[10]);
        b.insert_char_paired('/');
        b.undo();
        assert_eq!(b.rope.to_string(), "<ul><li>a<");
        assert!(!b.can_undo());
    }

    #[test]
    fn enter_between_tags_puts_the_closing_tag_on_its_own_line() {
        let mut b = typed_into("html", "<div>");
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "<div>\n  \n</div>");
        assert_eq!(b.cursor_position(), (1, 2));

        // At the indentation of the line being left.
        let mut b = markup_with_carets("html", "  <ul><li></li></ul>", &[10]);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "  <ul><li>\n    \n  </li></ul>");
        assert_eq!(b.cursor_position(), (1, 4));
    }

    #[test]
    fn enter_after_an_opening_tag_adds_a_level() {
        let after = |ext: &'static str, text: &str| {
            let mut b = markup_with_carets(ext, text, &[text.len()]);
            b.insert_newline_indented();
            b.rope.to_string()[text.len()..].to_owned()
        };
        assert_eq!(after("html", "<ul>"), "\n  ");
        assert_eq!(after("html", "  <section class=\"wide\">  "), "\n    ");
        assert_eq!(after("html", "<p>one</p><div>"), "\n  ");
        // A tag that began lines above still opens.
        assert_eq!(after("html", "<a\n    href=\"/notes\">"), "\n      ");
        assert_eq!(after("tsx", "return (\n    <Row>"), "\n      ");
        // Nothing left open by a void element, a closed or a closing tag.
        assert_eq!(after("html", "<br>"), "\n");
        assert_eq!(after("html", "<hr />"), "\n");
        assert_eq!(after("html", "<p>one</p>"), "\n");
        assert_eq!(after("html", "  </div>"), "\n  ");
        assert_eq!(after("html", "<p>one"), "\n");
        // And tags mean nothing outside markup.
        assert_eq!(after("txt", "<ul>"), "\n");
        assert_eq!(after("rs", "let a: Vec<T>"), "\n");
        assert_eq!(after("ts", "let a: Array<T>"), "\n");

        // Text between the tags stays with the closing tag.
        let mut b = markup_with_carets("html", "<p>one</p>", &[3]);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "<p>\n  one</p>");
    }

    #[test]
    fn tab_and_enter_agree_on_a_level_where_the_document_does_not_say() {
        // What Tab puts on an empty line, and Return after a brace.
        let levels = |b: &mut Buffer| {
            b.insert_tab();
            let tab = b.rope.to_string();
            b.undo();
            b.insert_char_paired('{');
            b.insert_newline_indented();
            let text = b.rope.to_string();
            let enter = text.lines().nth(1).unwrap_or_default().to_owned();
            (tab, enter)
        };
        let level = |ext: &'static str| {
            let mut b = Buffer::new();
            b.display_ext = Some(ext);
            levels(&mut b)
        };
        for ext in [
            "html", "svelte", "css", "js", "jsx", "ts", "tsx", "json", "yaml", "yml",
        ] {
            assert_eq!(level(ext), ("  ".to_owned(), "  ".to_owned()), "{ext}");
        }
        for ext in ["rs", "py", "c", "toml", "sh", "md", "txt"] {
            assert_eq!(level(ext), ("    ".to_owned(), "    ".to_owned()), "{ext}");
        }
        assert_eq!(levels(&mut Buffer::new()).0, "    ", "an untitled document");
        // Where spaces would be wrong.
        assert_eq!(level("go"), ("\t".to_owned(), "\t".to_owned()));
        let mut b = Buffer::new();
        b.path = Some("Makefile".into());
        assert_eq!(levels(&mut b), ("\t".to_owned(), "\t".to_owned()));

        // A style that was read from the file or .editorconfig still wins.
        let mut b = Buffer::new();
        b.display_ext = Some("html");
        b.indent_style = Some(crate::text::indent::Style {
            tabs: false,
            width: 4,
        });
        assert_eq!(levels(&mut b), ("    ".to_owned(), "    ".to_owned()));
        let mut b = Buffer::new();
        b.display_ext = Some("html");
        b.indent_style = Some(crate::text::indent::Style {
            tabs: true,
            width: 4,
        });
        assert_eq!(levels(&mut b), ("\t".to_owned(), "\t".to_owned()));

        // Tab stops at the next level, and Shift-Tab takes the same width.
        let mut b = markup_with_carets("css", "a", &[1]);
        b.insert_tab();
        assert_eq!(b.rope.to_string(), "a ");
        let mut b = markup_with_carets("css", "    a", &[5]);
        b.outdent();
        assert_eq!(b.rope.to_string(), "  a");
    }

    #[test]
    fn a_block_comment_wraps_each_line_and_comes_off_again() {
        use crate::syntax::Language;
        let (open, close) = Language::Html.block_comment().unwrap();
        let text = "<ul>\n  <li>one</li>  \n\n</ul>";
        let mut b = Buffer::from_text(text);
        b.select_all();
        b.toggle_block_comment(open, close);
        assert_eq!(
            b.rope.to_string(),
            "<!-- <ul> -->\n  <!-- <li>one</li> -->  \n\n<!-- </ul> -->"
        );
        b.toggle_block_comment(open, close);
        assert_eq!(b.rope.to_string(), text);
        b.undo();
        b.undo();
        assert_eq!(b.rope.to_string(), text, "each toggle is one step");
        assert!(!b.can_undo());

        // One line, at the caret, for CSS.
        let (open, close) = Language::Css.block_comment().unwrap();
        let mut b = with_carets("a {\n  color: red;\n}", &[8]);
        b.toggle_block_comment(open, close);
        assert_eq!(b.rope.to_string(), "a {\n  /* color: red; */\n}");
        b.toggle_block_comment(open, close);
        assert_eq!(b.rope.to_string(), "a {\n  color: red;\n}");

        // A block that is only partly commented gets commented whole.
        let mut b = Buffer::from_text("/* a */\nb");
        b.select_all();
        b.toggle_block_comment(open, close);
        assert_eq!(b.rope.to_string(), "/* /* a */ */\n/* b */");

        // Markers written without the spaces come off too.
        let mut b = Buffer::from_text("/*a*/\n/**/\n/* */");
        b.select_all();
        b.toggle_block_comment(open, close);
        assert_eq!(b.rope.to_string(), "a\n\n");

        // JSON has neither kind of comment.
        assert_eq!(Language::Json.line_comment(), None);
        assert_eq!(Language::Json.block_comment(), None);
        assert_eq!(Language::Html.line_comment(), None);
        assert_eq!(Language::Css.line_comment(), None);
    }

    #[test]
    fn an_apostrophe_and_a_backtick_are_text_in_html_and_markdown() {
        for ext in ["html", "svelte", "md"] {
            assert_eq!(typed_into(ext, "'").rope.to_string(), "'", "{ext}");
            assert_eq!(typed_into(ext, "`").rope.to_string(), "`", "{ext}");
            assert_eq!(typed_into(ext, "```").rope.to_string(), "```", "{ext}");
            // Double quotes still pair, and brackets.
            assert_eq!(typed_into(ext, "\"").rope.to_string(), "\"\"", "{ext}");
            assert_eq!(typed_into(ext, "(").rope.to_string(), "()", "{ext}");
            // One typed before another is typed, not stepped over.
            let mut b = markup_with_carets(ext, "'", &[0]);
            b.insert_char_paired('\'');
            assert_eq!(b.rope.to_string(), "''", "{ext}");
            assert_eq!(b.cursor(), 1);
        }
        // Around a selection they still wrap.
        let mut b = Buffer::from_text("code");
        b.display_ext = Some("md");
        b.select_all();
        b.insert_char_paired('`');
        assert_eq!(b.rope.to_string(), "`code`");
        // Everywhere else they pair as before.
        for ext in ["rs", "js", "css", "txt"] {
            assert_eq!(typed_into(ext, "'").rope.to_string(), "''", "{ext}");
            assert_eq!(typed_into(ext, "`").rope.to_string(), "``", "{ext}");
        }
        assert_eq!(typed_into("js", "`a`").rope.to_string(), "`a`");
    }

    #[test]
    fn replace_all_counts_and_replaces() {
        let mut b = Buffer::from_text("a b a b a");
        assert_eq!(b.replace_all("a", "X"), 3);
        assert_eq!(b.rope.to_string(), "X b X b X");
    }

    #[test]
    fn replace_all_handles_different_lengths() {
        let mut b = Buffer::from_text("aa aa");
        assert_eq!(b.replace_all("aa", "bbbb"), 2);
        assert_eq!(b.rope.to_string(), "bbbb bbbb");
    }

    fn wrapped(text: &str) -> Buffer {
        let mut b = Buffer::from_text(text);
        b.wrap = Some(20);
        b
    }

    #[test]
    fn wrapped_up_and_down_move_by_screen_row() {
        // Rows: "the quick brown fox " | "jumps over the lazy " | "dog", then "end".
        let mut b = wrapped("the quick brown fox jumps over the lazy dog\nend");
        b.place_cursor(4, Move); // "q"
        b.move_down(Move);
        assert_eq!(b.cursor(), 24, "column 4 of the second row");
        b.move_down(Move);
        assert_eq!(b.cursor(), 43, "the short last row clamps to its end");
        b.move_down(Move);
        assert_eq!(
            b.cursor(),
            47,
            "then the next line, still aiming at column 4"
        );
        b.move_up(Move);
        b.move_up(Move);
        assert_eq!(b.cursor(), 24);
        b.move_up(Move);
        assert_eq!(b.cursor(), 4);
    }

    #[test]
    fn wrapped_caret_at_a_row_end_stays_on_its_row() {
        let mut b = wrapped("the quick brown fox jumps over the lazy dog");
        b.place_cursor(40, Move); // "dog" row
        b.move_up(Move);
        // Column 0 of "jumps over the lazy ", not the break byte 40.
        assert_eq!(b.cursor(), 20);
        b.place_cursor(39, Move); // end of row two, just before the break
        b.move_up(Move);
        assert!(
            b.cursor() < 20,
            "stays on the first row, got {}",
            b.cursor()
        );
    }

    #[test]
    fn wrapped_scrolling_counts_rows_not_lines() {
        let text = "the quick brown fox jumps over the lazy dog\n".repeat(10);
        let mut b = wrapped(&text);
        b.scroll_by(4, 5);
        assert_eq!((b.scroll_line, b.scroll_row), (1, 1));
        b.scroll_smooth_by(1.5, 5);
        assert_eq!((b.scroll_line, b.scroll_row), (1, 2));
        assert!((b.scroll_fraction - 0.5).abs() < 1e-6);
        b.scroll_smooth_by(-9.0, 5);
        assert_eq!(
            (b.scroll_line, b.scroll_row, b.scroll_fraction),
            (0, 0, 0.0)
        );
        // 31 rows in all (the last line is empty): the top can go to row 26.
        b.scroll_by(1000, 5);
        assert_eq!((b.scroll_line, b.scroll_row), (8, 2));
    }

    #[test]
    fn wrapped_scroll_to_cursor_brings_the_row_into_view() {
        let text = "the quick brown fox jumps over the lazy dog\n".repeat(10);
        let mut b = wrapped(&text);
        let at = text.len() - 3; // "dog" on the last text line
        b.place_cursor(at, Move);
        b.scroll_to_cursor(4, 80);
        assert_eq!(b.cursor_row(), (9, 2));
        // Rows 8.2, 9.0, 9.1, 9.2: the caret's row is the bottom one.
        assert_eq!((b.scroll_line, b.scroll_row), (8, 2));
        b.place_cursor(0, Move);
        b.scroll_to_cursor(4, 80);
        assert_eq!((b.scroll_line, b.scroll_row), (0, 0));
    }

    const BLOCKS: &str =
        "fn a() {\n    one;\n    two;\n}\n\ndef b():\n    x = 1\n\n    return x\nend\n";

    #[test]
    fn fold_ranges_follow_indentation() {
        let b = Buffer::from_text(BLOCKS);
        // Braces: the closing line stays visible.
        assert_eq!(b.fold_range(0), Some((1, 2)));
        // Indentation: a blank line inside the block is part of it.
        assert_eq!(b.fold_range(5), Some((6, 8)));
        assert_eq!(b.fold_range(1), None, "nothing deeper follows");
        assert_eq!(b.fold_range(4), None, "blank lines do not fold");
    }

    #[test]
    fn folded_lines_are_skipped_by_motion_and_rows() {
        let mut b = Buffer::from_text(BLOCKS);
        b.place_cursor(0, Move);
        assert!(b.fold(0));
        assert!(b.is_folded_at(0) && b.is_hidden(1) && b.is_hidden(2) && !b.is_hidden(3));
        assert!(b.row_starts(1).is_empty());
        b.move_down(Move);
        assert_eq!(
            b.cursor_position().0,
            3,
            "down from the fold's head lands after it"
        );
        b.move_up(Move);
        assert_eq!(b.cursor_position().0, 0);
        assert!(b.unfold(0));
        assert!(b.folds.is_empty());
    }

    #[test]
    fn folding_around_the_caret_moves_it_to_the_head() {
        let mut b = Buffer::from_text(BLOCKS);
        b.place_cursor(b.rope.line_to_byte(2) + 4, Move);
        assert!(b.fold(0));
        assert_eq!(b.cursor_position(), (0, 8));
    }

    #[test]
    fn folds_move_with_edits_above_and_open_when_edited() {
        let mut b = Buffer::from_text(BLOCKS);
        b.fold(5);
        assert_eq!(b.folds, [(6, 8)]);
        b.place_cursor(0, Move);
        b.insert("// top\n");
        assert_eq!(b.folds, [(7, 9)], "a line inserted above shifts the fold");
        b.place_cursor(b.rope.line_to_byte(8), Move);
        b.insert("x");
        assert!(b.folds.is_empty(), "an edit inside the fold opens it");
        b.fold(6);
        assert!(!b.folds.is_empty());
        b.undo();
        assert!(b.folds.is_empty(), "undo opens folds");
    }

    #[test]
    fn landing_inside_a_fold_opens_it() {
        // Go to line, find and go to definition put the caret on a
        // hidden line, and Up from there indexed an empty row list.
        let mut b = Buffer::from_text(BLOCKS);
        b.fold(0);
        b.goto_line(2);
        assert!(b.folds.is_empty(), "the fold opens");
        b.move_up(Move);
        assert_eq!(b.cursor_position().0, 1);
        b.fold(0);
        b.select_range(b.rope.line_to_byte(1), b.rope.line_to_byte(1) + 2);
        assert!(b.folds.is_empty());
        // A caret put on a hidden line behind the API's back still moves.
        b.fold(0);
        b.cursor = b.rope.line_to_byte(2);
        b.anchor = b.cursor;
        b.move_up(Move);
        b.fold(0);
        b.cursor = b.rope.line_to_byte(2);
        b.move_down(Move);
    }

    #[test]
    fn cursors_land_on_char_boundaries() {
        // A click past a wrapped CJK row asked for the byte before the
        // break, inside a character.
        let mut b = Buffer::from_text("日本語");
        b.place_cursor(4, Move);
        assert_eq!(b.cursor, 3);
        b.insert("x");
        assert_eq!(b.rope.to_string(), "日x本語");
        b.add_cursor(8, 8);
        assert_eq!(b.extra, [(7, 7)]);
    }

    #[test]
    fn formatter_crlf_does_not_reach_the_rope() {
        // A CRLF file formatted by a server that answers in CRLF saved every
        // formatted line as CR CR LF.
        let mut b = Buffer::from_text("a\nb\n");
        b.replace_ranges(&[(0..4, "x\r\ny\r\n".into())]);
        assert_eq!(b.rope.to_string(), "x\ny\n");
        b.replace_all("y", "1\r2");
        assert_eq!(b.rope.to_string(), "x\n1\n2\n");
    }

    #[test]
    fn replace_all_keeps_the_caret_in_its_text() {
        let mut b = Buffer::from_text("aa x aa y");
        b.place_cursor(8, Move); // before "y"
        b.replace_all("aa", "b");
        assert_eq!(b.rope.to_string(), "b x b y");
        assert_eq!(b.cursor, 6, "still before y");
    }

    #[test]
    fn fold_all_folds_top_level_blocks() {
        let mut b = Buffer::from_text(BLOCKS);
        b.fold_all();
        assert_eq!(b.folds, [(1, 2), (6, 8)]);
    }

    #[test]
    fn replace_ranges_inserts_and_keeps_the_caret_in_place() {
        let mut b = Buffer::from_text("fn a(){x}");
        b.place_cursor(8, Motion::Move); // before `}`
        let n = b.replace_ranges(&[
            (4..4, "".into()),
            (6..6, " ".into()),
            (7..8, "\n    x\n".into()),
        ]);
        assert_eq!(n, 3);
        assert_eq!(b.rope.to_string(), "fn a() {\n    x\n}");
        assert_eq!(&b.rope.to_string()[b.cursor()..], "}");
        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "fn a(){x}");
    }

    #[test]
    fn replace_all_is_one_undo_step() {
        let mut b = Buffer::from_text("x x x");
        b.replace_all("x", "y");
        assert_eq!(b.rope.to_string(), "y y y");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "x x x",
            "a bad replace-all must be recoverable"
        );
    }

    #[test]
    fn ranged_replacements_with_different_lengths_undo_together() {
        let mut b = Buffer::from_text("ab12 cd34");
        assert_eq!(
            b.replace_ranges(&[(0..4, "12-ab".into()), (5..9, "34-cd".into())]),
            2
        );
        assert_eq!(b.rope.to_string(), "12-ab 34-cd");
        b.undo();
        assert_eq!(b.rope.to_string(), "ab12 cd34");
    }

    #[test]
    fn replace_all_on_no_matches_changes_nothing() {
        let mut b = Buffer::from_text("abc");
        assert_eq!(b.replace_all("zzz", "y"), 0);
        assert_eq!(b.rope.to_string(), "abc");
    }

    #[test]
    fn replace_current_only_fires_on_a_matching_selection() {
        let mut b = Buffer::from_text("find me");
        b.move_buffer_start(Move);
        for _ in 0..4 {
            b.move_right(Extend);
        }
        assert!(b.replace_current("find", "got"));
        assert_eq!(b.rope.to_string(), "got me");
        assert!(
            !b.replace_current("find", "x"),
            "selection no longer matches"
        );
    }

    #[test]
    fn replace_current_with_extra_cursors_replaces_only_the_match() {
        // Other selections of the same word, as Cmd-D leaves them.
        let mut b = Buffer::from_text("cat dog\ncat bird\ncat fish");
        b.move_buffer_start(Move);
        for _ in 0..3 {
            b.move_right(Extend);
        }
        b.add_cursor(8, 11);
        b.add_cursor(17, 20);
        assert!(b.replace_current("cat", "x"));
        assert_eq!(b.rope.to_string(), "x dog\ncat bird\ncat fish");
        assert_eq!(b.cursor_count(), 1);
        b.undo();
        assert_eq!(b.rope.to_string(), "cat dog\ncat bird\ncat fish");

        // Bare carets elsewhere get nothing typed at them either.
        let mut b = Buffer::from_text("cat dog\ncat bird");
        b.move_buffer_start(Move);
        for _ in 0..3 {
            b.move_right(Extend);
        }
        b.add_cursor(5, 5);
        b.add_cursor(12, 12);
        assert!(b.replace_current("cat", "x"));
        assert_eq!(b.rope.to_string(), "x dog\ncat bird");
        assert_eq!(b.cursor_count(), 1);
    }

    // ---- line operations -------------------------------------------------

    #[test]
    fn enter_carries_the_current_indentation() {
        let mut b = Buffer::from_text("    let x = 1;");
        b.move_buffer_end(Move);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "    let x = 1;\n    ");
    }

    #[test]
    fn enter_after_an_opening_brace_adds_a_level() {
        let mut b = Buffer::from_text("fn main() {");
        b.move_buffer_end(Move);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "fn main() {\n    ");
    }

    #[test]
    fn enter_between_braces_puts_the_closer_on_its_own_line() {
        let mut b = Buffer::from_text("fn main() {}");
        // Between the braces.
        for _ in 0..11 {
            b.move_right(Move);
        }
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "fn main() {\n    \n}");
        // And the caret lands on the blank middle line, not after the closer.
        assert_eq!(b.cursor_position(), (1, 4));
    }

    #[test]
    fn enter_respects_tab_indentation() {
        let mut b = Buffer::from_text("\tif x {");
        b.move_buffer_end(Move);
        b.insert_newline_indented();
        assert_eq!(
            b.rope.to_string(),
            "\tif x {\n\t\t",
            "should indent with tabs"
        );
    }

    #[test]
    fn enter_mid_line_does_not_add_a_level() {
        let mut b = Buffer::from_text("    { done }");
        b.move_line_end(Move);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "    { done }\n    ");
    }

    #[test]
    fn indent_and_outdent_a_selection() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        b.select_all();
        b.indent();
        assert_eq!(b.rope.to_string(), "    one\n    two\n    three\n");
        b.select_all();
        b.outdent();
        assert_eq!(b.rope.to_string(), "one\ntwo\nthree\n");
    }

    #[test]
    fn outdent_handles_partial_indentation() {
        let mut b = Buffer::from_text("  two spaces\n");
        b.outdent();
        assert_eq!(
            b.rope.to_string(),
            "two spaces\n",
            "should not refuse a short indent"
        );
        b.outdent();
        assert_eq!(
            b.rope.to_string(),
            "two spaces\n",
            "and should stop at zero"
        );
    }

    #[test]
    fn a_selection_ending_at_a_line_start_does_not_include_that_line() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        // Select "one\n" exactly.
        for _ in 0..4 {
            b.move_right(Extend);
        }
        b.indent();
        assert_eq!(
            b.rope.to_string(),
            "    one\ntwo\nthree\n",
            "dragging to the next line start should indent one line, not two"
        );
    }

    #[test]
    fn comment_toggles_as_a_block() {
        let mut b = Buffer::from_text("let a = 1;\nlet b = 2;\n");
        b.select_all();
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "// let a = 1;\n// let b = 2;\n");
        b.select_all();
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "let a = 1;\nlet b = 2;\n");
    }

    #[test]
    fn a_partly_commented_block_becomes_fully_commented() {
        let mut b = Buffer::from_text("// already\nnot yet\n");
        b.select_all();
        b.toggle_comment("//");
        assert_eq!(
            b.rope.to_string(),
            "// // already\n// not yet\n",
            "any uncommented line means the whole block gets commented"
        );
    }

    #[test]
    fn commenting_twice_restores_a_selection_that_ends_mid_line() {
        let mut b = Buffer::from_text("one\ntwo\nthree\n");
        b.select_range(0, "one\ntwo\nthr".len());
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "// one\n// two\n// three\n");
        assert_eq!(b.selected_text().as_deref(), Some("// one\n// two\n// thr"));
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "one\ntwo\nthree\n");
    }

    #[test]
    fn outdent_keeps_a_caret_inside_the_indent_on_its_line() {
        let mut b = Buffer::from_text("keep\n    foo");
        b.place_cursor("keep\n  ".len(), Move);
        b.outdent();
        assert_eq!(b.rope.to_string(), "keep\nfoo");
        assert_eq!(b.cursor_position(), (1, 0));
    }

    #[test]
    fn mixed_endings_stay_with_their_lines_when_lines_are_added() {
        let dir = scratch_dir("mixed");
        let path = dir.join("mixed.txt");
        std::fs::write(&path, "a\r\nb\nc\r\nd\n").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        b.place_cursor(2, Move); // start of "b"
        b.insert("X\n");
        b.save(None).expect("save");
        // Each old line keeps its ending; the new one takes the usual one
        // (a tie here, so LF).
        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nX\nb\nc\r\nd\n");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_failed_save_leaves_the_mixed_endings_where_they_were() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("mixed-failed");
        let path = dir.join("mixed.txt");
        std::fs::write(&path, "a\r\nb\r\nc\n").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        b.place_cursor(0, Move);
        b.insert("x\n");
        // Neither a replacement beside it nor a write in place can land.
        let mode = |p: &std::path::Path, m: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).expect("chmod")
        };
        mode(&path, 0o444);
        mode(&dir, 0o555);
        assert!(b.save(None).is_err(), "the save should fail");
        assert_eq!(std::fs::read(&path).unwrap(), b"a\r\nb\r\nc\n", "untouched");
        mode(&dir, 0o755);
        mode(&path, 0o644);
        b.save(None).expect("save");
        assert_eq!(std::fs::read(&path).unwrap(), b"x\r\na\r\nb\r\nc\n");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn undo_back_to_the_saved_text_is_not_unsaved() {
        let dir = scratch_dir("undo-saved");
        let path = dir.join("u.txt");
        std::fs::write(&path, "x").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        b.insert("a");
        b.save(None).expect("save");
        b.undo();
        assert!(b.is_dirty(), "the saved text had the a");
        b.redo();
        assert!(!b.is_dirty(), "redo is back at the saved text");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// A save ends the typing run: the keystroke after Cmd-S starts a new
    /// undo step, so one Undo lands on the saved text rather than before it.
    #[test]
    fn typing_after_save_is_its_own_undo_step() {
        let dir = scratch_dir("undo-after-save");
        let path = dir.join("u.txt");
        std::fs::write(&path, "").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        b.insert("a");
        b.save(None).expect("save");
        b.insert("b");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "a",
            "one undo is back at the saved text"
        );
        assert!(!b.is_dirty());
        // The same after a reload, which also puts the file's text in place.
        std::fs::write(&path, "ab").expect("external write");
        b.reload().expect("reload");
        b.insert("c");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "ab",
            "one undo is back at the reloaded text"
        );
        assert!(!b.is_dirty());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// The stamp is what `stat` said before the bytes were read, so a write
    /// that lands during the read leaves a stamp the file no longer matches
    /// and the next check reloads instead of trusting partial text.
    #[test]
    fn disk_stamp_is_taken_before_the_read() {
        let dir = scratch_dir("stamp-before-read");
        let path = dir.join("s.txt");
        std::fs::write(&path, "short").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        let read = Buffer::read_disk_with(&path, || {
            std::fs::write(&path, "a much longer text").expect("write during the read");
        })
        .expect("read");
        assert_ne!(
            read.stamp(),
            DiskStamp::of(&path).ok(),
            "the stamp predates the write, so the file reads as changed"
        );
        b.apply_disk(read);
        assert_eq!(b.rope.to_string(), "a much longer text");
        assert_eq!(b.disk_state(), DiskState::Changed);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn up_and_down_keep_the_column_on_screen_past_tabs() {
        let text = "\tab\nabcdefgh\n";
        let mut plain = Buffer::from_text(text);
        plain.place_cursor(1, Move); // after the tab, column 4 on screen
        plain.move_down(Move);
        assert_eq!(plain.cursor_position(), (1, 4));
        let mut wrapped = Buffer::from_text(text);
        wrapped.wrap = Some(80);
        wrapped.place_cursor(1, Move);
        wrapped.move_down(Move);
        assert_eq!(wrapped.cursor, plain.cursor, "the same with wrapping on");
    }

    #[test]
    fn comment_preserves_indentation() {
        let mut b = Buffer::from_text("    indented\n");
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "    // indented\n");
    }

    #[test]
    fn comment_skips_blank_lines() {
        let mut b = Buffer::from_text("a\n\nb\n");
        b.select_all();
        b.toggle_comment("//");
        assert_eq!(b.rope.to_string(), "// a\n\n// b\n");
    }

    #[test]
    fn duplicate_copies_the_line_below() {
        let mut b = Buffer::from_text("first\nsecond\n");
        b.duplicate_lines();
        assert_eq!(b.rope.to_string(), "first\nfirst\nsecond\n");
        // Repeating stacks, because the caret follows the copy.
        b.duplicate_lines();
        assert_eq!(b.rope.to_string(), "first\nfirst\nfirst\nsecond\n");
    }

    #[test]
    fn duplicate_works_on_a_last_line_without_a_newline() {
        let mut b = Buffer::from_text("only");
        b.duplicate_lines();
        // The file had no trailing newline, and duplicating a line is not a
        // reason to silently give it one.
        assert_eq!(b.rope.to_string(), "only\nonly");
    }

    #[test]
    fn move_line_down_and_back_is_identity() {
        let mut b = Buffer::from_text("a\nb\nc\n");
        b.move_lines(true);
        assert_eq!(b.rope.to_string(), "b\na\nc\n");
        b.move_lines(false);
        assert_eq!(b.rope.to_string(), "a\nb\nc\n");
    }

    #[test]
    fn move_line_carries_the_cursor() {
        let mut b = Buffer::from_text("a\nb\nc\n");
        b.goto_line(1); // on "b"
        b.move_lines(true);
        assert_eq!(b.rope.to_string(), "a\nc\nb\n");
        assert_eq!(
            b.cursor_position().0,
            2,
            "cursor should follow the moved line"
        );
    }

    #[test]
    fn move_line_refuses_past_the_edges() {
        let mut b = Buffer::from_text("a\nb\n");
        b.goto_line(0);
        b.move_lines(false);
        assert_eq!(
            b.rope.to_string(),
            "a\nb\n",
            "cannot move the first line up"
        );
        b.goto_line(1);
        // The last text line stays last; the empty line after the final
        // newline is not something to move past.
        for _ in 0..3 {
            b.move_lines(true);
        }
        assert_eq!(b.rope.to_string(), "a\nb\n");
    }

    #[test]
    fn move_line_survives_a_missing_trailing_newline() {
        let mut b = Buffer::from_text("a\nb");
        b.goto_line(0);
        b.move_lines(true);
        assert_eq!(
            b.rope.to_string(),
            "b\na",
            "must not gain or lose a newline"
        );
    }

    #[test]
    fn goto_line_clamps() {
        let mut b = Buffer::from_text("a\nb\nc\n");
        b.goto_line(1);
        assert_eq!(b.cursor_position(), (1, 0));
        b.goto_line(9999);
        assert_eq!(b.cursor_position().0, b.rope.len_lines() - 1);
    }

    #[test]
    fn line_operations_are_undoable_in_one_step() {
        let mut b = Buffer::from_text("one\ntwo\n");
        b.select_all();
        b.indent();
        assert_eq!(b.rope.to_string(), "    one\n    two\n");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "one\ntwo\n",
            "indent should undo as one step"
        );
    }

    // ---- undo ------------------------------------------------------------

    #[test]
    fn undo_restores_the_previous_state() {
        let mut b = Buffer::from_text("start");
        b.move_buffer_end(Move);
        b.insert(" more");
        assert_eq!(b.rope.to_string(), "start more");

        assert!(b.undo());
        assert_eq!(b.rope.to_string(), "start");
        assert_eq!(b.cursor(), 5, "cursor should come back too");

        assert!(b.redo());
        assert_eq!(b.rope.to_string(), "start more");
    }

    #[test]
    fn undo_on_an_empty_history_is_a_no_op() {
        let mut b = Buffer::from_text("x");
        assert!(!b.undo());
        assert!(!b.redo());
        assert_eq!(b.rope.to_string(), "x");
    }

    #[test]
    fn a_new_edit_clears_the_redo_stack() {
        let mut b = Buffer::from_text("");
        b.insert("a");
        b.undo();
        b.insert("b");
        assert!(!b.redo(), "redo should be gone after a divergent edit");
        assert_eq!(b.rope.to_string(), "b");
    }

    #[test]
    fn rapid_typing_coalesces_into_one_undo_step() {
        let mut b = Buffer::from_text("");
        for c in "hello".chars() {
            b.insert(&c.to_string());
        }
        assert_eq!(b.rope.to_string(), "hello");
        // All five inserts happened well inside the coalesce window, so one
        // undo should take the whole run.
        assert!(b.undo());
        assert_eq!(
            b.rope.to_string(),
            "",
            "undo stepped one character at a time"
        );
    }

    #[test]
    fn paste_is_its_own_undo_step() {
        let mut b = Buffer::from_text("");
        for c in "value".chars() {
            b.insert(&c.to_string());
        }
        b.insert(" = pasted;");
        b.insert("y");
        assert_eq!(b.rope.to_string(), "value = pasted;y");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "value = pasted;",
            "typing after a paste"
        );
        b.undo();
        assert_eq!(b.rope.to_string(), "value", "the paste on its own");
        b.undo();
        assert_eq!(b.rope.to_string(), "");
    }

    #[test]
    fn a_newline_is_its_own_undo_step() {
        let mut b = Buffer::from_text("");
        for c in "abc".chars() {
            b.insert(&c.to_string());
        }
        b.insert_newline_indented();
        b.insert("d");
        assert_eq!(b.rope.to_string(), "abc\nd");
        b.undo();
        assert_eq!(b.rope.to_string(), "abc\n");
        b.undo();
        assert_eq!(b.rope.to_string(), "abc", "Return undoes on its own");
        b.undo();
        assert_eq!(b.rope.to_string(), "");
    }

    #[test]
    fn a_newline_between_brackets_is_one_undo_step() {
        let mut b = Buffer::from_text("{}");
        b.place_cursor(1, Move);
        b.insert_newline_indented();
        assert_eq!(b.rope.to_string(), "{\n    \n}");
        assert_eq!(b.cursor_position(), (1, 4));
        b.undo();
        assert_eq!(b.rope.to_string(), "{}");
        assert!(!b.can_undo());
    }

    #[test]
    fn a_new_word_starts_a_new_undo_step() {
        let mut b = Buffer::from_text("");
        for c in "hello world".chars() {
            b.insert(&c.to_string());
        }
        b.undo();
        assert_eq!(b.rope.to_string(), "hello ");
        b.undo();
        assert_eq!(b.rope.to_string(), "");
        assert!(!b.can_undo());
    }

    #[test]
    fn an_auto_closed_pair_types_like_one_character() {
        let mut b = Buffer::from_text("");
        for c in "f(".chars() {
            b.insert_char_paired(c);
        }
        b.insert_char_paired('x');
        assert_eq!(b.rope.to_string(), "f(x)");
        b.undo();
        assert_eq!(b.rope.to_string(), "f()", "x starts a word");
        b.undo();
        assert_eq!(b.rope.to_string(), "", "f and the pair are one run");
    }

    #[test]
    fn an_input_method_commit_is_one_undo_step() {
        // A composition lives outside the buffer until it is committed, and
        // then arrives as one insert.
        let mut b = Buffer::from_text("");
        b.insert("a");
        b.insert("日本語");
        assert_eq!(b.rope.to_string(), "a日本語");
        b.undo();
        assert_eq!(b.rope.to_string(), "a");
        b.redo();
        assert_eq!(b.rope.to_string(), "a日本語");
    }

    /// What a save leaves: the text on disk, nothing unsaved.
    fn mark_saved(b: &mut Buffer) {
        b.saved = Some(b.rope.clone());
        b.dirty = false;
    }

    #[test]
    fn undo_and_redo_survive_a_journal_round_trip() {
        use crate::text::undo_journal::{decode, encode};
        let mut b = Buffer::from_text("one\n");
        b.insert("été ");
        b.last_edit = None;
        b.place_cursor(b.rope.len_bytes(), Move);
        b.insert("two\n");
        b.last_edit = None;
        b.insert("three\n");
        b.undo();
        mark_saved(&mut b);
        let (undo, redo) = b.undo_steps();
        assert_eq!((undo.len(), redo.len()), (2, 1));
        let bytes = encode(&b.rope, &undo, &redo);

        // Opened again: its own rope, the same text.
        let mut fresh = Buffer::from_text(&b.rope.to_string());
        mark_saved(&mut fresh);
        let base = fresh.rope.clone();
        let journal = decode(&bytes, &base).unwrap();
        let rev = fresh.undo_rev();
        assert!(fresh.adopt_undo(journal, &base));
        assert_ne!(fresh.undo_rev(), rev, "taking a journal moves the count");
        assert_eq!((fresh.undo_len(), fresh.redo_len()), (2, 1));
        assert!(!fresh.is_dirty());
        assert_eq!(fresh.rope.to_string(), b.rope.to_string());
        // The caret is the document's own, not the journal's.
        assert_eq!(fresh.cursor(), 0);
        fresh.place_cursor(b.cursor(), Move);

        for _ in 0..2 {
            assert!(b.undo() && fresh.undo());
            assert_eq!(fresh.rope.to_string(), b.rope.to_string());
            assert_eq!(fresh.cursor(), b.cursor());
            assert!(fresh.is_dirty());
        }
        assert_eq!(fresh.rope.to_string(), "one\n");
        for _ in 0..3 {
            assert!(b.redo() && fresh.redo());
            assert_eq!(fresh.rope.to_string(), b.rope.to_string());
            assert_eq!(fresh.cursor(), b.cursor());
        }
        assert_eq!(fresh.rope.to_string(), "été one\ntwo\nthree\n");
        assert!(fresh.undo());
        assert!(!fresh.is_dirty(), "back at the saved text");
    }

    #[test]
    fn a_journal_is_only_taken_by_an_untouched_document() {
        let journal = || Journal {
            undo: vec![Step {
                rope: Rope::from_text("before"),
                cursors: Cursors::default(),
            }],
            redo: Vec::new(),
        };
        let mut b = Buffer::from_text("text");
        mark_saved(&mut b);
        let base = b.rope.clone();
        assert!(
            !b.adopt_undo(journal(), &Rope::from_text("other")),
            "a different text"
        );
        b.insert("x");
        assert!(!b.adopt_undo(journal(), &base), "unsaved changes");
        b.undo();
        assert!(!b.is_dirty());
        assert!(!b.adopt_undo(journal(), &base), "something to redo");
        let mut b = Buffer::from_text("text");
        b.insert("x");
        mark_saved(&mut b);
        let base = b.rope.clone();
        assert!(!b.adopt_undo(journal(), &base), "something to undo");
        let mut frozen = Buffer::from_text("text");
        frozen.set_frozen(true);
        let base = frozen.rope.clone();
        assert!(
            !frozen.adopt_undo(journal(), &base),
            "a version from history"
        );
        assert_eq!(frozen.undo_len(), 0);
        let mut b = Buffer::from_text("text");
        let base = Rope::from_text("text");
        assert!(
            b.adopt_undo(journal(), &base),
            "the same text, another rope"
        );
        assert_eq!(b.undo_len(), 1);
    }

    #[test]
    fn undo_stack_is_capped() {
        let dir = scratch_dir("undo-cap");
        let path = dir.join("u.txt");
        std::fs::write(&path, "").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        for _ in 0..UNDO_LIMIT + 50 {
            b.insert("\n");
        }
        assert_eq!(b.undo_stack.len(), UNDO_LIMIT);
        b.save(None).expect("save");
        let mut undone = 0;
        while b.undo() {
            undone += 1;
            assert!(b.is_dirty());
        }
        assert_eq!(undone, UNDO_LIMIT);
        assert_eq!(b.rope.len_bytes(), 50, "the oldest steps were dropped");
        while b.redo() {}
        assert!(!b.is_dirty(), "redo is back at the saved text");
        assert_eq!(b.undo_stack.len(), UNDO_LIMIT);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn inserts_and_deletes_are_separate_undo_steps() {
        let mut b = Buffer::from_text("");
        b.insert("abc");
        b.backspace();
        assert_eq!(b.rope.to_string(), "ab");
        b.undo();
        assert_eq!(b.rope.to_string(), "abc", "delete should undo on its own");
        b.undo();
        assert_eq!(b.rope.to_string(), "");
    }

    #[test]
    fn movement_breaks_a_coalescing_run() {
        let mut b = Buffer::from_text("");
        b.insert("ab");
        b.move_left(Move);
        b.insert("X");
        assert_eq!(b.rope.to_string(), "aXb");
        b.undo();
        assert_eq!(
            b.rope.to_string(),
            "ab",
            "the insert after a move should be its own step"
        );
    }

    // ---- files -----------------------------------------------------------

    #[test]
    fn dirty_tracks_unsaved_edits() {
        let mut b = Buffer::from_text("x");
        assert!(!b.is_dirty());
        b.insert("y");
        assert!(b.is_dirty());
    }

    #[test]
    fn save_without_a_path_is_an_error_not_a_panic() {
        let mut b = Buffer::from_text("x");
        assert!(b.save(None).is_err());
    }

    #[test]
    fn open_canonicalises_the_path() {
        let dir = std::env::temp_dir().join("caio-canon-tests");
        std::fs::create_dir_all(dir.join("sub")).expect("mkdir");
        let real = dir.join("sub/file.txt");
        std::fs::write(&real, "x").expect("write");

        // The same file by an awkward route.
        let messy = dir.join("sub/../sub/./file.txt");
        let a = Buffer::open(&real).expect("open");
        let b = Buffer::open(&messy).expect("open");
        assert_eq!(
            a.path, b.path,
            "two routes to one file must produce one identity, or they open two tabs"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn round_trips_through_a_file() {
        let dir = std::env::temp_dir().join("crc-tests");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("roundtrip.txt");

        let mut b = Buffer::from_text("hello\nfile\n");
        b.save(Some(&path)).expect("save");
        assert!(!b.is_dirty(), "saving should clear the dirty flag");

        let reopened = Buffer::open(&path).expect("open");
        assert_eq!(reopened.rope.to_string(), "hello\nfile\n");
        // Canonical, not as-given: on macOS /var is a symlink to /private/var.
        let canonical = std::fs::canonicalize(&path).expect("canonicalize");
        assert_eq!(reopened.path.as_deref(), Some(canonical.as_path()));

        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn opened_crlf_file_edits_with_lf_and_saves_crlf() {
        let dir = std::env::temp_dir().join(format!(
            "caio-crlf-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("notes.txt");
        std::fs::write(&path, b"one\r\ntwo\r\n").unwrap();
        let mut buffer = Buffer::open(&path).unwrap();
        assert_eq!(buffer.rope.to_string(), "one\ntwo\n");
        buffer.place_cursor(3, Move);
        buffer.insert_newline_indented();
        buffer.insert("new");
        buffer.save(None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"one\r\nnew\r\ntwo\r\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn utf16_and_legacy_save_keep_their_encoding() {
        let dir = std::env::temp_dir().join(format!(
            "caio-enc-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let utf16 = dir.join("utf16.txt");
        std::fs::write(&utf16, b"\xff\xfeA\0\r\0\n\0").unwrap();
        let mut buffer = Buffer::open(&utf16).unwrap();
        assert_eq!(buffer.rope.to_string(), "A\n");
        buffer.insert("B");
        buffer.save(None).unwrap();
        assert_eq!(std::fs::read(&utf16).unwrap(), b"\xff\xfeB\0A\0\r\0\n\0");
        let legacy = dir.join("legacy.txt");
        std::fs::write(&legacy, b"caf\xe9\r\n").unwrap();
        let mut buffer = Buffer::open(&legacy).unwrap();
        assert_eq!(buffer.rope.to_string(), "café\n");
        buffer.insert("X");
        buffer.save(None).unwrap();
        assert_eq!(std::fs::read(&legacy).unwrap(), b"Xcaf\xe9\r\n");
        buffer.insert("😀");
        assert_eq!(
            buffer.save(None).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert_eq!(std::fs::read(&legacy).unwrap(), b"Xcaf\xe9\r\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn in_place_save_shrinks_and_grows_the_same_inode() {
        let dir = scratch_dir("in-place");
        let path = dir.join("linked.txt");
        std::fs::write(&path, "a long first version\n").expect("write");
        std::fs::hard_link(&path, dir.join("other")).expect("link");
        let mut b = Buffer::open(&path).expect("open");
        b.select_range(0, b.rope.len_bytes());
        b.insert("short\n");
        b.save(None).expect("save");
        assert_eq!(
            std::fs::read_to_string(dir.join("other")).unwrap(),
            "short\n"
        );
        b.insert("and now a much longer text than before\n");
        b.save(None).expect("save");
        assert_eq!(
            std::fs::read_to_string(dir.join("other")).unwrap(),
            "short\nand now a much longer text than before\n"
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_writable_file_in_a_locked_folder_still_saves() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch_dir("locked");
        let path = dir.join("notes.txt");
        std::fs::write(&path, "old").expect("write");
        let mut b = Buffer::open(&path).expect("open");
        b.insert("new ");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).expect("chmod");
        let saved = b.save(None);
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        saved.expect("save in place");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new old");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn recovered_text_asks_before_replacing_a_file_changed_since() {
        let dir = scratch_dir("recovered");
        let path = dir.join("draft.txt");
        std::fs::write(&path, "before the crash").expect("write");
        let at_crash = DiskStamp::of(&path).unwrap();
        assert_eq!(DiskStamp::decode(&at_crash.encode()), Some(at_crash));
        let mut quiet = Buffer::recovered(Some(path.clone()), "restored", Some(at_crash));
        assert_eq!(quiet.disk_state(), DiskState::Unchanged);
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(&path, "written by another program").expect("write");
        let mut b = Buffer::recovered(Some(path.clone()), "restored", Some(at_crash));
        assert_ne!(
            b.disk_state(),
            DiskState::Unchanged,
            "the change is flagged"
        );
        let refused = b.save(None).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "written by another program"
        );
        b.save_overwriting(None).expect("overwrite");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "restored");
        let _ = quiet.save(None);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    /// A recovered file whose folder is gone too: saving makes the folder
    /// again, and when it cannot, says which one.
    #[test]
    fn saving_recovered_text_makes_the_folder_it_was_in() {
        let dir = scratch_dir("recovered-folder");
        let path = dir.join("gone/deeper/notes.txt");
        let mut b = Buffer::recovered(Some(path.clone()), "back", None);
        assert!(b.is_dirty());
        b.save(None).expect("save");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "back");
        assert!(!b.is_dirty());

        // A file where a folder should be.
        std::fs::write(dir.join("blocker"), "").expect("write");
        let blocked = dir.join("blocker/inside/notes.txt");
        let mut b = Buffer::recovered(Some(blocked), "back", None);
        let error = b.save(None).unwrap_err().to_string();
        assert!(
            error.contains(&dir.join("blocker/inside").display().to_string()),
            "{error}"
        );

        // Only a recovered document: a new one is not given folders.
        let mut fresh = Buffer::from_text("new");
        assert!(fresh.save(Some(&dir.join("none/notes.txt"))).is_err());
        assert!(!dir.join("none").exists());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn save_preserves_mode_links_and_symlink_destination() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = std::env::temp_dir().join(format!(
            "caio-save-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("mkdir");
        let path = dir.join("script.sh");
        std::fs::write(&path, "old").expect("write");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let link = dir.join("shortcut");
        symlink(&path, &link).expect("symlink");
        let mut buffer = Buffer::open(&link).expect("open link");
        buffer.insert("new");
        buffer.save(None).expect("save");
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::metadata(&path).expect("stat").permissions().mode() & 0o777,
            0o755
        );
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "newold");

        let sibling = dir.join("second-name");
        std::fs::hard_link(&path, &sibling).expect("hard link");
        buffer.insert("!");
        buffer.save(None).expect("save linked file");
        assert_eq!(
            std::fs::read_to_string(&sibling).expect("read sibling"),
            "new!old"
        );
        assert_eq!(
            std::fs::metadata(&path).expect("stat").ino(),
            std::fs::metadata(&sibling).expect("stat").ino()
        );
        let mut other = Buffer::from_text("saved as a link");
        other.save(Some(&link)).expect("save as symlink");
        assert!(
            std::fs::symlink_metadata(&link)
                .expect("link")
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            std::fs::read_to_string(&sibling).expect("read sibling"),
            "saved as a link"
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn save_rejects_external_changes_and_keeps_the_buffer_dirty() {
        let dir = std::env::temp_dir().join(format!(
            "caio-conflict-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("mkdir");
        let path = dir.join("notes.txt");
        std::fs::write(&path, "old").expect("write");
        let mut buffer = Buffer::open(&path).expect("open");
        buffer.insert("mine");
        std::fs::write(&path, "theirs").expect("external write");
        assert_eq!(
            buffer.save(None).expect_err("conflict").kind(),
            std::io::ErrorKind::AlreadyExists
        );
        assert!(buffer.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "theirs");
        // The user saw the conflict and chose their copy.
        buffer.save_overwriting(None).expect("overwrite");
        assert!(!buffer.is_dirty());
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "mineold");
        assert_eq!(buffer.disk_state(), DiskState::Unchanged);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "caio-{tag}-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).expect("mkdir");
        dir
    }

    /// A file written by something else makes the buffer say so, and the
    /// buffer's own save does not.
    #[test]
    fn disk_state_sees_other_writers_but_not_its_own() {
        let dir = scratch_dir("stamp");
        let path = dir.join("notes.txt");
        std::fs::write(&path, "one\n").expect("write");
        let mut buffer = Buffer::open(&path).expect("open");
        assert_eq!(buffer.disk_state(), DiskState::Unchanged);

        buffer.insert("x");
        buffer.save(None).expect("save");
        assert_eq!(
            buffer.disk_state(),
            DiskState::Unchanged,
            "own save is not a change"
        );

        // Same length, so only the modification time can tell. Push it into
        // the future rather than sleeping past the timestamp resolution.
        std::fs::write(&path, "yone\n").expect("external write");
        let file = std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open");
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(2)),
        )
        .expect("touch");
        assert_eq!(buffer.disk_state(), DiskState::Changed);

        std::fs::remove_file(&path).expect("rm");
        assert_eq!(buffer.disk_state(), DiskState::Missing);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn reload_takes_the_disk_text_and_keeps_the_old_one_under_undo() {
        let dir = scratch_dir("reload");
        let path = dir.join("notes.txt");
        std::fs::write(&path, "alpha\nbeta\ngamma\n").expect("write");
        let mut buffer = Buffer::open(&path).expect("open");
        buffer.place_cursor(17, Motion::Move);
        assert_eq!(buffer.cursor(), 17);

        std::fs::write(&path, "alpha\n").expect("external write");
        buffer.reload().expect("reload");
        assert_eq!(buffer.rope.to_string(), "alpha\n");
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.disk_state(), DiskState::Unchanged);
        assert!(
            buffer.cursor() <= buffer.rope.len_bytes(),
            "caret clamped to the shorter text"
        );

        assert!(buffer.undo(), "the reload is one undo step");
        assert_eq!(buffer.rope.to_string(), "alpha\nbeta\ngamma\n");
        assert!(buffer.is_dirty(), "the old text is now an unsaved change");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_deleted_file_makes_the_buffer_dirty_and_save_recreates_it() {
        let dir = scratch_dir("missing");
        let path = dir.join("notes.txt");
        std::fs::write(&path, "keep me").expect("write");
        let mut buffer = Buffer::open(&path).expect("open");
        std::fs::remove_file(&path).expect("rm");
        assert_eq!(buffer.disk_state(), DiskState::Missing);
        buffer.note_missing_on_disk();
        assert!(buffer.is_dirty());
        assert_eq!(
            buffer.save(None).expect_err("gone").kind(),
            std::io::ErrorKind::NotFound
        );
        buffer.save_overwriting(None).expect("recreate");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "keep me");
        assert!(!buffer.is_dirty());
        assert_eq!(buffer.disk_state(), DiskState::Unchanged);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn horizontal_scroll_stops_at_the_longest_visible_line() {
        let mut b = Buffer::from_text("short\nalso short\n");
        b.scroll_columns_by(500, 10);
        assert_eq!(
            b.scroll_column, 10,
            "should stop at the longest line in view, not drift into nothing"
        );
        b.scroll_columns_by(-500, 10);
        assert_eq!(b.scroll_column, 0);
    }

    /// The "scrolled past the end" that would not reproduce. The clamp was
    /// correct at every size it was probed at, because it only ran while
    /// scrolling: what it missed was the limit moving with no scroll at all.
    #[test]
    fn the_view_cannot_be_left_past_the_end_by_growing_or_by_deleting() {
        let text: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let mut b = Buffer::from_text(&text);
        let lines = b.rope.len_lines();

        // Scroll to the bottom of a 20-row view, then make it 50 rows tall.
        b.scroll_by(1000, 20);
        assert_eq!(b.scroll_line, lines - 20);
        b.clamp_scroll(50, 80);
        assert_eq!(
            b.scroll_line,
            lines - 50,
            "no blank rows under the last line"
        );

        // At the bottom again, delete most of the file from under the view.
        b.scroll_by(1000, 20);
        b.select_all();
        b.insert("one\ntwo\n");
        b.clamp_scroll(20, 80);
        assert_eq!(b.scroll_line, 0);
    }

    #[test]
    fn a_file_past_the_limit_opens_read_only_and_refuses_every_edit() {
        let dir = std::env::temp_dir().join(format!("crc-big-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.txt");
        std::fs::write(&path, "one\ntwo\nthree\n").unwrap();

        let mut small = Buffer::open_with_limits(path.clone(), 100, 1000).unwrap();
        assert!(!small.is_read_only());
        small.insert("x");
        assert!(small.is_dirty());

        let mut big = Buffer::open_with_limits(path.clone(), 4, 1000).unwrap();
        assert!(big.is_read_only());
        let before = big.rope.to_string();
        big.insert("x");
        big.backspace();
        big.select_all();
        big.delete_forward();
        big.indent();
        big.toggle_comment("//");
        big.duplicate_lines();
        assert_eq!(big.replace_all("one", "1"), 0);
        assert!(!big.undo());
        assert_eq!(big.rope.to_string(), before);
        assert!(!big.is_dirty());

        let refused = Buffer::open_with_limits(path.clone(), 4, 8)
            .err()
            .expect("over the cap");
        assert_eq!(refused.kind(), std::io::ErrorKind::FileTooLarge);
        assert!(refused.to_string().contains("big.txt"), "{refused}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A version from history: every edit and save refused, but its text
    /// moves through `show_text`, as one edit, with the caret clamped.
    #[test]
    fn a_frozen_document_refuses_edits_and_takes_a_version_as_one_edit() {
        let mut b = Buffer::generated("notes.txt @ abc1234", "txt", "one\ntwo\nthree\n");
        b.set_frozen(true);
        b.drain_edits();
        b.goto_line(2);
        b.insert("x");
        b.backspace();
        b.select_all();
        b.delete_forward();
        assert!(!b.undo());
        assert_eq!(b.rope.to_string(), "one\ntwo\nthree\n");
        assert!(
            b.save(Some(std::path::Path::new("/nonexistent/never.txt")))
                .is_err()
        );
        assert!(!b.is_dirty());
        assert!(!b.has_pending_edits());

        b.scroll_line = 2;
        b.show_text("one\nTWO\r\n", None, 2, 9);
        assert_eq!(b.rope.to_string(), "one\nTWO\n", "line breaks as kept");
        let edits = b.drain_edits().expect("an edit, not a full parse");
        assert_eq!(
            edits,
            [crate::ide::diff::prefix_suffix_edit("one\ntwo\nthree\n", "one\nTWO\n").unwrap()]
        );
        // Line 2 is the empty last line now; the column is clamped to it.
        assert_eq!(b.cursor_position(), (2, 0));
        assert_eq!(b.selection(), None);
        assert_eq!(b.scroll_line, 2);
        b.show_text("solo", None, 1, 3);
        assert_eq!(b.cursor_position(), (0, 3));
        assert_eq!(b.scroll_line, 0);
        b.drain_edits();
        b.show_text("solo", None, 0, 2);
        assert!(!b.has_pending_edits(), "the same text is no edit");
        assert!(!b.can_undo() && !b.is_dirty());
        assert!(b.is_frozen());
    }

    /// A version that changes two places far apart, with the diff the
    /// history worker made: an edit for each, not one across the middle.
    #[test]
    fn a_version_with_its_diff_is_an_edit_per_change() {
        let old = "a\nb\n\u{65e5}\nd\ne\nf\n";
        let new = "a\nB\n\u{65e5}\nd\ne\n";
        let mut b = Buffer::generated("notes.txt @ abc1234", "txt", old);
        b.set_frozen(true);
        b.drain_edits();
        let changes = crate::ide::diff::changes(old, new);
        assert_eq!(changes.len(), 2);
        b.show_text(new, Some(&changes), 0, 0);
        assert_eq!(b.rope.to_string(), new);
        let edits = b.drain_edits().expect("edits, not a full parse");
        assert_eq!(
            edits,
            [
                // Line 1, whole, in the text as it was.
                Edit {
                    start_byte: 2,
                    old_end_byte: 4,
                    new_end_byte: 4,
                    start_point: (1, 0),
                    old_end_point: (2, 0),
                    new_end_point: (2, 0),
                },
                // Line 5, gone, past the three-byte character.
                Edit {
                    start_byte: 12,
                    old_end_byte: 14,
                    new_end_byte: 12,
                    start_point: (5, 0),
                    old_end_point: (6, 0),
                    new_end_point: (5, 0),
                },
            ]
        );
        // A diff of other texts is not replayed: one edit over what differs.
        b.show_text(old, Some(&changes), 0, 0);
        assert_eq!(
            b.drain_edits().expect("an edit"),
            [crate::ide::diff::prefix_suffix_edit(new, old).unwrap()]
        );
        // Nor is a diff past either end.
        let wrong = crate::ide::diff::changes("x\n", &format!("{old}g\nh\n"));
        b.show_text(new, Some(&wrong), 0, 0);
        assert_eq!(
            b.drain_edits().expect("an edit"),
            [crate::ide::diff::prefix_suffix_edit(old, new).unwrap()]
        );
        // No newline at the end, on either side.
        let (old, new) = ("one\ntwo", "one\nTWO\nthree");
        b.show_text(old, None, 0, 0);
        b.drain_edits();
        b.show_text(new, Some(&crate::ide::diff::changes(old, new)), 0, 0);
        assert_eq!(
            b.drain_edits().expect("an edit"),
            [crate::ide::diff::prefix_suffix_edit(old, new).unwrap()]
        );
    }

    /// A version restored from history: one undo step whatever was typed
    /// just before it, unsaved, nothing written, the caret where it was
    /// asked for, and undo and redo between the two texts.
    #[test]
    fn a_restored_version_is_one_undo_step_and_writes_nothing() {
        let dir = std::env::temp_dir().join(format!(
            "crc-restore-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("menu.txt");
        std::fs::write(&path, b"soup\r\nsalad\r\n").unwrap();
        let mut b = Buffer::open(&path).unwrap();
        b.goto_line(1);
        b.insert("x");
        b.insert("y");
        b.drain_edits();
        let typed = b.rope.to_string();
        assert_eq!(typed, "soup\nxysalad\n");
        // A commit's text with Windows line breaks and wide characters.
        let version = "soup\r\n\u{65e5}\u{672c} bread\r\nsalad\r\ncr\u{e8}me\r\n";
        assert!(b.restore_text(version, 1, 2));
        assert_eq!(
            b.rope.to_string(),
            "soup\n\u{65e5}\u{672c} bread\nsalad\ncr\u{e8}me\n"
        );
        assert!(b.is_dirty());
        assert_eq!(std::fs::read(&path).unwrap(), b"soup\r\nsalad\r\n");
        // Two characters into the line, past the three-byte ones.
        assert_eq!(b.cursor_position(), (1, 2));
        assert_eq!(b.cursor(), "soup\n".len() + 6);
        assert_eq!(b.selection(), None);
        let edits = b.drain_edits().expect("an edit, not a full parse");
        assert_eq!(edits.len(), 1);
        // Typing after it is a step of its own.
        b.insert("z");
        assert!(b.undo());
        assert!(b.undo(), "the restore");
        assert_eq!(b.rope.to_string(), typed, "the text from before it");
        assert!(b.is_dirty(), "still the typed text, not the file's");
        assert!(b.redo());
        assert_eq!(
            b.rope.to_string(),
            "soup\n\u{65e5}\u{672c} bread\nsalad\ncr\u{e8}me\n"
        );
        // A line and a column past the end are clamped.
        assert!(b.restore_text("one", 9, 9));
        assert_eq!(b.cursor_position(), (0, 3));
        // The text it already has is no edit, and not an undo step.
        b.drain_edits();
        let steps = b.undo_stack.len();
        assert!(!b.restore_text("one", 0, 0));
        assert_eq!(b.undo_stack.len(), steps);
        assert!(!b.has_pending_edits());
        assert_eq!(std::fs::read(&path).unwrap(), b"soup\r\nsalad\r\n");
        // The file's own text again: nothing unsaved, saved with its CRLF.
        assert!(b.restore_text("soup\r\nsalad\r\n", 0, 0));
        assert!(!b.is_dirty(), "the file's own text");
        assert!(b.restore_text("soup\nbread\n", 1, 0));
        b.save(None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"soup\r\nbread\r\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Edits refused, a version is refused too.
    #[test]
    fn a_locked_document_takes_no_restore() {
        let mut b = Buffer::generated("notes.txt @ abc1234", "txt", "one\n");
        b.set_frozen(true);
        assert!(!b.restore_text("two\n", 0, 0));
        assert_eq!(b.rope.to_string(), "one\n");
        assert!(!b.can_undo() && !b.is_dirty());
    }

    /// The real cap, on a sparse file: refused from its size alone, so the
    /// test reads nothing and costs nothing.
    #[test]
    fn a_file_past_two_gigabytes_is_refused_before_it_is_read() {
        let dir = std::env::temp_dir().join(format!("crc-huge-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("huge.bin.txt");
        std::fs::File::create(&path)
            .unwrap()
            .set_len(MAX_OPEN_BYTES + 1)
            .unwrap();
        let refused = Buffer::open(&path).err().expect("refused");
        assert_eq!(refused.kind(), std::io::ErrorKind::FileTooLarge);
        assert!(refused.to_string().contains("2.0 GB"), "{refused}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sizes_read_the_way_people_say_them() {
        assert_eq!(human_size(READ_ONLY_BYTES), "512 MB");
        assert_eq!(human_size(MAX_OPEN_BYTES), "2.0 GB");
        assert_eq!(human_size(1), "1 byte");
        assert_eq!(human_size(8), "8 bytes");
        assert_eq!(human_size(3000), "3 KB");
    }

    #[test]
    fn a_trackpad_scrolls_by_parts_of_a_line_and_stops_at_both_ends() {
        let text: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let mut b = Buffer::from_text(&text);
        let max = b.rope.len_lines() - 20;

        b.scroll_smooth_by(0.25, 20);
        b.scroll_smooth_by(0.5, 20);
        assert_eq!((b.scroll_line, b.scroll_fraction), (0, 0.75));
        b.scroll_smooth_by(0.5, 20);
        assert_eq!(b.scroll_line, 1);
        assert!((b.scroll_fraction - 0.25).abs() < 1e-6);

        b.scroll_smooth_by(-5.0, 20);
        assert_eq!((b.scroll_line, b.scroll_fraction), (0, 0.0));
        b.scroll_smooth_by(1000.5, 20);
        assert_eq!(
            (b.scroll_line, b.scroll_fraction),
            (max, 0.0),
            "nothing below the end"
        );

        // Whole-line scrolling keeps the fraction, except at the end.
        b.scroll_to(10, 20);
        b.scroll_smooth_by(0.5, 20);
        b.scroll_by(3, 20);
        assert_eq!((b.scroll_line, b.scroll_fraction), (13, 0.5));
        b.scroll_by(1000, 20);
        assert_eq!((b.scroll_line, b.scroll_fraction), (max, 0.0));
    }

    #[test]
    fn a_caret_on_a_partly_hidden_top_line_brings_it_fully_into_view() {
        let text: String = (0..100).map(|n| format!("line {n}\n")).collect();
        let mut b = Buffer::from_text(&text);
        b.scroll_smooth_by(10.5, 20);
        b.goto_line(12);
        b.scroll_to_cursor(20, 80);
        assert_eq!(
            (b.scroll_line, b.scroll_fraction),
            (10, 0.5),
            "caret already in view"
        );
        b.goto_line(10);
        b.scroll_to_cursor(20, 80);
        assert_eq!((b.scroll_line, b.scroll_fraction), (10, 0.0));
    }

    #[test]
    fn scrolling_down_off_a_long_line_does_not_leave_a_blank_view() {
        let mut text = format!("{}\n", "x".repeat(300));
        text.push_str(&"short\n".repeat(50));
        let mut b = Buffer::from_text(&text);

        b.scroll_columns_by(250, 10);
        assert_eq!(b.scroll_column, 250);
        // Down past the long line: every visible line is now 5 characters.
        b.scroll_by(20, 10);
        b.clamp_scroll(10, 80);
        assert_eq!(
            b.scroll_column, 0,
            "250 columns right of `short` is nothing at all"
        );

        // On the long line itself the limit is its end at the right edge,
        // not its end at the left edge with an empty view after it.
        b.scroll_by(-1000, 10);
        b.scroll_columns_by(1000, 10);
        b.clamp_scroll(10, 80);
        assert_eq!(b.scroll_column, 300 - 79);
    }

    #[test]
    fn a_trackpad_scrolls_sideways_by_parts_of_a_column() {
        let mut text = format!("{}\n", "x".repeat(300));
        text.push_str(&"short\n".repeat(50));
        let mut b = Buffer::from_text(&text);

        b.scroll_columns_smooth_by(0.25, 10);
        b.scroll_columns_smooth_by(0.5, 10);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (0, 0.75));
        b.scroll_columns_smooth_by(0.5, 10);
        assert_eq!(b.scroll_column, 1);
        assert!((b.scroll_x_fraction - 0.25).abs() < 1e-6);
        assert!((b.scroll_x() - 1.25).abs() < 1e-6);

        b.scroll_columns_smooth_by(-5.0, 10);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (0, 0.0));
        b.scroll_columns_smooth_by(10_000.5, 10);
        assert_eq!(
            (b.scroll_column, b.scroll_x_fraction),
            (300, 0.0),
            "the same right edge as whole columns"
        );
        b.scroll_columns_smooth_by(f32::NAN, 10);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (300, 0.0));

        // Whole columns keep the fraction, except at either end.
        b.scroll_columns_by(-1000, 10);
        b.scroll_columns_smooth_by(10.5, 10);
        b.scroll_columns_by(3, 10);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (13, 0.5));
        b.scroll_columns_by(-1000, 10);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (0, 0.0));

        // The frame's clamp pulls a fraction past the reach back with it.
        b.scroll_columns_smooth_by(250.5, 10);
        b.clamp_scroll(10, 80);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (300 - 79, 0.0));
        b.scroll_columns_by(-100, 10);
        b.scroll_columns_smooth_by(0.5, 10);
        b.clamp_scroll(10, 80);
        assert_eq!(
            (b.scroll_column, b.scroll_x_fraction),
            (121, 0.5),
            "inside the reach"
        );

        // Bringing the caret into view lands on a whole column.
        b.place_cursor(0, Move);
        b.scroll_to_cursor(10, 80);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (0, 0.0));
        b.scroll_columns_smooth_by(20.5, 10);
        b.wrap = Some(80);
        b.clamp_scroll(10, 80);
        assert_eq!((b.scroll_column, b.scroll_x_fraction), (0, 0.0));
    }

    #[test]
    fn input_ranges_are_utf16_from_the_start_of_the_line() {
        // An astral character is two UTF-16 units and four bytes.
        let mut b = Buffer::from_text("first\n\u{1f600}caf\u{e9} x\n");
        let line = "first\n".len();
        b.place_cursor(line + "\u{1f600}caf\u{e9}".len(), Move);
        assert_eq!(b.input_selection(), (2 + 4, 0));

        // Press and hold on the `e` that was just typed: replace one unit
        // before the caret.
        b.select_input_range(5, 1);
        assert_eq!(b.selected_text().as_deref(), Some("\u{e9}"));
        assert_eq!(b.input_selection(), (5, 1));
        b.insert("\u{ea}");
        assert_eq!(b.rope.line(1), "\u{1f600}caf\u{ea} x\n");

        // The emoji itself, and a range past the end of the line.
        b.select_input_range(0, 2);
        assert_eq!(b.selected_text().as_deref(), Some("\u{1f600}"));
        b.select_input_range(100, 5);
        assert_eq!(b.selection(), None);
        assert_eq!(b.cursor_position().0, 1, "clamped to the caret's own line");
    }

    #[test]
    fn a_double_click_takes_the_run_it_lands_in() {
        let b = Buffer::from_text("let caf\u{e9}_x = foo(bar);\nnext");
        let text = b.rope.to_string();
        let word = |at: usize| text[b.word_range_at(at)].to_string();
        assert_eq!(word(5), "caf\u{e9}_x", "inside a word, accents and all");
        assert_eq!(word(4), "caf\u{e9}_x", "at its first character");
        assert_eq!(word(3), " ", "on a space, the run of spaces");
        let paren = text.find('(').expect("paren");
        assert_eq!(word(paren), "(", "punctuation is its own run");
        let end = text.find('\n').expect("newline");
        assert_eq!(word(end), ");", "at the end of a line, what is to the left");
        assert_eq!(b.word_range_at(usize::MAX), text.len() - 4..text.len());
        assert_eq!(Buffer::new().word_range_at(0), 0..0);
    }

    #[test]
    fn a_triple_click_takes_the_line_and_its_ending() {
        let mut b = Buffer::from_text("one\ntwo\nthree");
        assert_eq!(b.line_range_at(5), 4..8);
        assert_eq!(
            b.line_range_at(10),
            8..13,
            "the last line has no ending to take"
        );

        let range = b.line_range_at(5);
        b.add_cursor(0, 0);
        b.select_range(range.start, range.end);
        assert_eq!(b.cursor_count(), 1, "a mouse selection is one cursor");
        b.backspace();
        assert_eq!(b.rope.to_string(), "one\nthree");
    }

    #[test]
    fn horizontal_scroll_does_nothing_when_everything_fits() {
        let mut b = Buffer::from_text("a\nb\n");
        b.scroll_columns_by(50, 10);
        assert_eq!(b.scroll_column, 1, "one character is the whole width here");
    }

    #[test]
    fn scrolling_follows_the_cursor() {
        let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
        let mut b = Buffer::from_text(&text);
        for _ in 0..50 {
            b.move_down(Move);
        }
        b.scroll_to_cursor(20, 0);
        let (line, _) = b.cursor_position();
        assert!((b.scroll_line..b.scroll_line + 20).contains(&line));
    }
}
