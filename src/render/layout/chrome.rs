//! The window's frame around the text: toolbar, tabs, sidebar, find bar
//! geometry, palette, home screen, scrollbar, breadcrumbs, response strip,
//! and the hit targets they leave behind.

use super::*;

/// Chrome heights in points. Deliberately fixed rather than multiples of
/// `line_height`: a control's size is a property of the platform, not of the
/// font the user picked. Tie them to the font and a 16pt setting grows the
/// tab bar by 23%, which no Mac app does.
/// Shared by document and terminal tabs.
pub const TAB_BAR_HEIGHT: f32 = 36.0;
pub const TOOLBAR_HEIGHT: f32 = 48.0;
pub const STATUS_HEIGHT: f32 = 28.0;
pub const BREADCRUMB_HEIGHT: f32 = 28.0;
/// The panel's title, with its actions at the right of the same row. Every
/// sidebar panel starts its content this far down.
pub const SIDEBAR_HEADER_HEIGHT: f32 = 40.0;
pub const SIDEBAR_ROW_HEIGHT: f32 = 28.0;
/// How much of its fill a selection in the Explorer keeps while the tree
/// does not have the keyboard.
const SIDEBAR_UNFOCUSED_FILL: f32 = 0.6;
/// How far its text moves from the accent toward plain text then.
const SIDEBAR_UNFOCUSED_TEXT: f32 = 0.55;
pub const FIND_ROW_HEIGHT: f32 = 34.0;
/// The find bar is a panel at most this wide at the top right of the
/// text (or the terminal's screen), over it rather than taking rows
/// from it, with this much air to the edges. It used to take two rows
/// across the column, which moved the whole file down to search it.
pub const FIND_PANEL_WIDTH: f32 = 560.0;
pub const FIND_PANEL_MARGIN: f32 = 6.0;

/// Every rectangle in the find bar, for drawing and for hit testing.
///
/// These were two sets of hand-written numbers: the drawing put a button at
/// `right - 180.0` and the click handler decided what had been pressed with
/// its own `right - 180.0`, its own `66.0`-point option slots and its own row
/// arithmetic. They were already only approximately the same, and the option
/// chips could be toggled by clicking beside them. One description, used by
/// both, is the rule in this codebase for a reason.
#[derive(Clone, Copy)]
pub struct FindGeometry {
    pub find_field: Viewport,
    pub replace_field: Viewport,
    /// Aa, Word, .* and Project, in that order.
    pub options: [Viewport; 4],
    pub previous: Viewport,
    pub next: Viewport,
    pub close: Viewport,
    /// "Replace"/"Search" and "All"/"Open", which is what the second row's
    /// buttons do in document and project mode respectively.
    pub replace_one: Viewport,
    pub replace_all: Viewport,
    /// The chevron that shows and hides the replace row; no width
    /// without one.
    pub toggle: Viewport,
}

impl FindGeometry {
    pub fn new(rect: Viewport) -> Self {
        Self::with_chips(rect, 4)
    }

    /// The bar with only the first `chips` option chips: the terminal's
    /// has no Project. The others are left with no width, so nothing hits
    /// them, and the field takes their room.
    pub fn with_chips(rect: Viewport, chips: usize) -> Self {
        const PAD: f32 = 12.0;
        const GAP: f32 = 6.0;
        const CHIP: f32 = 46.0;
        const NAV: f32 = 30.0;
        let row = |index: f32| Viewport {
            x: rect.x,
            y: rect.y + index * FIND_ROW_HEIGHT,
            width: rect.width,
            height: FIND_ROW_HEIGHT,
        };
        let inset = |r: Viewport, height: f32| Viewport {
            y: r.y + (FIND_ROW_HEIGHT - height) * 0.5,
            height,
            ..r
        };
        let control = 26.0;
        let right = rect.x + rect.width - PAD;
        // Right to left: close, the two nav buttons, then the option chips.
        let close = inset(
            Viewport {
                x: right - NAV,
                width: NAV,
                ..row(0.0)
            },
            control,
        );
        let next = inset(
            Viewport {
                x: close.x - GAP - NAV,
                width: NAV,
                ..row(0.0)
            },
            control,
        );
        let previous = inset(
            Viewport {
                x: next.x - GAP - NAV,
                width: NAV,
                ..row(0.0)
            },
            control,
        );
        let chips_right = previous.x - PAD;
        let shown = chips.min(4) as f32;
        let mut options = [close; 4];
        for (index, slot) in options.iter_mut().enumerate() {
            let at = index as f32;
            *slot = if at < shown {
                let x = chips_right - CHIP * (shown - at) - GAP * (shown - 1.0 - at);
                inset(
                    Viewport {
                        x,
                        width: CHIP,
                        ..row(0.0)
                    },
                    control,
                )
            } else {
                Viewport {
                    x: chips_right,
                    width: 0.0,
                    ..inset(row(0.0), control)
                }
            };
        }
        let field_width = (options[0].x - PAD - (rect.x + PAD)).max(0.0);
        let find_field = inset(
            Viewport {
                x: rect.x + PAD,
                width: field_width,
                ..row(0.0)
            },
            control,
        );
        // The second row's buttons sit under the chips, so the two fields keep
        // the same width and the eye has one left edge to follow.
        let replace_all = inset(
            Viewport {
                x: options[2].x,
                width: options[3].x + options[3].width - options[2].x,
                ..row(1.0)
            },
            control,
        );
        let replace_one = inset(
            Viewport {
                x: options[0].x,
                width: options[1].x + options[1].width - options[0].x,
                ..row(1.0)
            },
            control,
        );
        Self {
            find_field,
            replace_field: inset(
                Viewport {
                    x: find_field.x,
                    width: field_width,
                    ..row(1.0)
                },
                control,
            ),
            options,
            previous,
            next,
            close,
            replace_one,
            replace_all,
            toggle: Viewport {
                width: 0.0,
                ..find_field
            },
        }
    }

    /// The bar as a panel with `rows` rows (find, and replace under it)
    /// at the top right of `rect`, with its toggle for the replace row
    /// at the left when `toggle`; the terminal's bar has neither.
    pub fn panel(rect: Viewport, chips: usize, toggle: bool) -> Self {
        let mut g = Self::with_chips(rect, chips);
        if toggle {
            const TOGGLE: f32 = 22.0;
            g.toggle = Viewport {
                x: g.find_field.x - 4.0,
                width: TOGGLE,
                ..g.find_field
            };
            g.find_field.x += TOGGLE;
            g.find_field.width = (g.find_field.width - TOGGLE).max(0.0);
            g.replace_field.x += TOGGLE;
            g.replace_field.width = (g.replace_field.width - TOGGLE).max(0.0);
        }
        g
    }
}
/// The find bar's panel with `rows` rows at the top right of `column`,
/// the room under the breadcrumbs: as wide as [`FIND_PANEL_WIDTH`] or
/// the column less its margins.
pub fn find_panel(column: Viewport, rows: usize) -> Viewport {
    let width = FIND_PANEL_WIDTH
        .min(column.width - FIND_PANEL_MARGIN * 2.0)
        .max(0.0);
    Viewport {
        x: column.x + column.width - FIND_PANEL_MARGIN - width,
        y: column.y + FIND_PANEL_MARGIN,
        width,
        height: FIND_ROW_HEIGHT * rows as f32,
    }
}

/// The text rows under a find panel of `rows` rows: what it hides at
/// the top of the text, for a match to be shown below it.
pub fn find_panel_rows(rows: usize, line_height: f32) -> usize {
    ((FIND_PANEL_MARGIN + FIND_ROW_HEIGHT * rows as f32 - TEXT_TOP_PAD) / line_height.max(1.0))
        .ceil()
        .max(0.0) as usize
}

/// Air above the first line, so text is not glued to whatever is above it.
pub const TEXT_TOP_PAD: f32 = 8.0;
/// The response strip: one row of status and facts, one of segment buttons.
pub const RESPONSE_STRIP_HEIGHT: f32 = 72.0;
/// Narrowest the editor column may get before the sidebar gives way.
pub const EDITOR_MIN_WIDTH: f32 = 140.0;

/// Where everything in the window is.
///
/// There is exactly one of these per frame and everything reads it: the
/// renderer to draw, the mouse handlers to hit-test, the key handlers to know
/// how many rows fit. It exists because those used to work it out separately
/// and disagree. The renderer took the tab bar, the padding and the find bar
/// off the text area; the row count behind scrolling took off only the status
/// line, so the caret walked below the last drawn row and the end of a file
/// could not be scrolled into view; and clicks subtracted nothing at all, so
/// every one landed two rows low and a sidebar's width to the right.
#[derive(Clone, Debug)]
pub struct Chrome {
    pub toolbar: Viewport,
    /// The icon strip at the far left: Explorer, Search, Source Control,
    /// MCP. There whether or not the sidebar is.
    pub activity: Viewport,
    pub sidebar: Option<Viewport>,
    /// Across the top of the editor column.
    pub tabs: Viewport,
    pub breadcrumbs: Viewport,
    /// Under the tabs, one row for Find and two with Replace.
    pub find: Option<Viewport>,
    /// Above the text of a response tab: status, facts and the segment
    /// switch. `None` for every other document.
    pub response: Option<Viewport>,
    /// The terminal panel under the editor column, spanning every pane.
    pub terminal: Option<Viewport>,
    /// Agents mode's workspace inspector, at the right of the terminal.
    pub inspector: Option<Viewport>,
    /// The column beside the sidebar in Flows, which has it whole.
    pub page: Option<Viewport>,
    /// The text itself: line numbers and lines, nothing else.
    pub text: Viewport,
    /// Across the bottom of the whole window.
    pub status: Viewport,
    /// The preview pane: the right half of the focused pane's text, when
    /// a Markdown preview is showing beside it.
    pub preview: Option<Viewport>,
    /// How many editor panes share the column.
    pub panes: usize,
    /// The panes that do not have the keyboard, by pane index, each with
    /// its own tab bar, breadcrumbs and text. The focused pane is the
    /// `tabs`, `breadcrumbs`, `find`, `response` and `text` above.
    pub others: Vec<(usize, PaneChrome)>,
}

/// The rectangles of an unfocused pane.
#[derive(Clone, Copy, Debug)]
pub struct PaneChrome {
    pub tabs: Viewport,
    pub breadcrumbs: Viewport,
    pub text: Viewport,
}

impl PaneChrome {
    /// Tabs through text, as one target.
    pub fn whole(&self) -> Viewport {
        Viewport {
            x: self.tabs.x,
            y: self.tabs.y,
            width: self.tabs.width,
            height: self.text.y + self.text.height - self.tabs.y,
        }
    }
}

/// Between two panes: the divider's hairline.
pub const PANE_GAP: f32 = 1.0;
/// Room between a pane's text and the divider on its right, so a line
/// that runs on is cut short of the hairline rather than against it.
pub const PANE_TEXT_END: f32 = 8.0;
/// The narrowest the text or the page beside it is dragged to.
pub const PREVIEW_MIN: f32 = 160.0;
/// Points on the page's side of the split that take the divider's drag
/// rather than the page: a native view over the text would take the press.
pub const PREVIEW_GRAB: f32 = 6.0;

impl Chrome {
    /// `sidebar` is its width when showing. `find_rows` is 0, 1 or 2.
    pub fn new(window: Viewport, sidebar: Option<f32>, find_rows: usize) -> Chrome {
        Chrome::with_response(window, sidebar, find_rows, false)
    }

    /// As [`Chrome::new`], with the response strip when the active document
    /// is a response tab.
    pub fn with_response(
        window: Viewport,
        sidebar: Option<f32>,
        find_rows: usize,
        response: bool,
    ) -> Chrome {
        Chrome::with_panes(window, sidebar, find_rows, response, 1, 0, None)
    }

    /// As [`Chrome::with_response`], with the editor column shared equally
    /// by `panes` panes, of which `focused` has the keyboard.
    pub fn with_panes(
        window: Viewport,
        sidebar: Option<f32>,
        find_rows: usize,
        response: bool,
        panes: usize,
        focused: usize,
        terminal: Option<f32>,
    ) -> Chrome {
        let status_height = STATUS_HEIGHT.min(window.height);
        let status = Viewport {
            x: window.x,
            y: window.y + window.height - status_height,
            width: window.width,
            height: status_height,
        };
        let body = Viewport {
            height: window.height - status_height,
            ..window
        };
        let (toolbar, body) = body.split_top(TOOLBAR_HEIGHT);
        let activity = body.take_left(ACTIVITY_WIDTH.min(body.width));
        let body = body.inset_left(activity.width);

        // A sidebar that would squeeze the editor to nothing is not shown.
        let sidebar = sidebar
            .filter(|width| body.width > width + EDITOR_MIN_WIDTH)
            .map(|width| body.take_left(width));
        let full_column = match sidebar {
            Some(rect) => body.inset_left(rect.width),
            None => body,
        };
        // The terminal takes the bottom of the column, leaving the editor
        // at least a tab bar, breadcrumbs and a few lines.
        let (full_column, terminal) = match terminal {
            Some(height) => {
                let keep = TAB_BAR_HEIGHT + BREADCRUMB_HEIGHT + 80.0;
                let height = height.min(full_column.height - keep).max(0.0);
                let (top, bottom) = full_column.split_top(full_column.height - height);
                (top, (height > 0.0).then_some(bottom))
            }
            None => (full_column, None),
        };
        let panes = panes.max(1);
        let focused = focused.min(panes - 1);
        let pane_width =
            ((full_column.width - PANE_GAP * (panes - 1) as f32) / panes as f32).max(0.0);
        let pane_column = |index: usize| Viewport {
            x: full_column.x + index as f32 * (pane_width + PANE_GAP),
            width: pane_width,
            ..full_column
        };
        // A pane with another to its right keeps its text off the divider.
        let text_end = |index: usize, text: Viewport| {
            if index + 1 < panes {
                Viewport {
                    width: (text.width - PANE_TEXT_END).max(0.0),
                    ..text
                }
            } else {
                text
            }
        };
        let mut others = Vec::new();
        for index in (0..panes).filter(|i| *i != focused) {
            let (tabs, rest) = pane_column(index).split_top(TAB_BAR_HEIGHT);
            let (breadcrumbs, rest) = rest.split_top(BREADCRUMB_HEIGHT);
            let (_, text) = rest.split_top(TEXT_TOP_PAD);
            let text = text_end(index, text);
            others.push((
                index,
                PaneChrome {
                    tabs,
                    breadcrumbs,
                    text,
                },
            ));
        }
        let column = pane_column(focused);

        let (tabs, rest) = column.split_top(TAB_BAR_HEIGHT);
        let (breadcrumbs, rest) = rest.split_top(BREADCRUMB_HEIGHT);
        let find = match find_rows {
            0 => None,
            rows => Some(find_panel(rest, rows)),
        };
        let (response, rest) = if response {
            let (strip, rest) = rest.split_top(RESPONSE_STRIP_HEIGHT);
            (Some(strip), rest)
        } else {
            (None, rest)
        };
        let (_, text) = rest.split_top(TEXT_TOP_PAD);
        let text = text_end(focused, text);

        Chrome {
            toolbar,
            activity,
            sidebar,
            tabs,
            breadcrumbs,
            find,
            response,
            terminal,
            inspector: None,
            page: None,
            text,
            status,
            preview: None,
            panes,
            others,
        }
    }

    /// Gives the right half of the focused pane's text to the preview. The
    /// text keeps the left half, on a whole point.
    /// Gives the text `share` of the editor column's room and the page
    /// beside it the rest, each at least [`PREVIEW_MIN`] wide while the
    /// column has room for both. `only` gives the page the whole column.
    pub fn split_preview(&mut self, share: f32, only: bool) {
        if only {
            self.preview = Some(self.text);
            self.text.width = 0.0;
            return;
        }
        let room = (self.text.width - PANE_GAP).max(0.0);
        let least = PREVIEW_MIN.min(room / 2.0);
        let left = (room * share.clamp(0.0, 1.0))
            .floor()
            .clamp(least, (room - least).max(least));
        let preview = Viewport {
            x: self.text.x + left + PANE_GAP,
            width: (self.text.width - left - PANE_GAP).max(0.0),
            ..self.text
        };
        self.text.width = left;
        self.preview = Some(preview);
    }

    /// Agents mode: the terminal takes the editor column whole, and the
    /// activity strip goes, so the sidebar starts at the window's edge.
    /// The editor's rectangles are left with no height at the column's
    /// top, so nothing draws or answers a click there. `inspector` is the
    /// workspace inspector's width, taken from the column's right when the
    /// terminal keeps `terminal_min` beside it.
    pub fn terminal_only(mut self, inspector: Option<f32>, terminal_min: f32) -> Chrome {
        let strip = self.activity.width;
        self.activity.width = 0.0;
        if let Some(sidebar) = &mut self.sidebar {
            sidebar.x -= strip;
        }
        self.tabs.x -= strip;
        self.tabs.width += strip;
        let column = Viewport {
            height: self.status.y - self.tabs.y,
            ..self.tabs
        };
        let empty = Viewport {
            height: 0.0,
            ..self.tabs
        };
        self.tabs = empty;
        self.breadcrumbs = empty;
        self.text = empty;
        self.find = None;
        self.response = None;
        self.preview = None;
        self.others.clear();
        self.panes = 1;
        let mut column = column;
        if let Some(width) = inspector.filter(|w| column.width - w >= terminal_min) {
            column.width -= width;
            self.inspector = Some(Viewport {
                x: column.x + column.width,
                width,
                ..column
            });
        }
        self.terminal = Some(column);
        self
    }

    /// Flows: one page has the editor column whole, as the terminal has it
    /// in Agents mode. The editor and the terminal draw and answer nothing.
    pub fn page_only(self) -> Chrome {
        let mut chrome = self.terminal_only(None, 0.0);
        chrome.page = chrome.terminal.take();
        chrome
    }

    /// A point in the window, as a point relative to the text area, which is
    /// what [`offset_at_point`] takes.
    pub fn to_text(&self, x: f32, y: f32) -> (f32, f32) {
        (x - self.text.x, y - self.text.y)
    }
}

/// What a click on the home screen does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeAction {
    OpenFolder,
    NewFile,
    FindFile,
    OpenProject(std::path::PathBuf),
    /// Open these files, the last one shown.
    OpenFiles(Vec<std::path::PathBuf>),
    /// Show this repository in Source Control.
    ShowRepo(std::path::PathBuf),
    /// Open this saved MCP call and run it.
    RunCall(std::path::PathBuf),
    /// Show this terminal session, with the keyboard.
    ShowTerminal(usize),
    /// Install the downloaded update: Help > Restart to Update.
    RestartToUpdate,
    /// Open the app on disk again: Help > Restart crc.
    Restart,
}

/// A clickable row on the home screen.
#[derive(Clone, Debug)]
pub struct HomeHit {
    pub rect: Viewport,
    pub action: HomeAction,
}

/// The height of a Home row, and what one wheel line scrolls.
pub const HOME_ROW: f32 = 30.0;

/// How many recent folders Home lists: as many as the session keeps.
/// The column scrolls, so the pane does not bound the list.
pub const HOME_RECENT: usize = 8;

/// How far Home is scrolled, kept per window like the other pages'.
/// Home lays out everything it has and cuts to the pane; what is below
/// the pane is reached with the wheel, Page Up and Down, Home and End.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HomeView {
    /// How far the column is scrolled, in points.
    pub scroll: f32,
    /// Where it was drawn, for the wheel and the page keys.
    pub rect: Option<Viewport>,
    /// How tall the content was last frame, which bounds the scroll.
    pub content: f32,
}

impl HomeView {
    /// The most the column can scroll: what does not fit the pane.
    pub fn max_scroll(&self) -> f32 {
        let visible = self.rect.map_or(0.0, |r| r.height);
        (self.content - visible).max(0.0)
    }

    pub fn scroll_by(&mut self, points: f32) {
        self.scroll = (self.scroll + points).clamp(0.0, self.max_scroll());
    }

    /// Page Down (`pages` 1.0) or Page Up (-1.0): a pane's height less a
    /// row, so the last row seen is the first row then.
    pub fn page_by(&mut self, pages: f32) {
        let visible = self.rect.map_or(0.0, |r| r.height);
        self.scroll_by(pages * (visible - HOME_ROW).max(HOME_ROW));
    }

    pub fn to_top(&mut self) {
        self.scroll = 0.0;
    }

    pub fn to_end(&mut self) {
        self.scroll = self.max_scroll();
    }

    /// Whether the point is on the column as last drawn.
    pub fn over(&self, x: f32, y: f32) -> bool {
        self.rect.is_some_and(|r| r.contains(x, y))
    }

    /// For the self-test: how far it is scrolled, of how far it can be.
    pub fn report(&self) -> String {
        format!("{:.0} of {:.0}", self.scroll, self.max_scroll())
    }
}

/// The widest Home's column gets. Wider, and a row's detail drifts away
/// from its label and the shortcut on the right from both.
pub const HOME_MEASURE: f32 = 680.0;

/// Home's column in `rect`: its left edge and its width. Centred once the
/// pane is wider than the column; on a narrow pane it keeps a margin.
pub fn home_column(rect: Viewport) -> (f32, f32) {
    let width = (rect.width - 112.0)
        .clamp(240.0, HOME_MEASURE)
        .min((rect.width - 56.0).max(0.0));
    let x = rect.x + ((rect.width - width) / 2.0).max(28.0);
    (x, width)
}

