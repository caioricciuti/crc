//! The parts of one run's page: what the chosen step was asked, said,
//! printed, did and changed, and what a gate asks and lets in.
//!
//! Everything is laid out on every frame, as a page that scrolls is, and
//! only what is on the page is drawn: a step's output and its diff are cut
//! by the reader already, so the walk over them stays short.

use super::{Action, Decision, GateFocus, LINE, wrapped};
use crate::flow::api::{Asks, Changes, Cut, Detail, Gate, Stands, StepLine};
use crate::flow::state::Status;
use crate::platform::git_panel::{DIFF_LINE, draw_diff_lines};
use crate::project::icons;
use crate::render::{
    font::Atlas,
    layout::{self, Theme, Viewport},
    metal::GlyphInstance,
};

/// A step's row.
pub const STEP: f32 = layout::UI_CONTROL;
/// The widest a paragraph is set: wider is hard to read. Code and diffs
/// take the whole column.
pub const PROSE: f32 = 760.0;
/// A finding's tag and place, and the room around them and its problem.
const FINDING_HEAD: f32 = 24.0;
/// The widest the column of tool names gets in what an agent did.
const TOOL_MOST: f32 = 160.0;
/// One act of an agent.
const ACT: f32 = layout::UI_CONTROL_SM;
/// Between the parts of the page.
const GAP: f32 = 20.0;

/// The texts of the chosen step cut into lines, kept until they change.
#[derive(Default)]
pub struct Texts {
    asked: Option<(String, f32, Vec<String>)>,
    answer: Option<(String, f32, Vec<String>)>,
    summary: Option<(String, f32, Vec<String>)>,
    says: Option<(String, f32, Vec<String>)>,
    /// Each finding's problem, of the step and of the gate.
    findings: Vec<Option<(String, f32, Vec<String>)>>,
    gate_findings: Vec<Option<(String, f32, Vec<String>)>>,
    /// The code cards, cut into lines as wide as they are: a command, what
    /// it printed, and what a yes does.
    pub(super) command: Option<(String, usize, Vec<String>)>,
    printed: Option<(String, usize, Vec<String>)>,
    pub(super) deed: Option<(String, usize, Vec<String>)>,
}

/// How the gate's controls stand, as the panel has them.
pub struct Controls<'a> {
    pub reason: &'a crate::text::buffer::Buffer,
    pub focus: Option<GateFocus>,
    /// Each button and whether it can act now.
    pub buttons: &'a [(Decision, bool)],
    pub deciding: bool,
    /// Why the last decision on this run was not taken.
    pub failed: Option<&'a str>,
}

/// What draws the page, and where its column is.
pub struct Pen<'a> {
    pub atlas: &'a mut Atlas,
    pub theme: &'a Theme,
    pub out: &'a mut Vec<GlyphInstance>,
    pub hits: &'a mut Vec<(Viewport, Action)>,
    /// What of the page shows.
    pub page: Viewport,
    pub x: f32,
    pub width: f32,
}

impl Pen<'_> {
    pub(super) fn shows(&self, y: f32, height: f32) -> bool {
        y + height > self.page.y && y < self.page.y + self.page.height
    }

    pub(super) fn row(&self, y: f32, height: f32) -> Viewport {
        Viewport {
            x: self.x,
            y,
            width: self.width,
            height,
        }
    }

    /// A section's title; the y under it.
    pub(super) fn title(&mut self, y: f32, title: &str) -> f32 {
        if self.shows(y, LINE) {
            let row = self.row(y, LINE);
            layout::push_section_title(self.out, self.atlas, row, title, self.theme);
        }
        y + LINE + 4.0
    }

    /// One line of UI text; the y under it.
    pub(super) fn line(&mut self, y: f32, text: &str, colour: [f32; 4]) -> f32 {
        if self.shows(y, LINE) {
            let row = self.row(y, LINE);
            layout::push_ui_text_elided(self.out, self.atlas, row, text, colour);
        }
        y + LINE
    }

    pub(super) fn lines(&mut self, y: f32, lines: &[String], colour: [f32; 4]) -> f32 {
        super::paragraph(
            lines, self.x, y, self.width, self.page, colour, self.atlas, self.out,
        )
    }

    pub(super) fn hit(&mut self, rect: Viewport, action: Action, tip: Option<&str>) {
        if self.shows(rect.y, rect.height) {
            layout::hotspot(rect, layout::Cursor::Pointing, tip);
            self.hits.push((rect, action));
        }
    }
}

/// Text in the code face, as much as fits in `rect`.
fn code_line(pen: &mut Pen, rect: Viewport, text: &str, colour: [f32; 4]) {
    let (cell_w, cell_h) = pen.atlas.cell_size();
    let columns = (rect.width.max(0.0) / cell_w) as usize;
    let shown = crate::text::columns::fit_columns(text.chars(), columns);
    let top = rect.y + ((rect.height - cell_h) * 0.5).round();
    layout::push_text(pen.out, pen.atlas, rect.x, top, &shown, colour);
}

