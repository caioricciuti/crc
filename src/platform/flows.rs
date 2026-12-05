//! Flows in the window: the list of runs in the sidebar, and the run chosen
//! beside it.
//!
//! What it shows was read by a worker (`window/flows.rs`). Nothing here
//! touches the disk.

use crate::flow::api::{Group, Row, Standing};
use crate::project::icons;
use crate::render::{
    font::Atlas,
    layout::{self, Theme, Viewport},
    metal::GlyphInstance,
};
use std::sync::mpsc;

/// A run's row: its task, then how it stands.
pub const ROW: f32 = 46.0;
/// A group's heading.
const HEADING: f32 = 28.0;
/// A line of text on the page.
const LINE: f32 = 20.0;
/// The page's margin, and the widest its text gets.
const MARGIN: f32 = 24.0;
const PAGE_WIDTH: f32 = 680.0;

const GROUPS: [(Group, &str); 3] = [
    (Group::Yours, "Waiting on you"),
    (Group::Running, "Running"),
    (Group::Ended, "Ended"),
];

const HOW: &str = "Start one in a terminal: crc --flow run <file> task=\"\u{2026}\"";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A run's row, by its place in the list.
    Select(usize),
    TryAgain,
}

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
}

impl Panel {
    /// A read is under way.
    pub fn busy(&self) -> bool {
        self.reading.is_some()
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
        match answer {
            Ok(rows) => {
                if let Some(id) = &self.selected
                    && !rows.iter().any(|r| r.id == *id)
                {
                    self.selected = None;
                    self.page_scroll = 0.0;
                }
                self.rows = Some(rows);
                self.error = None;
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
        self.error = None;
    }

    fn rows(&self) -> &[Row] {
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

    pub fn select(&mut self, index: usize) {
        let Some(id) = self.rows().get(index).map(|r| r.id.clone()) else {
            return;
        };
        if self.selected.as_ref() != Some(&id) {
            self.page_scroll = 0.0;
        }
        self.selected = Some(id);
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

    pub fn hit(&self, x: f32, y: f32) -> Option<Action> {
        self.hits
            .iter()
            .find(|(rect, _)| rect.contains(x, y))
            .map(|(_, action)| action.clone())
    }

    /// A region by the name a self-test script uses, as last drawn:
    /// `flows.run.0` (by the place in the list), `flows.again`.
    pub fn named(&self, name: &str) -> Option<Viewport> {
        let want = match name.strip_prefix("flows.")? {
            "again" => Action::TryAgain,
            rest => Action::Select(rest.strip_prefix("run.")?.parse().ok()?),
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
            "{} list={list} page={} scroll={:.0}/{:.0} reads={} ticking={} watching={}",
            if on { "on" } else { "off" },
            if self.page.is_empty() { "-" } else { self.page },
            self.scroll,
            self.scroll_end,
            self.reads,
            self.ticking,
            self.watcher.is_some(),
        )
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
        if let Some(column) = column {
            self.draw_list(column, now, atlas, theme, out);
        }
        self.draw_page(page, now, atlas, theme, out);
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
        layout::push_sidebar_title(out, atlas, column, "Flows", 0, theme);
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
            let hint = "One shows here as soon as it begins.";
            note(list, "No runs", hint, atlas, theme, out);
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
        let tip = (layout::ui_text_width(atlas, &run.title) > row.width - 16.0)
            .then_some(run.title.as_str());
        if self.selected.as_ref() == Some(&run.id) {
            layout::push_rounded_rect(out, row, layout::UI_RADIUS, theme.sidebar_selected);
        } else if layout::hovered(row) {
            layout::push_rounded_rect(out, row, layout::UI_RADIUS, theme.row_hover);
        }
        layout::hotspot(row, layout::Cursor::Pointing, tip);
        let line = |y: f32| Viewport {
            x: row.x + 8.0,
            y: row.y + y,
            width: (row.width - 16.0).max(0.0),
            height: LINE,
        };
        layout::push_ui_text_elided(out, atlas, line(4.0), &run.title, theme.text);
        // How it stands is never cut, its age neither: the repository's name
        // gives way.
        let under = line(22.0);
        let word = run.standing.word();
        let word_w = layout::ui_text_width(atlas, word).min(under.width);
        layout::push_ui_text(out, atlas, under, word, colour(run.standing, theme));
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
        let start = out.len();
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
            return;
        }
        if self.rows.is_none() {
            self.page = "loading";
            return;
        }
        let Some(at) = self.selected_index() else {
            let title = if self.rows().is_empty() {
                self.page = "empty";
                "No runs yet"
            } else {
                self.page = "none";
                "Choose a run"
            };
            let state = layout::EmptyState::new(title, HOW).icon(icons::FLOW);
            layout::push_empty_state(out, atlas, page, state, theme);
            return;
        };
        self.page = "run";
        let run = self.rows()[at].clone();
        let width = (page.width - MARGIN * 2.0).clamp(0.0, PAGE_WIDTH);
        let x = page.x + MARGIN;
        let first = out.len();
        let mut y = page.y + 20.0 - self.page_scroll;

        // The UI face is measured, and the title is larger and bold.
        let fits = width * 0.68;
        let title: String = run.title.chars().take(100).collect();
        let title = layout::elide_end(atlas, &title, fits);
        layout::push_page_title(out, atlas, x, y, &title, theme.text, width);
        y += layout::UI_CONTROL + layout::UI_INSET;

        let facts = [
            (
                "State",
                vec![(run.standing.word().to_owned(), colour(run.standing, theme))],
            ),
            ("Repository", vec![(run.place.clone(), theme.text)]),
            ("Flow", vec![(run.flow.clone(), theme.text)]),
            ("Began", vec![(began(&run, now), theme.text)]),
        ];
        y = super::inspector::card(out, atlas, x, y, width, &facts, theme) + 16.0;

        let why = match run.standing {
            Standing::Waiting => "It goes on once you have decided.",
            Standing::Paused => "It was cut off in a step, and goes on once you have decided.",
            Standing::CutOff => "Whatever ran it is gone, and it was not done.",
            _ => run.why.as_str(),
        };
        if !why.is_empty() {
            let lines = wrapped(&mut self.wrapped_why, why, width, atlas);
            y = paragraph(lines, x, y, width, page, theme.text, atlas, out) + 16.0;
        }
        // The title is its first line; a short task is all said with that.
        if title != run.task.trim() && !run.task.trim().is_empty() {
            let row = Viewport {
                x,
                y,
                width,
                height: LINE,
            };
            layout::push_section_title(out, atlas, row, "Task", theme);
            y += LINE + 4.0;
            let lines = wrapped(&mut self.wrapped, run.task.trim(), width, atlas);
            y = paragraph(lines, x, y, width, page, theme.text, atlas, out);
        }
        let height = y + self.page_scroll + MARGIN - page.y;
        self.page_end = (height - page.height).max(0.0);
        if self.page_scroll > self.page_end {
            // The window grew, or the text got shorter: from its end.
            self.page_scroll = self.page_end;
            out.truncate(start);
            return self.draw_page(page, now, atlas, theme, out);
        }
        clip(out, first, page);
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

/// How a run stands, beside the word that says it.
fn colour(standing: Standing, theme: &Theme) -> [f32; 4] {
    match standing {
        Standing::Waiting | Standing::Paused | Standing::CutOff => theme.diff_modified,
        Standing::Running => theme.accent,
        Standing::Succeeded => theme.diff_added,
        Standing::Failed => theme.diff_removed,
        Standing::Cancelled => theme.gutter_text,
    }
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
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        let page = Viewport {
            x: WINDOW.width,
            width: page_width,
            ..WINDOW
        };
        panel.draw(Some(WINDOW), page, 1, &mut atlas, &Theme::dark(), &mut out);
        out
    }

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
            for (rect, _) in &panel.hits {
                assert!(rect.y >= top && rect.y + rect.height <= bottom + 0.01);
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
}