/// A folder's path cut to fit: the home folder as `~`, then, when the
/// whole does not fit, the middle elided and the last two components
/// kept, since where a folder sits says more than where its disk starts.
/// `fits` says whether a candidate fits the room.
pub fn elide_path(path: &str, mut fits: impl FnMut(&str) -> bool) -> String {
    let path = shorten_home(path);
    if fits(&path) {
        return path;
    }
    let parts: Vec<&str> = path.split('/').collect();
    let n = parts.len();
    let tail = |keep: usize| parts[n - keep.min(n)..].join("/");
    let mut candidates = Vec::new();
    // The head is the root's first folder or `~`, kept when something
    // lies between it and the last two parts.
    let head = if parts[0].is_empty() { 2 } else { 1 };
    if n > head + 2 {
        candidates.push(format!("{}/\u{2026}/{}", parts[..head].join("/"), tail(2)));
    }
    if n > 2 {
        candidates.push(format!("\u{2026}/{}", tail(2)));
    }
    if n > 1 {
        candidates.push(format!("\u{2026}/{}", tail(1)));
    }
    candidates
        .into_iter()
        .find(|c| fits(c))
        .unwrap_or_else(|| tail(1))
}

/// The home screen: what the editor column shows with nothing open.
///
/// Drawn natively rather than as a Markdown document, so it can have rows
/// you click, the project's recent folders, and the UI font instead of a
/// monospace table. Appends to `out`; the caller clears and paints the
/// background first, as for every other panel. `update` is a downloaded
/// release's version; `replaced` says the app on disk was replaced under
/// this one, which a restart puts right. `hits` receives the rows.
///
/// Unscrolled: for a pane that keeps no [`HomeView`], such as the other
/// half of a split. The focused pane draws with [`build_home_view`].
#[allow(clippy::too_many_arguments)]
pub fn build_home(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    theme: &Theme,
    project: Option<&std::path::Path>,
    recent: &[std::path::PathBuf],
    summary: Option<&crate::project::workspace::Summary>,
    terminals: &[(String, String)],
    update: Option<&str>,
    replaced: bool,
    hits: &mut Vec<HomeHit>,
) {
    let mut view = HomeView::default();
    build_home_view(
        out, atlas, rect, theme, project, recent, summary, terminals, update, replaced, &mut view,
        hits,
    );
}

/// [`build_home`] scrolled by `view`, which learns where the column was
/// drawn and how tall its content is. Everything is laid out; what lies
/// outside `rect` is cut away, from the glyphs, the hits and the hotspots.
#[allow(clippy::too_many_arguments)]
pub fn build_home_view(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    theme: &Theme,
    project: Option<&std::path::Path>,
    recent: &[std::path::PathBuf],
    summary: Option<&crate::project::workspace::Summary>,
    terminals: &[(String, String)],
    update: Option<&str>,
    replaced: bool,
    view: &mut HomeView,
    hits: &mut Vec<HomeHit>,
) {
    const ROW: f32 = HOME_ROW;
    const GAP: f32 = 18.0;
    hits.clear();
    view.rect = None;
    if rect.width < 200.0 || rect.height < 120.0 {
        view.content = 0.0;
        view.scroll = 0.0;
        return;
    }
    view.rect = Some(rect);
    // Last frame's content bounds this frame's scroll, as on the pages.
    view.scroll_by(0.0);
    let start = out.len();
    let spots = super::ui::hotspots_len();
    let (x, width) = home_column(rect);
    let compact = rect.height < 440.0 && width >= 480.0;
    let top_pad = if compact {
        16.0
    } else {
        (rect.height * 0.06).clamp(24.0, 48.0)
    };
    let mut y = rect.y + top_pad - view.scroll;
    // Nothing is left out for want of height: the column scrolls.
    let bottom = f32::INFINITY;
    let dim = theme.status_text;

    // Wordmark and the one-line situation report.
    let logo = Viewport {
        x,
        y,
        width: 40.0,
        height: 40.0,
    };
    push_surface(
        out,
        logo,
        12.0,
        theme.palette_border,
        theme.sidebar_background,
    );
    for (dx, dy, w, h, ink) in [
        (10.0, 10.0, 3.0, 20.0, theme.accent),
        (16.0, 15.0, 14.0, 3.0, theme.syn_keyword),
        (16.0, 22.0, 10.0, 3.0, theme.syn_function),
    ] {
        push_rounded_rect(
            out,
            Viewport {
                x: x + dx,
                y: y + dy,
                width: w,
                height: h,
            },
            1.5,
            ink,
        );
    }
    push_prose(
        out,
        atlas,
        x + 52.0,
        y + 1.0,
        26.0,
        Face::Bold,
        "crc",
        theme.text,
        width - 52.0,
    );
    let line = |y: f32| Viewport {
        x,
        y,
        width,
        height: 20.0,
    };
    let situation = match project.and_then(|p| p.file_name()) {
        Some(name) => format!("Nothing is open in {}.", name.to_string_lossy()),
        None => "No project is open.".to_owned(),
    };
    if compact {
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x: x + 126.0,
                width: width - 126.0,
                ..line(y + 10.0)
            },
            &situation,
            dim,
        );
        y += 54.0;
    } else {
        push_ui_text_elided(out, atlas, line(y + 52.0), &situation, dim);
        y += 72.0 + GAP;
    }

    let section = |out: &mut Vec<GlyphInstance>, atlas: &mut Atlas, y: &mut f32, title: &str| {
        push_section_title(out, atlas, line(*y), title, theme);
        *y += 28.0;
    };

    // A downloaded update waits for one click.
    if let Some(version) = update
        && y + 22.0 + ROW <= bottom
    {
        section(out, atlas, &mut y, "Update");
        let rect = home_row(
            out,
            atlas,
            theme,
            (x, width),
            y,
            icons::REFRESH,
            &format!("crc {version} is ready"),
            "Restart to Update",
        );
        hits.push(HomeHit {
            rect,
            action: HomeAction::RestartToUpdate,
        });
        y += ROW + GAP;
    }

    // Start: the three things to do from here, each with its shortcut,
    // and the restart an install over the running app asks for.
    if !compact {
        section(out, atlas, &mut y, "Start");
    }
    let actions = [
        (
            icons::FOLDER,
            "Open Folder\u{2026}",
            shortcut_text(key_mods::COMMAND | key_mods::SHIFT, "O"),
            HomeAction::OpenFolder,
        ),
        (
            icons::NEW_FILE,
            "New File",
            shortcut_text(key_mods::COMMAND, "N"),
            HomeAction::NewFile,
        ),
        (
            icons::SEARCH,
            "Go to File",
            shortcut_text(key_mods::COMMAND, "P"),
            HomeAction::FindFile,
        ),
    ];
    let restart = replaced.then_some((
        icons::REFRESH,
        "Restart crc",
        String::new(),
        HomeAction::Restart,
    ));
    let wide = width >= 480.0;
    let card_width = ((width - 24.0) / 3.0).floor();
    for (i, (glyph, label, keys, action)) in actions.into_iter().enumerate() {
        let row = if wide {
            Viewport {
                x: x + i as f32 * (card_width + 12.0),
                y,
                width: card_width,
                height: 76.0,
            }
        } else {
            Viewport {
                x,
                y,
                width,
                height: 40.0,
            }
        };
        let over = hovered(row);
        let face = if pressed(row) {
            theme.control_pressed
        } else if over {
            theme.control_hover
        } else {
            theme.sidebar_background
        };
        push_surface(
            out,
            row,
            UI_RADIUS_LG,
            if over { theme.accent } else { theme.divider },
            face,
        );
        let ink = [theme.syn_function, theme.syn_type, theme.syn_keyword][i];
        let icon = Viewport {
            x: row.x + 10.0,
            y: row.y + if wide { 10.0 } else { 8.0 },
            width: 24.0,
            height: 24.0,
        };
        push_icon_scaled(out, atlas, icon, glyph, ink, 1.3);
        let key_width = key_cap_width(atlas, &keys);
        let cap = Viewport {
            x: row.x + row.width - key_width - 10.0,
            y: icon.y + 1.0,
            width: key_width,
            height: UI_CONTROL_SM,
        };
        push_key_cap(out, atlas, cap, &keys, face, theme);
        let text = if wide {
            Viewport {
                x: row.x + 14.0,
                y: y + 40.0,
                width: row.width - 28.0,
                height: 24.0,
            }
        } else {
            Viewport {
                x: row.x + 40.0,
                width: (cap.x - row.x - 44.0).max(0.0),
                ..row
            }
        };
        push_strong(out, atlas, text, label, theme.text);
        hotspot(row, Cursor::Pointing, Some(label));
        hits.push(HomeHit { rect: row, action });
        if !wide {
            y += 48.0;
        }
    }
    if wide {
        y += 80.0;
    }
    if let Some((glyph, label, keys, action)) = restart {
        let rect = home_row(out, atlas, theme, (x, width), y, glyph, label, &keys);
        hits.push(HomeHit { rect, action });
        y += ROW;
    }
    y += GAP;

    // Keep Start visible above an arbitrarily long list of sessions.
    // Within the list, sessions waiting for input come first.
    if !terminals.is_empty() && y + 22.0 + ROW <= bottom {
        section(out, atlas, &mut y, "Terminals");
        let mut order: Vec<usize> = (0..terminals.len()).collect();
        order.sort_by_key(|&i| !terminals[i].1.starts_with("waiting"));
        for i in order {
            if y + ROW > bottom {
                break;
            }
            let (name, doing) = &terminals[i];
            let rect = home_row(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::TERMINAL,
                name,
                doing,
            );
            if doing.starts_with("waiting") {
                push_rounded_rect(
                    out,
                    Viewport {
                        x: x - 6.0,
                        y: y + 12.5,
                        width: 5.0,
                        height: 5.0,
                    },
                    2.5,
                    theme.accent,
                );
            }
            hits.push(HomeHit {
                rect,
                action: HomeAction::ShowTerminal(i),
            });
            y += ROW;
        }
        y += GAP;
    }

    if let Some(summary) = summary {
        y = home_workspace(out, atlas, theme, (x, width), y, bottom, summary, hits);
    }

    // Recent: folders opened before, the name as the label and where it
    // is, cut to fit, dimmed after it. The whole path is the tooltip.
    let recent: Vec<&std::path::PathBuf> = recent
        .iter()
        .filter(|p| Some(p.as_path()) != project)
        .take(HOME_RECENT)
        .collect();
    if y + 22.0 + ROW <= bottom {
        section(out, atlas, &mut y, "Recent");
        if recent.is_empty() {
            // The small variant: under a heading, an icon would outweigh
            // the rows of the sections around it.
            let state =
                EmptyState::new("No recent folders", "Folders you open will be listed here.");
            let column = Viewport {
                x: x - UI_INSET,
                y,
                width: width + UI_INSET * 2.0,
                height: state.height(atlas, width + UI_INSET * 2.0),
            };
            push_empty_state(out, atlas, column, state, theme);
            y += column.height;
        }
        for path in recent {
            if y + ROW > bottom {
                break;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            let full = path.display().to_string();
            let room = home_detail_width(atlas, width, &name);
            let parent = path
                .parent()
                .map(|p| {
                    elide_path(&p.display().to_string(), |s| {
                        ui_text_width(atlas, s) <= room
                    })
                })
                .unwrap_or_default();
            let rect = home_row_tipped(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::FOLDER,
                &name,
                &parent,
                Some(&full),
            );
            hits.push(HomeHit {
                rect,
                action: HomeAction::OpenProject(path.clone()),
            });
            y += ROW;
        }
        y += GAP;
    }

    // Keys: the rest of the shortcuts, two columns, each key in a cap of
    // one width so they read as keys and the actions line up.
    let keys = [
        (
            shortcut_text(key_mods::COMMAND, "B"),
            "Show or hide the sidebar",
        ),
        (
            shortcut_text(key_mods::COMMAND | key_mods::OPTION, "G"),
            "Source Control",
        ),
        (
            shortcut_text(key_mods::COMMAND | key_mods::SHIFT, "F"),
            "Find in project",
        ),
        (
            shortcut_text(key_mods::COMMAND | key_mods::SHIFT, "C"),
            "Claude Code",
        ),
        (shortcut_text(key_mods::COMMAND, "O"), "Open a file"),
        (shortcut_text(key_mods::COMMAND, "="), "Zoom in"),
    ];
    const KEY_ROW: f32 = 28.0;
    let rows_needed = keys.len().div_ceil(2) as f32 * KEY_ROW;
    if y + 22.0 + rows_needed + 30.0 <= bottom {
        section(out, atlas, &mut y, "Keyboard shortcuts");
        let column = width / 2.0;
        let cap_w = keys
            .iter()
            .map(|(combo, _)| key_cap_width(atlas, combo))
            .fold(0.0, f32::max);
        for (i, (combo, what)) in keys.iter().enumerate() {
            let cx = x + (i % 2) as f32 * column;
            let cy = y + (i / 2) as f32 * KEY_ROW;
            let cap = Viewport {
                x: cx,
                y: cy + ((KEY_ROW - UI_CONTROL_SM) * 0.5).floor(),
                width: cap_w,
                height: UI_CONTROL_SM,
            };
            push_key_cap(out, atlas, cap, combo, theme.tab_active, theme);
            push_ui_text_elided(
                out,
                atlas,
                Viewport {
                    x: cx + cap_w + UI_INSET,
                    y: cy + 4.0,
                    width: (column - cap_w - UI_INSET * 2.0).max(0.0),
                    height: 20.0,
                },
                what,
                theme.text,
            );
        }
        y += rows_needed + GAP;
    }

    if y + 20.0 <= bottom {
        push_ui_text_elided(
            out,
            atlas,
            line(y),
            "Start typing to create an untitled document.",
            dim,
        );
        y += 20.0;
    }
    view.content = y + 16.0 - (rect.y - view.scroll);

    // Cut to the pane: a row scrolled out of it is neither seen, clicked
    // nor pointed at.
    let (top, bottom) = (rect.y, rect.y + rect.height);
    for quad in &mut out[start..] {
        clip_vertical(quad, top, bottom);
    }
    hits.retain_mut(|hit| {
        let y0 = hit.rect.y.max(top);
        let y1 = (hit.rect.y + hit.rect.height).min(bottom);
        hit.rect.y = y0;
        hit.rect.height = y1 - y0;
        y1 > y0
    });
    super::ui::clip_hotspots(spots, rect);
}

/// The width a Home row's label takes: its text, capped so the detail
/// after it keeps some room.
fn home_label_width(atlas: &mut Atlas, width: f32, label: &str) -> f32 {
    (ui_text_width(atlas, label) + 4.0).min(width * 0.6)
}

/// The room a Home row's detail has after its label.
fn home_detail_width(atlas: &mut Atlas, width: f32, label: &str) -> f32 {
    (width - 32.0 - home_label_width(atlas, width, label) - 10.0).max(0.0)
}

#[allow(clippy::too_many_arguments)]
fn home_row(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    theme: &Theme,
    (x, width): (f32, f32),
    y: f32,
    glyph: char,
    label: &str,
    detail: &str,
) -> Viewport {
    home_row_tipped(out, atlas, theme, (x, width), y, glyph, label, detail, None)
}

/// [`home_row`] with a tooltip: the whole of what the detail cut short.
#[allow(clippy::too_many_arguments)]
fn home_row_tipped(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    theme: &Theme,
    (x, width): (f32, f32),
    y: f32,
    glyph: char,
    label: &str,
    detail: &str,
    tip: Option<&str>,
) -> Viewport {
    const ROW: f32 = 30.0;
    let whole = Viewport {
        x: x - 8.0,
        y,
        width: width + 16.0,
        height: ROW,
    };
    let over = super::ui::hovered(whole);
    if over {
        push_rounded_rect(out, whole, UI_RADIUS, theme.row_hover);
    }
    hotspot(whole, Cursor::Pointing, tip);
    push_icon_centered(
        out,
        atlas,
        Viewport {
            x,
            y,
            width: 24.0,
            height: ROW,
        },
        glyph,
        if over {
            theme.accent
        } else {
            theme.status_text
        },
    );
    let label_w = home_label_width(atlas, width, label);
    let detail_w = home_detail_width(atlas, width, label);
    push_ui_text_elided(
        out,
        atlas,
        Viewport {
            x: x + 32.0,
            y: y + 5.0,
            width: label_w,
            height: 20.0,
        },
        label,
        theme.text,
    );
    push_ui_text_elided(
        out,
        atlas,
        Viewport {
            x: x + 32.0 + label_w + 10.0,
            y: y + 5.0,
            width: detail_w,
            height: 20.0,
        },
        detail,
        theme.status_text,
    );
    Viewport {
        x: x - 8.0,
        y,
        width: width + 16.0,
        height: ROW,
    }
}

/// Home's workspace sections: what waits on you, the repositories, and
/// what changed since the last visit. Each is left out when empty or when
/// it no longer fits. Returns where the next section starts.
#[allow(clippy::too_many_arguments)]
fn home_workspace(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    theme: &Theme,
    (x, width): (f32, f32),
    mut y: f32,
    bottom: f32,
    summary: &crate::project::workspace::Summary,
    hits: &mut Vec<HomeHit>,
) -> f32 {
    const ROW: f32 = 30.0;
    const GAP: f32 = 18.0;
    let dim = theme.status_text;
    let section = |out: &mut Vec<GlyphInstance>, atlas: &mut Atlas, y: &mut f32, title: &str| {
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x,
                y: *y,
                width,
                height: 20.0,
            },
            title,
            dim,
        );
        *y += 22.0;
        push_rect(out, atlas, [x, *y - 4.0], [width, 1.0], theme.hairline);
    };
    let settings = &summary.settings;

    // The session: the state doc to start from, the log and state to end with.
    let mut session = Vec::new();
    if let Some(state) = &settings.state {
        session.push((
            icons::FILE,
            "Start Session",
            "read where things stand",
            HomeAction::OpenFiles(vec![state.clone()]),
        ));
        let mut end = Vec::new();
        end.extend(settings.log.clone());
        end.push(state.clone());
        session.push((
            icons::HISTORY,
            "End Session",
            if settings.log.is_some() {
                "update the log and the state"
            } else {
                "update the state"
            },
            HomeAction::OpenFiles(end),
        ));
    }
    if !session.is_empty() && y + 22.0 + ROW <= bottom {
        section(out, atlas, &mut y, "Session");
        for (glyph, label, detail, action) in session {
            if y + ROW > bottom {
                break;
            }
            let rect = home_row(out, atlas, theme, (x, width), y, glyph, label, detail);
            hits.push(HomeHit { rect, action });
            y += ROW;
        }
        y += GAP;
    }

    if !summary.waiting.is_empty()
        && let Some(state) = &settings.state
        && y + 22.0 + ROW <= bottom
    {
        section(out, atlas, &mut y, "Waiting on you");
        for item in &summary.waiting {
            if y + ROW > bottom {
                break;
            }
            push_rect(out, atlas, [x + 9.0, y + 13.0], [5.0, 5.0], theme.accent);
            push_ui_text_elided(
                out,
                atlas,
                Viewport {
                    x: x + 32.0,
                    y: y + 5.0,
                    width: width - 32.0,
                    height: 20.0,
                },
                item,
                theme.text,
            );
            hits.push(HomeHit {
                rect: Viewport {
                    x: x - 8.0,
                    y,
                    width: width + 16.0,
                    height: ROW,
                },
                action: HomeAction::OpenFiles(vec![state.clone()]),
            });
            y += ROW;
        }
        y += GAP;
    }

    if !summary.repos.is_empty() && y + 22.0 + ROW <= bottom {
        section(out, atlas, &mut y, "Repositories");
        for repo in &summary.repos {
            if y + ROW > bottom {
                break;
            }
            let detail = match repo.changes {
                0 => repo.status.clone(),
                1 => format!("{}  ·  1 change", repo.status),
                n => format!("{}  ·  {n} changes", repo.status),
            };
            let full = repo.path.display().to_string();
            let rect = home_row_tipped(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::FOLDER,
                &repo.label,
                &detail,
                Some(&full),
            );
            hits.push(HomeHit {
                rect,
                action: HomeAction::ShowRepo(repo.path.clone()),
            });
            y += ROW;
        }
        y += GAP;
    }

    if !summary.calls.is_empty() && y + 22.0 + ROW <= bottom {
        section(out, atlas, &mut y, "Saved calls");
        for saved in &summary.calls {
            if y + ROW > bottom {
                break;
            }
            let rect = home_row(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::SYMBOL_METHOD,
                &saved.name,
                &saved.target,
            );
            hits.push(HomeHit {
                rect,
                action: HomeAction::RunCall(saved.path.clone()),
            });
            y += ROW;
        }
        y += GAP;
    }

    let committed: Vec<_> = summary
        .repos
        .iter()
        .filter(|r| !r.commits.is_empty())
        .collect();
    if summary.since.is_some()
        && (!committed.is_empty() || !summary.notes.is_empty())
        && y + 22.0 + ROW <= bottom
    {
        section(out, atlas, &mut y, "Since you were last here");
        for repo in committed {
            if y + ROW > bottom {
                break;
            }
            let detail = match repo.commits.len() {
                1 => format!("1 commit: {}", repo.commits[0]),
                n => format!("{n} commits, latest: {}", repo.commits[0]),
            };
            let rect = home_row(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::HISTORY,
                &repo.label,
                &detail,
            );
            hits.push(HomeHit {
                rect,
                action: HomeAction::ShowRepo(repo.path.clone()),
            });
            y += ROW;
        }
        for note in &summary.notes {
            if y + ROW > bottom {
                break;
            }
            let label = note
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let full = note.display().to_string();
            let room = home_detail_width(atlas, width, &label);
            let detail = note
                .parent()
                .map(|p| {
                    elide_path(&p.display().to_string(), |s| {
                        ui_text_width(atlas, s) <= room
                    })
                })
                .unwrap_or_default();
            let rect = home_row_tipped(
                out,
                atlas,
                theme,
                (x, width),
                y,
                icons::FILE,
                &label,
                &detail,
                Some(&full),
            );
            hits.push(HomeHit {
                rect,
                action: HomeAction::OpenFiles(vec![note.clone()]),
            });
            y += ROW;
        }
        y += GAP;
    }
    y
}