/// Placeholder rows while the page is read.
pub fn skeleton(pen: &mut Pen, y: f32, rows: usize) -> f32 {
    for n in 0..rows {
        let row = pen.row(y + n as f32 * STEP, STEP);
        if pen.shows(row.y, STEP) {
            let widths = (0.55 - n as f32 * 0.07, 0.0);
            layout::push_skeleton_row(pen.out, row, 14.0, widths, false, pen.theme);
        }
    }
    y + rows as f32 * STEP + GAP
}

/// How long its last attempt took, or has taken so far.
pub(super) fn took(step: &StepLine, now: i64) -> String {
    let Some(began) = step.began else {
        return String::new();
    };
    let end = match (step.ended, &step.status) {
        (Some(end), _) => end,
        (None, Status::Running | Status::Waiting) => now,
        // Cut off, with no end written: how long is not known.
        _ => return String::new(),
    };
    duration((end - began).max(0) / 1000)
}

pub(super) fn duration(seconds: i64) -> String {
    match seconds {
        s if s < 60 => format!("{s} s"),
        s if s < 3600 => match s % 60 {
            0 => format!("{} min", s / 60),
            rest => format!("{} min {rest} s", s / 60),
        },
        s => match (s / 60) % 60 {
            0 => format!("{} h", s / 3600),
            rest => format!("{} h {rest} min", s / 3600),
        },
    }
}

pub fn status_colour(status: &Status, theme: &Theme) -> [f32; 4] {
    match status {
        Status::Succeeded => theme.diff_added,
        Status::Failed(_) => theme.diff_removed,
        Status::Running => theme.accent,
        Status::Waiting | Status::Interrupted => theme.diff_modified,
        Status::Pending | Status::Skipped | Status::Cancelled => theme.gutter_text,
    }
}

/// How a review's verdict stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mood {
    Good,
    Problems,
    Bad,
    Other,
}

/// A review's verdict as a person says it, with how many problems it
/// found, and how it stands. A word crc does not know is shown as it is.
pub fn verdict(word: &str, findings: usize) -> (String, Mood) {
    match word {
        "approve" => ("Looks good".into(), Mood::Good),
        "change" => {
            let said = match findings {
                0 => "Found problems".into(),
                1 => "1 problem found".into(),
                n => format!("{n} problems found"),
            };
            (said, Mood::Problems)
        }
        "reject" => ("Rejected".into(), Mood::Bad),
        other => (other.to_owned(), Mood::Other),
    }
}

/// Where a finding is: its file, and its line when it names one.
pub fn place(found: &crate::flow::api::Found) -> String {
    match found.line {
        0 => found.file.clone(),
        n => format!("{}:{n}", found.file),
    }
}

/// The task of a fix for what a review found: a line that its commit takes
/// for its subject, then one line for each finding.
pub fn fix_task(findings: &[crate::flow::api::Found]) -> String {
    let mut task = match findings.len() {
        1 => "Fix 1 problem found in review".to_owned(),
        n => format!("Fix {n} problems found in review"),
    };
    for found in findings {
        let problem = found.problem.split_whitespace().collect::<Vec<_>>();
        task += &format!("\n- {}: {}", place(found), problem.join(" "));
    }
    task
}

