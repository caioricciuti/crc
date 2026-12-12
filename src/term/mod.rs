//! A terminal: the screen a program running in a pseudo-terminal draws.
//!
//! Bytes from the program go through [`Term::advance`], an escape sequence
//! parser in the shape of the DEC VT500 state machine, into a grid of cells
//! with a cursor, a scroll region, an alternate screen and scrollback. What
//! the program asks back (the cursor position, which terminal this is) is
//! queued in [`Term::take_replies`] for the caller to write to the program.
//!
//! The target is what `claude`, shells and the usual full-screen tools use:
//! xterm's cursor and editing controls, SGR colours up to 24-bit, bracketed
//! paste, the alternate screen, DEC line drawing, mode queries, and the mouse
//! modes, which [`mouse`] turns into reports. There is no reflow on resize;
//! programs redraw on SIGWINCH.

pub mod hold;
pub mod keys;
pub mod marks;
pub mod mouse;
mod parser;
pub mod pty;
pub mod status;
pub mod tap;
mod text;
pub use text::*;

use std::collections::VecDeque;

use crate::text::columns::display_width;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Color {
    #[default]
    Default,
    /// The 256-colour palette: 0-15 the named colours, then the cube and
    /// the greys.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u16 = 1;
pub const DIM: u16 = 1 << 1;
pub const ITALIC: u16 = 1 << 2;
pub const UNDERLINE: u16 = 1 << 3;
pub const INVERSE: u16 = 1 << 4;
pub const HIDDEN: u16 = 1 << 5;
pub const STRIKE: u16 = 1 << 6;
/// The right half of a two-column character; drawn by the left half.
pub const WIDE_TAIL: u16 = 1 << 7;
/// On a line's last cell: the text went on to the next line by wrapping,
/// not by a newline, so copying joins the two.
pub const WRAPPED: u16 = 1 << 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub fg: Color,
    pub bg: Color,
    pub flags: u16,
    /// The link the program put this cell in with OSC 8, by its number in
    /// the terminal's table ([`Term::link_url`]); 0 for none.
    pub link: u16,
}

impl Default for Cell {
    fn default() -> Self {
        Cell {
            ch: ' ',
            fg: Color::Default,
            bg: Color::Default,
            flags: 0,
            link: 0,
        }
    }
}

impl Cell {
    /// An empty cell in the current background, as erasing leaves.
    fn blank(pen: &Cell) -> Cell {
        Cell {
            bg: pen.bg,
            ..Cell::default()
        }
    }
}

/// Lines of history kept above the primary screen.
const SCROLLBACK: usize = 10_000;
/// The longest OSC string kept; the rest is dropped.
const MAX_OSC: usize = 4096;
/// The most text a program may copy through OSC 52, decoded; a longer
/// copy is dropped whole.
const MAX_CLIPBOARD: usize = 1 << 20;
/// The longest OSC 52 string kept: its base64 at the cap, with room for
/// the number and the selection.
const MAX_OSC_CLIPBOARD: usize = MAX_CLIPBOARD.div_ceil(3) * 4 + 64;
/// Parameters beyond this many in one sequence are ignored.
const MAX_PARAMS: usize = 32;
/// The most text OSC 8 link targets may take, all told; links past it
/// show as plain text.
const MAX_LINK_BYTES: usize = 4 << 20;

#[derive(Clone, Copy, Debug, Default)]
struct Saved {
    row: usize,
    col: usize,
    pen: Cell,
    origin: bool,
    line_drawing: bool,
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    Ground,
    Escape,
    /// ESC followed by an intermediate byte: `(`, `)`, `#`, ` ` and so on.
    EscapeIntermediate(u8),
    Csi,
    Osc,
    /// A string to skip: DCS, SOS, PM, APC. Ends at ST or BEL.
    Ignore,
}

/// Modes a program switches with `CSI ? n h` and `l`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub origin: bool,
    pub autowrap: bool,
    pub cursor_visible: bool,
    pub bracketed_paste: bool,
    pub focus_events: bool,
    pub mouse: mouse::Tracking,
    pub sgr_mouse: bool,
    pub urxvt_mouse: bool,
    pub insert: bool,
    pub sync: bool,
}

impl Modes {
    /// The flag private mode `n` switches. The alternate screen (47, 1047,
    /// 1049) is not a flag here: switching it moves the screens.
    fn flag(&mut self, n: usize) -> Option<&mut bool> {
        Some(match n {
            1 => &mut self.app_cursor,
            6 => &mut self.origin,
            7 => &mut self.autowrap,
            25 => &mut self.cursor_visible,
            1004 => &mut self.focus_events,
            1006 => &mut self.sgr_mouse,
            1015 => &mut self.urxvt_mouse,
            2004 => &mut self.bracketed_paste,
            2026 => &mut self.sync,
            _ => return None,
        })
    }
}

pub struct Term {
    cols: usize,
    rows: usize,
    screen: Vec<Vec<Cell>>,
    /// The other screen: the primary while the alternate is showing.
    other: Vec<Vec<Cell>>,
    alternate: bool,
    scrollback: VecDeque<Vec<Cell>>,
    /// Lines ever dropped from the front of history. Lines are numbered
    /// from the first one kept, so a selection stays on its text while
    /// output pushes it up.
    dropped: u64,
    row: usize,
    col: usize,
    /// The cursor sits past the last column; the next character wraps.
    pending_wrap: bool,
    pen: Cell,
    saved: Saved,
    saved_alternate: Saved,
    top: usize,
    bottom: usize,
    tabs: Vec<bool>,
    pub modes: Modes,
    /// G0 is DEC Special Graphics: `q` draws a line.
    line_drawing: bool,
    pub title: String,
    /// Default text and background colours, as OSC 10 and 11 report them
    /// to a program that asks (neovim, prompts that pick a palette). The
    /// panel keeps them in step with the theme.
    pub colors: ([u8; 3], [u8; 3]),
    replies: Vec<u8>,
    /// What the program asked to be told, newest last, until taken:
    /// the text of an OSC 9, 777 or 99 notification, or an empty string
    /// for the bell.
    notices: Vec<String>,
    /// What the program says it is doing, through OSC 7501 (Claude
    /// Code does): the root record is its own state, the rest its tasks.
    pub status: status::Records,
    /// Text the program copied through OSC 52, the newest only, until
    /// taken for the pasteboard.
    clipboard: Option<String>,
    /// The targets of OSC 8 links, each once: a cell's `link` is its
    /// place here plus one. Kept for the life of the session, as cells in
    /// history may still name them.
    links: Vec<String>,
    link_ids: std::collections::HashMap<String, u16>,
    link_bytes: usize,
    state: State,
    params: Vec<Vec<u16>>,
    private: Option<u8>,
    intermediate: Option<u8>,
    osc: Vec<u8>,
    /// The OSC string ran past its limit and lost bytes.
    osc_overflow: bool,
    /// ESC seen inside an OSC or ignored string, which may be ST.
    string_escape: bool,
    /// Bytes of a UTF-8 character split across reads.
    utf8: Vec<u8>,
    /// Bumped by every change, so a drawer can tell a frame is stale.
    pub generation: u64,
}

impl Term {
    pub fn new(cols: usize, rows: usize) -> Term {
        let (cols, rows) = (cols.max(2), rows.max(1));
        let mut term = Term {
            cols,
            rows,
            screen: vec![vec![Cell::default(); cols]; rows],
            other: vec![vec![Cell::default(); cols]; rows],
            alternate: false,
            scrollback: VecDeque::new(),
            dropped: 0,
            row: 0,
            col: 0,
            pending_wrap: false,
            pen: Cell::default(),
            saved: Saved::default(),
            saved_alternate: Saved::default(),
            top: 0,
            bottom: rows - 1,
            tabs: Vec::new(),
            modes: Modes {
                autowrap: true,
                cursor_visible: true,
                ..Modes::default()
            },
            line_drawing: false,
            title: String::new(),
            colors: ([0xdd, 0xe1, 0xe1], [0x1c, 0x1e, 0x1f]),
            replies: Vec::new(),
            notices: Vec::new(),
            status: status::Records::default(),
            clipboard: None,
            links: Vec::new(),
            link_ids: std::collections::HashMap::new(),
            link_bytes: 0,
            state: State::Ground,
            params: Vec::new(),
            private: None,
            intermediate: None,
            osc: Vec::new(),
            osc_overflow: false,
            string_escape: false,
            utf8: Vec::new(),
            generation: 0,
        };
        term.reset_tabs();
        term
    }