/// `/Users/name/...` as `~/...`, the way people read their own paths.
pub(super) fn shorten_home(path: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    shorten_home_in(path, &home)
}
/// [`shorten_home`] against a given home folder. The prefix has to end at
/// a path boundary, or a neighbour whose name starts with the user's own
/// would be shown as inside the home folder.
fn shorten_home_in(path: &str, home: &str) -> String {
    match path.strip_prefix(home) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => {
            format!("~{rest}")
        }
        _ => path.to_owned(),
    }
}

/// Width of the editor's overlay scrollbar thumb, in points.
pub const SCROLLBAR_WIDTH: f32 = 5.0;
/// Air between the thumb and the pane's edges.
pub(super) const SCROLLBAR_INSET: f32 = 4.0;
/// A thumb never shrinks below this, or a long file has nothing to grab.
pub(super) const SCROLLBAR_MIN_THUMB: f32 = 24.0;

/// The vertical run the thumb moves along: the pane's height less an inset
/// at each end.
pub fn scrollbar_track(viewport: Viewport) -> Viewport {
    Viewport {
        x: viewport.x + viewport.width - SCROLLBAR_WIDTH - SCROLLBAR_INSET,
        y: viewport.y + SCROLLBAR_INSET,
        width: SCROLLBAR_WIDTH,
        height: (viewport.height - 2.0 * SCROLLBAR_INSET).max(0.0),
    }
}

/// Where the overlay scrollbar's thumb is for a document in `viewport`, or
/// `None` when the whole document fits and there is nothing to scroll.
///
/// One function for drawing and for hit testing, so the thumb you grab is
/// the thumb you see. The thumb's share of the track is the view's share
/// of the lines, and its position is the scroll's share of the way to the
/// last position, which is what makes the bottom of the thumb meet the
/// bottom of the track exactly when the last line is in view.
/// Files up to this many lines have their wrapped rows counted for the
/// scrollbar; past it, lines outnumber the view anyway and count as one.
pub(super) const COUNT_ROWS_UP_TO: usize = 4000;

/// What the scrollbar measures in, and where the view is in it: screen rows
/// for a small wrapped file (a line may be several), shown lines otherwise
/// (a folded line is none). With rows counted, the line each row is in, to
/// map a drag back to a line.
pub(super) fn scroll_extent(buffer: &Buffer) -> (usize, f32, Vec<usize>) {
    let total = buffer.rope.len_lines();
    if !buffer.row_mode() {
        let at = buffer.scroll_line as f32 + buffer.scroll_fraction;
        return (total, at, Vec::new());
    }
    if buffer.wrap.is_some() && total <= COUNT_ROWS_UP_TO {
        let mut units = Vec::new();
        let mut at = 0.0;
        for line in 0..total {
            if line == buffer.scroll_line {
                at = (units.len() + buffer.scroll_row) as f32 + buffer.scroll_fraction;
            }
            let rows = buffer.row_starts(line).len();
            units.extend(std::iter::repeat_n(line, rows));
        }
        return (units.len(), at, units);
    }
    // Lines, less the ones folds hide, from the fold list alone.
    let hidden_before = |line: usize| -> usize {
        buffer
            .folds
            .iter()
            .map(|&(a, b)| (b + 1).min(line).saturating_sub(a))
            .sum()
    };
    let shown = total - hidden_before(total);
    let at =
        (buffer.scroll_line - hidden_before(buffer.scroll_line)) as f32 + buffer.scroll_fraction;
    (shown, at, Vec::new())
}

/// The line at shown position `unit`: the inverse of [`scroll_extent`].
pub(super) fn line_at_unit(buffer: &Buffer, unit: usize, units: &[usize]) -> usize {
    if !units.is_empty() {
        return units
            .get(unit)
            .copied()
            .unwrap_or(buffer.rope.len_lines().saturating_sub(1));
    }
    let mut line = unit;
    for &(a, b) in &buffer.folds {
        if a <= line {
            line += b + 1 - a;
        }
    }
    line
}

pub fn scrollbar_thumb(buffer: &Buffer, viewport: Viewport, line_height: f32) -> Option<Viewport> {
    let rows = viewport.rows(line_height);
    let (total, at, _) = scroll_extent(buffer);
    if rows == 0 || total <= rows {
        return None;
    }
    let track = scrollbar_track(viewport);
    if track.height <= SCROLLBAR_MIN_THUMB {
        return None;
    }
    let height = (track.height * rows as f32 / total as f32).max(SCROLLBAR_MIN_THUMB);
    let max_scroll = (total - rows) as f32;
    let at = (at / max_scroll).clamp(0.0, 1.0);
    Some(Viewport {
        x: track.x,
        y: track.y + (track.height - height) * at,
        width: track.width,
        height,
    })
}

/// A match tick's height on the scrollbar's track.
pub const SCROLLBAR_TICK: f32 = 2.0;

/// Where on the track line `line` is, as the thumb measures it: the top
/// of a tick for a find match there, or `None` when the document fits
/// the view and there is no thumb to read it against.
pub fn scrollbar_tick_y(
    buffer: &Buffer,
    viewport: Viewport,
    line_height: f32,
    line: usize,
) -> Option<f32> {
    scrollbar_thumb(buffer, viewport, line_height)?;
    let (total, _, units) = scroll_extent(buffer);
    let unit = if !units.is_empty() {
        units.partition_point(|&l| l < line)
    } else {
        let hidden: usize = buffer
            .folds
            .iter()
            .map(|&(a, b)| (b + 1).min(line).saturating_sub(a))
            .sum();
        line - hidden
    };
    let track = scrollbar_track(viewport);
    let run = (track.height - SCROLLBAR_TICK).max(0.0);
    Some(track.y + run * (unit as f32 / total.max(1) as f32).clamp(0.0, 1.0))
}

/// The scroll line that puts the thumb's top at `y` on the track, for a
/// drag: the inverse of [`scrollbar_thumb`].
pub fn scrollbar_line_at(buffer: &Buffer, viewport: Viewport, line_height: f32, y: f32) -> usize {
    let rows = viewport.rows(line_height);
    let (total, _, units) = scroll_extent(buffer);
    let Some(thumb) = scrollbar_thumb(buffer, viewport, line_height) else {
        return 0;
    };
    let track = scrollbar_track(viewport);
    let run = track.height - thumb.height;
    if run <= 0.0 {
        return 0;
    }
    let at = ((y - track.y) / run).clamp(0.0, 1.0);
    let unit = ((total - rows) as f32 * at).round() as usize;
    line_at_unit(buffer, unit, &units)
}

// ---- timeline -------------------------------------------------------------
// A horizontal track with one slot per version, oldest at the left: the
// File History strip's. One set of functions for drawing and for hit
// testing, as with the scrollbar.

/// Points between neighbouring slots below which they get no tick each: a
/// 1pt tick needs air either side to read as one.
pub const TIMELINE_TICK_MIN: f32 = 3.0;
/// Air at each end of the track, so the thumb on the first or the last
/// slot is drawn whole inside it.
pub const TIMELINE_INSET: f32 = 8.0;

/// Where the slots are spread: the track less its insets, as its left
/// edge and its length.
fn timeline_run(track: Viewport) -> (f32, f32) {
    (
        track.x + TIMELINE_INSET,
        (track.width - 2.0 * TIMELINE_INSET).max(0.0),
    )
}

/// Where slot `index` of `slots` is on `track`: the first at the left end
/// of the run, the last at the right, one alone in the middle.
pub fn timeline_x(track: Viewport, slots: usize, index: usize) -> f32 {
    let (x0, run) = timeline_run(track);
    if slots < 2 {
        return x0 + run * 0.5;
    }
    x0 + run * index.min(slots - 1) as f32 / (slots - 1) as f32
}

/// The slot nearest `x`, the ends past the run included: the inverse of
/// [`timeline_x`].
pub fn timeline_slot_at(track: Viewport, slots: usize, x: f32) -> usize {
    let (x0, run) = timeline_run(track);
    if slots < 2 || run <= 0.0 {
        return 0;
    }
    let at = ((x - x0) / run).clamp(0.0, 1.0);
    (at * (slots - 1) as f32).round() as usize
}

/// Whether `slots` are too close on `track` for a tick each: then the
/// track is drawn as one band, with the thumb alone on it.
pub fn timeline_dense(track: Viewport, slots: usize) -> bool {
    let (_, run) = timeline_run(track);
    slots > 1 && run / ((slots - 1) as f32) < TIMELINE_TICK_MIN
}

/// The part of `track` that is slot `index`'s: halfway to each neighbour,
/// and out to the track's ends for the first and the last.
pub fn timeline_column(track: Viewport, slots: usize, index: usize) -> Viewport {
    let index = index.min(slots.saturating_sub(1));
    let at = timeline_x(track, slots, index);
    let left = if index == 0 {
        track.x
    } else {
        (timeline_x(track, slots, index - 1) + at) * 0.5
    };
    let right = if index + 1 >= slots {
        track.x + track.width
    } else {
        (at + timeline_x(track, slots, index + 1)) * 0.5
    };
    Viewport {
        x: left,
        width: (right - left).max(0.0),
        ..track
    }
}

/// Results the Cmd-P palette lists; more than fit, so the list scrolls.
pub const PALETTE_RESULTS: usize = 100;
pub const PALETTE_HEADER: f32 = 84.0;
/// One line to a row: the title, then what it is or where it lives,
/// dimmed, on the same line. Two lines doubled the list's height for a
/// word ("File", "crc") that a glance does not need on its own line.
pub const PALETTE_ROW: f32 = 36.0;
/// The footer's hint, with air under it as well as over it.
pub const PALETTE_FOOTER: f32 = 38.0;

/// Rows sketched while a palette list is on its way.
pub const PALETTE_SKELETON_ROWS: usize = 3;

/// Between a row's title and its dimmed detail.
const PALETTE_DETAIL_GAP: f32 = 8.0;
/// Between the last row and the footer's rule.
const PALETTE_FOOTER_GAP: f32 = 4.0;

/// How many rows the palette makes room for: its `count`, or the
/// sketched ones while the list is `loading` and still empty.
pub fn palette_rows_shown(count: usize, loading: bool) -> usize {
    if loading && count == 0 {
        PALETTE_SKELETON_ROWS
    } else {
        count
    }
}

pub fn palette_rect(window: Viewport, count: usize) -> Viewport {
    let width = 570.0f32.min((window.width - 32.0).max(0.0));
    let height = (PALETTE_HEADER + count.clamp(1, 9) as f32 * PALETTE_ROW + PALETTE_FOOTER)
        .min((window.height - 100.0).max(0.0));
    Viewport {
        x: window.x + (window.width - width) * 0.5,
        y: window.y + 72.0,
        width,
        height,
    }
}

pub fn palette_row_at(rect: Viewport, x: f32, y: f32) -> Option<usize> {
    if !rect.contains(x, y)
        || y < rect.y + PALETTE_HEADER
        || y >= rect.y + rect.height - PALETTE_FOOTER
    {
        return None;
    }
    Some(((y - rect.y - PALETTE_HEADER) / PALETTE_ROW) as usize)
}

pub fn palette_visible_rows(rect: Viewport) -> usize {
    ((rect.height - PALETTE_HEADER - PALETTE_FOOTER).max(0.0) / PALETTE_ROW) as usize
}

/// `scroll` moved by `delta` rows, kept where the last of `len` rows can
/// still fill `visible` of them.
pub fn scroll_clamped(scroll: usize, delta: isize, len: usize, visible: usize) -> usize {
    scroll
        .saturating_add_signed(delta)
        .min(len.saturating_sub(visible))
}

/// The last first row that still fills the list.
pub fn palette_max_scroll(count: usize, visible: usize) -> usize {
    count.saturating_sub(visible)
}

/// The first row to show so `selected` is in view, moving `scroll` as
/// little as possible: the list follows the keyboard only when it has to.
pub fn palette_follow(scroll: usize, selected: usize, count: usize, visible: usize) -> usize {
    let scroll = if selected < scroll {
        selected
    } else if visible > 0 && selected >= scroll + visible {
        selected + 1 - visible
    } else {
        scroll
    };
    scroll.min(palette_max_scroll(count, visible))
}

pub fn toolbar_sidebar(rect: Viewport) -> Viewport {
    Viewport {
        x: rect.x + 88.0,
        y: toolbar_control_y(rect),
        width: UI_CONTROL,
        height: UI_CONTROL,
    }
}

/// The top of every toolbar control: centred in the bar, above its
/// hairline.
fn toolbar_control_y(rect: Viewport) -> f32 {
    rect.y + ((rect.height - UI_CONTROL) * 0.5).floor()
}

pub(super) fn project_name(tree: &Tree) -> String {
    tree.root()
        .and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "crc".into())
}

/// What the window shows between its toolbar and its status line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surface {
    /// The documents and the project's sidebar, the terminal docked under
    /// them while it is open.
    #[default]
    Editor,
    /// The workspaces, the terminal with the whole column.
    Agents,
    /// The flows' runs. No terminal shows; the sessions keep running.
    Flows,
}

/// The project title and disclosure share this rectangle for drawing, clicks
/// and cursor shape. Its width follows the measured system-font label.
pub fn toolbar_project(tree: &Tree, atlas: &mut Atlas, rect: Viewport) -> Viewport {
    let x = toolbar_sidebar(rect).x + UI_CONTROL + UI_GAP;
    let right = toolbar_mode(rect).x;
    let available = (right - x - 12.0).max(0.0);
    let width = if available >= 42.0 {
        (ui_text_width(atlas, &project_name(tree)) + PROJECT_CHROME)
            .min(260.0)
            .min(available)
    } else {
        0.0
    };
    Viewport {
        x,
        y: toolbar_control_y(rect),
        width,
        height: UI_CONTROL,
    }
}

/// Folder icon, gaps and chevron around the project name.
pub(super) const PROJECT_CHROME: f32 = 62.0;

/// The right group stays against the trailing edge. Search gives up its
/// prompt before the three destinations give up their labels.
pub fn toolbar_search(rect: Viewport) -> Viewport {
    let preferred: f32 = match rect.width as u32 {
        980.. => 248.0,
        800.. => 162.0,
        600.. => 122.0,
        _ => UI_CONTROL,
    };
    let width = preferred.min((rect.width - 156.0).max(0.0));
    Viewport {
        x: rect.x + rect.width - width - UI_INSET,
        y: toolbar_control_y(rect),
        width,
        height: UI_CONTROL,
    }
}

pub fn toolbar_terminal(rect: Viewport) -> Viewport {
    let search = toolbar_search(rect);
    let width = if rect.width >= 480.0 { UI_CONTROL } else { 0.0 };
    Viewport {
        x: search.x - width - if width > 0.0 { 8.0 } else { 0.0 },
        width,
        ..search
    }
}

const MODE_WIDTHS: [f32; 3] = [94.0, 100.0, 92.0];
const MODE_WIDE: f32 = MODE_WIDTHS[0] + MODE_WIDTHS[1] + MODE_WIDTHS[2];

/// Keep navigation centred until it needs to make room for the project
/// menu. The compact layout still exposes all destinations at 420pt.
pub fn toolbar_mode(rect: Viewport) -> Viewport {
    let right = toolbar_terminal(rect).x - 12.0;
    let width = match rect.width as u32 {
        800.. => MODE_WIDE,
        420.. => 108.0,
        _ => 0.0,
    };
    let centre = rect.x + ((rect.width - width) * 0.5).floor();
    Viewport {
        x: if width == 0.0 {
            right
        } else {
            centre.max(rect.x + 234.0).min(right - width)
        },
        y: rect.y + ((rect.height - 34.0) * 0.5).floor(),
        width,
        height: 34.0,
    }
}

pub fn toolbar_mode_segments(rect: Viewport) -> [(Surface, Viewport); 3] {
    let switch = toolbar_mode(rect);
    let widths = if switch.width == MODE_WIDE {
        MODE_WIDTHS
    } else {
        [switch.width / 3.0; 3]
    };
    let mut x = switch.x;
    std::array::from_fn(|i| {
        let cell = Viewport {
            x,
            width: widths[i],
            ..switch
        };
        x += widths[i];
        ([Surface::Editor, Surface::Agents, Surface::Flows][i], cell)
    })
}

/// The three mode marks are drawn on a 16pt grid, independent of the
/// editor's font size. An editor pane, a robot and a branching workflow.
fn mode_mark(
    out: &mut Vec<GlyphInstance>,
    rect: Viewport,
    mode: Surface,
    ink: [f32; 4],
    ground: [f32; 4],
) {
    let mut mark = |x, y, width, height, radius, colour| {
        push_rounded_rect(
            out,
            Viewport {
                x: rect.x + x,
                y: rect.y + y,
                width,
                height,
            },
            radius,
            colour,
        )
    };
    match mode {
        Surface::Editor => {
            mark(0.5, 1.5, 15.0, 13.0, 3.0, ink);
            mark(2.0, 3.0, 12.0, 10.0, 1.5, ground);
            mark(5.0, 2.0, 1.5, 12.0, 0.5, ink);
            mark(8.0, 5.5, 4.5, 1.5, 0.75, ink);
            mark(8.0, 9.0, 3.0, 1.5, 0.75, ink);
        }
        Surface::Agents => {
            mark(7.25, 1.5, 1.5, 4.0, 0.75, ink);
            mark(4.5, 1.0, 4.25, 1.5, 0.75, ink);
            mark(0.0, 7.0, 16.0, 4.5, 1.0, ink);
            mark(1.5, 4.0, 13.0, 10.5, 3.0, ink);
            mark(3.0, 5.5, 10.0, 7.5, 1.75, ground);
            for x in [5.0, 9.5] {
                mark(x, 7.5, 1.5, 3.0, 0.75, ink);
            }
        }
        Surface::Flows => {
            mark(2.5, 3.0, 1.5, 10.5, 0.75, ink);
            mark(3.0, 7.25, 10.5, 1.5, 0.75, ink);
            mark(12.0, 3.0, 1.5, 5.5, 0.75, ink);
            for (x, y) in [(0.5, 0.0), (10.0, 0.0), (0.5, 10.5)] {
                mark(x, y, 5.5, 5.5, 2.75, ink);
                mark(x + 1.5, y + 1.5, 2.5, 2.5, 1.25, ground);
            }
        }
    }
}

/// `shown`: whether what the button left of the finder is for shows, which
/// the button says: in the editor the terminal panel, in Agents mode the
/// workspace inspector (its button takes the Terminal button's place, and
/// is not drawn with `None`). Flows has no button there.
pub fn build_toolbar(
    tree: &Tree,
    surface: Surface,
    shown: Option<bool>,
    atlas: &mut Atlas,
    rect: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    push_rect(
        out,
        atlas,
        [rect.x, rect.y],
        [rect.width, rect.height],
        theme.sidebar_background,
    );
    Button::new(toolbar_sidebar(rect))
        .tone(Tone::Ghost)
        .icon(icons::SIDEBAR_LEFT)
        .tip("Show or Hide the Sidebar  \u{2318}B")
        .draw(out, atlas, theme);
    let search = toolbar_search(rect);
    let project = project_name(tree);
    let project_rect = toolbar_project(tree, atlas, rect);
    // The editor's project is no business of the other modes.
    if project_rect.width > 0.0 && surface == Surface::Editor {
        // The folder, its name and a chevron on one control, so it reads
        // as the menu it is.
        Button::new(project_rect)
            .tone(Tone::Ghost)
            .tip("Project: open, reveal or add files")
            .draw(out, atlas, theme);
        push_icon_centered(
            out,
            atlas,
            Viewport {
                x: project_rect.x + 6.0,
                width: 22.0,
                ..project_rect
            },
            icons::for_directory(&project, false).glyph,
            theme.accent,
        );
        let label_width = (project_rect.width - PROJECT_CHROME + 8.0).max(0.0);
        let label = elide_middle(atlas, &project, label_width);
        push_ui_text(
            out,
            atlas,
            Viewport {
                x: project_rect.x + 30.0,
                width: label_width,
                ..project_rect
            },
            &label,
            theme.text,
        );
        push_icon_centered(
            out,
            atlas,
            Viewport {
                x: project_rect.x + project_rect.width - 24.0,
                width: 20.0,
                ..project_rect
            },
            icons::CHEVRON_DOWN,
            theme.status_text,
        );
    }
    let switch = toolbar_mode(rect);
    if switch.width > 0.0 {
        let wide = switch.width == MODE_WIDE;
        let cells = toolbar_mode_segments(rect);
        let selected = cells
            .iter()
            .find(|(mode, _)| *mode == surface)
            .map(|(_, r)| *r);
        segment_track(out, switch, selected, theme);
        for (mode, cell) in cells {
            let (label, tip) = match mode {
                Surface::Editor => ("Editor", "Editor  \u{21e7}\u{2318}A"),
                Surface::Agents => ("Agents", "Agents  \u{21e7}\u{2318}A"),
                Surface::Flows => ("Flows", "Flows"),
            };
            let on = mode == surface;
            let over = hovered(cell);
            if pressed(cell) || (over && !on) {
                push_rounded_rect(
                    out,
                    cell.inset(3.0, 3.0),
                    8.0,
                    if pressed(cell) {
                        theme.palette_selected
                    } else {
                        theme.row_hover
                    },
                );
            }
            let ink = if on {
                theme.accent
            } else if over {
                theme.text
            } else {
                theme.status_text
            };
            let text_w = if wide {
                ui_text_width(atlas, label)
            } else {
                0.0
            };
            let width = if wide { 24.0 + text_w } else { 16.0 };
            let x = atlas.metrics.snap(cell.x + (cell.width - width) * 0.5);
            mode_mark(
                out,
                Viewport {
                    x,
                    y: cell.y + 9.0,
                    width: 16.0,
                    height: 16.0,
                },
                mode,
                ink,
                theme.tab_active,
            );
            if wide {
                push_ui_text(
                    out,
                    atlas,
                    Viewport {
                        x: x + 24.0,
                        width: text_w + 1.0,
                        ..cell
                    },
                    label,
                    if on { theme.text } else { ink },
                );
            }
            hotspot(cell, Cursor::Pointing, Some(tip));
        }
    }
    let terminal = toolbar_terminal(rect);
    if terminal.width > 0.0 && surface == Surface::Editor {
        Button::new(terminal)
            .icon(icons::TERMINAL)
            .on(shown.unwrap_or(false))
            .tip("Terminal  \u{2303}`")
            .draw(out, atlas, theme);
    }
    if terminal.width > 0.0
        && let Some(shown) = shown.filter(|_| surface == Surface::Agents)
    {
        Button::new(terminal)
            .icon(icons::SIDEBAR_RIGHT)
            .on(shown)
            .tip("Show or Hide the Workspace Inspector  \u{2325}\u{2318}I")
            .draw(out, atlas, theme);
    }
    let over = hovered(search);
    let bed = if over {
        theme.control_hover
    } else {
        theme.tab_active
    };
    push_surface(
        out,
        search,
        UI_RADIUS,
        if over {
            theme.palette_border
        } else {
            theme.divider
        },
        bed,
    );
    hotspot(
        search,
        Cursor::Pointing,
        Some("Search files and commands  \u{2318}P"),
    );
    push_icon_centered(
        out,
        atlas,
        Viewport {
            x: search.x + 4.0,
            width: 20.0,
            ..search
        },
        icons::SEARCH,
        theme.status_text,
    );
    if search.width >= 100.0 {
        let hint = if search.width >= 220.0 {
            "Files and commands…"
        } else {
            "Search"
        };
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x: search.x + 28.0,
                width: search.width - 68.0,
                ..search
            },
            hint,
            theme.status_text,
        );
        push_key_cap(
            out,
            atlas,
            Viewport {
                x: search.x + search.width - 35.0,
                y: search.y + 5.0,
                width: 30.0,
                height: 18.0,
            },
            "\u{2318}P",
            bed,
            theme,
        );
    }
    push_rect(
        out,
        atlas,
        [rect.x, rect.y + rect.height - 0.5],
        [rect.width, 0.5],
        theme.hairline,
    );
}