/// The chosen step: what it was asked, its answer, what it printed, what
/// its agent said it did and what it changed. `None` while that is read.
/// What the agent did is listed only while `acts_open`.
pub fn detail(
    pen: &mut Pen,
    y: f32,
    step: &StepLine,
    detail: Option<&Detail>,
    texts: &mut Texts,
    acts_open: bool,
    now: i64,
) -> f32 {
    let theme = pen.theme;
    if pen.shows(y, layout::UI_CONTROL) {
        let title = step.key.to_string();
        layout::push_heading(
            pen.out,
            pen.atlas,
            pen.x,
            y + 4.0,
            &title,
            theme.text,
            pen.width,
        );
    }
    let mut y = y + layout::UI_CONTROL;
    let mut said = vec![step.status.word().to_owned(), step.who.clone()];
    let time = took(step, now);
    if !time.is_empty() {
        said.push(time);
    }
    if step.attempts > 1 {
        said.push(format!("{} attempts", step.attempts));
    }
    said.retain(|s| !s.is_empty());
    y = pen.line(y, &said.join(" \u{b7} "), theme.status_text);
    if let Status::Failed(why) = &step.status {
        y = pen.line(y, why, theme.diff_removed);
    }
    y += 12.0;
    let Some(detail) = detail else {
        return skeleton(pen, y, 3);
    };
    let before = y;
    if let Some(review) = &detail.review {
        y = pen.title(y, "Review report");
        if let Some(word) = &review.verdict {
            if pen.shows(y, LINE) {
                let (said, mood) = verdict(word, review.findings.len());
                let colour = match mood {
                    Mood::Good => theme.diff_added,
                    Mood::Bad => theme.diff_removed,
                    Mood::Problems | Mood::Other => theme.diff_modified,
                };
                layout::push_tag(pen.out, pen.atlas, pen.x, pen.row(y, LINE), &said, colour);
            }
            y += LINE + 4.0;
        }
        let lines = wrapped(
            &mut texts.summary,
            &review.summary,
            pen.width.min(PROSE),
            pen.atlas,
        );
        y = pen.lines(y, lines, theme.text) + 8.0;
        texts
            .findings
            .resize_with(review.findings.len(), Default::default);
        for (n, found) in review.findings.iter().enumerate() {
            let kept = &mut texts.findings[n];
            y = finding(pen, y, found, kept, Action::Finding(n), |found| {
                format!("Open {} at line {}", found.file, found.line)
            });
        }
        // What was found, as the task of a fix: begun only by its Start.
        if matches!(step.status, Status::Succeeded) && !review.findings.is_empty() {
            y = fix_button(pen, y + 8.0);
        }
        y += GAP;
    } else if let Some(answer) = &detail.answer {
        y = pen.title(y, "Agent response");
        y = text(pen, y, answer, &mut texts.answer) + GAP;
    }
    if let Some(asked) = &detail.asked {
        y = pen.title(
            y,
            if step.who == "command" {
                "Command"
            } else {
                "Instructions"
            },
        );
        y = match step.who == "command" {
            true => code(pen, y, &asked.text, 0, &mut texts.command),
            false => text(pen, y, asked, &mut texts.asked),
        } + GAP;
    }
    if let Some(printed) = &detail.printed {
        y = pen.title(y, &attempt("Output", detail.attempt, step.attempts));
        y = code(pen, y, &printed.text, printed.left_out, &mut texts.printed) + GAP;
    }
    if let Some(acts) = &detail.acts {
        y = pen.title(
            y,
            &attempt("Reported by the agent", detail.attempt, step.attempts),
        );
        if acts.is_empty() {
            y = pen.line(y, "It reported nothing.", theme.status_text);
        } else {
            y = acts_toggle(pen, y, acts.len(), acts_open);
        }
        if acts_open && !acts.is_empty() {
            y = pen.line(
                y + 4.0,
                "As its program reported it while it worked; crc did not check it.",
                theme.gutter_text,
            ) + 4.0;
            // The tools' names whole, up to a point: the rest is the acts'.
            let mut tool_w: f32 = 0.0;
            if pen.shows(y, acts.len() as f32 * ACT) {
                for act in acts {
                    tool_w = tool_w.max(layout::ui_text_width(pen.atlas, &act.tool));
                }
            }
            let tool_w = tool_w.ceil().min(TOOL_MOST).min(pen.width * 0.3);
            for act in acts {
                if pen.shows(y, ACT) {
                    act_row(pen, pen.row(y, ACT), act, tool_w);
                }
                y += ACT;
            }
        }
        y += GAP;
    }
    match &detail.changes {
        Some(Ok(changes)) => y = diff(pen, y, "Changes", changes) + GAP,
        Some(Err(why)) => {
            y = pen.title(y, "Changes");
            y = pen.line(y, &format!("Not read: {why}"), theme.diff_removed) + GAP;
        }
        None => {}
    }
    if y == before {
        y = nothing(pen, y, &step.status);
    }
    y
}

fn attempt(title: &str, attempt: u32, of: u32) -> String {
    match of {
        0 | 1 => title.to_owned(),
        _ => format!("{title}, attempt {attempt} of {of}"),
    }
}

/// A text in lines as wide as the page, and what of it was left out.
fn text(pen: &mut Pen, y: f32, cut: &Cut, kept: &mut Option<(String, f32, Vec<String>)>) -> f32 {
    let lines = wrapped(kept, cut.text.trim_end(), pen.width.min(PROSE), pen.atlas);
    let mut y = pen.lines(y, lines, pen.theme.text);
    if cut.left_out > 0 {
        let said = format!("The rest, {}, is not shown.", size(cut.left_out));
        y = pen.line(y + 4.0, &said, pen.theme.gutter_text);
    }
    y
}

fn size(bytes: usize) -> String {
    match bytes {
        b if b < 1024 => format!("{b} bytes"),
        b => format!("{} KiB", b.div_ceil(1024)),
    }
}

/// Lines in the code face on a card, after a word on those left out. A line
/// too long for the card goes on under it: what a person approves is seen
/// whole. Cut into lines once for each text and width, in `kept`.
pub(super) fn code(
    pen: &mut Pen,
    y: f32,
    text: &str,
    left_out: usize,
    kept: &mut Option<(String, usize, Vec<String>)>,
) -> f32 {
    let mut y = y;
    if left_out > 0 {
        let said = match left_out {
            1 => "The first line is not shown.".to_owned(),
            n => format!("The first {n} lines are not shown."),
        };
        y = pen.line(y, &said, pen.theme.gutter_text) + 4.0;
    }
    let (cell_w, _) = pen.atlas.cell_size();
    let columns = ((pen.width - 20.0).max(0.0) / cell_w) as usize;
    if kept
        .as_ref()
        .is_none_or(|(of, at, _)| of != text || *at != columns)
    {
        *kept = Some((text.to_owned(), columns, wrap_code(text, columns)));
    }
    let lines = kept.as_ref().map_or(&[][..], |(_, _, lines)| lines);
    let count = lines.len().max(1);
    let card = pen.row(y, count as f32 * DIFF_LINE + 12.0);
    if pen.shows(card.y, card.height) {
        layout::push_card(pen.out, card, pen.theme);
    }
    let inner = Viewport {
        x: card.x + 10.0,
        width: (card.width - 20.0).max(0.0),
        ..card
    };
    // Only the lines on the page are looked at closely.
    let top = y + 6.0;
    let first = ((pen.page.y - top) / DIFF_LINE).floor().max(0.0) as usize;
    let shown = (pen.page.height / DIFF_LINE).ceil() as usize + 2;
    for (n, line) in lines.iter().enumerate().skip(first).take(shown) {
        let row = Viewport {
            y: top + n as f32 * DIFF_LINE,
            height: DIFF_LINE,
            ..inner
        };
        if pen.shows(row.y, DIFF_LINE) {
            code_line(pen, row, line, pen.theme.text);
        }
    }
    card.y + card.height
}