    pub fn cols(&self) -> usize {
        self.cols
    }

    pub fn rows(&self) -> usize {
        self.rows
    }

    /// Where the cursor is, row then column.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    pub fn is_alternate(&self) -> bool {
        self.alternate
    }

    pub fn scrollback_len(&self) -> usize {
        if self.alternate {
            0
        } else {
            self.scrollback.len()
        }
    }

    /// Row `index` of the view scrolled `back` lines into history.
    pub fn visible_row(&self, index: usize, back: usize) -> &[Cell] {
        let back = back.min(self.scrollback_len());
        if index < back {
            &self.scrollback[self.scrollback.len() - back + index]
        } else {
            &self.screen[index - back]
        }
    }

    /// What the program has asked to be told, to write back to it.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    /// The text the program last copied through OSC 52, once.
    pub fn take_clipboard(&mut self) -> Option<String> {
        self.clipboard.take()
    }

    /// The notifications since the last call, oldest first.
    pub fn take_notices(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notices)
    }

    /// Keeps a notification, dropping the oldest past a handful: only the
    /// newest is shown, and a program that rings in a loop must not grow
    /// this without bound.
    pub(super) fn notice(&mut self, text: String) {
        if self.notices.len() == 8 {
            self.notices.remove(0);
        }
        let text: String = text.chars().filter(|c| !c.is_control()).take(300).collect();
        self.notices.push(text.trim().to_owned());
    }

    /// The target of OSC 8 link `id`, as a cell holds it.
    pub fn link_url(&self, id: u16) -> Option<&str> {
        self.links
            .get(usize::from(id).checked_sub(1)?)
            .map(String::as_str)
    }

    /// The number a link to `url` goes by, a new one for a new target, or
    /// 0 once the table is full.
    fn link_id(&mut self, url: &str) -> u16 {
        if let Some(&id) = self.link_ids.get(url) {
            return id;
        }
        if self.links.len() >= usize::from(u16::MAX) || self.link_bytes + url.len() > MAX_LINK_BYTES
        {
            return 0;
        }
        self.links.push(url.to_owned());
        self.link_bytes += url.len();
        let id = self.links.len() as u16;
        self.link_ids.insert(url.to_owned(), id);
        id
    }

    /// The number of screen row 0, counting from the first line kept.
    fn screen_base(&self) -> u64 {
        self.dropped + self.scrollback.len() as u64
    }

    /// The number of the first line still kept: those before it are gone,
    /// off the end of history or cleared.
    pub fn first_line(&self) -> u64 {
        self.dropped
    }

    /// The number of row `row` of the view scrolled `back` lines.
    pub fn view_line(&self, row: usize, back: usize) -> u64 {
        self.screen_base() - back.min(self.scrollback_len()) as u64 + row as u64
    }

    /// Line `line` by number, if it is still kept.
    pub fn line(&self, line: u64) -> Option<&[Cell]> {
        let index = line.checked_sub(self.dropped)? as usize;
        match index.checked_sub(self.scrollback.len()) {
            None => self.scrollback.get(index).map(Vec::as_slice),
            Some(row) => self.screen.get(row).map(Vec::as_slice),
        }
    }

    /// Changes the size. The cursor's line stays on screen: when rows are
    /// lost, the lines above it go into history, as xterm does.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        for screen in [&mut self.screen, &mut self.other] {
            for line in screen.iter_mut() {
                // A wrapped line says so on its last cell; widened, that
                // cell is mid-line and the mark has to move with the end,
                // or a copy splits what was one line.
                let old = line.len();
                let wrapped = line.last().is_some_and(|c| c.flags & WRAPPED != 0);
                line.resize(cols, Cell::default());
                if wrapped && cols > old && old > 0 {
                    line[old - 1].flags &= !WRAPPED;
                    line[cols - 1].flags |= WRAPPED;
                }
            }
        }
        if rows < self.rows {
            let lost = (self.row + 1).saturating_sub(rows);
            for line in self.screen.drain(..lost) {
                if !self.alternate {
                    retire(&mut self.scrollback, &mut self.dropped, line);
                }
            }
            self.screen.truncate(rows);
            self.row -= lost;
            let lost_other = self.other.len() - rows;
            // With the alternate screen showing, `other` is the shell's
            // screen: its top lines go to history as they would have with
            // it showing, not away.
            for line in self.other.drain(..lost_other) {
                if self.alternate {
                    retire(&mut self.scrollback, &mut self.dropped, line);
                }
            }
        } else {
            self.screen.resize(rows, vec![Cell::default(); cols]);
            self.other.resize(rows, vec![Cell::default(); cols]);
        }
        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bottom = rows - 1;
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(cols - 1);
        self.pending_wrap = false;
        self.reset_tabs();
        self.generation += 1;
    }

    fn csi(&mut self, command: u8) {
        let private = self.private;
        let intermediate = self.intermediate;
        let n = self.param(0, 1);
        match (private, intermediate, command) {
            (None, None, b'A') => self.move_rows_clamped(-(n as isize)),
            (None, None, b'B' | b'e') => self.move_rows_clamped(n as isize),
            (None, None, b'C' | b'a') => self.set_col(self.col + n),
            (None, None, b'D') => self.set_col(self.col.saturating_sub(n)),
            (None, None, b'E') => {
                self.move_rows_clamped(n as isize);
                self.set_col(0);
            }
            (None, None, b'F') => {
                self.move_rows_clamped(-(n as isize));
                self.set_col(0);
            }
            (None, None, b'G' | b'`') => self.set_col(n - 1),
            (None, None, b'H' | b'f') => {
                let (row, col) = (self.param(0, 1) - 1, self.param(1, 1) - 1);
                self.goto(row, col);
            }
            (None, None, b'd') => {
                let col = self.col;
                self.goto(n - 1, col);
            }
            (None | Some(b'?'), None, b'J') => self.erase_display(self.param(0, 0)),
            (None | Some(b'?'), None, b'K') => self.erase_line(self.param(0, 0)),
            (None, None, b'X') => {
                let blank = Cell::blank(&self.pen);
                let (row, col) = (self.row, self.col);
                let end = (col + n).min(self.cols);
                self.screen[row][col..end].fill(blank);
                self.pending_wrap = false;
            }
            (None, None, b'@') => {
                let blank = Cell::blank(&self.pen);
                let (row, col, cols) = (self.row, self.col, self.cols);
                let n = n.min(cols - col);
                let line = &mut self.screen[row];
                line[col..].rotate_right(n);
                line[col..col + n].fill(blank);
            }
            (None, None, b'P') => {
                let blank = Cell::blank(&self.pen);
                let (row, col, cols) = (self.row, self.col, self.cols);
                let n = n.min(cols - col);
                let line = &mut self.screen[row];
                line[col..].rotate_left(n);
                line[cols - n..].fill(blank);
                self.pending_wrap = false;
            }
            (None, None, b'L') => {
                if (self.top..=self.bottom).contains(&self.row) {
                    self.scroll_down_from(self.row, n);
                    self.col = 0;
                }
            }
            (None, None, b'M') => {
                if (self.top..=self.bottom).contains(&self.row) {
                    self.scroll_up_from(self.row, n, false);
                    self.col = 0;
                }
            }
            (None, None, b'S') => self.scroll_up_from(self.top, n, true),
            (None, None, b'T') => self.scroll_down_from(self.top, n),
            (None, None, b'I') => self.tab_forward(n),
            (None, None, b'Z') => {
                for _ in 0..n {
                    self.col = (0..self.col).rev().find(|&c| self.tabs[c]).unwrap_or(0);
                }
                self.pending_wrap = false;
            }
            (None, None, b'g') => match self.param(0, 0) {
                0 => {
                    if let Some(stop) = self.tabs.get_mut(self.col) {
                        *stop = false;
                    }
                }
                3 => self.tabs.fill(false),
                _ => {}
            },
            (None, None, b'r') => {
                let top = self.param(0, 1) - 1;
                let bottom = self.param(1, self.rows).min(self.rows) - 1;
                if top < bottom {
                    self.top = top;
                    self.bottom = bottom;
                    self.goto(0, 0);
                }
            }
            (None, None, b's') => self.save_cursor(),
            (None, None, b'u') => self.restore_cursor(),
            (None, None, b'm') => self.sgr(),
            (None, None, b'n') => match self.param(0, 0) {
                5 => self.replies.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let row = if self.modes.origin {
                        self.row.saturating_sub(self.top)
                    } else {
                        self.row
                    };
                    let reply = format!("\x1b[{};{}R", row + 1, self.col + 1);
                    self.replies.extend_from_slice(reply.as_bytes());
                }
                _ => {}
            },
            // Primary device attributes: a VT220 with ANSI colour.
            (None, None, b'c') if self.param(0, 0) == 0 => {
                self.replies.extend_from_slice(b"\x1b[?62;22c")
            }
            (Some(b'>'), None, b'c') => self.replies.extend_from_slice(b"\x1b[>0;0;0c"),
            (None, None, b'h') => self.set_ansi_modes(true),
            (None, None, b'l') => self.set_ansi_modes(false),
            (Some(b'?'), None, b'h') => self.set_private_modes(true),
            (Some(b'?'), None, b'l') => self.set_private_modes(false),
            // DECRQM: is this mode set?
            (Some(b'?'), Some(b'$'), b'p') => {
                let mode = self.param(0, 0);
                let state = match self.private_mode(mode) {
                    Some(true) => 1,
                    Some(false) => 2,
                    None => 0,
                };
                let reply = format!("\x1b[?{mode};{state}$y");
                self.replies.extend_from_slice(reply.as_bytes());
            }
            // Everything else, including the kitty keyboard queries (`CSI ?
            // u`), which unanswered tell a program to use legacy keys.
            _ => {}
        }
    }

    fn set_ansi_modes(&mut self, on: bool) {
        for i in 0..self.params.len() {
            if self.param(i, 0) == 4 {
                self.modes.insert = on;
            }
        }
    }

    fn private_mode(&self, mode: usize) -> Option<bool> {
        match mode {
            47 | 1047 | 1049 => Some(self.alternate),
            1000 | 1002 | 1003 => Some(self.modes.mouse == mouse_tracking(mode)),
            _ => {
                let mut modes = self.modes;
                modes.flag(mode).copied()
            }
        }
    }

    fn set_private_modes(&mut self, on: bool) {
        for i in 0..self.params.len() {
            match self.param(i, 0) {
                47 | 1047 => self.switch_screen(on, false),
                1049 => self.switch_screen(on, true),
                n @ (1000 | 1002 | 1003) => {
                    self.modes.mouse = if on {
                        mouse_tracking(n)
                    } else {
                        mouse::Tracking::Off
                    };
                }
                n => {
                    if let Some(flag) = self.modes.flag(n) {
                        *flag = on;
                    }
                    if n == 6 {
                        self.goto(0, 0);
                    }
                }
            }
        }
    }

    /// Into or out of the alternate screen, which has no history.
    fn switch_screen(&mut self, on: bool, save_cursor: bool) {
        if on == self.alternate {
            return;
        }
        if on && save_cursor {
            self.saved_alternate = self.snapshot();
        }
        std::mem::swap(&mut self.screen, &mut self.other);
        self.alternate = on;
        if on {
            let blank = Cell::blank(&self.pen);
            for line in &mut self.screen {
                line.fill(blank);
            }
        } else if save_cursor {
            let saved = self.saved_alternate;
            self.apply(saved);
        }
        self.pending_wrap = false;
    }

    fn sgr(&mut self) {
        let params = std::mem::take(&mut self.params);
        let mut i = 0;
        let flat = |p: &Vec<u16>| p.first().copied().unwrap_or(0);
        while i < params.len() {
            let p = &params[i];
            let code = flat(p);
            match code {
                0 => {
                    self.pen.fg = Color::Default;
                    self.pen.bg = Color::Default;
                    self.pen.flags = 0;
                }
                1 => self.pen.flags |= BOLD,
                2 => self.pen.flags |= DIM,
                3 => self.pen.flags |= ITALIC,
                // `4:0` is no underline; any other style is an underline.
                4 => {
                    if p.get(1) == Some(&0) {
                        self.pen.flags &= !UNDERLINE;
                    } else {
                        self.pen.flags |= UNDERLINE;
                    }
                }
                7 => self.pen.flags |= INVERSE,
                8 => self.pen.flags |= HIDDEN,
                9 => self.pen.flags |= STRIKE,
                21 => self.pen.flags |= UNDERLINE,
                22 => self.pen.flags &= !(BOLD | DIM),
                23 => self.pen.flags &= !ITALIC,
                24 => self.pen.flags &= !UNDERLINE,
                27 => self.pen.flags &= !INVERSE,
                28 => self.pen.flags &= !HIDDEN,
                29 => self.pen.flags &= !STRIKE,
                30..=37 => self.pen.fg = Color::Indexed((code - 30) as u8),
                39 => self.pen.fg = Color::Default,
                40..=47 => self.pen.bg = Color::Indexed((code - 40) as u8),
                49 => self.pen.bg = Color::Default,
                90..=97 => self.pen.fg = Color::Indexed((code - 90 + 8) as u8),
                100..=107 => self.pen.bg = Color::Indexed((code - 100 + 8) as u8),
                38 | 48 | 58 => {
                    // Either `38:5:n` / `38:2::r:g:b` in one parameter, or
                    // `38;5;n` / `38;2;r;g;b` across several.
                    let (color, used) = if p.len() > 1 {
                        (extended(&p[1..]), 0)
                    } else {
                        let rest: Vec<u16> = params[i + 1..].iter().map(flat).collect();
                        match rest.first() {
                            Some(5) => (extended(&rest[..rest.len().min(2)]), 2),
                            Some(2) => (extended(&rest[..rest.len().min(4)]), 4),
                            _ => (None, 0),
                        }
                    };
                    i += used;
                    if let Some(color) = color {
                        match code {
                            38 => self.pen.fg = color,
                            48 => self.pen.bg = color,
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn print(&mut self, ch: char) {
        if is_zero_width(ch) {
            return;
        }
        let ch = if self.line_drawing {
            line_drawing(ch)
        } else {
            ch
        };
        let width = display_width(ch).min(2);
        if self.pending_wrap && self.modes.autowrap {
            let last = self.cols - 1;
            self.screen[self.row][last].flags |= WRAPPED;
            self.col = 0;
            self.linefeed();
        }
        self.pending_wrap = false;
        if width == 2 && self.col + 1 >= self.cols {
            if self.modes.autowrap {
                let blank = Cell::blank(&self.pen);
                self.screen[self.row][self.col] = Cell {
                    flags: WRAPPED,
                    ..blank
                };
                self.col = 0;
                self.linefeed();
            } else {
                self.col = self.cols - 2;
            }
        }
        let (row, col) = (self.row, self.col);
        if self.modes.insert {
            let line = &mut self.screen[row];
            line[col..].rotate_right(width);
        }
        // Writing over half of a wide character leaves a blank of the other.
        self.clear_wide_at(row, col);
        if width == 2 {
            self.clear_wide_at(row, col + 1);
        }
        self.screen[row][col] = Cell {
            ch,
            flags: self.pen.flags & !WIDE_TAIL,
            ..self.pen
        };
        if width == 2 {
            self.screen[row][col + 1] = Cell {
                ch: ' ',
                flags: WIDE_TAIL,
                ..self.pen
            };
        }
        if col + width >= self.cols {
            self.col = self.cols - 1;
            self.pending_wrap = true;
        } else {
            self.col = col + width;
        }
    }

    fn clear_wide_at(&mut self, row: usize, col: usize) {
        let Some(cell) = self.screen[row].get(col).copied() else {
            return;
        };
        if cell.flags & WIDE_TAIL != 0 && col > 0 {
            self.screen[row][col - 1].ch = ' ';
        } else if col + 1 < self.cols && self.screen[row][col + 1].flags & WIDE_TAIL != 0 {
            self.screen[row][col + 1] = Cell {
                flags: 0,
                ..self.screen[row][col + 1]
            };
        }
    }

    fn linefeed(&mut self) {
        self.pending_wrap = false;
        if self.row == self.bottom {
            self.scroll_up_from(self.top, 1, true);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        self.pending_wrap = false;
        if self.row == self.top {
            self.scroll_down_from(self.top, 1);
        } else {
            self.row = self.row.saturating_sub(1);
        }
    }

    /// Scrolls rows `from..=bottom` up by `n`. Lines leaving the top of the
    /// whole primary screen go into history when `keep` is set.
    fn scroll_up_from(&mut self, from: usize, n: usize, keep: bool) {
        let n = n.min(self.bottom + 1 - from);
        let blank = vec![Cell::blank(&self.pen); self.cols];
        for _ in 0..n {
            let line = self.screen.remove(from);
            if keep && from == 0 && !self.alternate {
                retire(&mut self.scrollback, &mut self.dropped, line);
            }
            self.screen.insert(self.bottom, blank.clone());
        }
    }

    fn scroll_down_from(&mut self, from: usize, n: usize) {
        let n = n.min(self.bottom + 1 - from);
        let blank = vec![Cell::blank(&self.pen); self.cols];
        for _ in 0..n {
            self.screen.remove(self.bottom);
            self.screen.insert(from, blank.clone());
        }
    }

    fn erase_display(&mut self, mode: usize) {
        let blank = Cell::blank(&self.pen);
        let (row, col) = (self.row, self.col);
        match mode {
            0 => {
                self.screen[row][col..].fill(blank);
                for line in &mut self.screen[row + 1..] {
                    line.fill(blank);
                }
            }
            1 => {
                for line in &mut self.screen[..row] {
                    line.fill(blank);
                }
                self.screen[row][..=col].fill(blank);
            }
            2 => {
                for line in &mut self.screen {
                    line.fill(blank);
                }
            }
            3 => {
                self.dropped += self.scrollback.len() as u64;
                self.scrollback.clear();
            }
            _ => {}
        }
        self.pending_wrap = false;
    }

    /// Clear Terminal: the history goes, and so does the screen but the
    /// cursor's line, which moves to the top. Nothing is said to the
    /// program. A full-screen program keeps its screen, which it owns; the
    /// shell's history under it goes. Lines keep their numbers: what went
    /// counts as dropped.
    pub fn clear_all(&mut self) {
        let mut gone = self.scrollback.len() as u64;
        self.scrollback.clear();
        if !self.alternate {
            let row = self.row;
            let blank = Cell::blank(&self.pen);
            self.screen.drain(..row);
            for line in &mut self.screen[1..] {
                line.fill(blank);
            }
            self.screen.resize(self.rows, vec![blank; self.cols]);
            gone += row as u64;
            // The column and a pending wrap stay: the next character goes
            // where it would have gone.
            self.row = 0;
        }
        self.dropped += gone;
        self.generation += 1;
    }

    fn erase_line(&mut self, mode: usize) {
        let blank = Cell::blank(&self.pen);
        let (row, col) = (self.row, self.col);
        let line = &mut self.screen[row];
        match mode {
            0 => line[col..].fill(blank),
            1 => line[..=col].fill(blank),
            2 => line.fill(blank),
            _ => {}
        }
        self.pending_wrap = false;
    }

    /// Moves within the scroll region when the cursor is in it, as CUU and
    /// CUD do, and within the screen otherwise.
    fn move_rows_clamped(&mut self, delta: isize) {
        let (low, high) = if (self.top..=self.bottom).contains(&self.row) {
            (self.top, self.bottom)
        } else {
            (0, self.rows - 1)
        };
        self.row = self.row.saturating_add_signed(delta).clamp(low, high);
        self.pending_wrap = false;
    }

    fn set_col(&mut self, col: usize) {
        self.col = col.min(self.cols - 1);
        self.pending_wrap = false;
    }

    /// CUP: in origin mode, relative to the scroll region.
    fn goto(&mut self, row: usize, col: usize) {
        let (offset, last) = if self.modes.origin {
            (self.top, self.bottom)
        } else {
            (0, self.rows - 1)
        };
        self.row = (row + offset).min(last);
        self.set_col(col);
    }

    fn tab_forward(&mut self, n: usize) {
        for _ in 0..n {
            self.col = (self.col + 1..self.cols)
                .find(|&c| self.tabs[c])
                .unwrap_or(self.cols - 1);
        }
        self.pending_wrap = false;
    }

    fn reset_tabs(&mut self) {
        self.tabs = (0..self.cols).map(|c| c > 0 && c % 8 == 0).collect();
    }

    fn snapshot(&self) -> Saved {
        Saved {
            row: self.row,
            col: self.col,
            pen: self.pen,
            origin: self.modes.origin,
            line_drawing: self.line_drawing,
        }
    }

    fn apply(&mut self, saved: Saved) {
        self.row = saved.row.min(self.rows - 1);
        self.col = saved.col.min(self.cols - 1);
        self.pen = saved.pen;
        self.modes.origin = saved.origin;
        // The region may have changed since the save; origin mode keeps
        // the cursor inside it.
        if saved.origin {
            self.row = self.row.clamp(self.top, self.bottom);
        }
        self.line_drawing = saved.line_drawing;
        self.pending_wrap = false;
    }

    fn save_cursor(&mut self) {
        self.saved = self.snapshot();
    }

    fn restore_cursor(&mut self) {
        let saved = self.saved;
        self.apply(saved);
    }

    fn reset(&mut self) {
        let mut fresh = Term::new(self.cols, self.rows);
        std::mem::swap(&mut fresh.scrollback, &mut self.scrollback);
        // History keeps its links.
        std::mem::swap(&mut fresh.links, &mut self.links);
        std::mem::swap(&mut fresh.link_ids, &mut self.link_ids);
        fresh.link_bytes = self.link_bytes;
        fresh.dropped = self.dropped;
        fresh.generation = self.generation;
        *self = fresh;
    }
}

/// The mouse tracking private mode `n` (1000, 1002 or 1003) turns on.
fn mouse_tracking(n: usize) -> mouse::Tracking {
    match n {
        1003 => mouse::Tracking::Any,
        1002 => mouse::Tracking::Button,
        _ => mouse::Tracking::Press,
    }
}

/// Adds a line to history, counting in `dropped` the oldest line when it
/// had to go to make room. Free, not a method: callers drain the screen
/// while they push. The blanks after the line's text are not kept, since
/// most lines are short and history at the grid's full width costs tens of
/// megabytes a tab; every reader of a history line takes a short one as
/// blank past its end. A wrap mark or a coloured blank on the last cell
/// is not a default cell, so a line that has one keeps its width.
fn retire(history: &mut VecDeque<Vec<Cell>>, dropped: &mut u64, mut line: Vec<Cell>) {
    if history.len() == SCROLLBACK {
        history.pop_front();
        *dropped += 1;
    }
    let text = line
        .iter()
        .rposition(|c| *c != Cell::default())
        .map_or(0, |i| i + 1);
    line.truncate(text);
    line.shrink_to_fit();
    history.push_back(line);
}

/// A colour from the parameters after 38 or 48: `5;n` or `2;r;g;b`, where
/// the colon form may carry an empty colour-space id before r, g, b.
fn extended(p: &[u16]) -> Option<Color> {
    match p {
        [5, n, ..] => Some(Color::Indexed((*n).min(255) as u8)),
        [2, _, r, g, b, ..] | [2, r, g, b] => Some(Color::Rgb(
            (*r).min(255) as u8,
            (*g).min(255) as u8,
            (*b).min(255) as u8,
        )),
        _ => None,
    }
}

/// Marks that attach to the character before them. The grid holds one
/// character per cell, so they are dropped rather than given a cell.
fn is_zero_width(ch: char) -> bool {
    matches!(ch as u32,
        0x0300..=0x036F | 0x200B..=0x200F | 0x2060..=0x2064 | 0xFE00..=0xFE0F
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xE0100..=0xE01EF)
}

/// DEC Special Graphics, for programs that draw boxes with `ESC ( 0`.
fn line_drawing(ch: char) -> char {
    match ch {
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'q' => '─',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'a' => '▒',
        '`' => '◆',
        'f' => '°',
        'g' => '±',
        '~' => '·',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        _ => ch,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notifications_and_the_bell_are_kept_for_the_window() {
        let mut t = Term::new(10, 40);
        t.advance(b"\x1b]9;Claude needs your permission\x07");
        t.advance(b"\x1b]9;4;1;50\x07");
        t.advance(b"\x1b]777;notify;Codex;Approve the patch?\x1b\\");
        t.advance(b"\x1b]99;i=1:d=0;Build done\x1b\\");
        t.advance(b"plain\x07text");
        assert_eq!(
            t.take_notices(),
            [
                "Claude needs your permission",
                "Codex: Approve the patch?",
                "Build done",
                "",
            ]
        );
        assert!(t.take_notices().is_empty());
        // A program that rings in a loop keeps only the newest few.
        for _ in 0..50 {
            t.advance(b"\x07");
        }
        assert_eq!(t.take_notices().len(), 8);
    }

    #[test]
    fn osc_52_copies_to_the_clipboard() {
        let mut t = Term::new(40, 5);
        // BEL and ST both end it; every selection is the one pasteboard.
        t.advance(b"\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(t.take_clipboard().as_deref(), Some("hello"));
        assert_eq!(t.take_clipboard(), None);
        for selection in ["", "p", "s", "cs"] {
            t.advance(format!("\x1b]52;{selection};d29ybGQ=\x1b\\").as_bytes());
            assert_eq!(
                t.take_clipboard().as_deref(),
                Some("world"),
                "{selection:?}"
            );
        }
        // Split across reads anywhere, ST included; the newest copy wins.
        t.advance(b"\x1b]52;c;Zmly");
        t.advance(b"c3Q=\x07\x1b]5");
        t.advance(b"2;c;bGluZSBvbmUK");
        t.advance(b"bGluZSB0d28=\x1b");
        t.advance(b"\\");
        assert_eq!(t.take_clipboard().as_deref(), Some("line one\nline two"));
        // A read is refused and answered with nothing; an empty payload
        // does not clear what the person copied.
        t.advance(b"\x1b]52;c;?\x07\x1b]52;c;\x07\x1b]52;c;====\x07");
        assert_eq!(t.take_clipboard(), None);
        assert!(t.take_replies().is_empty());
        // Bad base64, bad UTF-8 and an unknown selection are dropped.
        t.advance(b"\x1b]52;c;not base64!\x07");
        let bad_utf8 = crate::base64::encode(&[0xff, 0xfe]);
        t.advance(format!("\x1b]52;c;{bad_utf8}\x07").as_bytes());
        t.advance(b"\x1b]52;x;aGVsbG8=\x07\x1b]52;aGVsbG8=\x07");
        assert_eq!(t.take_clipboard(), None);
        // Up to the cap is copied whole; past it, nothing is.
        let full = "a".repeat(MAX_CLIPBOARD);
        t.advance(format!("\x1b]52;c;{}\x07", crate::base64::encode(full.as_bytes())).as_bytes());
        assert_eq!(t.take_clipboard().map(|s| s.len()), Some(MAX_CLIPBOARD));
        let over = "a".repeat(MAX_CLIPBOARD + 1);
        t.advance(format!("\x1b]52;c;{}\x07", crate::base64::encode(over.as_bytes())).as_bytes());
        assert_eq!(t.take_clipboard(), None);
        // The parser is back on the ground after each, and other strings
        // keep their own limit.
        t.advance(b"\x1b]2;title\x07ok");
        assert_eq!(t.title, "title");
        assert_eq!(t.visible_row(0, 0)[0].ch, 'o');
        assert_eq!(t.take_clipboard(), None);
    }

    #[test]
    fn program_status_is_answered_and_kept() {
        use status::{Kind, State};
        let mut t = Term::new(40, 5);
        // The probe gets the same body back, and nothing else ever does.
        t.advance(b"\x1b]7501;?\x1b\\");
        assert_eq!(t.take_replies(), b"\x1b]7501;?\x1b\\");
        t.advance(b"\x1b]7501;state=working:app=claude-code\x07");
        assert_eq!(t.status.root().map(|s| s.state), Some(State::Working));
        assert!(t.take_replies().is_empty());
        let msg = crate::base64::encode(b"Run cargo test?");
        t.advance(format!("\x1b]7501;state=blocked:kind=permission:msg={msg}\x1b\\").as_bytes());
        let root = t.status.root().expect("root");
        assert_eq!(
            (root.state, root.kind),
            (State::Blocked, Some(Kind::Permission))
        );
        assert_eq!(root.text(), "Run cargo test?");
        // A task of its own, by id; the shell prompt ends what runs.
        t.advance(b"\x1b]7501;state=working:id=bg1\x1b\\");
        assert_eq!(t.status.len(), 2);
        t.advance(b"\x1b]7501;state=done\x1b\\");
        t.advance(b"\x1b]133;A\x1b\\");
        assert_eq!(t.status.root().map(|s| s.state), Some(State::Done));
        assert!(t.status.get("bg1").is_none());
        // A bad report changes nothing; a full reset drops the records.
        t.advance(b"\x1b]7501;state=odd\x1b\\");
        assert_eq!(t.status.root().map(|s| s.state), Some(State::Done));
        t.advance(b"\x1bc");
        assert!(t.status.is_empty());
        // Nothing of it reaches the notices.
        assert!(t.take_notices().is_empty());
    }

    fn term(input: &str) -> Term {
        let mut t = Term::new(20, 5);
        t.advance(input.as_bytes());
        t
    }

    #[test]
    fn colour_queries_are_answered() {
        let mut t = term("\x1b]11;?\x07");
        let reply = String::from_utf8(t.take_replies()).unwrap();
        assert!(reply.starts_with("\x1b]11;rgb:1c1c/1e1e/1f1f"), "{reply:?}");
    }

    #[test]
    fn text_wraps_and_scrolls_into_history() {
        let t = term("0123456789012345678901\r\nline2\r\n3\r\n4\r\n5\r\n6");
        assert_eq!(t.scrollback_len(), 2);
        assert_eq!(t.screen_text(), "line2\n3\n4\n5\n6");
        let first: String = t.visible_row(0, 2).iter().map(|c| c.ch).collect();
        assert_eq!(first.trim_end(), "01234567890123456789");
        let second: String = t.visible_row(1, 2).iter().map(|c| c.ch).collect();
        assert_eq!(second.trim_end(), "01");
    }

    #[test]
    fn history_keeps_a_line_only_as_wide_as_its_text() {
        // The blanks after a short line are not kept, or history costs the
        // full width of the grid for every line that ever scrolled off.
        let t = term("ab\r\n\x1b[41mc\x1b[0m\r\n\r\n3\r\n4\r\n5\r\n6\r\n7");
        assert_eq!(t.scrollback_len(), 3);
        assert_eq!(t.line(0).unwrap().len(), 2);
        // A coloured blank is part of the line; the default ones after it
        // are not.
        assert_eq!(t.line(1).unwrap().len(), 1);
        assert!(t.line(2).unwrap().is_empty());
        let wrapped = term("0123456789012345678901\r\n3\r\n4\r\n5\r\n6\r\n7");
        // A line the terminal wrapped says so on its last cell, which is
        // kept whole.
        assert_eq!(wrapped.line(0).unwrap().len(), 20);
        assert_eq!(wrapped.line(1).unwrap().len(), 2);
        // Every reader of history takes a short line as the rest blank.
        assert_eq!(t.text_between((0, 0), (0, 20)), "ab");
        assert_eq!(t.word_at(0, 15), Some((0, 2)));
        assert_eq!(t.one_line_between((0, 0), (1, 20)), "ab c");
        assert!(t.haystack().text.starts_with("ab\nc\n\n3"));
        assert_eq!(t.line_chars(0).len(), 2);
        assert!(t.link_at(0, 15).is_none());
    }

    #[test]
    fn short_history_lines_of_long_words_copy_as_one_line_with_a_space() {
        // Neither line reached the right edge, so the program broke them
        // itself: a space belongs between the words, even though the two
        // together are wider than the grid. A line trimmed in history must
        // not pass for one that filled its row.
        let t = term("aaaaaaaaaaaaaaa\r\nbbbbbbbbbbbbbbb\r\n3\r\n4\r\n5\r\n6\r\n7");
        assert_eq!(t.scrollback_len(), 2);
        assert!(t.line(0).unwrap().len() < t.cols());
        assert_eq!(
            t.one_line_between((0, 0), (1, 20)),
            "aaaaaaaaaaaaaaa bbbbbbbbbbbbbbb"
        );
        // Lines that did fill their rows are joined as the edge broke them.
        let full = term("aaaaaaaaaaaaaaaaaaaa\r\nbbbbbbbbbbbbbbbbbbbb\r\n3\r\n4\r\n5\r\n6\r\n7");
        assert_eq!(full.line(0).unwrap().len(), 20);
        assert_eq!(
            full.one_line_between((0, 0), (1, 20)),
            "aaaaaaaaaaaaaaaaaaaabbbbbbbbbbbbbbbbbbbb"
        );
    }

    #[test]
    fn the_last_column_waits_before_wrapping() {
        // Twenty characters fill the line without moving to the next; CR
        // then returns on the same line, which is what prompts rely on.
        let t = term("abcdefghijklmnopqrst\rX");
        assert_eq!(t.screen_text(), "Xbcdefghijklmnopqrst");
        assert_eq!(t.cursor(), (0, 1));
    }

    #[test]
    fn cursor_movement_and_erasing() {
        let t = term("hello world\x1b[1;7HWORLD\x1b[1;3H\x1b[K");
        assert_eq!(t.screen_text(), "he");
        let t = term("aaaa\r\nbbbb\r\ncccc\x1b[2;2H\x1b[1J");
        assert_eq!(t.screen_text(), "\n  bb\ncccc");
        let t = term("abcdef\x1b[1;2H\x1b[2P");
        assert_eq!(t.screen_text(), "adef");
        let t = term("abcdef\x1b[1;2H\x1b[2@");
        assert_eq!(t.screen_text(), "a  bcdef");
        let t = term("abcdef\x1b[1;2H\x1b[3X");
        assert_eq!(t.screen_text(), "a   ef");
        let t = term("x\x1b[5;5H\x1b[2A\x1b[3Cy");
        assert_eq!(t.cursor(), (2, 8));
    }

    #[test]
    fn ink_style_redraw_moves_up_and_erases() {
        // What a React-for-terminals app does between frames: up to the top
        // of its last output, erase each line, write the new frame.
        let mut t = term("> old input\r\n  status\r\n");
        t.advance(b"\x1b[2K\x1b[1A\x1b[2K\x1b[1A\x1b[2K\x1b[G> new\r\n  done");
        assert_eq!(t.screen_text(), "> new\n  done");
    }

    #[test]
    fn scroll_regions_insert_and_delete_lines() {
        let mut t = term("1\r\n2\r\n3\r\n4\r\n5");
        t.advance(b"\x1b[2;4r\x1b[4;1H\n");
        assert_eq!(t.screen_text(), "1\n3\n4\n\n5");
        assert_eq!(t.scrollback_len(), 0, "a region scroll keeps no history");
        t.advance(b"\x1b[2;1H\x1b[L");
        assert_eq!(t.screen_text(), "1\n\n3\n4\n5");
        t.advance(b"\x1b[M");
        assert_eq!(t.screen_text(), "1\n3\n4\n\n5");
        t.advance(b"\x1b[r\x1b[1;1H\x1bM");
        assert_eq!(t.screen_text(), "\n1\n3\n4");
    }

    #[test]
    fn colours_and_attributes() {
        let t =
            term("\x1b[1;31;42ma\x1b[38;5;208mb\x1b[38;2;1;2;3;48:2::4:5:6mc\x1b[0md\x1b[7;4:0m");
        let row = t.visible_row(0, 0);
        assert_eq!(row[0].fg, Color::Indexed(1));
        assert_eq!(row[0].bg, Color::Indexed(2));
        assert_eq!(row[0].flags, BOLD);
        assert_eq!(row[1].fg, Color::Indexed(208));
        assert_eq!(row[2].fg, Color::Rgb(1, 2, 3));
        assert_eq!(row[2].bg, Color::Rgb(4, 5, 6));
        assert_eq!(
            row[3],
            Cell {
                ch: 'd',
                ..Cell::default()
            }
        );
        assert_eq!(t.pen.flags, INVERSE);
    }

    #[test]
    fn utf8_split_across_reads_and_wide_characters() {
        let mut t = Term::new(6, 2);
        let bytes = "é漢✻".as_bytes();
        for byte in bytes {
            t.advance(std::slice::from_ref(byte));
        }
        assert_eq!(t.screen_text(), "é漢✻");
        assert_eq!(t.visible_row(0, 0)[2].flags, WIDE_TAIL);
        assert_eq!(t.cursor(), (0, 4));
        // A wide character that does not fit wraps whole.
        t.advance("x漢".as_bytes());
        assert_eq!(t.screen_text(), "é漢✻x\n漢");
        // Combining marks and variation selectors take no cell.
        let t = term("e\u{301}\u{fe0f}!");
        assert_eq!(t.screen_text(), "e!");
    }

    #[test]
    fn replies_to_queries() {
        let mut t = term("ab\x1b[6n\x1b[c\x1b[>c\x1b[?2004h\x1b[?2004$p\x1b[?9999$p");
        assert_eq!(
            String::from_utf8(t.take_replies()).unwrap(),
            "\x1b[1;3R\x1b[?62;22c\x1b[>0;0;0c\x1b[?2004;1$y\x1b[?9999;0$y"
        );
        assert!(t.take_replies().is_empty());
        assert!(t.modes.bracketed_paste);
    }

    #[test]
    fn every_private_mode_reports_what_was_set() {
        for mode in [
            1, 6, 7, 25, 47, 1047, 1049, 1000, 1002, 1003, 1004, 1006, 1015, 2004, 2026,
        ] {
            let mut t = term(&format!(
                "\x1b[?{mode}h\x1b[?{mode}$p\x1b[?{mode}l\x1b[?{mode}$p"
            ));
            assert_eq!(
                String::from_utf8(t.take_replies()).unwrap(),
                format!("\x1b[?{mode};1$y\x1b[?{mode};2$y"),
                "mode {mode}"
            );
        }
    }

    #[test]
    fn mouse_tracking_is_one_level_the_last_set_wins() {
        let mut t = term("\x1b[?1000h\x1b[?1006h");
        assert_eq!(t.modes.mouse, mouse::Tracking::Press);
        assert!(t.modes.sgr_mouse);
        t.advance(b"\x1b[?1002h");
        assert_eq!(t.modes.mouse, mouse::Tracking::Button);
        t.advance(b"\x1b[?1000$p\x1b[?1002$p");
        assert_eq!(
            String::from_utf8(t.take_replies()).unwrap(),
            "\x1b[?1000;2$y\x1b[?1002;1$y"
        );
        t.advance(b"\x1b[?1003h");
        assert_eq!(t.modes.mouse, mouse::Tracking::Any);
        // Resetting any of the three turns reporting off.
        t.advance(b"\x1b[?1000l");
        assert_eq!(t.modes.mouse, mouse::Tracking::Off);
        assert!(t.modes.sgr_mouse);
        t.advance(b"\x1b[?1002h\x1b[?1006l");
        assert_eq!(t.modes.mouse, mouse::Tracking::Button);
        assert!(!t.modes.sgr_mouse);
    }

    #[test]
    fn restored_cursor_stays_in_the_scroll_region() {
        // A cursor saved above a region set later underflowed the
        // origin-relative row in the position report.
        let mut t = term("\x1b[?6h\x1b7\x1b[5;10r\x1b8\x1b[6n");
        assert_eq!(String::from_utf8(t.take_replies()).unwrap(), "\x1b[1;1R");
    }

    #[test]
    fn alternate_screen_keeps_the_primary() {
        let mut t = term("shell$ ");
        t.advance(b"\x1b[?1049h\x1b[H\x1b[2Jfull screen");
        assert!(t.is_alternate());
        assert_eq!(t.screen_text(), "full screen");
        t.advance(b"\x1b[?1049l");
        assert_eq!(t.screen_text(), "shell$");
        assert_eq!(t.cursor(), (0, 7));
    }

    #[test]
    fn strings_are_skipped_and_titles_kept() {
        let t = term("\x1b]0;my title\x07a\x1b]8;;http://x\x1b\\b\x1bP1$r\x1b\\c\x1b_Gi=1\x1b\\d");
        assert_eq!(t.title, "my title");
        assert_eq!(t.screen_text(), "abcd");
    }

    #[test]
    fn line_drawing_and_tabs() {
        let t = term("\x1b(0lqk\x1b(B\tx");
        assert_eq!(t.screen_text(), "┌─┐     x");
        let t = term("a\x1b[3Ib");
        assert_eq!(t.cursor(), (0, 19));
    }

    #[test]
    fn saved_cursor_and_reset() {
        let mut t = term("\x1b[3;4H\x1b[31m\x1b7\x1b[H\x1b[0m\x1b8x");
        assert_eq!(t.cursor(), (2, 4));
        assert_eq!(t.visible_row(2, 0)[3].fg, Color::Indexed(1));
        t.advance(b"\x1bc");
        assert_eq!(t.screen_text(), "");
        assert_eq!(t.cursor(), (0, 0));
    }

    #[test]
    fn resize_keeps_the_cursor_line() {
        let mut t = term("1\r\n2\r\n3\r\n4\r\n5");
        t.resize(10, 2);
        assert_eq!(t.screen_text(), "4\n5");
        assert_eq!(t.cursor(), (1, 1));
        assert_eq!(t.scrollback_len(), 3);
        t.resize(30, 4);
        assert_eq!((t.cols(), t.rows()), (30, 4));
        t.advance(b"\x1b[4;30Hz");
        assert_eq!(t.cursor(), (3, 29));
    }

    #[test]
    fn garbage_never_panics() {
        // A fixed LCG over bytes weighted towards escape characters.
        let mut seed = 0x9E3779B97F4A7C15u64;
        let mut t = Term::new(7, 3);
        for round in 0..20_000 {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let pick = (seed >> 33) as usize;
            let byte = match pick % 6 {
                0 => 0x1B,
                1 => b"[]();?:0123456789$>"[pick / 7 % 19],
                2 => b"ABCDGHJKLMPSTXZ@dfghlmnrsu`cq"[pick / 7 % 29],
                3 => (pick / 7 % 256) as u8,
                _ => b'a' + (pick / 7 % 26) as u8,
            };
            t.advance(&[byte]);
            if round % 997 == 0 {
                t.resize(2 + pick % 9, 1 + pick % 5);
            }
            let (row, col) = t.cursor();
            assert!(row < t.rows() && col < t.cols());
        }
    }

    #[test]
    fn copied_text_joins_wrapped_lines_and_follows_scrolling() {
        let mut t = Term::new(10, 4);
        // One long line that wraps, then two short ones.
        t.advance(b"abcdefghijklm\r\nshort  \r\nlast");
        let first = t.view_line(0, 0);
        assert_eq!(
            t.text_between((first, 0), (first + 3, 4)),
            "abcdefghijklm\nshort\nlast"
        );
        assert_eq!(t.text_between((first + 2, 2), (first, 8)), "ijklm\nsh");
        // Output pushes everything up; the same numbers find the same text.
        t.advance(b"\r\nmore\r\nand more");
        assert_eq!(t.text_between((first, 0), (first + 1, 10)), "abcdefghijklm");
        assert_eq!(t.view_line(0, 0), first + 2);
    }

    #[test]
    fn rows_join_into_one_line() {
        let rows = |r: &[(&str, bool)]| {
            r.iter()
                .map(|(s, full)| (s.to_string(), *full))
                .collect::<Vec<_>>()
        };
        // A program broke the line between words: a space goes back.
        assert_eq!(
            join_rows(
                &rows(&[("  run git commit", true), ("  -F /tmp/msg.txt", false)]),
                16
            ),
            "run git commit -F /tmp/msg.txt"
        );
        // A word too long for a line was split at the edge: glued back.
        assert_eq!(
            join_rows(
                &rows(&[("  -F /very/long/", true), ("  path/to/msg.txt", false)]),
                16
            ),
            "-F /very/long/path/to/msg.txt"
        );
        // Only after a full row.
        assert_eq!(
            join_rows(
                &rows(&[("  -F /very/", false), ("  path/to/msg.txt", false)]),
                16
            ),
            "-F /very/ path/to/msg.txt"
        );
        // Blanks around rows go, and so do empty rows.
        assert_eq!(
            join_rows(
                &rows(&[("   echo   ", false), ("    ", false), ("\thi  ", false)]),
                16
            ),
            "echo hi"
        );
        assert_eq!(join_rows(&rows(&[("", false), ("  ", false)]), 16), "");
    }

    #[test]
    fn one_line_copy_joins_rows_a_program_broke() {
        let mut t = Term::new(16, 4);
        t.advance(b"  run git commit\r\n  -F /tmp/msg.txt");
        let first = t.view_line(0, 0);
        // The second row is one column too long, so the terminal wraps it.
        let end = (first + 2, 16);
        assert_eq!(
            t.text_between((first, 0), end),
            "  run git commit\n  -F /tmp/msg.txt"
        );
        assert_eq!(
            t.one_line_between((first, 0), end),
            "run git commit -F /tmp/msg.txt"
        );
        // Lines the terminal wrapped join with nothing, as Copy does.
        let mut t = Term::new(10, 2);
        t.advance(b"abcdefghijklm");
        let first = t.view_line(0, 0);
        assert_eq!(
            t.one_line_between((first, 0), (first + 1, 10)),
            "abcdefghijklm"
        );
    }

    #[test]
    fn clear_all_keeps_only_the_cursor_line() {
        let mut t = Term::new(10, 5);
        for n in 1..=30 {
            t.advance(format!("{n}\r\n").as_bytes());
        }
        t.advance(b"$ ab");
        assert!(t.scrollback_len() > 0);
        let prompt = t.view_line(t.cursor().0, 0);
        let generation = t.generation;
        t.clear_all();
        assert_eq!(t.scrollback_len(), 0);
        assert_eq!(t.screen_text(), "$ ab");
        assert_eq!(t.cursor(), (0, 4));
        assert!(t.generation > generation);
        // The line keeps its number, and nothing is kept before it.
        assert_eq!(t.view_line(0, 0), prompt);
        assert!(t.line(prompt - 1).is_none());
        assert_eq!(t.text_between((prompt, 0), (prompt, 10)), "$ ab");
        // Output carries on under it.
        t.advance(b"c\r\nnext");
        assert_eq!(t.screen_text(), "$ abc\nnext");
        assert_eq!(t.view_line(1, 0), prompt + 1);
    }

    #[test]
    fn clear_all_leaves_a_full_screen_program_alone() {
        let mut t = Term::new(10, 3);
        for n in 1..=10 {
            t.advance(format!("{n}\r\n").as_bytes());
        }
        t.advance(b"\x1b[?1049h\x1b[Hfull\r\nscreen");
        let generation = t.generation;
        t.clear_all();
        assert_eq!(t.screen_text(), "full\nscreen");
        assert_eq!(t.cursor(), (1, 6));
        assert!(t.generation > generation);
        // Back on the shell's screen, its history is gone.
        t.advance(b"\x1b[?1049l");
        assert_eq!(t.scrollback_len(), 0);
    }

    #[test]
    fn line_numbers_survive_history_dropping_off() {
        let mut t = Term::new(4, 1);
        for n in 0..SCROLLBACK + 5 {
            t.advance(format!("\r\n{}", n % 10).as_bytes());
        }
        let oldest = t.view_line(0, t.scrollback_len());
        assert!(t.line(oldest - 1).is_none(), "dropped lines are gone");
        assert!(t.line(oldest).is_some());
        assert!(
            t.line(t.view_line(0, 0) + 1).is_none(),
            "nothing below the screen"
        );
    }

    #[test]
    fn words_and_paths_under_a_click() {
        let t = term("see src/main.rs:42 now");
        let line = t.view_line(0, 0);
        assert_eq!(t.word_at(line, 6), Some((4, 18)));
        assert_eq!(t.word_at(line, 3), Some((3, 4)), "a blank is a word of one");
        let chars: Vec<char> = t.line_chars(line).into_iter().map(|(_, c)| c).collect();
        assert_eq!(
            path_at(&chars, 8),
            Some(("src/main.rs".into(), Some(42), None))
        );
        assert_eq!(path_at(&chars, 1), None, "a word without a slash or dot");
        let text: Vec<char> = "(at /tmp/a b.rs:3:9.) 'x/y.txt'".chars().collect();
        assert_eq!(path_at(&text, 6), Some(("/tmp/a".into(), None, None)));
        assert_eq!(path_at(&text, 12), Some(("b.rs".into(), Some(3), Some(9))));
        assert_eq!(path_at(&text, 10), None, "a blank is no path");
        assert_eq!(path_at(&text, 26), Some(("x/y.txt".into(), None, None)));
        let url: Vec<char> = "file:///p/a.rs:7".chars().collect();
        assert_eq!(path_at(&url, 9), Some(("/p/a.rs".into(), Some(7), None)));
    }

    #[test]
    fn web_addresses_in_text() {
        let at = |text: &str, index: usize| {
            let chars: Vec<char> = text.chars().collect();
            url_at(&chars, index)
        };
        let pr = "https://example.com/owner/repo/pull/341";
        assert_eq!(
            at(pr, 0).as_deref(),
            Some(pr),
            "plain, from its first character"
        );
        assert_eq!(at(&format!("PR: {pr}"), 30).as_deref(), Some(pr));
        // Punctuation that ends a sentence is not part of it.
        assert_eq!(at(&format!("Opened {pr}."), 10).as_deref(), Some(pr));
        assert_eq!(at(&format!("{pr}, then {pr}?!"), 5).as_deref(), Some(pr));
        // Brackets and quotes it did not open are not part of it.
        assert_eq!(at(&format!("(see {pr})"), 10).as_deref(), Some(pr));
        assert_eq!(at(&format!("[{pr}]"), 3).as_deref(), Some(pr));
        assert_eq!(at(&format!("'{pr}'"), 3).as_deref(), Some(pr));
        assert_eq!(at(&format!("\"{pr}\""), 3).as_deref(), Some(pr));
        assert_eq!(at(&format!("<{pr}>"), 3).as_deref(), Some(pr));
        // Ones it did open are.
        let wiki = "https://example.com/wiki/Crab_(food)";
        assert_eq!(at(&format!("({wiki})."), 4).as_deref(), Some(wiki));
        assert_eq!(
            at(wiki, 33).as_deref(),
            Some(wiki),
            "from inside the brackets"
        );
        // A query and a fragment.
        let query = "http://example.com/search?q=a+b&page=2#results";
        assert_eq!(at(&format!("go {query}"), 20).as_deref(), Some(query));
        // Two back to back are two.
        let two = "https://example.com/a,https://example.com/b";
        assert_eq!(at(two, 25).as_deref(), Some("https://example.com/b"));
        assert_eq!(at(two, 3).as_deref(), Some("https://example.com/a"));
        // Not one: no address, a scheme alone, a blank, the text before.
        assert_eq!(at("see src/main.rs:42", 6), None);
        assert_eq!(at("https:// and", 2), None);
        assert_eq!(at(&format!("x {pr}"), 1), None);
        assert_eq!(at(&format!("see:{pr}"), 1), None);
        assert_eq!(at("ftp://example.com/file", 4), None);
        assert_eq!(at("", 0), None);
        assert_eq!(at(pr, 99), None);
    }

    #[test]
    fn a_web_address_is_found_across_a_wrap() {
        let mut t = Term::new(20, 4);
        // 39 characters at 20 columns: the terminal wraps it once.
        let pr = "https://example.com/owner/repo/pull/341";
        t.advance(format!("{pr} ok\r\nnext").as_bytes());
        let first = t.view_line(0, 0);
        let whole = Link {
            url: pr.to_owned(),
            spans: vec![(first, 0, 20), (first + 1, 0, 19)],
        };
        assert_eq!(t.link_at(first, 3), Some(whole.clone()));
        assert_eq!(t.link_at(first + 1, 10), Some(whole));
        assert_eq!(t.link_at(first + 1, 20), None, "past it, on the blank");
        assert_eq!(t.link_at(first + 2, 1), None, "a newline ends the line");
        // A hard newline is not a wrap: each row is its own line.
        let mut t = Term::new(20, 4);
        t.advance(b"https://example.com/\r\nowner/repo");
        let first = t.view_line(0, 0);
        assert_eq!(
            t.link_at(first, 3).map(|l| l.url),
            Some("https://example.com/".to_owned())
        );
        assert_eq!(t.link_at(first + 1, 3), None);
    }

    #[test]
    fn osc_8_links_are_kept_per_cell() {
        let mut t = Term::new(20, 4);
        // BEL and ST both end it; the link is the text between the two.
        t.advance(b"a \x1b]8;;https://example.com/one\x07here\x1b]8;;\x07 b");
        t.advance(b"\r\n\x1b]8;id=x;https://example.com/two\x1b\\there\x1b]8;;\x1b\\");
        let first = t.view_line(0, 0);
        assert_eq!(t.screen_text(), "a here b\nthere");
        let link = t.link_at(first, 3).expect("osc 8 link");
        assert_eq!(link.url, "https://example.com/one");
        assert_eq!(link.spans, vec![(first, 2, 6)]);
        assert_eq!(t.link_at(first, 7), None, "after it closed");
        assert_eq!(
            t.link_at(first + 1, 0).map(|l| l.url).as_deref(),
            Some("https://example.com/two")
        );
        // The same target twice is one entry.
        t.advance(b"\x1b]8;;https://example.com/one\x07x\x1b]8;;\x07");
        assert_eq!(t.links.len(), 2);
        // A link wins over an address in its visible text.
        let mut t = Term::new(40, 4);
        t.advance(b"\x1b]8;;https://example.com/real\x07https://example.com/shown\x1b]8;;\x07");
        assert_eq!(
            t.link_at(t.view_line(0, 0), 5).map(|l| l.url).as_deref(),
            Some("https://example.com/real")
        );
        // A second link before the first ends replaces it; one never
        // closed runs on, across a wrap, until a reset.
        let mut t = Term::new(10, 4);
        t.advance(b"\x1b]8;;https://example.com/a\x07ab\x1b]8;;https://example.com/b\x07cd");
        let first = t.view_line(0, 0);
        assert_eq!(
            t.link_at(first, 0).map(|l| l.spans),
            Some(vec![(first, 0, 2)])
        );
        t.advance(b"efghijklmn\x1b[0m");
        let b = t.link_at(first + 1, 1).expect("still open across the wrap");
        assert_eq!(b.url, "https://example.com/b");
        assert_eq!(b.spans, vec![(first, 2, 10), (first + 1, 0, 4)]);
        t.advance(b"\x1bco");
        assert_eq!(t.visible_row(0, 0)[0].link, 0, "a reset ends it");
        // Other schemes, and a target with a blank, are not followed.
        let mut t = Term::new(20, 4);
        t.advance(b"\x1b]8;;javascript:alert(1)\x07x\x1b]8;;mailto:a@example.com\x07y");
        t.advance(b"\x1b]8;;https://example.com/a b\x07z\x1b]8;;\x07");
        assert!(t.visible_row(0, 0)[..3].iter().all(|c| c.link == 0));
        assert!(t.links.is_empty());
        // File targets are.
        t.advance(b"\x1b]8;;file:///tmp/notes.txt\x07f\x1b]8;;\x07");
        assert_eq!(
            t.link_url(t.visible_row(0, 0)[3].link),
            Some("file:///tmp/notes.txt")
        );
    }

    #[test]
    fn the_palette_matches_xterm() {
        let named = [[0.5; 4]; 16];
        assert_eq!(palette(3, &named), [0.5; 4]);
        assert_eq!(palette(16, &named), [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(palette(231, &named), [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(palette(232, &named)[0], 8.0 / 255.0);
    }
}