/// One palette result, ready to draw: a file or a command.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaletteRow {
    /// The file-type glyph. Commands have none.
    pub icon: Option<char>,
    pub title: String,
    /// The parent folder of a file, the menu of a command.
    pub detail: String,
    /// A command's key equivalent, drawn at the trailing edge.
    pub shortcut: String,
}

/// Everything the palette needs to draw itself.
///
/// Grouped rather than passed as six parameters: they are one thing, and a
/// long positional argument list is where a caller eventually swaps two of
/// the same type without the compiler noticing.
pub struct PaletteView<'a> {
    /// Swatches in row order, only in the theme picker.
    pub samples: &'a [ThemeSample],
    pub rows: &'a [PaletteRow],
    /// The heading over the rows: "Project files", "Commands"...
    pub heading: &'a str,
    /// What an empty list says.
    pub empty: &'a str,
    /// The list is empty only because what fills it is still being
    /// worked out: rows are sketched in its place, not `empty`.
    pub loading: bool,
    /// The field's hint while it is empty.
    pub placeholder: &'a str,
    /// What Return does, for the footer: "Open", "Run", "Switch".
    pub action: &'a str,
    pub query: &'a str,
    pub selected: usize,
    /// The first row shown. Scrolling moves it without moving `selected`.
    pub scroll: usize,
    pub cursor: usize,
    /// Selected byte range in the query. The field carried only a caret, so
    /// Select All changed the buffer and drew nothing: the text looked
    /// untouched and the command looked broken.
    pub selection: Option<std::ops::Range<usize>>,
}

/// A file as a palette row: its name over the folder it is in.
pub fn palette_file_row(finder: &Finder, hit: &Match) -> Option<PaletteRow> {
    let entry = finder.entry(hit.index)?;
    let title = entry
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.relative.clone());
    let detail = std::path::Path::new(&entry.relative)
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Project root".into());
    Some(PaletteRow {
        icon: Some(icons::for_file(&entry.path).glyph),
        title,
        detail,
        shortcut: String::new(),
    })
}

/// Draws the fuzzy-open palette: a query line above a list of results.
///
/// Characters that the query matched are tinted, which is what makes a fuzzy
/// list readable: without it, a subsequence match looks arbitrary.
/// The palette's query field, right of its search glyph. Drawing, clicks
/// and the I-beam all use this.
pub fn palette_input(rect: Viewport) -> Viewport {
    Viewport {
        x: rect.x + PALETTE_INPUT_PAD,
        y: rect.y + 8.0,
        width: (rect.width - PALETTE_INPUT_PAD - palette_escape_width() - 30.0).max(0.0),
        height: 38.0,
    }
}

fn palette_escape_width() -> f32 {
    34.0
}

/// The palette's "esc" key cap, which closes it.
pub fn palette_escape(rect: Viewport) -> Viewport {
    Viewport {
        x: rect.x + rect.width - 16.0 - palette_escape_width(),
        y: rect.y + 8.0 + ((38.0 - UI_CONTROL_SM) * 0.5).floor(),
        width: palette_escape_width(),
        height: UI_CONTROL_SM,
    }
}

pub struct ThemeSample {
    pub colors: Theme,
    pub automatic: bool,
}

/// A sample of the actual editor background, focus and syntax colours.
pub fn push_theme_sample(
    out: &mut Vec<GlyphInstance>,
    rect: Viewport,
    sample: &Theme,
    automatic: bool,
    theme: &Theme,
) {
    if automatic {
        let half = (rect.width - 2.0) * 0.5;
        for (i, appearance) in [Theme::light(), Theme::dark()].into_iter().enumerate() {
            let tile = Viewport {
                x: rect.x + i as f32 * (half + 2.0),
                width: half,
                ..rect
            };
            push_surface(out, tile, 5.0, theme.palette_border, appearance.tab_active);
            for (j, ink) in [appearance.accent, appearance.syn_keyword]
                .into_iter()
                .enumerate()
            {
                push_rounded_rect(
                    out,
                    Viewport {
                        x: tile.x + 6.0,
                        y: tile.y + 6.0 + 6.0 * j as f32,
                        width: half - 12.0 - j as f32 * 6.0,
                        height: 3.0,
                    },
                    1.5,
                    ink,
                );
            }
        }
        return;
    }
    push_surface(out, rect, 6.0, theme.palette_border, sample.tab_active);
    let swatches = [
        sample.accent,
        sample.syn_keyword,
        sample.syn_function,
        sample.syn_string,
    ];
    let step = (rect.width - 8.0) / swatches.len() as f32;
    let size = (step - 4.0).min(rect.height - 6.0);
    for (i, colour) in swatches.into_iter().enumerate() {
        let x = rect.x + 4.0 + step * (i as f32 + 0.5) - size * 0.5;
        let y = rect.y + (rect.height - size) * 0.5;
        push_rounded_rect(
            out,
            Viewport {
                x,
                y,
                width: size,
                height: size,
            },
            size / 2.0,
            colour,
        );
    }
}

pub fn build_palette(
    palette: PaletteView<'_>,
    atlas: &mut Atlas,
    viewport: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    let PaletteView {
        samples,
        rows,
        heading,
        empty,
        loading,
        placeholder,
        action,
        query,
        selected,
        scroll,
        cursor,
        selection,
    } = palette;
    push_floating_panel(out, viewport, 12.0, theme);
    let input = palette_input(viewport);
    push_icon_scaled(
        out,
        atlas,
        Viewport {
            x: viewport.x + 12.0,
            width: PALETTE_INPUT_PAD - 16.0,
            ..input
        },
        icons::SEARCH,
        theme.gutter_text,
        1.15,
    );
    hotspot(input, Cursor::Text, None);
    push_ui_field(
        out,
        atlas,
        input,
        (9.0, 20.0),
        &UiField {
            text: query,
            cursor,
            selection,
            placeholder,
            focused: true,
        },
        theme,
    );
    // The key cap that closes the palette, lit when the pointer is on it.
    let escape = palette_escape(viewport);
    push_key_cap(
        out,
        atlas,
        escape,
        "esc",
        if super::ui::hovered(escape) {
            theme.control_hover
        } else {
            theme.palette_background
        },
        theme,
    );
    hotspot(escape, Cursor::Pointing, Some("Close"));
    push_rect(
        out,
        atlas,
        [viewport.x + 1.0, viewport.y + 51.0],
        [(viewport.width - 2.0).max(0.0), 0.5],
        theme.hairline,
    );
    push_strong(
        out,
        atlas,
        Viewport {
            x: viewport.x + 18.0,
            y: viewport.y + 51.0,
            width: viewport.width - 36.0,
            height: PALETTE_HEADER - 51.0,
        },
        heading,
        theme.status_text,
    );
    if rows.is_empty() && loading {
        // On its way: the shape of the rows to come, an icon and a
        // line each, as a row is laid out.
        for n in 0..PALETTE_SKELETON_ROWS {
            push_skeleton_row(
                out,
                Viewport {
                    x: viewport.x + 14.0,
                    y: viewport.y + PALETTE_HEADER + n as f32 * PALETTE_ROW,
                    width: viewport.width - 32.0,
                    height: PALETTE_ROW,
                },
                20.0,
                (0.38 + 0.12 * (n % 2) as f32, 0.0),
                false,
                theme,
            );
        }
    } else if rows.is_empty() {
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x: viewport.x + 18.0,
                y: viewport.y + PALETTE_HEADER + 12.0,
                width: viewport.width - 36.0,
                height: 26.0,
            },
            empty,
            theme.status_text,
        );
    }
    let visible = palette_visible_rows(viewport);
    let first = scroll.min(palette_max_scroll(rows.len(), visible));
    if rows.len() > visible && visible > 0 {
        // An overlay scrollbar: a thumb in the list's trailing gutter,
        // sized by the share of rows in view.
        let track_y = viewport.y + PALETTE_HEADER + 4.0;
        let track = visible as f32 * PALETTE_ROW - 8.0;
        let thumb = (track * visible as f32 / rows.len() as f32).max(24.0);
        let at = first as f32 / palette_max_scroll(rows.len(), visible) as f32;
        let [r, g, b, _] = theme.status_text;
        push_rounded_rect(
            out,
            Viewport {
                x: viewport.x + viewport.width - 7.0,
                y: track_y + (track - thumb) * at,
                width: 4.0,
                height: thumb,
            },
            2.0,
            [r, g, b, 0.45],
        );
    }
    for (row, (index, item)) in rows
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .enumerate()
    {
        let y = viewport.y + PALETTE_HEADER + row as f32 * PALETTE_ROW;
        let rect = Viewport {
            x: viewport.x + 8.0,
            y,
            width: viewport.width - 16.0,
            height: PALETTE_ROW,
        };
        if index == selected {
            push_rounded_rect(out, rect, UI_RADIUS, theme.palette_selected);
        } else if super::ui::hovered(rect) {
            push_rounded_rect(out, rect, UI_RADIUS, theme.row_hover);
        }
        hotspot(rect, Cursor::Pointing, None);
        if let Some(icon) = item.icon {
            // Centred on the row, beside both of its lines.
            push_icon_centered(
                out,
                atlas,
                Viewport {
                    x: rect.x + 6.0,
                    width: 24.0,
                    ..rect
                },
                icon,
                icons::tint(icon, theme),
            );
        }
        let text_x = if let Some(sample) = samples.get(index).filter(|_| rect.width >= 210.0) {
            let frame = Viewport {
                x: rect.x + 10.0,
                y: y + (PALETTE_ROW - 22.0) * 0.5,
                width: 68.0,
                height: 22.0,
            };
            push_theme_sample(out, frame, &sample.colors, sample.automatic, theme);
            90.0
        } else if item.icon.is_some() {
            38.0
        } else {
            12.0
        };
        let shortcut_width = if item.shortcut.is_empty() {
            0.0
        } else {
            ui_text_width(atlas, &item.shortcut) + 16.0
        };
        let text_width = (rect.width - text_x - 18.0 - shortcut_width).max(0.0);
        let line = Viewport {
            x: rect.x + text_x,
            width: text_width,
            ..rect
        };
        // The title keeps its room; the detail after it, dimmed, takes
        // what is left and is cut first.
        let title_w = push_ui_text_elided(
            out,
            atlas,
            line,
            &item.title,
            if index == selected {
                theme.accent
            } else {
                theme.text
            },
        );
        let detail_x = title_w + PALETTE_DETAIL_GAP;
        if !item.detail.is_empty() && detail_x < text_width {
            push_ui_text_elided(
                out,
                atlas,
                Viewport {
                    x: line.x + detail_x,
                    width: text_width - detail_x,
                    ..line
                },
                &item.detail,
                theme.status_text,
            );
        }
        if !item.shortcut.is_empty() {
            push_ui_text_right(
                out,
                atlas,
                Viewport {
                    x: rect.x + rect.width - 12.0 - shortcut_width,
                    y,
                    width: shortcut_width,
                    height: PALETTE_ROW,
                },
                &item.shortcut,
                theme.status_text,
            );
        }
    }
    let footer = viewport.y + viewport.height - PALETTE_FOOTER;
    push_rect(
        out,
        atlas,
        [viewport.x + 1.0, footer + PALETTE_FOOTER_GAP],
        [viewport.width - 2.0, 0.5],
        theme.hairline,
    );
    push_ui_text_elided(
        out,
        atlas,
        Viewport {
            x: viewport.x + 18.0,
            y: footer + PALETTE_FOOTER_GAP,
            width: viewport.width - 36.0,
            height: PALETTE_FOOTER - PALETTE_FOOTER_GAP,
        },
        // Escape is the key cap at the top right; said once.
        &format!("↑ ↓  Navigate       ↵  {action}"),
        theme.status_text,
    );
}

/// Tab metrics in points, deliberately not multiples of the font cell: a
/// control's size is a property of the platform, not of the user's font.
pub const TAB_PADDING_X: f32 = 12.0;
pub const TAB_CLOSE_SLOT: f32 = 22.0;
pub(super) const TAB_MIN_WIDTH: f32 = 120.0;
/// Side of the square hit box around the close glyph. Bigger than the glyph
/// on purpose: the target is what you aim at, not what you see.
pub const TAB_CLOSE_HIT: f32 = 18.0;
pub(super) const TAB_MAX_WIDTH: f32 = 240.0;

pub fn tab_width(docs: &Documents, index: usize, advance: f32) -> f32 {
    let icon_cells = if docs
        .iter()
        .nth(index)
        .and_then(|b| b.path.as_deref())
        .is_some()
        || docs.is_home()
    {
        3
    } else {
        0
    };
    let label_cells: usize = docs.title(index).chars().map(display_width).sum();
    (((label_cells + icon_cells + 2) as f32) * advance + TAB_PADDING_X * 2.0 + TAB_CLOSE_SLOT)
        .clamp(TAB_MIN_WIDTH, TAB_MAX_WIDTH)
}

/// Where each tab sits, so a click can be resolved back to a document.
#[derive(Clone, Copy, Debug)]
pub struct TabHit {
    pub index: usize,
    /// Logical-point span of the whole tab.
    pub x0: f32,
    pub x1: f32,
    /// Span of the close button, which is a narrower target inside it.
    pub close_x0: f32,
    pub close_x1: f32,
}

/// Lays out the tab bar and returns where each tab landed.
///
/// Returning the geometry rather than recomputing it for hit-testing is the
/// same rule the sidebar and gutter follow: one place decides where a thing
/// is drawn, and clicks consult that, so the two cannot drift apart.
#[allow(clippy::too_many_arguments)]
pub fn build_tab_bar(
    docs: &Documents,
    first: usize,
    hovered: Option<usize>,
    atlas: &mut Atlas,
    viewport: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
    hits: &mut Vec<TabHit>,
) {
    build_tab_bar_in(
        docs, first, hovered, true, atlas, viewport, theme, out, hits,
    );
}

/// The first tab the strip shows: `requested`, unless the active tab would
/// not fit from there (or is that tab), in which case as many tabs before
/// the active one as fit in `width`.
pub fn tab_strip_start(docs: &Documents, requested: usize, width: f32, advance: f32) -> usize {
    tab_strip_start_by(docs, requested, width, |index| {
        tab_width(docs, index, advance)
    })
}

/// The icon a tab leads with, if any.
fn tab_icon(docs: &Documents, index: usize) -> Option<icons::Icon> {
    match docs.iter().nth(index).and_then(|b| b.path.as_deref()) {
        Some(path) => Some(icons::for_file(path)),
        None if docs.is_home() => Some(icons::Icon { glyph: icons::HOME }),
        None => None,
    }
}

/// A tab's width with its title measured in the UI font it is drawn in.
/// [`tab_width`] counts monospace cells, which a proportional title does
/// not fill: every tab had a different amount of air after its name.
///
/// Every tab is its content, the same padding and the close slot, as a
/// terminal tab is, whether or not its cross shows: a floor as wide as
/// [`TAB_MIN_WIDTH`] padded short names out, so the gap before the slot
/// changed from tab to tab and the widths read as arbitrary.
pub fn tab_width_ui(docs: &Documents, index: usize, atlas: &mut Atlas) -> f32 {
    let icon = tab_icon(docs, index).map_or(0.0, |i| icon_width(atlas, i.glyph) + 6.0);
    let label = ui_text_width(atlas, &docs.title(index));
    // The 4pt keeps a title measured to the fraction from being cut by
    // the rounding of the room it is drawn in.
    (icon + label + 4.0 + TAB_PADDING_X * 2.0 + TAB_CLOSE_SLOT)
        .clamp(TAB_UI_MIN_WIDTH, TAB_MAX_WIDTH)
}

/// The narrowest a tab drawn in the UI font gets: room to aim at.
const TAB_UI_MIN_WIDTH: f32 = 72.0;

/// [`tab_strip_start`] with the widths given by `width_of`.
pub fn tab_strip_start_by(
    docs: &Documents,
    requested: usize,
    width: f32,
    mut width_of: impl FnMut(usize) -> f32,
) -> usize {
    let requested = requested.min(docs.len().saturating_sub(1));
    let active = docs.active_index();
    let mut fits_from = |start: usize, target: usize| {
        let used: f32 = (start..=target).map(&mut width_of).sum();
        used <= width
    };
    if active >= requested && fits_from(requested, active) && requested != active {
        return requested;
    }
    let mut start = active;
    let mut used = width_of(active);
    while start > 0 {
        let previous = width_of(start - 1);
        if used + previous > width {
            break;
        }
        start -= 1;
        used += previous;
    }
    start
}