/// `text` in lines of at most `columns` cells: broken after a space where the
/// line has one past its indent, else between two characters. What goes on
/// under a line keeps its indent, so an indented list still reads as one.
pub fn wrap_code(text: &str, columns: usize) -> Vec<String> {
    use crate::text::columns::display_width;
    let columns = columns.max(1);
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.replace('\t', "    ");
        let indent = line.len() - line.trim_start_matches(' ').len();
        // An indent of half the card or more leaves no room to go on in.
        let indent = if indent * 2 >= columns { 0 } else { indent };
        let mut rest = line.as_str();
        let mut lead = "";
        loop {
            let room = columns - lead.len();
            let mut width = 0;
            let mut end = rest.len();
            for (at, c) in rest.char_indices() {
                width += display_width(c);
                if width > room {
                    end = at;
                    break;
                }
            }
            if end == rest.len() {
                out.push(format!("{lead}{rest}"));
                break;
            }
            // At least one character, however wide it is.
            let end = end.max(rest.chars().next().map_or(1, char::len_utf8));
            let cut = match rest[..end].rfind(' ') {
                Some(at) if !rest[..at].trim().is_empty() => at + 1,
                _ => end,
            };
            out.push(format!("{lead}{}", rest[..cut].trim_end()));
            rest = rest[cut..].trim_start_matches(' ');
            lead = &line[..indent];
            if rest.is_empty() {
                break;
            }
        }
    }
    out
}

/// How tall a finding is whose problem takes `lines` lines.
pub fn finding_height(lines: usize) -> f32 {
    FINDING_HEAD + LINE * lines.max(1) as f32
}

/// A finding from `y`: its severity and where it is, then its problem in
/// as many lines as it takes, cut once in `kept`. The whole of it is
/// pressed for `action`, and `tip` says what that does. Where it ends.
fn finding(
    pen: &mut Pen,
    y: f32,
    found: &crate::flow::api::Found,
    kept: &mut Option<(String, f32, Vec<String>)>,
    action: Action,
    tip: impl Fn(&crate::flow::api::Found) -> String,
) -> f32 {
    let theme = pen.theme;
    let width = (pen.width - 16.0).clamp(0.0, PROSE);
    let lines = wrapped(kept, found.problem.trim(), width, pen.atlas);
    let height = finding_height(lines.len());
    let row = pen.row(y, height);
    if !pen.shows(y, height) {
        return y + height;
    }
    if layout::hovered(row) {
        layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.row_hover);
    }
    let colour = match found.severity.as_str() {
        "high" => theme.diff_removed,
        "medium" => theme.diff_modified,
        _ => theme.gutter_text,
    };
    let top = Viewport {
        x: row.x + 8.0,
        y: row.y + 3.0,
        width: (row.width - 16.0).max(0.0),
        height: LINE,
    };
    let tag = layout::push_tag(pen.out, pen.atlas, top.x, top, &found.severity, colour);
    let at = Viewport {
        x: top.x + tag + 8.0,
        width: (top.width - tag - 8.0).max(0.0),
        ..top
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, at, &place(found), theme.text);
    super::paragraph(
        lines,
        top.x,
        row.y + FINDING_HEAD - 2.0,
        width,
        pen.page,
        theme.status_text,
        pen.atlas,
        pen.out,
    );
    pen.hit(row, action, Some(&tip(found)));
    y + height
}

/// The button that has what a review found fixed, from `y`; where it ends.
fn fix_button(pen: &mut Pen, y: f32) -> f32 {
    const LABEL: &str = "Draft a fix";
    let width = layout::Button::new(pen.row(y, layout::UI_CONTROL))
        .label(LABEL)
        .content_width(pen.atlas, layout::UI_INSET)
        .max(80.0)
        .ceil();
    let rect = Viewport {
        width: width.min(pen.width),
        ..pen.row(y, layout::UI_CONTROL)
    };
    if pen.shows(y, layout::UI_CONTROL) {
        layout::Button::new(rect)
            .label(LABEL)
            .tone(layout::Tone::Primary)
            .tip("Use these findings in a new Fix flow. You can edit the task before starting.")
            .draw(pen.out, pen.atlas, pen.theme);
        pen.hits.push((rect, Action::FixFindings));
    }
    y + layout::UI_CONTROL
}