/// [`build_tab_bar`] for a pane that may not have the keyboard: without it,
/// the active tab shows no close cross, since Cmd-W would not close it.
#[allow(clippy::too_many_arguments)]
pub fn build_tab_bar_in(
    docs: &Documents,
    first: usize,
    hovered: Option<usize>,
    focused: bool,
    atlas: &mut Atlas,
    viewport: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
    hits: &mut Vec<TabHit>,
) {
    hits.clear();
    let m = atlas.metrics;
    let solid = atlas.solid_uv();
    let hairline = 1.0 / m.scale;

    out.push(GlyphInstance {
        pos: [viewport.x, viewport.y],
        size: [viewport.width, viewport.height],
        uv: solid,
        color: theme.tab_bar,
        ..Default::default()
    });

    let widths: Vec<f32> = (0..docs.len())
        .map(|index| tab_width_ui(docs, index, atlas))
        .collect();
    let start = tab_strip_start_by(docs, first, viewport.width, |index| widths[index]);

    let mut x = viewport.x;

    for (index, &natural_width) in widths.iter().enumerate().skip(start.min(docs.len())) {
        let active = index == docs.active_index();
        let dirty = docs.iter().nth(index).is_some_and(|b| b.is_dirty());
        let title = docs.title(index);

        // The file's icon leads the title, then a little air.
        let icon = tab_icon(docs, index);
        let remaining = viewport.x + viewport.width - x;
        if remaining <= 0.0 {
            break;
        }
        if natural_width > remaining && !hits.is_empty() {
            break;
        }
        // A very narrow window still gets one usable tab instead of an empty
        // strip. The label and close slot already clip to the same rectangle.
        let width = natural_width.min(remaining);

        if active || hovered == Some(index) {
            push_tab_face(
                out,
                Viewport {
                    x,
                    width,
                    ..viewport
                },
                active,
                theme,
            );
        } else if index > 0 {
            // Separator between inactive tabs, suppressed either side of the
            // active one so it reads as one shape with the page.
            let previous_active = index == docs.active_index() + 1;
            if !previous_active {
                out.push(GlyphInstance {
                    pos: [x, viewport.y + 6.0],
                    size: [hairline, viewport.height - 12.0],
                    uv: solid,
                    color: theme.hairline,
                    ..Default::default()
                });
            }
        }

        let color = if active {
            theme.tab_text
        } else {
            theme.tab_text_inactive
        };
        let mut label_x = x + TAB_PADDING_X;
        if let Some(icon) = icon {
            let w = icon_width(atlas, icon.glyph);
            push_icon_centered(
                out,
                atlas,
                Viewport {
                    x: label_x,
                    width: w,
                    ..viewport
                },
                icon.glyph,
                icons::tint(icon.glyph, theme),
            );
            label_x += w + 6.0;
        }
        // Middle ellipsis keeps the extension visible, which is the half
        // people actually scan for; measured in the font it is drawn in.
        let room = (x + width - TAB_PADDING_X - TAB_CLOSE_SLOT - label_x).max(0.0);
        let shown = elide_middle(atlas, &title, room);
        push_ui_text(
            out,
            atlas,
            Viewport {
                x: label_x,
                y: viewport.y,
                width: (x + width - TAB_PADDING_X - TAB_CLOSE_SLOT - label_x).max(0.0),
                height: viewport.height,
            },
            &shown,
            color,
        );

        // The close slot. A dot for unsaved work, a cross otherwise, both in
        // the same column so a tab does not resize as you type into it.
        //
        // The cross appears on the active tab and on whichever tab the
        // pointer is over. Drawing one on every tab is a Windows convention
        // that turns the bar into a wall of targets you can hit by accident;
        // drawing it only on the active tab left no way to close the others
        // without selecting them first. Hover is the middle answer. A dirty
        // tab shows the cross on hover too, so the dot never blocks closing.
        let close_x = x + width - TAB_PADDING_X - m.advance;
        let hovered_here = hovered == Some(index);
        // A generous hit box, TAB_CLOSE_HIT points square and centred on the
        // glyph. A one-character target is the reason closing a tab felt bad:
        // the glyph is about 8pt wide and the finger is not.
        let centre_x = close_x + m.advance * 0.5;
        let close_box = Viewport {
            x: centre_x - TAB_CLOSE_HIT * 0.5,
            y: viewport.y + ((viewport.height - TAB_CLOSE_HIT) * 0.5).floor(),
            width: TAB_CLOSE_HIT,
            height: TAB_CLOSE_HIT,
        };
        if hovered_here || (active && focused && !dirty) {
            // The same close glyph as every other close button, on a
            // square that lights up under the pointer.
            if super::ui::hovered(close_box) {
                push_rounded_rect(out, close_box, UI_RADIUS_SM, theme.control_hover);
            }
            push_icon_centered(
                out,
                atlas,
                close_box,
                icons::CLOSE,
                if hovered_here {
                    theme.tab_text
                } else {
                    theme.tab_text_inactive
                },
            );
            hotspot(close_box, Cursor::Pointing, Some("Close Tab  \u{2318}W"));
        } else if dirty {
            // Unsaved: a dot where the cross would be.
            push_rounded_rect(
                out,
                Viewport {
                    x: centre_x - 4.0,
                    y: close_box.y + TAB_CLOSE_HIT * 0.5 - 4.0,
                    width: 8.0,
                    height: 8.0,
                },
                4.0,
                theme.tab_dirty,
            );
        }
        hits.push(TabHit {
            index,
            x0: x,
            x1: x + width,
            close_x0: centre_x - TAB_CLOSE_HIT * 0.5,
            close_x1: centre_x + TAB_CLOSE_HIT * 0.5,
        });
        x += width;
    }

    push_rect(
        out,
        atlas,
        [viewport.x, viewport.y + viewport.height - hairline],
        [viewport.width, hairline],
        theme.hairline,
    );
}

/// Shared document and terminal tab treatment. Keep the whole cell
/// clickable, with space around the selected title.
pub fn push_tab_face(out: &mut Vec<GlyphInstance>, cell: Viewport, active: bool, theme: &Theme) {
    let face = cell.inset(3.0, 4.0);
    if active {
        let fill = if theme.is_dark() {
            theme.tab_hover
        } else {
            theme.tab_active
        };
        push_surface(out, face, UI_RADIUS, mixed(fill, theme.text, 0.2), fill);
    } else {
        push_rounded_rect(out, face, UI_RADIUS, theme.row_hover);
    }
}

/// Visible tree rows exclude the project header and use UI control spacing.
pub fn sidebar_rows(viewport: Viewport) -> usize {
    ((viewport.height - SIDEBAR_HEADER_HEIGHT).max(0.0) / SIDEBAR_ROW_HEIGHT).floor() as usize
}

/// The two halves of the Explorer / Source Control switcher.
///
/// Source control lives in the sidebar rather than in a window-filling modal,
/// so it needs somewhere to be switched to.
/// Width of the icon strip at the window's left edge.
pub const ACTIVITY_WIDTH: f32 = 44.0;

/// The panels the icon strip switches between, top to bottom.
pub const ACTIVITY_ICONS: [(char, &str); 4] = [
    ('\u{eaf0}', "explorer"),       // cod-files
    ('\u{ea6d}', "search"),         // cod-search
    ('\u{ea68}', "source-control"), // cod-source_control
    ('\u{eb2d}', "mcp"),            // cod-plug
];

/// What each icon in the strip is, said when the pointer rests on it.
pub const ACTIVITY_TIPS: [&str; 4] = [
    "Explorer",
    "Search  \u{21e7}\u{2318}F",
    "Source Control  \u{2325}\u{2318}G",
    "MCP Servers",
];

/// Each icon's square in the strip.
pub fn activity_items(strip: Viewport) -> [Viewport; 4] {
    let size = ACTIVITY_WIDTH;
    std::array::from_fn(|i| Viewport {
        x: strip.x,
        y: strip.y + 6.0 + i as f32 * size,
        width: size,
        height: size,
    })
}

/// The icon strip. `active` is the panel the sidebar shows, when it shows;
/// `badge` counts Source Control's changes.
pub fn push_activity(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    strip: Viewport,
    theme: &Theme,
    active: Option<usize>,
    badge: usize,
) {
    push_rect(
        out,
        atlas,
        [strip.x, strip.y],
        [strip.width, strip.height],
        theme.sidebar_background,
    );
    push_rect(
        out,
        atlas,
        [strip.x + strip.width - 1.0, strip.y],
        [1.0, strip.height],
        theme.hairline,
    );
    if let Some(cell) = active.and_then(|i| activity_items(strip).get(i).copied())
        && cell.y + cell.height <= strip.y + strip.height
    {
        let selection = motion::slide(strip, cell.inset(5.0, 5.0));
        push_rounded_rect(out, selection, 10.0, theme.sidebar_selected);
    }
    for (i, rect) in activity_items(strip).into_iter().enumerate() {
        if rect.y + rect.height > strip.y + strip.height {
            break;
        }
        let on = active == Some(i);
        let over = hovered(rect);
        if over && !on {
            push_rounded_rect(
                out,
                Viewport {
                    x: rect.x + 6.0,
                    y: rect.y + 4.0,
                    width: rect.width - 12.0,
                    height: rect.height - 8.0,
                },
                UI_RADIUS,
                theme.control_hover,
            );
        }
        hotspot(rect, Cursor::Pointing, Some(ACTIVITY_TIPS[i]));
        push_icon_scaled(
            out,
            atlas,
            rect,
            ACTIVITY_ICONS[i].0,
            if on {
                theme.accent
            } else if over {
                theme.text
            } else {
                theme.status_text
            },
            1.45,
        );
        // Source Control's count, on its own icon.
        if i == 2 {
            push_badge(out, atlas, rect, badge, theme.sidebar_background, theme);
        }
    }
}

/// The sidebar's title row: the panel's name at the left, its actions at
/// the right, one control tall, centred in the header.
pub fn sidebar_title_row(viewport: Viewport) -> Viewport {
    Viewport {
        x: viewport.x + UI_INSET,
        y: viewport.y + ((SIDEBAR_HEADER_HEIGHT - UI_CONTROL) * 0.5).floor(),
        width: (viewport.width - UI_INSET * 2.0).max(0.0),
        height: UI_CONTROL,
    }
}

/// The title row in two halves, for anything that lines up with the old
/// Explorer / Source Control switcher.
pub fn sidebar_switcher(viewport: Viewport) -> (Viewport, Viewport) {
    let track = sidebar_title_row(viewport);
    let half = track.width * 0.5;
    (
        Viewport {
            width: half,
            ..track
        },
        Viewport {
            x: track.x + half,
            width: track.width - half,
            ..track
        },
    )
}

/// Side of each header action. Square, so a row of them is a row and not a
/// ragged line of differently sized pills.
pub const SIDEBAR_ACTION: f32 = 24.0;

/// `N` square header actions, right-aligned in the title row, left to right.
pub fn sidebar_header_buttons<const N: usize>(viewport: Viewport) -> [Viewport; N] {
    const GAP: f32 = 2.0;
    let row = sidebar_title_row(viewport);
    // The icons' own side bearing puts the last one a few points in from
    // the edge; moving the row out by as much lines the glyph up with the
    // content below.
    let right = row.x + row.width + 4.0;
    let y = row.y + ((row.height - SIDEBAR_ACTION) * 0.5).floor();
    std::array::from_fn(|index| {
        let from_right = (N - index) as f32;
        Viewport {
            x: right - from_right * SIDEBAR_ACTION - (from_right - 1.0) * GAP,
            y,
            width: SIDEBAR_ACTION,
            height: SIDEBAR_ACTION,
        }
    })
}

/// A sidebar panel's name in its title row, clipped short of `actions`
/// buttons. Returns the rectangle it took.
pub fn push_sidebar_title(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    viewport: Viewport,
    title: &str,
    actions: usize,
    theme: &Theme,
) -> Viewport {
    let row = sidebar_title_row(viewport);
    let used = actions as f32 * (SIDEBAR_ACTION + 2.0);
    let rect = Viewport {
        width: (row.width - used - UI_GAP).max(0.0),
        ..row
    };
    push_section_title(out, atlas, rect, title, theme);
    rect
}

/// The Explorer's action buttons and the label beside them.
///
/// Returns the label rectangle and the buttons in drawing order: new file,
/// new folder, collapse all, refresh, on the title row's right.
pub fn sidebar_actions(viewport: Viewport) -> (Viewport, [Viewport; 4]) {
    let buttons = sidebar_header_buttons::<4>(viewport);
    let row = sidebar_title_row(viewport);
    let label = Viewport {
        width: (buttons[0].x - row.x - UI_GAP).max(0.0),
        ..row
    };
    (label, buttons)
}

/// Lays out the file-tree sidebar into `out`, appending to whatever is there.
///
/// Returns the number of rows drawn. Rows are exactly one line tall, which
/// keeps hit-testing a division rather than a search. With `scm` set, the
/// header and switcher are drawn and the body is left to the source-control
/// panel, which fills the same column.
pub fn build_sidebar(
    tree: &Tree,
    scm: bool,
    atlas: &mut Atlas,
    viewport: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) -> usize {
    build_sidebar_with_edit(tree, scm, None, atlas, viewport, theme, out)
}

/// A name being typed into the tree: a new file or folder about to exist,
/// or an item being renamed in place.
#[derive(Clone, Debug)]
pub struct SidebarEdit<'a> {
    /// The visible row the field occupies.
    pub row: usize,
    pub depth: usize,
    /// Renaming replaces the item's own row; creating inserts a row.
    pub replaces: bool,
    pub is_dir: bool,
    pub text: &'a str,
    pub cursor: usize,
    pub selection: Option<std::ops::Range<usize>>,
    /// What is wrong with the name as typed, or odd about it: said under
    /// the field, which is outlined in the note's colour.
    pub note: Option<FieldNote<'a>>,
}

/// The colour of a row's Git mark and of its name: the ones the letters
/// in Source Control's list have. A rename is in the colour of a new
/// file, the accent being the selection's here.
pub fn git_mark_colour(mark: crate::project::marks::Mark, theme: &Theme) -> [f32; 4] {
    use crate::project::marks::Mark;
    match mark {
        Mark::Modified | Mark::Contains => theme.diff_modified,
        Mark::Added | Mark::Untracked | Mark::Renamed => theme.diff_added,
        Mark::Deleted | Mark::Conflicted | Mark::ContainsConflict => theme.diff_removed,
    }
}

/// Where a row's Git mark goes in the Explorer `viewport`, on the row at
/// `y`: at the right edge, inside the row's pill.
pub fn sidebar_mark_slot(viewport: Viewport, y: f32) -> Viewport {
    Viewport {
        x: viewport.x + viewport.width - UI_INSET - ROW_MARK,
        y,
        width: ROW_MARK,
        height: SIDEBAR_ROW_HEIGHT,
    }
}

/// What the Explorer says with no folder open.
pub fn sidebar_empty_state() -> EmptyState<'static> {
    EmptyState::new("No folder open", "Open one to browse its files")
        .icon(icons::FOLDER)
        .button("Open Folder", None)
}

/// The room under the Explorer's title, where its empty state is centred.
fn sidebar_empty_body(viewport: Viewport) -> Viewport {
    Viewport {
        y: viewport.y + SIDEBAR_HEADER_HEIGHT,
        height: (viewport.height - SIDEBAR_HEADER_HEIGHT).max(0.0),
        ..viewport
    }
}

/// Where the empty Explorer's Open Folder button lands, for a click on it.
pub fn sidebar_empty_button(atlas: &mut Atlas, viewport: Viewport) -> Option<Viewport> {
    sidebar_empty_state()
        .layout(atlas, sidebar_empty_body(viewport))
        .button
}

/// [`build_sidebar`] with an inline name field at `edit`.
pub fn build_sidebar_with_edit(
    tree: &Tree,
    scm: bool,
    edit: Option<SidebarEdit<'_>>,
    atlas: &mut Atlas,
    viewport: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) -> usize {
    let m = atlas.metrics;
    let (cell_w, cell_h) = atlas.cell_size();
    let solid = atlas.solid_uv();
    let glyph_dy = m.glyph_dy(SIDEBAR_ROW_HEIGHT);

    // Panel background and the hairline separating it from the editor.
    out.push(GlyphInstance {
        pos: [viewport.x, viewport.y],
        size: [viewport.width, viewport.height],
        uv: solid,
        color: theme.sidebar_background,
        ..Default::default()
    });
    // One device pixel, not one logical point. A 1.0pt line is 2px on a
    // Retina display, and AppKit never draws one that thick. This is the
    // single most legible "not a Mac app" tell.
    let hairline = 1.0 / m.scale;
    out.push(GlyphInstance {
        pos: [viewport.x + viewport.width - hairline, viewport.y],
        size: [hairline, viewport.height],
        uv: solid,
        color: theme.divider,
        ..Default::default()
    });

    let rows = sidebar_rows(viewport);
    if rows == 0 {
        return 0;
    }

    // No folder: the one empty state, with the one thing to do. Home,
    // beside it, lists the rest.
    if tree.root().is_none() {
        push_sidebar_title(out, atlas, viewport, "Explorer", 0, theme);
        push_empty_state(
            out,
            atlas,
            sidebar_empty_body(viewport),
            sidebar_empty_state(),
            theme,
        );
        return 0;
    }

    // The panel's name and its actions, on one row.
    let title = if scm { "Source control" } else { "Explorer" };
    if scm {
        // The panel draws its own actions and the rest of the column.
        return 0;
    }
    let (_, actions) = sidebar_actions(viewport);
    push_sidebar_title(out, atlas, viewport, title, actions.len(), theme);
    // The commands act on the selected item's folder; the tooltip says
    // which, so there is no guessing before committing.
    let where_to = tree
        .target_dir()
        .and_then(|dir| {
            tree.root()
                .and_then(|root| dir.strip_prefix(root).ok())
                .map(|rel| rel.to_string_lossy().into_owned())
        })
        .filter(|rel| !rel.is_empty());
    let in_folder = |what: &str| match &where_to {
        Some(dir) => format!("{what} in {dir}"),
        None => format!("{what} at the Project Root"),
    };
    let tips = [
        in_folder("New File"),
        in_folder("New Folder"),
        "Collapse Folders".to_owned(),
        "Refresh Explorer".to_owned(),
    ];
    for ((rect, glyph), tip) in actions
        .iter()
        .zip([
            icons::NEW_FILE,
            icons::NEW_FOLDER,
            icons::COLLAPSE_ALL,
            icons::REFRESH,
        ])
        .zip(&tips)
    {
        Button::new(*rect)
            .icon(glyph)
            .tone(Tone::Ghost)
            .tip(tip)
            .draw(out, atlas, theme);
    }

    // An inserted field is one more row; a rename takes its item's row.
    let total = tree.len() + usize::from(edit.as_ref().is_some_and(|e| !e.replaces));
    let first = tree.scroll.min(total.saturating_sub(1));
    let last = (first + rows).min(total);
    let mut drawn = 0;
    // The name field's box, once its row is drawn: what it says about the
    // name goes over the rows next to it, after them.
    let mut field = None;

    for visible in first..last {
        let y = sidebar_row_rect(viewport, visible - first).y;
        if let Some(edit) = edit.as_ref().filter(|e| e.row == visible) {
            field = Some(push_sidebar_edit_row(edit, atlas, viewport, y, theme, out));
            drawn += 1;
            continue;
        }
        let i = match &edit {
            Some(e) if !e.replaces && visible > e.row => visible - 1,
            _ => visible,
        };
        let Some(entry) = tree.rows().get(i) else {
            break;
        };

        let row_rect = Viewport {
            y,
            height: SIDEBAR_ROW_HEIGHT,
            ..viewport
        };
        let selected = tree.is_selected(i);
        let pill = Viewport {
            x: viewport.x + 6.0,
            y: y + 1.0,
            width: (viewport.width - 12.0).max(0.0),
            height: SIDEBAR_ROW_HEIGHT - 2.0,
        };
        // The keyboard's row, while the tree has the keyboard: an outline,
        // so it can be told from the rest of a selection, and found when
        // nothing is selected. The fills over it are washes, so the inside
        // of the ring is put back to the panel's colour first.
        if tree.focused && tree.cursor_row() == Some(i) {
            push_rounded_rect(out, pill, UI_RADIUS_SM + 1.0, faded(theme.accent, 0.6));
            push_rounded_rect(
                out,
                Viewport {
                    x: pill.x + 1.0,
                    y: pill.y + 1.0,
                    width: (pill.width - 2.0).max(0.0),
                    height: pill.height - 2.0,
                },
                UI_RADIUS_SM,
                theme.sidebar_background,
            );
        }
        if selected {
            // Full strength with the keyboard, a step back without it.
            let fill = if tree.focused {
                theme.sidebar_selected
            } else {
                faded(theme.sidebar_selected, SIDEBAR_UNFOCUSED_FILL)
            };
            push_rounded_rect(out, pill, UI_RADIUS_SM + 1.0, fill);
        } else {
            push_row_hover(out, row_rect, theme);
        }

        // Chevron, icon, name. Each icon is two cells wide, and a file gets
        // the chevron's two blank cells so names line up down a folder.
        let indent = UI_INSET + entry.depth as f32 * 16.0;
        let chevron_w = (cell_w * 2.0).max(16.0);
        let icon_w = (cell_w * 2.0).max(18.0) + 6.0;
        let mut column = indent;
        let mut draw_icon = |glyph: char, color: [f32; 4], column: f32| {
            if let Some(slot) = atlas.slot_for(glyph) {
                out.push(GlyphInstance {
                    pos: [m.snap(viewport.x + column), y + glyph_dy],
                    size: [cell_w * slot.cells as f32, cell_h],
                    uv: slot.uv,
                    flags: slot.flags(),
                    color,
                    ..Default::default()
                });
            }
        };
        let icon = if entry.is_dir {
            let chevron = if entry.expanded {
                icons::CHEVRON_DOWN
            } else {
                icons::CHEVRON_RIGHT
            };
            draw_icon(chevron, theme.gutter_text, column);
            icons::for_directory(&entry.name, entry.expanded)
        } else {
            icons::for_file(&entry.path)
        };
        // Ignored by Git: icon and name at half strength, so what the
        // repository does not track reads as a step back from what it does.
        let ignored = tree.ignored(&entry.path);
        // Cut and not yet pasted: dimmed the same way, selected or not, as
        // an item on its way out of here.
        let cut = tree.is_cut(&entry.path);
        let dim = |[r, g, b, a]: [f32; 4]| {
            if ignored == crate::project::tree::Ignored::No && !cut {
                [r, g, b, a]
            } else {
                [r, g, b, a * 0.45]
            }
        };
        column += chevron_w;
        // A selected row is in the accent with the keyboard; without it,
        // in the brightest text colour, so it still reads as picked out.
        let picked = if tree.focused {
            theme.accent
        } else {
            mixed(
                theme.accent,
                theme.sidebar_directory,
                SIDEBAR_UNFOCUSED_TEXT,
            )
        };
        let picked = if cut { faded(picked, 0.45) } else { picked };
        draw_icon(
            icon.glyph,
            if selected {
                picked
            } else {
                dim(icons::tint(icon.glyph, theme))
            },
            column,
        );
        column += icon_w;

        // Git's word on the row: its letter at the right edge, or a dot
        // for a folder with changes inside, and the name in its colour.
        // One lookup, and none outside a repository or in a clean one.
        let mark = tree.git_mark(&entry.path);
        let color = if selected {
            picked
        } else if ignored == crate::project::tree::Ignored::Preview {
            // Would be ignored once the .gitignore being typed is saved.
            let [r, g, b, _] = theme.accent;
            [r, g, b, 0.8]
        } else if let Some(mark) = mark {
            dim(git_mark_colour(mark, theme))
        } else if entry.is_dir {
            dim(theme.sidebar_directory)
        } else {
            dim(theme.sidebar_text)
        };
        let name_x = viewport.x + column;
        let mut name_end = viewport.x + viewport.width - 14.0;
        // The mark has its own room and the name ends short of it. A row
        // with no room for it past the icon goes without, rather than
        // show a part of one. It keeps its colour on a selected row, where
        // the name is the selection's.
        if let Some(mark) = mark {
            let slot = sidebar_mark_slot(viewport, y);
            if slot.x >= name_x {
                let colour = dim(git_mark_colour(mark, theme));
                push_row_mark(out, atlas, slot, mark.letter(), colour);
                hotspot(slot, Cursor::Pointing, Some(mark.tip()));
                name_end = slot.x - UI_GAP;
            }
        }
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x: name_x,
                y,
                width: (name_end - name_x).max(0.0),
                height: SIDEBAR_ROW_HEIGHT,
            },
            &entry.name,
            color,
        );
        drawn += 1;
    }

    if let Some((field, note)) = field.zip(edit.as_ref().and_then(|e| e.note)) {
        push_field_note(out, atlas, field, viewport, note, theme);
    }

    drawn
}

/// What lights up while a drag over the tree would drop on `on`: the rows
/// of that folder with what shows inside it, as far as they are in sight,
/// or everything under the header for the project root. `None` with the
/// folder scrolled out of sight.
pub fn sidebar_drop_band(
    tree: &Tree,
    on: crate::project::tree::DropOn,
    viewport: Viewport,
) -> Option<Viewport> {
    let band = |y: f32, height: f32| Viewport {
        x: viewport.x + 4.0,
        y,
        width: (viewport.width - 8.0).max(0.0),
        height,
    };
    match on {
        crate::project::tree::DropOn::Root => {
            let top = viewport.y + SIDEBAR_HEADER_HEIGHT;
            let height = viewport.y + viewport.height - top - 4.0;
            (height > 0.0).then(|| band(top, height))
        }
        crate::project::tree::DropOn::Folder(index) => {
            let first = tree.scroll.min(tree.len().saturating_sub(1));
            let from = index.max(first);
            let to = tree.end_of(index).min(first + sidebar_rows(viewport));
            (to > from).then(|| {
                band(
                    sidebar_row_rect(viewport, from - first).y,
                    (to - from) as f32 * SIDEBAR_ROW_HEIGHT,
                )
            })
        }
    }
}

/// The name field in the tree, drawn where the item will appear: the same
/// indent, an icon that follows the extension as it is typed, and a caret.
/// Outlined in the accent, or in the colour of what it has to say about
/// the name. The field's box.
pub(super) fn push_sidebar_edit_row(
    edit: &SidebarEdit<'_>,
    atlas: &mut Atlas,
    viewport: Viewport,
    y: f32,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) -> Viewport {
    let m = atlas.metrics;
    let (cell_w, cell_h) = atlas.cell_size();
    let glyph_dy = m.glyph_dy(SIDEBAR_ROW_HEIGHT);
    let indent = 12.0 + edit.depth as f32 * 16.0 + 16.0;
    let icon = if edit.is_dir {
        icons::for_directory(edit.text, false)
    } else {
        icons::for_file(std::path::Path::new(edit.text))
    };
    if let Some(slot) = atlas.slot_for(icon.glyph) {
        out.push(GlyphInstance {
            pos: [m.snap(viewport.x + indent), y + glyph_dy],
            size: [cell_w * slot.cells as f32, cell_h],
            uv: slot.uv,
            flags: slot.flags(),
            color: theme.status_text,
            ..Default::default()
        });
    }
    let field = Viewport {
        x: viewport.x + indent + 22.0,
        y: y + 2.0,
        width: (viewport.width - indent - 22.0 - 12.0).max(0.0),
        height: SIDEBAR_ROW_HEIGHT - 4.0,
    };
    let outline = edit
        .note
        .map_or(theme.accent, |note| note.tone.colour(theme));
    push_rounded_rect(out, field, 4.0, outline);
    push_rounded_rect(
        out,
        Viewport {
            x: field.x + 1.0,
            y: field.y + 1.0,
            width: (field.width - 2.0).max(0.0),
            height: (field.height - 2.0).max(0.0),
        },
        3.0,
        theme.tab_active,
    );
    let input = Viewport {
        x: field.x + 6.0,
        y: field.y,
        width: (field.width - 12.0).max(0.0),
        height: field.height,
    };
    push_ui_field(
        out,
        atlas,
        input,
        (3.0, input.height - 6.0),
        &UiField {
            text: edit.text,
            cursor: edit.cursor,
            selection: edit.selection.clone(),
            placeholder: "",
            focused: true,
        },
        theme,
    );
    field
}

/// Something the pointer can land on, named so input handling, cursor
/// shapes and scripted tests all address the same rectangle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Hit {
    ToolbarSidebar,
    ToolbarProject,
    ToolbarSearch,
    /// Shows or hides the terminal panel.
    ToolbarTerminal,
    /// Shows or hides the workspace inspector, in Agents mode.
    ToolbarInspector,
    /// A part of the mode switch.
    ToolbarMode(Surface),
    /// The grab band on the terminal panel's top edge.
    TerminalDivider,
    /// A session tab in the terminal panel's header, its close button, and
    /// the button that starts a new shell.
    TerminalTab(usize),
    TerminalClose(usize),
    TerminalNew,
    /// Gives the panel all the editor can give up, or its own height back.
    TerminalMaximize,
    /// Hides the panel; the sessions keep running.
    TerminalHide,
    /// The terminal's screen.
    Terminal,
    /// An icon in the strip: 0 Explorer, 1 Search, 2 Source Control,
    /// 3 MCP.
    Activity(usize),
    /// New file, new folder, collapse all, refresh.
    SidebarAction(usize),
    SidebarRow(usize),
    /// The grab band on the divider between sidebar and editor.
    SidebarDivider,
    /// The grab band between the text and the page beside it.
    PreviewDivider,
    Tab(usize),
    TabClose(usize),
    /// Empty tab strip, right of the last tab.
    TabStrip,
    ResponseSegment(usize),
    /// Accept and Reject above a change proposed by Claude.
    ReviewAccept,
    ReviewReject,
    /// Start Task and Open on GitHub above an issue's tab.
    IssueStartTask,
    IssueOpenGitHub,
    /// Above a version from a file's history: Older, Newer, the close
    /// button, and the timeline of the versions.
    ScrubOlder,
    ScrubNewer,
    /// The filter: All, Commits or Local versions.
    ScrubFilter,
    /// What the gutter marks against: the version before, or the working
    /// tree; and Restore This Version.
    ScrubCompare,
    ScrubRestore,
    ScrubClose,
    ScrubTrack,
    /// Above a document with merge conflicts: the inline or side-by-side
    /// switch (`true` for side by side), Previous and Next (`true`), and
    /// Mark Resolved.
    ConflictMode(bool),
    ConflictStep(bool),
    ConflictResolve,
    /// Resolves conflict `n` of the active document one way, from its
    /// marker line or its header in the columns.
    ConflictTake(usize, crate::project::conflict::Take),
    /// Above a CSV or TSV document: the Grid (`true`) or Text half of the
    /// mode switch, and the grid itself.
    TableMode(bool),
    TableBody,
    /// The Query segment beside the modes: opens or closes the SQL field.
    TableQuery,
    /// The SQL field itself, while it is open.
    TableQueryField,
    /// Runs the field's statement through DuckDB.
    TableRun,
    /// On a result tab: back to the file the query ran over.
    TableBack,
    TableExport,
    /// A part of the breadcrumb path, left to right.
    Breadcrumb(usize),
    Find,
    /// The terminal's find bar's Filter chip, filter mode's list, and the
    /// `n`th row showing in it.
    FindFilter,
    FindFilterList,
    FindFilterRow(usize),
    Text,
    Status,
    /// The branch named in the status bar: it opens the branch list.
    StatusBranch,
    /// The button beside a status-line message that asks for something.
    StatusAction,
    /// The branch at the top of Source Control: it opens the branch list.
    GitBranch,
    /// The repository menu in Source Control's header, in a workspace of
    /// several: it opens the repository list.
    GitRepo,
    /// Source Control's other controls, named for scripts: `refresh`,
    /// `more`, `pull`, `push`, `message`, `commit`. Clicks on them go
    /// through the panel's own hit testing, with the same geometry.
    Git(&'static str),
    /// The `n`th row of Source Control's list on screen, and its staging
    /// control.
    GitRow(usize),
    GitToggle(usize),
    /// The Search view's controls, named for scripts: `collapse`,
    /// `clear`, `filters`, `toggle`, `query`, `case`, `word`, `regex`,
    /// `replace`, `replace-all`, `include`, `exclude`; and the `n`th row
    /// of its list, counted over every row listed.
    Search(&'static str),
    SearchRow(usize),
    /// An unfocused editor pane, tabs through text. A click gives it the
    /// keyboard and is then handled as a click in the focused pane.
    Pane(usize),
}

impl Hit {
    /// The name a script uses: `toolbar.sidebar`, `sidebar.action.0`,
    /// `tab.close.1`, `response.segment.2`.
    pub fn name(&self) -> String {
        match self {
            Hit::ToolbarSidebar => "toolbar.sidebar".into(),
            Hit::ToolbarProject => "toolbar.project".into(),
            Hit::ToolbarSearch => "toolbar.search".into(),
            Hit::ToolbarTerminal => "toolbar.terminal".into(),
            Hit::ToolbarInspector => "toolbar.inspector".into(),
            Hit::ToolbarMode(surface) => match surface {
                Surface::Editor => "toolbar.editor",
                Surface::Agents => "toolbar.agents",
                Surface::Flows => "toolbar.flows",
            }
            .into(),
            Hit::TerminalDivider => "terminal.divider".into(),
            Hit::TerminalTab(i) => format!("terminal.tab.{i}"),
            Hit::TerminalClose(i) => format!("terminal.close.{i}"),
            Hit::TerminalNew => "terminal.new".into(),
            Hit::TerminalMaximize => "terminal.maximize".into(),
            Hit::TerminalHide => "terminal.hide".into(),
            Hit::Terminal => "terminal".into(),
            Hit::Activity(i) => format!("activity.{}", ACTIVITY_ICONS[*i].1),
            Hit::SidebarAction(i) => format!("sidebar.action.{i}"),
            Hit::SidebarRow(i) => format!("sidebar.row.{i}"),
            Hit::SidebarDivider => "sidebar.divider".into(),
            Hit::PreviewDivider => "preview.divider".into(),
            Hit::Tab(i) => format!("tab.{i}"),
            Hit::TabClose(i) => format!("tab.close.{i}"),
            Hit::TabStrip => "tab.strip".into(),
            Hit::ResponseSegment(i) => format!("response.segment.{i}"),
            Hit::ReviewAccept => "review.accept".into(),
            Hit::ReviewReject => "review.reject".into(),
            Hit::IssueStartTask => "issue.start".into(),
            Hit::IssueOpenGitHub => "issue.github".into(),
            Hit::ScrubOlder => "scrub.older".into(),
            Hit::ScrubNewer => "scrub.newer".into(),
            Hit::ScrubClose => "scrub.close".into(),
            Hit::ScrubFilter => "scrub.filter".into(),
            Hit::ScrubCompare => "scrub.compare".into(),
            Hit::ScrubRestore => "scrub.restore".into(),
            Hit::ScrubTrack => "scrub.track".into(),
            Hit::ConflictMode(side) => if *side {
                "conflict.side"
            } else {
                "conflict.inline"
            }
            .into(),
            Hit::ConflictStep(forward) => if *forward {
                "conflict.next"
            } else {
                "conflict.previous"
            }
            .into(),
            Hit::ConflictResolve => "conflict.resolve".into(),
            Hit::ConflictTake(i, take) => format!("conflict.{}.{i}", take.name()),
            Hit::TableMode(grid) => if *grid {
                "table.mode.grid"
            } else {
                "table.mode.text"
            }
            .into(),
            Hit::TableBody => "table.body".into(),
            Hit::TableQuery => "table.query".into(),
            Hit::TableQueryField => "table.query.field".into(),
            Hit::TableRun => "table.run".into(),
            Hit::TableBack => "table.back".into(),
            Hit::TableExport => "table.export".into(),
            Hit::Breadcrumb(i) => format!("breadcrumb.{i}"),
            Hit::Find => "find".into(),
            Hit::FindFilter => "find.filter".into(),
            Hit::FindFilterList => "find.filter.list".into(),
            Hit::FindFilterRow(i) => format!("find.filter.row.{i}"),
            Hit::Text => "text".into(),
            Hit::Status => "status".into(),
            Hit::StatusBranch => "status.branch".into(),
            Hit::StatusAction => "status.action".into(),
            Hit::GitBranch => "git.branch".into(),
            Hit::GitRepo => "git.repo".into(),
            Hit::Git(name) => format!("git.{name}"),
            Hit::GitRow(i) => format!("git.row.{i}"),
            Hit::GitToggle(i) => format!("git.toggle.{i}"),
            Hit::Search(name) => format!("search.{name}"),
            Hit::SearchRow(i) => format!("search.row.{i}"),
            Hit::Pane(i) => format!("pane.{i}"),
        }
    }
}

/// The rectangles of one frame, in hit-testing order: the first region
/// containing a point wins, so specific targets are listed before the
/// areas that contain them.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub regions: Vec<(Hit, Viewport)>,
}

impl Frame {
    pub fn push(&mut self, hit: Hit, rect: Viewport) {
        if rect.width > 0.0 && rect.height > 0.0 {
            self.regions.push((hit, rect));
        }
    }

    /// What is under `(x, y)`.
    pub fn hit(&self, x: f32, y: f32) -> Option<&Hit> {
        self.regions
            .iter()
            .find(|(_, rect)| rect.contains(x, y))
            .map(|(hit, _)| hit)
    }

    /// Where `hit` is, if it is on screen.
    pub fn rect(&self, hit: &Hit) -> Option<Viewport> {
        self.regions
            .iter()
            .find(|(h, _)| h == hit)
            .map(|(_, rect)| *rect)
    }

    /// Where the region called `name` is, for scripts.
    pub fn named(&self, name: &str) -> Option<Viewport> {
        self.regions
            .iter()
            .find(|(h, _)| h.name() == name)
            .map(|(_, rect)| *rect)
    }
}

/// Which sidebar row is at `y`, or `None` past the last row.
/// The rectangle of the sidebar row `on_screen` rows below the first one
/// shown. [`sidebar_row_at`] is the inverse.
pub fn sidebar_row_rect(viewport: Viewport, on_screen: usize) -> Viewport {
    Viewport {
        y: viewport.y + SIDEBAR_HEADER_HEIGHT + on_screen as f32 * SIDEBAR_ROW_HEIGHT,
        height: SIDEBAR_ROW_HEIGHT,
        ..viewport
    }
}

pub fn sidebar_row_at(
    tree: &Tree,
    field: Option<SidebarField>,
    viewport: Viewport,
    y: f32,
) -> Option<usize> {
    if y < viewport.y + SIDEBAR_HEADER_HEIGHT || y >= viewport.y + viewport.height {
        return None;
    }
    let row = ((y - viewport.y - SIDEBAR_HEADER_HEIGHT) / SIDEBAR_ROW_HEIGHT).floor() as usize;
    let total = tree.len() + usize::from(field.is_some_and(|f| f.inserted));
    let visible = tree.scroll.min(total.saturating_sub(1)) + row;
    if visible >= total {
        return None;
    }
    tree_row_at(visible, field)
}

/// A name field open in the sidebar: the visible row it takes, and whether
/// it is inserted (New File, New Folder) rather than over a row (Rename).
#[derive(Clone, Copy, Debug)]
pub struct SidebarField {
    pub row: usize,
    pub inserted: bool,
}

/// The tree row drawn at visible row `visible`: none where the field is, and
/// one up below an inserted field, which pushes the rows under it down.
pub fn tree_row_at(visible: usize, field: Option<SidebarField>) -> Option<usize> {
    match field {
        Some(f) if f.row == visible => None,
        Some(f) if f.inserted && visible > f.row => Some(visible - 1),
        _ => Some(visible),
    }
}

/// File location uses the same geometry in the app and the offline frame.
/// The segment buttons of a response strip, in [`Segment::ALL`] order.
pub fn response_segments(atlas: &mut Atlas, strip: Viewport, labels: [&str; 3]) -> [Viewport; 3] {
    let mut x = strip.x + 16.0;
    let y = strip.y + 39.0;
    let mut rects = [strip; 3];
    for (rect, label) in rects.iter_mut().zip(labels) {
        let width = ui_text_width(atlas, label) + 24.0;
        *rect = Viewport {
            x,
            y,
            width,
            height: UI_CONTROL,
        };
        x += width + 4.0;
    }
    rects
}

/// Status, facts and the segment switch above a response body.
pub fn build_response_strip(
    view: &crate::http::view::View,
    atlas: &mut Atlas,
    strip: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    use crate::http::view::{Segment, Verdict};
    let tone = match view.verdict() {
        Verdict::Pending => theme.status_text,
        Verdict::Success => theme.diff_added,
        Verdict::Redirect => theme.syn_constant,
        Verdict::ClientError | Verdict::ServerError | Verdict::Failed => theme.diff_removed,
    };
    // Row one: the status pill, then the facts.
    let pill = strip_pill(out, atlas, strip, &view.status(), tone);
    strip_facts(out, atlas, strip, pill, &view.facts(), theme);
    // Row two: the segments.
    let headers = format!("Headers {}", view.header_count());
    let labels = [
        Segment::Body.label(),
        headers.as_str(),
        Segment::Request.label(),
    ];
    for ((rect, label), segment) in response_segments(atlas, strip, labels)
        .into_iter()
        .zip(labels)
        .zip(Segment::ALL)
    {
        Button::new(rect)
            .label(label)
            .tone(Tone::Ghost)
            .on(segment == view.segment)
            .draw(out, atlas, theme);
    }
    push_rect(
        out,
        atlas,
        [strip.x, strip.y + strip.height - 1.0],
        [strip.width, 1.0],
        theme.hairline,
    );
}

/// One part of the breadcrumb path: the folder or file it names, and
/// where its label is, so a click can offer what is in it.
#[derive(Clone, Debug, PartialEq)]
pub struct Crumb {
    pub path: std::path::PathBuf,
    pub label: String,
    pub rect: Viewport,
}

pub(super) const CRUMB_SEPARATOR: &str = "  \u{203a}  ";

/// How many parts of a path outside both the project and the home folder
/// the breadcrumb row shows: the file and the two folders above it.
const CRUMBS_OUTSIDE: usize = 3;

/// The breadcrumb row's parts for `path`, each with the full path it
/// names: below the project `root` when the file is in it; otherwise `~`
/// and what is below `home`; otherwise only the last few parts, since the
/// whole path from `/` pushes the file's own name off the row.
fn crumb_parts(
    path: &std::path::Path,
    root: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> Vec<(std::path::PathBuf, String)> {
    let within = |root: &std::path::Path, path: &std::path::Path| {
        path.strip_prefix(root)
            .ok()
            .map(|rel| (root.to_path_buf(), rel.to_path_buf()))
    };
    // The root and the file may name the same folder differently (a
    // symlinked /var and /private/var); only then is it worth asking the
    // file system.
    let found = root.and_then(|root| {
        within(root, path).or_else(|| {
            let root = std::fs::canonicalize(root).ok()?;
            let path = std::fs::canonicalize(path).ok()?;
            within(&root, &path)
        })
    });
    let below = |(mut base, relative): (std::path::PathBuf, std::path::PathBuf)| {
        relative
            .components()
            .map(|part| {
                base.push(part);
                (
                    base.clone(),
                    part.as_os_str().to_string_lossy().into_owned(),
                )
            })
            .collect::<Vec<_>>()
    };
    if let Some(found) = found {
        return below(found);
    }
    if let Some(found) = home.and_then(|home| within(home, path)) {
        let mut parts = vec![(found.0.clone(), "~".to_owned())];
        parts.extend(below(found));
        return parts;
    }
    let mut parts = below((std::path::PathBuf::new(), path.to_path_buf()));
    parts.drain(..parts.len().saturating_sub(CRUMBS_OUTSIDE));
    parts
}

/// The breadcrumb row's parts, left to right, as drawn: relative to the
/// project root when the file is in it, see [`crumb_parts`]. Parts past
/// the row's right edge are left out.
pub fn breadcrumb_segments(
    buffer: &Buffer,
    tree: &Tree,
    atlas: &mut Atlas,
    rect: Viewport,
) -> Vec<Crumb> {
    let Some(path) = buffer.path.as_deref() else {
        return Vec::new();
    };
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .filter(|home| home.is_absolute());
    let separator = ui_text_width(atlas, CRUMB_SEPARATOR);
    let right = rect.x + rect.width - 20.0;
    let mut x = rect.x + 20.0;
    let mut crumbs = Vec::new();
    for (path, label) in crumb_parts(path, tree.root(), home.as_deref()) {
        let width = ui_text_width(atlas, &label);
        if x >= right {
            break;
        }
        crumbs.push(Crumb {
            path,
            label,
            rect: Viewport {
                x: x - 4.0,
                width: (width + 8.0).min(right - x + 4.0),
                ..rect
            },
        });
        x += width + separator;
    }
    crumbs
}

/// The row under the tabs naming the open file, each part a target. Home
/// has no file, so the row is empty there.
pub fn build_breadcrumbs(
    buffer: &Buffer,
    tree: &Tree,
    home: bool,
    atlas: &mut Atlas,
    rect: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    let crumbs = breadcrumb_segments(buffer, tree, atlas, rect);
    if crumbs.is_empty() && !home {
        let label = buffer.display_name();
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x: rect.x + 20.0,
                width: (rect.width - 40.0).max(0.0),
                ..rect
            },
            &label,
            theme.status_text,
        );
    }
    let right = rect.x + rect.width - 20.0;
    let last = crumbs.len().saturating_sub(1);
    for (index, crumb) in crumbs.iter().enumerate() {
        // Each part opens its folder's menu: it lights up like a button.
        let pad = Viewport {
            y: crumb.rect.y + ((crumb.rect.height - UI_CONTROL_SM) * 0.5).floor(),
            height: UI_CONTROL_SM,
            ..crumb.rect
        };
        if super::ui::hovered(crumb.rect) {
            push_rounded_rect(out, pad, UI_RADIUS_SM, theme.control_hover);
        }
        hotspot(crumb.rect, Cursor::Pointing, None);
        let x = crumb.rect.x + 4.0;
        // The file itself reads brighter than the folders leading to it.
        let color = if index == last {
            theme.text
        } else {
            theme.status_text
        };
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x,
                width: (right - x).max(0.0),
                ..rect
            },
            &crumb.label,
            color,
        );
        if index < last {
            let sx = x + ui_text_width(atlas, &crumb.label);
            push_ui_text(
                out,
                atlas,
                Viewport {
                    x: sx,
                    width: (right - sx).max(0.0),
                    ..rect
                },
                CRUMB_SEPARATOR,
                theme.gutter_text,
            );
        }
    }
    // Home has no path to show: the band is part of the page, with no
    // rule cutting an empty strip off the top of it.
    if home && crumbs.is_empty() {
        return;
    }
    push_rect(
        out,
        atlas,
        [rect.x, rect.y + rect.height - 1.0 / atlas.metrics.scale],
        [rect.width, 1.0 / atlas.metrics.scale],
        theme.hairline,
    );
}