/// The line that shows or hides what an agent did, `count` acts; the y
/// under it.
fn acts_toggle(pen: &mut Pen, y: f32, count: usize, open: bool) -> f32 {
    let theme = pen.theme;
    let said = format!(
        "It reported {count} {}. {} {}",
        if count == 1 { "action" } else { "actions" },
        if open { "Hide" } else { "Show" },
        if count == 1 { "it" } else { "them" },
    );
    if !pen.shows(y, ACT) {
        return y + ACT;
    }
    let chevron = match open {
        true => icons::CHEVRON_DOWN,
        false => icons::CHEVRON_RIGHT,
    };
    let chevron_w = layout::icon_width(pen.atlas, chevron);
    let text_w = layout::ui_text_width(pen.atlas, &said);
    let row = Viewport {
        width: (chevron_w + text_w + 6.0 + 16.0).ceil().min(pen.width),
        ..pen.row(y, ACT)
    };
    if layout::hovered(row) {
        layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.row_hover);
    }
    let mark = Viewport {
        x: row.x + 8.0,
        width: chevron_w,
        ..row
    };
    layout::push_icon_centered(pen.out, pen.atlas, mark, chevron, theme.gutter_text);
    let text = Viewport {
        x: mark.x + chevron_w + 6.0,
        width: (row.x + row.width - mark.x - chevron_w - 6.0).max(0.0),
        ..row
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, text, &said, theme.status_text);
    pen.hit(row, Action::Acts, None);
    y + ACT
}

fn act_row(pen: &mut Pen, row: Viewport, act: &crate::flow::acts::Act, tool_w: f32) {
    let theme = pen.theme;
    let end = match act.end {
        None => ("not ended".to_owned(), theme.gutter_text),
        Some(end) if !end.failed => (String::new(), theme.gutter_text),
        Some(crate::flow::acts::End { code: Some(n), .. }) => {
            (format!("exit code {n}"), theme.diff_removed)
        }
        Some(_) => ("failed".to_owned(), theme.diff_removed),
    };
    let end_w = layout::ui_text_width(pen.atlas, &end.0);
    let inner = Viewport {
        x: row.x + 8.0,
        width: (row.width - 16.0).max(0.0),
        ..row
    };
    layout::push_ui_text_right(pen.out, pen.atlas, inner, &end.0, end.1);
    let tool_w = tool_w.min(inner.width * 0.3);
    let tool = Viewport {
        width: tool_w,
        ..inner
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, tool, &act.tool, theme.status_text);
    let about = Viewport {
        x: inner.x + tool_w + 8.0,
        width: (inner.width - tool_w - 8.0 - end_w - 12.0).max(0.0),
        ..inner
    };
    let said = act.about.as_deref().unwrap_or_default();
    layout::push_ui_text_elided(pen.out, pen.atlas, about, said, theme.text);
}

/// What the step changed, or what a gate lets in, file by file. Only the
/// files and lines on the page are drawn: a gate's diff has no end but its
/// own.
fn diff(pen: &mut Pen, y: f32, title: &str, changes: &Changes) -> f32 {
    let theme = pen.theme;
    let mut y = pen.title(y, title);
    let added: usize = changes.files.iter().map(|f| f.added).sum();
    let removed: usize = changes.files.iter().map(|f| f.removed).sum();
    let files = changes.files.len() + changes.more_files;
    let said = format!(
        "{files} {}, +{added} \u{2212}{removed}",
        if files == 1 { "file" } else { "files" }
    );
    y = pen.line(y, &said, theme.gutter_text) + 4.0;
    for file in &changes.files {
        let row = pen.row(y, STEP);
        if pen.shows(y, STEP) {
            let (letter, colour) = match file.kind {
                'A' => ("A", theme.diff_added),
                'D' => ("D", theme.diff_removed),
                _ => ("M", theme.diff_modified),
            };
            let mark = Viewport {
                x: row.x + 4.0,
                width: layout::ROW_MARK,
                ..row
            };
            layout::push_row_mark(pen.out, pen.atlas, mark, Some(letter), colour);
            let counts = format!("+{} \u{2212}{}", file.added, file.removed);
            let counts_w = layout::ui_text_width(pen.atlas, &counts);
            let inner = Viewport {
                x: mark.x + layout::ROW_MARK + 8.0,
                width: (row.width - layout::ROW_MARK - 20.0).max(0.0),
                ..row
            };
            layout::push_ui_text_right(pen.out, pen.atlas, inner, &counts, theme.gutter_text);
            let path = Viewport {
                width: (inner.width - counts_w - 12.0).max(0.0),
                ..inner
            };
            layout::push_ui_text_elided(pen.out, pen.atlas, path, &file.path, theme.text);
        }
        y += STEP;
        let height = file.lines.len() as f32 * DIFF_LINE;
        let block = pen.row(y, height);
        if pen.shows(y, height) {
            // From the first line on the page, as many as it holds.
            let first = ((pen.page.y - y) / DIFF_LINE).floor().max(0.0) as usize;
            let rect = Viewport {
                y: y + first as f32 * DIFF_LINE,
                height: (pen.page.y + pen.page.height - y - first as f32 * DIFF_LINE)
                    .min(height - first as f32 * DIFF_LINE)
                    + DIFF_LINE,
                ..block
            };
            draw_diff_lines(
                &file.lines,
                first,
                "",
                &|_| None,
                None,
                pen.atlas,
                rect,
                theme,
                pen.out,
            );
        }
        y += height + 8.0;
    }
    let mut cut = Vec::new();
    if changes.more_lines > 0 {
        cut.push(format!("{} more lines", changes.more_lines));
    }
    if changes.more_files > 0 {
        cut.push(format!("{} more files", changes.more_files));
    }
    if !cut.is_empty() {
        let said = format!("{} are not shown.", cut.join(" and "));
        y = pen.line(y, &said, theme.gutter_text);
    }
    y
}

/// A commit that waits for the touch of a key: how long it still waits.
pub fn signing(pen: &mut Pen, y: f32, until: i64, now: i64) -> f32 {
    let left = ((until - now).max(0) + 999) / 1000;
    let said = format!(
        "Touch your key to sign the commit \u{b7} {}:{:02} left",
        left / 60,
        left % 60
    );
    let row = pen.row(y, LINE);
    if pen.shows(y, LINE + 6.0) {
        layout::push_ui_text_elided(pen.out, pen.atlas, row, &said, pen.theme.text);
        let bar = Viewport {
            y: y + LINE + 4.0,
            height: 2.0,
            ..row
        };
        layout::push_progress(pen.out, pen.atlas, bar, pen.theme);
    }
    y + LINE + 6.0 + GAP
}

/// What the run waits for you to decide, as the detail shows it: what a
/// yes does, how its checks stand on the files, what was found, and all it
/// lets in. The decision itself is in the page's head.
pub fn gate_body(pen: &mut Pen, y: f32, gate: &Gate, texts: &mut Texts) -> f32 {
    let theme = pen.theme;
    if pen.shows(y, layout::UI_CONTROL) {
        layout::push_heading(
            pen.out,
            pen.atlas,
            pen.x,
            y + 4.0,
            "Your decision",
            theme.text,
            pen.width,
        );
    }
    let mut y = y + layout::UI_CONTROL + 8.0;
    if let Some(says) = &gate.says {
        y = pen.title(y, "What approval allows");
        y = match gate.deed {
            true => code(pen, y, &says.text, 0, &mut texts.deed),
            false => text(pen, y, says, &mut texts.says),
        } + GAP;
    }
    if !gate.checks.is_empty() {
        y = pen.title(y, "Checks on these files");
        for check in &gate.checks {
            if pen.shows(y, STEP) {
                check_row(pen, pen.row(y, STEP), check);
            }
            y += STEP;
        }
        y += GAP;
    }
    if !gate.findings.is_empty() {
        y = pen.title(y, "Open findings");
        texts
            .gate_findings
            .resize_with(gate.findings.len(), Default::default);
        for (n, (key, found)) in gate.findings.iter().enumerate() {
            let kept = &mut texts.gate_findings[n];
            y = finding(pen, y, found, kept, Action::GateFinding(n), |found| {
                format!(
                    "Open {} at line {}, as {key} found it",
                    found.file, found.line
                )
            });
        }
        y += GAP;
    }
    match &gate.changes {
        Some(Ok(changes)) => y = diff(pen, y, "Changes to approve", changes) + GAP,
        Some(Err(why)) => {
            y = pen.title(y, "Changes to approve");
            y = pen.line(y, &format!("Not read: {why}"), theme.diff_removed) + GAP;
        }
        None => {}
    }
    y
}

/// What a gate asks, in a line.
pub fn headline(gate: &Gate) -> String {
    match &gate.asks {
        Asks::Step(key) => format!("Approve {key}?"),
        Asks::Loop { id, passes } => format!("{id} reached its limit of {passes} passes"),
    }
}

/// The decision, in the page's head: what it is about, what keeps a yes
/// out, then the field and the buttons on a card. No button is the
/// default: Return presses none.
pub fn decision(pen: &mut Pen, y: f32, gate: &Gate, controls: &Controls) -> f32 {
    const PAD: f32 = 14.0;
    let theme = pen.theme;
    let at = pen.out.len();
    let (x, width) = (pen.x, pen.width);
    pen.x = x + PAD;
    pen.width = (width - PAD * 2.0).max(0.0);
    let mut inner = y + PAD - 2.0;
    if pen.shows(inner, layout::UI_CONTROL_SM) {
        let row = pen.row(inner, layout::UI_CONTROL_SM);
        layout::push_ui_text_elided(pen.out, pen.atlas, row, &headline(gate), theme.text);
    }
    inner += layout::UI_CONTROL_SM;
    if gate.signs {
        let said = "Your key signs the commit: touch it when it asks. crc waits 2 minutes.";
        inner = pen.line(inner, said, theme.diff_modified);
    }
    if let Some(why) = &gate.refused {
        inner = pen.line(
            inner,
            &format!("It cannot be approved: {why}."),
            theme.diff_removed,
        );
    }
    if let Some(why) = controls.failed {
        inner = pen.line(inner, &format!("Not done: {why}"), theme.diff_removed);
    }
    inner = decide(pen, inner + 8.0, controls);
    pen.x = x;
    pen.width = width;
    let card = pen.row(y, inner + PAD - y);
    if pen.shows(card.y, card.height) {
        let mut under = Vec::new();
        layout::push_rounded_rect(
            &mut under,
            card,
            layout::UI_RADIUS_LG,
            layout::faded(theme.diff_modified, 0.07),
        );
        pen.out.splice(at..at, under);
    }
    card.y + card.height + 20.0
}