/// The breadcrumb row over a tab that shows another file's text, such as
/// a version from its history: that file's path, as the row would name
/// it, but read-only. Its parts open nothing, so none lights up or takes
/// the pointer.
pub fn build_breadcrumb_trail(
    buffer: &Buffer,
    tree: &Tree,
    atlas: &mut Atlas,
    rect: Viewport,
    theme: &Theme,
    out: &mut Vec<GlyphInstance>,
) {
    let crumbs = breadcrumb_segments(buffer, tree, atlas, rect);
    let right = rect.x + rect.width - 20.0;
    let last = crumbs.len().saturating_sub(1);
    for (index, crumb) in crumbs.iter().enumerate() {
        let x = crumb.rect.x + 4.0;
        let color = if index == last {
            theme.text
        } else {
            theme.status_text
        };
        push_ui_text_elided(
            out,
            atlas,
            Viewport {
                x,
                width: (right - x).max(0.0),
                ..rect
            },
            &crumb.label,
            color,
        );
        if index < last {
            let sx = x + ui_text_width(atlas, &crumb.label);
            push_ui_text(
                out,
                atlas,
                Viewport {
                    x: sx,
                    width: (right - sx).max(0.0),
                    ..rect
                },
                CRUMB_SEPARATOR,
                theme.gutter_text,
            );
        }
    }
    push_rect(
        out,
        atlas,
        [rect.x, rect.y + rect.height - 1.0 / atlas.metrics.scale],
        [rect.width, 1.0 / atlas.metrics.scale],
        theme.hairline,
    );
}

#[cfg(test)]
mod home_tests {
    use super::*;

    /// `~` stands for the home folder itself, never for a longer name that
    /// merely starts the same way.
    #[test]
    fn shorten_home_needs_a_path_boundary() {
        assert_eq!(shorten_home_in("/home/sam/notes", "/home/sam"), "~/notes");
        assert_eq!(shorten_home_in("/home/sam", "/home/sam"), "~");
        assert_eq!(
            shorten_home_in("/home/samantha/notes", "/home/sam"),
            "/home/samantha/notes"
        );
        assert_eq!(shorten_home_in("/tmp/notes", "/home/sam"), "/tmp/notes");
        assert_eq!(shorten_home_in("/tmp/notes", ""), "/tmp/notes");
    }

    #[test]
    fn every_action_row_is_a_hit_and_recents_skip_the_open_project() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let rect = Viewport {
            x: 240.0,
            y: 116.0,
            width: 860.0,
            height: 616.0,
        };
        let here = std::path::PathBuf::from("/tmp/personal-notes");
        let recent = vec![
            here.clone(),
            std::path::PathBuf::from("/tmp/recipes"),
            std::path::PathBuf::from("/tmp/garden-log"),
        ];
        build_home(
            &mut out,
            &mut atlas,
            rect,
            &Theme::default(),
            Some(&here),
            &recent,
            None,
            &[],
            None,
            false,
            &mut hits,
        );
        let actions: Vec<&HomeAction> = hits.iter().map(|h| &h.action).collect();
        assert_eq!(
            actions[..3],
            [
                &HomeAction::OpenFolder,
                &HomeAction::NewFile,
                &HomeAction::FindFile
            ]
        );
        assert_eq!(
            actions[3..],
            [
                &HomeAction::OpenProject("/tmp/recipes".into()),
                &HomeAction::OpenProject("/tmp/garden-log".into())
            ],
            "the open project is not offered as recent"
        );
        for hit in &hits {
            assert!(hit.rect.x >= rect.x && hit.rect.x + hit.rect.width <= rect.x + rect.width);
            assert!(hit.rect.y >= rect.y && hit.rect.y + hit.rect.height <= rect.y + rect.height);
        }
        assert!(!out.is_empty());
    }

    #[test]
    fn a_workspace_adds_its_session_waiting_repositories_and_changes() {
        use crate::project::workspace::{RepoSummary, Settings, Summary};
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let rect = Viewport {
            x: 0.0,
            y: 0.0,
            width: 860.0,
            height: 1400.0,
        };
        let root = std::path::PathBuf::from("/tmp/garden-log");
        let state = root.join("docs/state.md");
        let log = root.join("docs/log.md");
        let repo = |name: &str, commits: &[&str]| RepoSummary {
            path: root.join(name),
            label: name.into(),
            status: "main".into(),
            changes: 1,
            commits: commits.iter().map(|c| c.to_string()).collect(),
        };
        let summary = Summary {
            settings: Settings {
                state: Some(state.clone()),
                log: Some(log.clone()),
                waiting_heading: None,
                private_markers: Vec::new(),
            },
            waiting: vec!["Water the tomatoes".into()],
            repos: vec![
                repo("app", &["fix the watering schedule"]),
                repo("site", &[]),
            ],
            notes: vec![root.join("docs/plants.md")],
            since: Some(1),
            calls: Vec::new(),
        };
        build_home(
            &mut out,
            &mut atlas,
            rect,
            &Theme::default(),
            Some(&root),
            &[],
            Some(&summary),
            &[("claude".into(), "waiting: Approve?".into())],
            None,
            false,
            &mut hits,
        );
        let actions: Vec<HomeAction> = hits.iter().map(|h| h.action.clone()).collect();
        assert_eq!(actions[3], HomeAction::ShowTerminal(0));
        assert_eq!(
            actions[4..],
            [
                HomeAction::OpenFiles(vec![state.clone()]),
                HomeAction::OpenFiles(vec![log, state.clone()]),
                HomeAction::OpenFiles(vec![state]),
                HomeAction::ShowRepo(root.join("app")),
                HomeAction::ShowRepo(root.join("site")),
                HomeAction::ShowRepo(root.join("app")),
                HomeAction::OpenFiles(vec![root.join("docs/plants.md")]),
            ]
        );
        for (index, hit) in hits.iter().enumerate() {
            for next in &hits[index + 1..] {
                let (a, b) = (hit.rect, next.rect);
                assert!(
                    a.y + a.height <= b.y + 0.01 || (a.y == b.y && a.x + a.width <= b.x),
                    "{a:?} overlaps {b:?}"
                );
            }
        }
    }

    #[test]
    fn the_column_is_centred_in_a_wide_pane_and_keeps_a_margin_in_a_narrow_one() {
        let pane = |width: f32| Viewport {
            x: 240.0,
            y: 0.0,
            width,
            height: 800.0,
        };
        // Wide: the column stops at its measure and sits in the middle.
        let (x, width) = home_column(pane(1200.0));
        assert_eq!(width, HOME_MEASURE);
        let left = x - 240.0;
        let right = 240.0 + 1200.0 - (x + width);
        assert!((left - right).abs() < 0.01, "left {left}, right {right}");
        // Narrow (a 900 pt window beside the sidebar): the column shrinks
        // and keeps the same margin on both sides.
        let (x, width) = home_column(pane(660.0));
        assert!((240.0..HOME_MEASURE).contains(&width));
        assert!((x - 240.0 - (240.0 + 660.0 - x - width)).abs() < 0.01);
        assert!(x - 240.0 >= 28.0);
        // Narrower than the column's floor: it still fits the pane.
        let (x, width) = home_column(pane(260.0));
        assert!(x + width <= 240.0 + 260.0);
        assert!(x - 240.0 >= 28.0);
    }

    #[test]
    fn a_recent_path_is_cut_from_the_left_and_keeps_its_last_two_parts() {
        let within = |n: usize| move |s: &str| s.chars().count() <= n;
        let deep = "/private/var/folders/g1/abc/T/tmp.x";
        assert_eq!(elide_path(deep, within(40)), deep, "fits: shown whole");
        assert_eq!(
            elide_path(deep, within(24)),
            "/private/\u{2026}/T/tmp.x",
            "the disk's first folder, the middle gone, the last two kept"
        );
        assert_eq!(elide_path(deep, within(12)), "\u{2026}/T/tmp.x");
        assert_eq!(elide_path(deep, within(8)), "\u{2026}/tmp.x");
        assert_eq!(
            elide_path(deep, within(3)),
            "tmp.x",
            "nothing fits: the name"
        );
        assert_eq!(
            elide_path("~/Desktop/notes/garden", within(16)),
            "~/\u{2026}/notes/garden"
        );
        assert_eq!(
            elide_path("~/a/notes/garden", within(15)),
            "\u{2026}/notes/garden",
            "the head goes when keeping it does not fit"
        );
    }

    #[test]
    fn a_recent_row_tells_the_whole_path_and_hits_in_the_column() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let rect = Viewport {
            x: 0.0,
            y: 0.0,
            width: 660.0,
            height: 800.0,
        };
        let deep = std::path::PathBuf::from(
            "/private/var/folders/a-long-folder-name/another-long-folder-name/and-one-more/garden",
        );
        super::super::ui::begin_frame();
        build_home(
            &mut out,
            &mut atlas,
            rect,
            &Theme::default(),
            None,
            std::slice::from_ref(&deep),
            None,
            &[],
            None,
            false,
            &mut hits,
        );
        let row = hits
            .iter()
            .find(|h| h.action == HomeAction::OpenProject(deep.clone()))
            .expect("the recent folder is a row");
        let (x, width) = home_column(rect);
        assert!(row.rect.x + row.rect.width <= x + width + 8.0 + 0.01);
        let spots = super::super::ui::hotspots();
        let tip = spots
            .iter()
            .find(|s| s.rect == row.rect)
            .and_then(|s| s.tip.as_deref());
        assert_eq!(
            tip,
            Some(deep.to_str().unwrap()),
            "the tooltip is the whole path"
        );
    }

    #[test]
    fn home_offers_a_restart_once_the_app_on_disk_was_replaced() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let rect = Viewport {
            x: 0.0,
            y: 0.0,
            width: 800.0,
            height: 616.0,
        };
        for replaced in [false, true] {
            build_home(
                &mut out,
                &mut atlas,
                rect,
                &Theme::default(),
                None,
                &[],
                None,
                &[],
                None,
                replaced,
                &mut hits,
            );
            assert_eq!(
                hits.iter().any(|h| h.action == HomeAction::Restart),
                replaced
            );
        }
        // Last in Start, under the three ways to begin.
        let start: Vec<&HomeAction> = hits.iter().take(4).map(|h| &h.action).collect();
        assert_eq!(
            start,
            [
                &HomeAction::OpenFolder,
                &HomeAction::NewFile,
                &HomeAction::FindFile,
                &HomeAction::Restart
            ]
        );
    }

    #[test]
    fn short_home_keeps_start_and_four_sessions_above_the_terminal() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut hits = vec![];
        let sessions = ["working", "waiting: finished", "working", "idle"]
            .map(|status| ("Shell".into(), status.into()));
        build_home(
            &mut vec![],
            &mut atlas,
            Viewport::new(1316.0, 352.0),
            &Theme::dark(),
            None,
            &[],
            None,
            &sessions,
            None,
            false,
            &mut hits,
        );
        assert!(hits.len() >= 7);
        assert_eq!(hits[0].action, HomeAction::OpenFolder);
        assert_eq!(hits[2].action, HomeAction::FindFile);
        assert_eq!(hits[3].action, HomeAction::ShowTerminal(1));
        assert!(hits[6].rect.y + hits[6].rect.height <= 352.0);
    }

    #[test]
    fn a_tall_home_scrolls_to_its_last_row_and_no_further() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut hits = Vec::new();
        // An 1100 by 600 window: the pane beside the sidebar and under the
        // toolbar and tabs.
        let rect = Viewport {
            x: 240.0,
            y: 116.0,
            width: 860.0,
            height: 440.0,
        };
        let recent: Vec<std::path::PathBuf> = (1..=HOME_RECENT)
            .map(|n| std::path::PathBuf::from(format!("/tmp/garden-{n}")))
            .collect();
        let mut view = HomeView::default();
        let mut draw = |view: &mut HomeView, hits: &mut Vec<HomeHit>| {
            let mut out = Vec::new();
            super::super::ui::begin_frame();
            build_home_view(
                &mut out,
                &mut atlas,
                rect,
                &Theme::default(),
                None,
                &recent,
                None,
                &[],
                None,
                false,
                view,
                hits,
            );
            out
        };
        let out = draw(&mut view, &mut hits);
        assert!(
            view.content > rect.height,
            "eight folders overflow the pane"
        );
        assert_eq!(view.scroll, 0.0);
        let bottom = rect.y + rect.height;
        assert!(
            out.iter()
                .all(|q| q.pos[1] >= rect.y && q.pos[1] + q.size[1] <= bottom + 0.01),
            "every glyph is cut to the pane"
        );
        let last = HomeAction::OpenProject(recent[HOME_RECENT - 1].clone());
        assert!(
            !hits.iter().any(|h| h.action == last),
            "the last recent row is below the pane and not a hit"
        );
        for spot in super::super::ui::hotspots() {
            assert!(spot.rect.y >= rect.y && spot.rect.y + spot.rect.height <= bottom + 0.01);
        }

        // Scrolling further than there is content stops at the end, where
        // the last row is on screen and the first has gone.
        view.scroll_by(10_000.0);
        let max = view.max_scroll();
        assert!(max > 0.0 && view.scroll == max);
        let _ = draw(&mut view, &mut hits);
        assert_eq!(view.scroll, max, "the content height is stable");
        let row = hits
            .iter()
            .find(|h| h.action == last)
            .expect("the last recent row is reachable");
        assert!(row.rect.y >= rect.y && row.rect.y + row.rect.height <= bottom + 0.01);
        assert!(!hits.iter().any(|h| h.action == HomeAction::OpenFolder));

        // A page back, then Home and End.
        view.page_by(-1.0);
        assert_eq!(view.scroll, (max - (rect.height - HOME_ROW)).max(0.0));
        view.to_top();
        assert_eq!(view.scroll, 0.0);
        view.to_end();
        assert_eq!(view.scroll, max);
        assert_eq!(view.report(), format!("{max:.0} of {max:.0}"));
    }

    #[test]
    fn a_tiny_pane_draws_nothing_rather_than_overflowing() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let mut hits = Vec::new();
        let rect = Viewport {
            x: 0.0,
            y: 0.0,
            width: 150.0,
            height: 100.0,
        };
        build_home(
            &mut out,
            &mut atlas,
            rect,
            &Theme::default(),
            None,
            &[],
            None,
            &[],
            None,
            false,
            &mut hits,
        );
        assert!(hits.is_empty());
        assert!(out.is_empty());
    }
}

#[cfg(test)]
mod palette_loading_tests {
    use super::*;

    fn built(rows: &[PaletteRow], loading: bool) -> Vec<GlyphInstance> {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let window = Viewport {
            x: 0.0,
            y: 0.0,
            width: 1200.0,
            height: 800.0,
        };
        let rect = palette_rect(window, palette_rows_shown(rows.len(), loading));
        take_animating();
        build_palette(
            PaletteView {
                samples: &[],
                rows,
                heading: "Project files",
                empty: "No matching files",
                loading,
                placeholder: "",
                action: "Open",
                query: "",
                selected: 0,
                scroll: 0,
                cursor: 0,
                selection: None,
            },
            &mut atlas,
            rect,
            &Theme::dark(),
            &mut out,
        );
        out
    }

    #[test]
    fn an_empty_list_on_its_way_is_sketched_not_declared_empty() {
        // Still loading: rows breathe in the list, which has room for them.
        let while_loading = built(&[], true);
        assert!(take_animating(), "the sketched rows breathe");
        assert_eq!(palette_rows_shown(0, true), PALETTE_SKELETON_ROWS);
        // Loaded and empty: the words, and nothing moves.
        let empty = built(&[], false);
        assert!(!take_animating(), "an empty list is still");
        assert_eq!(palette_rows_shown(0, false), 0);
        assert_ne!(while_loading.len(), empty.len());
        // Rows in hand: the flag changes nothing, nothing is sketched.
        let row = PaletteRow {
            title: "main.rs".into(),
            ..Default::default()
        };
        let _ = built(std::slice::from_ref(&row), true);
        assert!(!take_animating());
        assert_eq!(palette_rows_shown(1, true), 1);
    }
}

#[cfg(test)]
mod narrow_sidebar_tests {
    use super::*;

    /// The narrowest the window lets the sidebar be dragged, and the width
    /// it has out of the box.
    const WIDTHS: [f32; 2] = [140.0, 240.0];

    fn column(width: f32) -> Viewport {
        Viewport {
            x: 48.0,
            y: 48.0,
            width,
            height: 600.0,
        }
    }