/// The field for why, and the buttons, the yes last; a bar under them while
/// the decision is under way.
fn decide(pen: &mut Pen, y: f32, controls: &Controls) -> f32 {
    let theme = pen.theme;
    // The buttons as wide as their words, the yes last.
    let buttons: Vec<(Decision, bool, f32)> = (controls.buttons.iter())
        .map(|(decision, can)| {
            let button =
                layout::Button::new(pen.row(y, layout::UI_CONTROL)).label(decision.label());
            (
                *decision,
                *can,
                button.content_width(pen.atlas, 14.0).max(80.0).ceil(),
            )
        })
        .collect();
    let buttons_w: f32 = buttons.iter().map(|b| b.2).sum::<f32>()
        + layout::UI_GAP * buttons.len().saturating_sub(1) as f32;
    // Beside the field when the field keeps room enough to read.
    let inline = pen.width - buttons_w - layout::UI_GAP * 2.0 >= 280.0;
    let field = Viewport {
        width: if inline {
            pen.width - buttons_w - layout::UI_GAP * 2.0
        } else {
            pen.width
        },
        ..pen.row(y, layout::UI_CONTROL)
    };
    if pen.shows(y, layout::UI_CONTROL) {
        let focused = controls.focus == Some(GateFocus::Reason);
        if focused {
            layout::push_focus_ring(pen.out, field, layout::UI_RADIUS, 1.5, theme);
        }
        layout::push_rounded_rect(pen.out, field, layout::UI_RADIUS, theme.tab_active);
        let text = controls.reason.rope.to_string();
        let placeholder = match controls.buttons.iter().any(|(d, _)| *d == Decision::End) {
            true => "Why it ends here (needed to end it)",
            false => "Why not (needed to reject)",
        };
        layout::push_ui_field(
            pen.out,
            pen.atlas,
            Viewport {
                x: field.x + 10.0,
                width: (field.width - 20.0).max(0.0),
                ..field
            },
            (5.0, field.height - 10.0),
            &layout::UiField {
                text: &text,
                cursor: controls.reason.cursor(),
                selection: controls.reason.selection(),
                placeholder,
                focused,
            },
            theme,
        );
    }
    if pen.shows(field.y, field.height) {
        layout::hotspot(field, layout::Cursor::Text, None);
        pen.hits.push((field, Action::Reason));
    }
    let (mut x, y) = if inline {
        (pen.x + pen.width - buttons_w, y)
    } else {
        (pen.x, y + layout::UI_CONTROL + 8.0)
    };
    for (decision, can, width) in buttons {
        let rect = Viewport {
            x,
            y,
            width,
            height: layout::UI_CONTROL,
        };
        if rect.x + rect.width > pen.x + pen.width + 0.5 {
            break;
        }
        if pen.shows(y, layout::UI_CONTROL) {
            if controls.focus == Some(GateFocus::Button(decision)) {
                layout::push_focus_ring(pen.out, rect, layout::UI_RADIUS, 1.5, theme);
            }
            let button = layout::Button::new(rect)
                .label(decision.label())
                .enabled(can && !controls.deciding);
            match decision {
                d if d.needs_reason() && !can => {
                    button.tip("Say why first").draw(pen.out, pen.atlas, theme)
                }
                _ => button.draw(pen.out, pen.atlas, theme),
            }
            pen.hits.push((rect, Action::Decide(decision)));
        }
        x += width + layout::UI_GAP;
    }
    let mut y = y + layout::UI_CONTROL;
    if controls.deciding && pen.shows(y, 6.0) {
        let bar = Viewport {
            y: y + 4.0,
            height: 2.0,
            ..pen.row(y, 2.0)
        };
        layout::push_progress(pen.out, pen.atlas, bar, theme);
    }
    y += 6.0;
    y
}

fn check_row(pen: &mut Pen, row: Viewport, check: &crate::flow::api::Check) {
    let theme = pen.theme;
    let colour = match check.stands {
        Stands::Here => theme.diff_added,
        Stands::Stale | Stands::Changed => theme.diff_modified,
        Stands::Failed => theme.diff_removed,
        Stands::NotRun => theme.gutter_text,
    };
    let mark = Viewport {
        x: row.x + 8.0,
        width: layout::ROW_MARK,
        ..row
    };
    layout::push_row_mark(pen.out, pen.atlas, mark, None, colour);
    let mut x = mark.x + layout::ROW_MARK + 8.0;
    let end = row.x + row.width - 8.0;
    let name = check.key.to_string();
    let name_w = layout::ui_text_width(pen.atlas, &name).min((end - x).max(0.0));
    let text = Viewport {
        x,
        width: name_w,
        ..row
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, text, &name, theme.text);
    x += name_w + 8.0;
    let tag = Viewport {
        x,
        width: (end - x).max(0.0),
        ..row
    };
    x += layout::push_tag(pen.out, pen.atlas, x, tag, check.stands.word(), colour) + 8.0;
    let mut about = format!("verifies {}", check.verifies);
    if check.clean {
        about += " · clean worktree";
    }
    if check.required {
        about += " \u{b7} required";
    }
    let rest = Viewport {
        x,
        width: (end - x).max(0.0),
        ..row
    };
    if layout::ui_text_width(pen.atlas, &about) <= rest.width {
        layout::push_ui_text_right(pen.out, pen.atlas, rest, &about, theme.gutter_text);
    }
}

/// A step with nothing to show yet, or ever.
fn nothing(pen: &mut Pen, y: f32, status: &Status) -> f32 {
    let (title, hint) = match status {
        Status::Pending => (
            "Queued",
            "Instructions and output will appear when this step starts.",
        ),
        Status::Skipped => ("Skipped", "The condition for this step was not met."),
        Status::Running => ("Running", "Waiting for the first output."),
        Status::Waiting => ("Waiting on you", "Review the decision above to continue."),
        Status::Cancelled => ("Cancelled", "This step stopped before producing output."),
        _ => ("Output unavailable", "Step output is kept for one week."),
    };
    let state = layout::EmptyState::new(title, hint).icon(icons::FLOW);
    let height = state.height(pen.atlas, pen.width);
    let rect = pen.row(y, height);
    if pen.shows(y, height) {
        layout::push_empty_state(pen.out, pen.atlas, rect, state, pen.theme);
    }
    y + height + GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_code_line_goes_on_under_itself_at_its_indent() {
        let text = "Commit 2 file(s) on the new branch flow/a/w\n  M planner.py\nWith:\n  Plan the watering by the rain";
        assert_eq!(
            wrap_code(text, 20),
            [
                "Commit 2 file(s) on",
                "the new branch",
                "flow/a/w",
                "  M planner.py",
                "With:",
                "  Plan the watering",
                "  by the rain",
            ]
        );
        // No space to break at: between characters, the indent kept.
        assert_eq!(
            wrap_code("  abcdefghijkl", 6),
            ["  abcd", "  efgh", "  ijkl"]
        );
        // Wide characters count twice, and one always fits.
        assert_eq!(wrap_code("果樹園の地図", 5), ["果樹", "園の", "地図"]);
        assert_eq!(wrap_code("果", 1), ["果"]);
        assert_eq!(wrap_code("a\n\nb", 4), ["a", "", "b"]);
        let joined: String = wrap_code(&"x".repeat(100), 7).concat();
        assert_eq!(joined, "x".repeat(100));
    }

    fn found(line: u64, problem: &str) -> crate::flow::api::Found {
        crate::flow::api::Found {
            severity: "high".into(),
            file: "planner.py".into(),
            line,
            problem: problem.into(),
        }
    }

    #[test]
    fn a_verdict_reads_as_a_person_says_it() {
        assert_eq!(verdict("approve", 0), ("Looks good".into(), Mood::Good));
        assert_eq!(
            verdict("change", 4),
            ("4 problems found".into(), Mood::Problems)
        );
        assert_eq!(
            verdict("change", 1),
            ("1 problem found".into(), Mood::Problems)
        );
        assert_eq!(
            verdict("change", 0),
            ("Found problems".into(), Mood::Problems)
        );
        assert_eq!(verdict("reject", 2), ("Rejected".into(), Mood::Bad));
        assert_eq!(verdict("maybe", 2), ("maybe".into(), Mood::Other));
    }

    #[test]
    fn a_finding_is_as_tall_as_its_problem() {
        // One line keeps the old row's height; each more adds a line.
        assert_eq!(finding_height(1), 44.0);
        assert_eq!(finding_height(0), 44.0);
        assert_eq!(finding_height(3), 84.0);
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut kept = None;
        let long = "Beds of someone who is away are still planned, ".repeat(12);
        let lines = wrapped(&mut kept, long.trim(), 300.0, &mut atlas).len();
        assert!(lines > 3, "a long problem takes lines: {lines}");
        assert!(finding_height(lines) > finding_height(1));
        let short = wrapped(&mut kept, "Not tested.", 300.0, &mut atlas).len();
        assert_eq!(finding_height(short), 44.0);
    }

    #[test]
    fn a_fix_is_asked_for_each_finding() {
        let task = fix_task(&[
            found(3, "Beds of someone\nwho is away are still planned."),
            found(0, "No test."),
        ]);
        assert_eq!(
            task,
            "Fix 2 problems found in review\n\
             - planner.py:3: Beds of someone who is away are still planned.\n\
             - planner.py: No test."
        );
        // Its first line is what its commit says, the findings under it.
        let message = crate::flow::deed::commit_message(&task);
        let (subject, body) = message.split_once("\n\n").unwrap();
        assert_eq!(subject, "Fix 2 problems found in review");
        assert!(body.starts_with("- planner.py:3: "), "{body}");
        assert_eq!(
            fix_task(&[found(0, "No test.")]),
            "Fix 1 problem found in review\n- planner.py: No test."
        );
    }

    #[test]
    fn durations_read_as_a_person_says_them() {
        let said: Vec<String> = [0, 59, 60, 184, 3600, 3720].map(duration).into();
        assert_eq!(
            said,
            ["0 s", "59 s", "1 min", "3 min 4 s", "1 h", "1 h 2 min"]
        );
        let mut step = StepLine {
            key: crate::flow::state::Key::new("a", 0),
            round: None,
            status: Status::Interrupted,
            who: String::new(),
            attempts: 1,
            began: Some(1000),
            ended: None,
        };
        assert_eq!(took(&step, 99_000), "");
        step.status = Status::Running;
        assert_eq!(took(&step, 10_000), "9 s");
        step.ended = Some(5000);
        assert_eq!(took(&step, 99_000), "4 s");
    }
}