    /// A project whose names are longer than any sidebar.
    fn long_named_tree() -> Tree {
        let root = std::env::temp_dir().join(format!("crc-explorer-narrow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let beds = root.join("greenhouse-ventilation-and-watering-notes");
        std::fs::create_dir_all(&beds).unwrap();
        for name in [
            "seedling-watering-schedule-for-the-north-bed.md",
            "\u{82d7}\u{5e8a}\u{306e}\u{6c34}\u{306f}\u{3051}\u{304c}\u{9045}\u{3059}\u{304e}\u{308b}\u{554f}\u{984c}.txt",
            "a.rs",
        ] {
            std::fs::write(root.join(name), "").unwrap();
            std::fs::write(beds.join(name), "").unwrap();
        }
        let mut tree = Tree::new();
        tree.open(&root);
        let folder = tree.rows().iter().position(|e| e.is_dir).unwrap();
        tree.toggle(folder);
        tree
    }

    #[test]
    fn the_explorer_cuts_no_label_at_the_narrowest_sidebar() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::default();
        let tree = long_named_tree();
        assert!(tree.len() >= 7, "the folder is open: {}", tree.len());
        for width in WIDTHS {
            for tree in [&tree, &Tree::new()] {
                let column = column(width);
                let mut out = Vec::new();
                take_cut_labels();
                build_sidebar(tree, false, &mut atlas, column, &theme, &mut out);
                assert_eq!(
                    frame_faults(&out, column),
                    Vec::<String>::new(),
                    "the Explorer at {width}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(tree.root().unwrap());
    }

    /// The breadcrumb names a file from the project root, from `~`, or by
    /// its last few folders, and every part keeps the path it stands for.
    #[test]
    fn breadcrumbs_start_at_the_project_then_home_then_the_last_folders() {
        use std::path::{Path, PathBuf};
        let parts = |path: &str, root: Option<&str>, home: Option<&str>| {
            crumb_parts(Path::new(path), root.map(Path::new), home.map(Path::new))
        };
        let part = |path: &str, label: &str| (PathBuf::from(path), label.to_owned());
        let home = Some("/home/ada");

        // Inside the project: below its root, whether or not that is in
        // the home folder.
        assert_eq!(
            parts(
                "/home/ada/garden/beds/north.html",
                Some("/home/ada/garden"),
                home
            ),
            vec![
                part("/home/ada/garden/beds", "beds"),
                part("/home/ada/garden/beds/north.html", "north.html"),
            ]
        );
        // Outside it, or with no project open, but under home.
        for root in [Some("/home/ada/garden"), None] {
            assert_eq!(
                parts("/home/ada/notes/trips/lisbon.md", root, home),
                vec![
                    part("/home/ada", "~"),
                    part("/home/ada/notes", "notes"),
                    part("/home/ada/notes/trips", "trips"),
                    part("/home/ada/notes/trips/lisbon.md", "lisbon.md"),
                ]
            );
        }
        // Outside both: the file and the two folders above it.
        for home in [home, None] {
            assert_eq!(
                parts(
                    "/srv/sites/garden/pages/index.html",
                    Some("/home/ada/garden"),
                    home
                ),
                vec![
                    part("/srv/sites/garden", "garden"),
                    part("/srv/sites/garden/pages", "pages"),
                    part("/srv/sites/garden/pages/index.html", "index.html"),
                ]
            );
        }
        // A short path has nothing to leave out.
        assert_eq!(
            parts("/etc/hosts", None, home),
            vec![
                part("/", "/"),
                part("/etc", "etc"),
                part("/etc/hosts", "hosts")
            ]
        );
        // A folder that only starts with home's name is not inside it.
        assert_eq!(
            parts("/home/adamant/a.txt", None, home).first(),
            Some(&part("/home", "home"))
        );
    }

    /// The folder a drag would drop into lights up with the rows that show
    /// inside it; the project root, as the whole list.
    #[test]
    fn the_drop_band_covers_the_folder_and_what_shows_inside_it() {
        use crate::project::tree::DropOn;
        const ROW: f32 = SIDEBAR_ROW_HEIGHT;
        let files = crate::project::TempTree::new(
            "explorer-drop-band",
            &[
                ("recipes/bread.md", ""),
                ("recipes/soup.md", ""),
                ("trips/lisbon.md", ""),
                ("garden.txt", ""),
                ("journal.md", ""),
            ],
        );
        let mut tree = Tree::new();
        tree.open(&files.0);
        tree.toggle(0);
        // recipes/, bread.md, soup.md, trips/, garden.txt, journal.md
        let column = Viewport {
            x: 44.0,
            y: 48.0,
            width: 240.0,
            height: 400.0,
        };
        let top = column.y + SIDEBAR_HEADER_HEIGHT;
        let band = |tree: &Tree, on, column| {
            sidebar_drop_band(tree, on, column).map(|band| (band.y, band.height))
        };
        // An open folder with the two rows inside it, a closed one alone.
        assert_eq!(
            band(&tree, DropOn::Folder(0), column),
            Some((top, 3.0 * ROW))
        );
        assert_eq!(
            band(&tree, DropOn::Folder(3), column),
            Some((top + 3.0 * ROW, ROW))
        );
        // The root: everything under the header, inset like the rows.
        let root = sidebar_drop_band(&tree, DropOn::Root, column).unwrap();
        assert_eq!((root.x, root.width), (48.0, 232.0));
        assert_eq!(
            (root.y, root.height),
            (top, 400.0 - SIDEBAR_HEADER_HEIGHT - 4.0)
        );
        // Scrolled part of the way past the folder, then all of the way.
        tree.scroll = 1;
        assert_eq!(
            band(&tree, DropOn::Folder(0), column),
            Some((top, 2.0 * ROW))
        );
        tree.scroll = 3;
        assert_eq!(band(&tree, DropOn::Folder(0), column), None);
        // A column with room for two rows shows two of the three.
        tree.scroll = 0;
        let short = Viewport {
            height: SIDEBAR_HEADER_HEIGHT + 2.0 * ROW + 5.0,
            ..column
        };
        assert_eq!(
            band(&tree, DropOn::Folder(0), short),
            Some((top, 2.0 * ROW))
        );
    }

    #[test]
    fn a_panel_title_gives_way_to_its_header_buttons() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::default();
        for width in WIDTHS {
            for (title, actions) in [("Explorer", 4), ("Source control", 2), ("Workspace", 2)] {
                let column = column(width);
                let mut out = Vec::new();
                take_cut_labels();
                let rect = push_sidebar_title(&mut out, &mut atlas, column, title, actions, &theme);
                assert_eq!(
                    frame_faults(&out, rect),
                    Vec::<String>::new(),
                    "{title} at {width}"
                );
            }
        }
    }
}

/// The Explorer's Git marks and the note under its name field, as drawn.
#[cfg(test)]
mod explorer_git_tests {
    use super::*;
    use crate::project::git::{Change, Snapshot};
    use crate::project::marks::Mark;

    const WIDTHS: [f32; 2] = [140.0, 240.0];

    fn column(width: f32) -> Viewport {
        Viewport {
            x: 48.0,
            y: 48.0,
            width,
            height: 600.0,
        }
    }

    fn change(path: &str, index: u8, worktree: u8) -> Change {
        Change {
            path: path.into(),
            original: None,
            index,
            worktree,
        }
    }

    /// A kitchen notebook with every kind of row: changed files, a name
    /// longer than any sidebar, a folder with changes inside, one with a
    /// conflict inside, a row four folders down, and files Git has
    /// nothing to say about. `recipes` and the folders down to
    /// `deep.md` are open.
    fn notebook(name: &str) -> (crate::project::TempTree, Tree) {
        let files = crate::project::TempTree::new(
            name,
            &[
                ("plots/tomatoes.md", ""),
                ("recipes/a-very-long-recipe-name-for-sunday-lunch.md", ""),
                ("recipes/bread.md", ""),
                ("recipes/pancakes.md", ""),
                ("recipes/soup.md", ""),
                ("trips/lisbon.md", ""),
                ("years/2026/may/week/deep.md", ""),
                ("garden.txt", ""),
                ("groceries.txt", ""),
                ("journal.md", ""),
                ("letters.txt", ""),
                ("scratch.log", ""),
            ],
        );
        let mut tree = Tree::new();
        tree.open(&files.0);
        tree.clear_selection();
        for folder in ["recipes", "years", "2026", "may", "week"] {
            let row = tree
                .rows()
                .iter()
                .position(|e| e.is_dir && e.name == folder)
                .unwrap_or_else(|| panic!("no folder {folder}"));
            tree.toggle(row);
        }
        let snapshot = Snapshot {
            root: files.0.clone(),
            branch: "main".into(),
            changes: vec![
                change("plots/tomatoes.md", b'U', b'U'),
                change(
                    "recipes/a-very-long-recipe-name-for-sunday-lunch.md",
                    b' ',
                    b'M',
                ),
                change("recipes/bread.md", b' ', b'M'),
                change("recipes/pancakes.md", b'?', b'?'),
                change("years/2026/may/week/deep.md", b' ', b'M'),
                change("garden.txt", b'A', b' '),
                change("groceries.txt", b'R', b' '),
                change("journal.md", b' ', b'M'),
            ],
            in_progress: None,
            head_message: None,
            head_pushed: false,
        };
        assert!(tree.sync_git(1, Some(&snapshot), &files.0));
        tree.set_ignored(std::sync::Arc::new(
            [files.0.join("scratch.log")].into_iter().collect(),
        ));
        (files, tree)
    }

    fn row_of(tree: &Tree, name: &str) -> usize {
        tree.rows()
            .iter()
            .position(|e| e.name == name)
            .unwrap_or_else(|| panic!("no row {name}"))
    }

    /// The quads on the row of `name` in `colour`, left of the mark's
    /// room and in it.
    fn row_quads(
        out: &[GlyphInstance],
        tree: &Tree,
        column: Viewport,
        name: &str,
        colour: [f32; 4],
    ) -> (Vec<GlyphInstance>, Vec<GlyphInstance>) {
        let y = sidebar_row_rect(column, row_of(tree, name) - tree.scroll).y;
        let slot = sidebar_mark_slot(column, y);
        out.iter()
            .filter(|q| q.color == colour && q.pos[1] >= y && q.pos[1] < y + SIDEBAR_ROW_HEIGHT)
            .partition(|q| q.pos[0] < slot.x)
    }

    /// The mark is whole at the narrowest sidebar and at the usual one,
    /// in both themes: the whole of the letter is inside the room kept
    /// for it, and the name ends short of that room. Nothing is cut at an
    /// edge and nothing leaves the column.
    #[test]
    fn a_mark_is_never_cut_and_the_name_ends_before_it() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let (_files, tree) = notebook("explorer-marks-whole");
        for theme in [Theme::dark(), Theme::light()] {
            for width in WIDTHS {
                let column = column(width);
                let mut out = Vec::new();
                take_cut_labels();
                build_sidebar(&tree, false, &mut atlas, column, &theme, &mut out);
                assert_eq!(
                    frame_faults(&out, column),
                    Vec::<String>::new(),
                    "the Explorer at {width}"
                );
                for (name, mark) in [
                    (
                        "a-very-long-recipe-name-for-sunday-lunch.md",
                        Mark::Modified,
                    ),
                    ("bread.md", Mark::Modified),
                    ("pancakes.md", Mark::Untracked),
                    ("garden.txt", Mark::Added),
                    ("groceries.txt", Mark::Renamed),
                    ("journal.md", Mark::Modified),
                ] {
                    let colour = git_mark_colour(mark, &theme);
                    let (label, letter) = row_quads(&out, &tree, column, name, colour);
                    let y = sidebar_row_rect(column, row_of(&tree, name)).y;
                    let slot = sidebar_mark_slot(column, y);
                    // A glyph's quad is as wide as its cell and ends where
                    // the room does; the letter is whole when its advance
                    // is inside both.
                    let advance = ui_text_width(&mut atlas, mark.letter().expect("a letter"));
                    let starts = slot.x + (slot.width - advance) * 0.5;
                    assert_eq!(letter.len(), 1, "{name} has one letter at {width}");
                    let drawn = letter[0];
                    assert!(
                        drawn.pos[0] >= slot.x
                            && drawn.pos[0] + drawn.size[0] <= slot.x + slot.width + 0.51,
                        "{name}'s letter leaves its room at {width}: {drawn:?} in {slot:?}"
                    );
                    assert!(
                        drawn.pos[0] <= starts + 0.51
                            && drawn.pos[0] + drawn.size[0] >= starts + advance - 0.51,
                        "{name}'s letter is cut at {width}: {drawn:?}, {advance} from {starts}"
                    );
                    assert!(
                        !label.is_empty(),
                        "{name} keeps some of its name at {width}"
                    );
                    for quad in &label {
                        assert!(
                            quad.pos[0] + quad.size[0] <= slot.x - UI_GAP + 0.51,
                            "{name} runs into its mark at {width}: {quad:?}"
                        );
                    }
                }
            }
        }
    }

    /// Every letter fits the room kept for it.
    #[test]
    fn every_letter_fits_the_room_of_a_mark() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        for mark in [
            Mark::Modified,
            Mark::Added,
            Mark::Untracked,
            Mark::Deleted,
            Mark::Renamed,
            Mark::Conflicted,
        ] {
            let letter = mark.letter().expect("a letter");
            let width = ui_text_width(&mut atlas, letter);
            assert!(width <= ROW_MARK, "{letter} is {width} wide");
        }
    }

    /// A folder says what it holds with a dot, in the colour of a change
    /// or of a conflict; a row with no room for a mark past its icon goes
    /// without one rather than show a part of it.
    #[test]
    fn a_folder_has_a_dot_and_a_row_with_no_room_has_no_mark() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::default();
        let (_files, tree) = notebook("explorer-marks-dots");
        let dots = |out: &[GlyphInstance], name: &str, colour: [f32; 4], column: Viewport| {
            let (_, mark) = row_quads(out, &tree, column, name, colour);
            mark.iter()
                .filter(|q| q.flags & crate::render::metal::ROUNDED != 0)
                .map(|q| q.size)
                .collect::<Vec<_>>()
        };
        for width in WIDTHS {
            let column = column(width);
            let mut out = Vec::new();
            build_sidebar(&tree, false, &mut atlas, column, &theme, &mut out);
            assert_eq!(
                dots(&out, "recipes", theme.diff_modified, column),
                [[6.0, 6.0]],
                "at {width}"
            );
            assert_eq!(
                dots(&out, "plots", theme.diff_removed, column),
                [[6.0, 6.0]],
                "a conflict inside, at {width}"
            );
            assert_eq!(
                dots(&out, "years", theme.diff_modified, column),
                [[6.0, 6.0]]
            );
            // A folder with nothing changed in it, and a file Git has
            // nothing to say about, have no mark.
            for (name, colour) in [
                ("trips", theme.sidebar_directory),
                ("letters.txt", theme.sidebar_text),
            ] {
                let (label, mark) = row_quads(&out, &tree, column, name, colour);
                assert!(!label.is_empty() && mark.is_empty(), "{name} at {width}");
            }
            for colour in [theme.diff_modified, theme.diff_added, theme.diff_removed] {
                let (label, mark) = row_quads(&out, &tree, column, "letters.txt", colour);
                assert!(label.is_empty() && mark.is_empty());
            }
        }
        // The glyph of the letter M, by where it is in the atlas.
        let mut m = Vec::new();
        let anywhere = sidebar_mark_slot(column(240.0), 0.0);
        push_row_mark(&mut m, &mut atlas, anywhere, Some("M"), theme.diff_modified);
        let is_m = |q: &GlyphInstance| q.uv[..2] == m[0].uv[..2];
        // With room, a row four folders down has its letter.
        let wide = column(240.0);
        let mut out = Vec::new();
        build_sidebar(&tree, false, &mut atlas, wide, &theme, &mut out);
        let (_, letter) = row_quads(&out, &tree, wide, "deep.md", theme.diff_modified);
        assert_eq!(letter.len(), 1);
        assert!(is_m(&letter[0]));
        // At the narrowest width its icon reaches the mark's room: no
        // letter, whole or cut, and the name ends as it always did.
        let narrow = column(140.0);
        let mut out = Vec::new();
        take_cut_labels();
        build_sidebar(&tree, false, &mut atlas, narrow, &theme, &mut out);
        let (name, rest) = row_quads(&out, &tree, narrow, "deep.md", theme.diff_modified);
        assert!(!name.iter().chain(&rest).any(is_m), "{name:?} {rest:?}");
        assert_eq!(frame_faults(&out, narrow), Vec::<String>::new());
    }

    /// A selected row's name is the selection's and its letter keeps the
    /// mark's colour; a cut row and an ignored one are dimmed, mark and
    /// all. In both themes every one of them stands off the sidebar.
    #[test]
    fn selected_cut_and_ignored_rows_stay_readable() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let luminance = |c: [f32; 4]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
        for theme in [Theme::dark(), Theme::light()] {
            let (files, mut tree) = notebook("explorer-marks-states");
            let column = column(240.0);
            tree.focused = true;
            tree.select(row_of(&tree, "journal.md"));
            tree.set_cut(vec![files.0.join("recipes/bread.md")]);
            let mut out = Vec::new();
            build_sidebar(&tree, false, &mut atlas, column, &theme, &mut out);
            let amber = theme.diff_modified;
            // Selected: the name in the accent, the letter in amber.
            let (name, letter) = row_quads(&out, &tree, column, "journal.md", theme.accent);
            assert!(!name.is_empty() && letter.is_empty());
            let (name, letter) = row_quads(&out, &tree, column, "journal.md", amber);
            assert!(name.is_empty());
            assert_eq!(letter.len(), 1);
            // Cut: name and letter at the strength a cut row has.
            let dimmed = faded(amber, 0.45);
            let (name, letter) = row_quads(&out, &tree, column, "bread.md", dimmed);
            assert!(!name.is_empty());
            assert_eq!(letter.len(), 1);
            // Ignored: dimmed as before, and no mark.
            let (name, letter) = row_quads(
                &out,
                &tree,
                column,
                "scratch.log",
                faded(theme.sidebar_text, 0.45),
            );
            assert!(!name.is_empty() && letter.is_empty());
            // Each colour a mark can have is far enough from the
            // sidebar's to read, on its own and under the selection's
            // wash.
            let ground = luminance(theme.sidebar_background);
            let wash = mixed(
                theme.sidebar_background,
                theme.sidebar_selected,
                theme.sidebar_selected[3],
            );
            for colour in [theme.diff_modified, theme.diff_added, theme.diff_removed] {
                assert!((luminance(colour) - ground).abs() > 0.25, "{colour:?}");
                assert!(
                    (luminance(colour) - luminance(wash)).abs() > 0.25,
                    "{colour:?}"
                );
            }
        }
    }

    /// Outside a repository, and in a clean one, the Explorer draws what
    /// it drew before there were marks: the same quads, one for one.
    #[test]
    fn a_tree_with_no_marks_draws_as_it_did() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::default();
        let (files, marked) = notebook("explorer-marks-none");
        let mut plain = Tree::new();
        plain.open(&files.0);
        plain.clear_selection();
        let mut clean = plain.clone();
        let nothing = Snapshot {
            root: files.0.clone(),
            branch: "main".into(),
            changes: Vec::new(),
            in_progress: None,
            head_message: None,
            head_pushed: false,
        };
        assert!(clean.sync_git(9, Some(&nothing), &files.0));
        let column = column(240.0);
        let draw = |tree: &Tree, atlas: &mut Atlas| {
            let mut out = Vec::new();
            build_sidebar(tree, false, atlas, column, &theme, &mut out);
            out.iter()
                .map(|q| (q.pos, q.size, q.uv, q.color, q.flags))
                .collect::<Vec<_>>()
        };
        let before = draw(&plain, &mut atlas);
        assert_eq!(draw(&clean, &mut atlas), before);
        // And with marks there is more to draw.
        let mut collapsed = marked.clone();
        for folder in ["week", "may", "2026", "years", "recipes"] {
            collapsed.toggle(row_of(&collapsed, folder));
        }
        assert!(draw(&collapsed, &mut atlas).len() > before.len());
    }

    fn edit<'a>(row: usize, text: &'a str, note: Option<FieldNote<'a>>) -> SidebarEdit<'a> {
        SidebarEdit {
            row,
            depth: 0,
            replaces: false,
            is_dir: false,
            text,
            cursor: text.len(),
            selection: None,
            note,
        }
    }

    /// What is wrong with the name is said right under the field, as wide
    /// as it, over the row below and after it; the field is outlined in
    /// the note's colour. At the narrowest sidebar the line ends in an
    /// ellipsis, and nothing is cut or leaves the column.
    #[test]
    fn the_name_field_says_what_is_wrong_under_itself() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let (_files, tree) = notebook("explorer-field-note");
        for theme in [Theme::dark(), Theme::light()] {
            for width in WIDTHS {
                let column = column(width);
                let y = sidebar_row_rect(column, 2).y;
                let mut plain = Vec::new();
                build_sidebar_with_edit(
                    &tree,
                    false,
                    Some(edit(2, "soup.md", None)),
                    &mut atlas,
                    column,
                    &theme,
                    &mut plain,
                );
                let outline_of = |out: &[GlyphInstance]| {
                    out.iter()
                        .find(|q| q.pos[1] == y + 2.0 && q.size[1] == SIDEBAR_ROW_HEIGHT - 4.0)
                        .map(|q| {
                            (
                                q.color,
                                Viewport {
                                    x: q.pos[0],
                                    y: q.pos[1],
                                    width: q.size[0],
                                    height: q.size[1],
                                },
                            )
                        })
                        .expect("the field's outline")
                };
                assert_eq!(outline_of(&plain).0, theme.accent);
                for (tone, colour) in [
                    (NoteTone::Error, theme.diff_removed),
                    (NoteTone::Warning, theme.diff_modified),
                ] {
                    let note = FieldNote {
                        text: "This name is already taken",
                        tone,
                    };
                    let mut out = Vec::new();
                    take_cut_labels();
                    build_sidebar_with_edit(
                        &tree,
                        false,
                        Some(edit(2, "soup.md", Some(note))),
                        &mut atlas,
                        column,
                        &theme,
                        &mut out,
                    );
                    assert_eq!(
                        frame_faults(&out, column),
                        Vec::<String>::new(),
                        "at {width}"
                    );
                    let (outline, field) = outline_of(&out);
                    assert_eq!(outline, colour, "the field's outline at {width}");
                    // The note's own quads come after everything else.
                    let added = &out[plain.len()..];
                    let panel = added.first().expect("the note");
                    assert_eq!(panel.color, colour);
                    assert_eq!(panel.pos[1], field.y + field.height + 2.0);
                    assert_eq!(panel.size[1], FIELD_NOTE);
                    // It ends where the field ends. With room for its line
                    // it is as wide as the field; without, it grows to the
                    // left and stays inside the column.
                    assert_eq!(
                        panel.pos[0] + panel.size[0],
                        field.x + field.width,
                        "at {width}"
                    );
                    if width == 240.0 {
                        assert_eq!(panel.pos[0], field.x);
                    } else {
                        assert!(panel.pos[0] < field.x, "wider than the field at {width}");
                        assert_eq!(panel.pos[0], column.x + UI_GAP);
                    }
                    let text: Vec<_> = added
                        .iter()
                        .filter(|q| q.flags & crate::render::metal::ROUNDED == 0)
                        .collect();
                    assert!(!text.is_empty(), "the note says something at {width}");
                    for quad in text {
                        assert_eq!(quad.color, colour);
                        assert!(
                            quad.pos[0] >= panel.pos[0]
                                && quad.pos[0] + quad.size[0]
                                    <= panel.pos[0] + panel.size[0] + 0.51,
                            "the note's text leaves it at {width}"
                        );
                    }
                }
            }
        }
    }

    /// On the last row the column shows there is no room under the
    /// field: the note goes right above it.
    #[test]
    fn the_note_goes_above_a_field_on_the_last_row() {
        let field = Viewport {
            x: 90.0,
            y: 300.0,
            width: 120.0,
            height: 22.0,
        };
        let roomy = Viewport {
            x: 48.0,
            y: 48.0,
            width: 240.0,
            height: 600.0,
        };
        assert_eq!(field_note_rect(field, roomy, 0.0).y, 324.0);
        // Exactly enough room is enough.
        let exact = Viewport {
            height: 324.0 + FIELD_NOTE - 48.0,
            ..roomy
        };
        assert_eq!(field_note_rect(field, exact, 0.0).y, 324.0);
        let tight = Viewport {
            height: exact.height - 1.0,
            ..roomy
        };
        let above = field_note_rect(field, tight, 100.0);
        assert_eq!(above.y, 300.0 - 2.0 - FIELD_NOTE);
        assert_eq!(
            (above.x, above.width, above.height),
            (90.0, 120.0, FIELD_NOTE)
        );
        // A line wider than the field has the note grow to the left, as
        // far as the bounds go, and end where the field ends.
        let wider = field_note_rect(field, roomy, 150.0);
        assert_eq!((wider.x, wider.width), (60.0, 150.0));
        let widest = field_note_rect(field, roomy, 400.0);
        assert_eq!(
            (widest.x, widest.width),
            (48.0 + UI_GAP, 210.0 - 48.0 - UI_GAP)
        );
    }
}
