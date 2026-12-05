//! The head of a run's page, across its whole width: the task, how the run
//! stands, its facts, what can be done about it, and, while it waits on
//! you, the decision.
//!
//! How it stands is only ever what the engine says: the run's standing,
//! the gate it waits at and how the checks of that gate stand on the files.
//! An ended run is not called verified, as nothing says so of it.

use super::page::{self, Controls, Pen, duration};
use super::{Action, LINE, wrapped};
use crate::flow::api::{Asks, Gate, Page, Row, Standing, Stands};
use crate::project::icons;
use crate::render::layout::{self, Theme, Viewport};

/// A badge's height: how the run stands, beside its title.
const BADGE: f32 = layout::UI_CONTROL_SM;
/// Between two facts in a row, and between the rows.
const FACT_GAP: f32 = 32.0;
const FACT: f32 = LINE * 2.0 + 2.0;
/// The widest a fact's value is drawn before it is cut.
const FACT_WIDE: f32 = 360.0;

/// How a run stands, in words and its colour. `gate` is what it waits for
/// on its page, once that is read.
pub fn standing(
    standing: Standing,
    gate: Option<&Gate>,
    theme: &Theme,
) -> (&'static str, [f32; 4]) {
    match standing {
        Standing::Waiting => match gate.map(|g| &g.asks) {
            Some(Asks::Step(_)) => ("Waiting for approval", theme.diff_modified),
            Some(Asks::Loop { .. }) => ("Waiting for a decision", theme.diff_modified),
            None => ("Waiting on you", theme.diff_modified),
        },
        Standing::Paused => ("Paused", theme.diff_modified),
        Standing::CutOff => ("Interrupted", theme.diff_modified),
        Standing::Running => ("Running", theme.accent),
        Standing::Succeeded => ("Succeeded", theme.diff_added),
        Standing::Failed => ("Failed", theme.diff_removed),
        Standing::Cancelled => ("Cancelled", theme.status_text),
    }
}

/// How the files a gate lets in were verified, as its checks stand on
/// them: verified only when every check passed on exactly these files.
pub fn verification(gate: &Gate, theme: &Theme) -> (&'static str, [f32; 4], String) {
    let names = |stands: &[Stands]| {
        let named: Vec<String> = (gate.checks.iter())
            .filter(|c| stands.contains(&c.stands))
            .map(|c| c.key.to_string())
            .collect();
        named.join(", ")
    };
    let not = [Stands::Failed, Stands::NotRun, Stands::Changed];
    if gate.checks.is_empty() {
        let tip = "No step of the flow verifies these files".to_owned();
        ("Unverified", theme.status_text, tip)
    } else if gate.checks.iter().any(|c| not.contains(&c.stands)) {
        let tip = format!("Not passed on these files: {}", names(&not));
        ("Unverified", theme.diff_removed, tip)
    } else if gate.checks.iter().any(|c| c.stands == Stands::Stale) {
        let tip = format!("Passed on files changed since: {}", names(&[Stands::Stale]));
        ("Stale verification", theme.diff_modified, tip)
    } else {
        let tip = format!("Passed on exactly these files: {}", names(&[Stands::Here]));
        ("Verified", theme.diff_added, tip)
    }
}

/// A badge: a tinted pill with a dot and the word. Its width.
fn badge(pen: &mut Pen, x: f32, y: f32, label: &str, colour: [f32; 4], tip: Option<&str>) -> f32 {
    let text = layout::ui_text_width(pen.atlas, label);
    let width = (text + 30.0).round().min((pen.x + pen.width - x).max(0.0));
    if width < 30.0 {
        return 0.0;
    }
    let pill = Viewport {
        x,
        y,
        width,
        height: BADGE,
    };
    if pen.shows(y, BADGE) {
        layout::push_rounded_rect(
            pen.out,
            pill,
            layout::UI_RADIUS,
            layout::faded(colour, 0.16),
        );
        let dot = Viewport {
            x: x + 10.0,
            y: y + (BADGE - 6.0) * 0.5,
            width: 6.0,
            height: 6.0,
        };
        layout::push_rounded_rect(pen.out, dot, 3.0, colour);
        let words = Viewport {
            x: x + 22.0,
            width: (width - 30.0).max(0.0),
            ..pill
        };
        layout::push_ui_text_elided(pen.out, pen.atlas, words, label, colour);
        if let Some(tip) = tip {
            layout::hotspot(pill, layout::Cursor::Arrow, Some(tip));
        }
    }
    width
}

/// The roles and the accounts they were given, as the steps name them.
fn accounts(page: &Page) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for step in &page.steps {
        if step.who.contains('\u{b7}') && !seen.contains(&step.who.as_str()) {
            seen.push(&step.who);
        }
    }
    seen.join(", ")
}

/// How long it has taken: until now while it runs or waits, else until
/// the last a step was heard of.
fn total(run: &Row, page: Option<&Page>, now: i64) -> Option<String> {
    match run.standing {
        Standing::Running | Standing::Waiting => Some(format!(
            "{} so far",
            duration((now - run.began).max(0) / 1000)
        )),
        _ => {
            let steps = page?.steps.iter();
            let end = steps.filter_map(|s| s.ended.or(s.began)).max()?;
            Some(duration((end - run.began).max(0) / 1000))
        }
    }
}

/// What the header is drawn from.
pub struct Head<'a> {
    pub run: &'a Row,
    pub page: Option<&'a Page>,
    pub controls: &'a Controls<'a>,
    /// When, in milliseconds since 1970.
    pub now: i64,
    pub began: String,
}

/// Draws the header from `y`; where it ends.
pub fn draw(
    pen: &mut Pen,
    y: f32,
    head: &Head,
    why_kept: &mut Option<(String, f32, Vec<String>)>,
) -> f32 {
    let theme = pen.theme;
    let run = head.run;
    let gate = head.page.and_then(|p| p.gate.as_ref());
    let next = head.page.map_or(&[][..], |p| &p.next[..]);

    // The actions, at the right of the title when there is room for both.
    let widths: Vec<f32> = (next.iter())
        .map(|n| {
            let button = layout::Button::new(pen.row(0.0, layout::UI_CONTROL))
                .label(&n.say)
                .icon(icons::COPY);
            button.content_width(pen.atlas, 12.0).ceil()
        })
        .collect();
    let actions_w: f32 =
        widths.iter().sum::<f32>() + layout::UI_GAP * widths.len().saturating_sub(1) as f32;
    let title: String = run.title.chars().take(160).collect();
    // Measured as drawn: the title is larger and bold.
    let mut drawn = Vec::new();
    let title_w = layout::push_page_title(
        &mut drawn,
        pen.atlas,
        pen.x,
        y,
        &title,
        theme.text,
        f32::MAX,
    );
    let beside = actions_w > 0.0 && title_w.min(320.0) + 32.0 + actions_w <= pen.width;
    let room = if beside {
        pen.width - actions_w - 32.0
    } else {
        pen.width
    };
    if pen.shows(y, layout::UI_CONTROL) {
        if title_w <= room {
            pen.out.extend(drawn);
        } else {
            // In the UI face's measure, as much as the room holds.
            let ui_w = layout::ui_text_width(pen.atlas, &title).max(1.0);
            let fit = layout::elide_end(pen.atlas, &title, room * ui_w / title_w.max(1.0));
            layout::push_page_title(pen.out, pen.atlas, pen.x, y, &fit, theme.text, room);
            layout::hotspot(
                pen.row(y, layout::UI_CONTROL),
                layout::Cursor::Arrow,
                Some(&title),
            );
        }
    }
    if beside {
        actions(pen, pen.x + pen.width - actions_w, y, next, &widths);
    }
    let mut y = y + layout::UI_CONTROL + 10.0;

    // How it stands, and why.
    let (word, colour) = standing(run.standing, gate, theme);
    let mut x = pen.x;
    x += badge(pen, x, y, word, colour, None);
    if let Some(gate) = gate {
        let (word, colour, tip) = verification(gate, theme);
        x += layout::UI_GAP + badge(pen, x + layout::UI_GAP, y, word, colour, Some(&tip));
    }
    let why = match run.standing {
        Standing::Waiting if gate.is_some() => "",
        Standing::Waiting => "It goes on once you have decided.",
        Standing::Paused => "It was cut off in a step, and goes on once you have decided.",
        Standing::CutOff => "Whatever ran it is gone, and it was not done.",
        Standing::Running => "",
        _ if !run.why.is_empty() => run.why.as_str(),
        _ => head.page.map_or("", |p| p.why.as_str()),
    };
    let inline = x + 14.0;
    let why_w = layout::ui_text_width(pen.atlas, why);
    if why.is_empty() || inline + why_w <= pen.x + pen.width {
        if !why.is_empty() && pen.shows(y, BADGE) {
            let row = Viewport {
                x: inline,
                y,
                width: pen.x + pen.width - inline,
                height: BADGE,
            };
            layout::push_ui_text_elided(pen.out, pen.atlas, row, why, theme.text);
        }
        y += BADGE + 16.0;
    } else {
        y += BADGE + 8.0;
        let lines = wrapped(why_kept, why, pen.width.min(page::PROSE), pen.atlas);
        y = pen.lines(y, lines, theme.text) + 12.0;
    }

    // The facts, in as many rows as they take.
    let mut facts = vec![
        ("Repository", run.place.clone()),
        ("Flow", run.flow.clone()),
    ];
    if let Some(page) = head.page {
        let accounts = accounts(page);
        if !accounts.is_empty() {
            facts.push(("Accounts", accounts));
        }
    }
    facts.push(("Began", head.began.clone()));
    if let Some(total) = total(run, head.page, head.now) {
        facts.push(("Total time", total));
    }
    let mut x = pen.x;
    for (label, value) in &facts {
        let w = layout::ui_text_width(pen.atlas, label)
            .max(layout::ui_text_width(pen.atlas, value))
            .min(FACT_WIDE)
            .min(pen.width)
            .ceil();
        if x > pen.x && x + w > pen.x + pen.width {
            x = pen.x;
            y += FACT + 8.0;
        }
        if pen.shows(y, FACT) {
            let at = |dy: f32| Viewport {
                x,
                y: y + dy,
                width: w + 1.0,
                height: LINE,
            };
            layout::push_ui_text_elided(pen.out, pen.atlas, at(0.0), label, theme.status_text);
            layout::push_ui_text_elided(pen.out, pen.atlas, at(LINE + 2.0), value, theme.text);
            if *label == "Repository" {
                let tip = run.repo.display().to_string();
                let both = Viewport {
                    height: LINE * 2.0 + 2.0,
                    ..at(0.0)
                };
                layout::hotspot(both, layout::Cursor::Arrow, Some(&tip));
            }
        }
        x += w + FACT_GAP;
    }
    y += FACT + 16.0;

    if !beside && !next.is_empty() {
        // One row each where they do not fit side by side.
        let mut x = pen.x;
        let mut at = Vec::new();
        for (n, w) in widths.iter().enumerate() {
            if x > pen.x && x + w > pen.x + pen.width {
                x = pen.x;
                y += layout::UI_CONTROL + layout::UI_GAP;
            }
            at.push((n, x, y));
            x += w + layout::UI_GAP;
        }
        for (n, x, y) in at {
            let w = widths[n].min(pen.width);
            action(pen, x, y, w, n, &next[n]);
        }
        y += layout::UI_CONTROL + 16.0;
    }
    if let Some(until) = head.page.and_then(|p| p.signing) {
        y = page::signing(pen, y, until, head.now);
    }
    if let Some(gate) = gate {
        y = page::decision(pen, y, gate, head.controls);
    }
    y
}

/// The commands of what can be done now, as buttons from `x`; a press
/// copies one.
fn actions(pen: &mut Pen, x: f32, y: f32, next: &[crate::flow::api::Next], widths: &[f32]) {
    let mut x = x;
    for (n, (item, w)) in next.iter().zip(widths).enumerate() {
        action(pen, x, y, *w, n, item);
        x += w + layout::UI_GAP;
    }
}

fn action(pen: &mut Pen, x: f32, y: f32, width: f32, n: usize, item: &crate::flow::api::Next) {
    let rect = Viewport {
        x,
        y,
        width,
        height: layout::UI_CONTROL,
    };
    if !pen.shows(y, layout::UI_CONTROL) {
        return;
    }
    let tip = format!("Copy {}", item.command);
    layout::Button::new(rect)
        .label(&item.say)
        .icon(icons::COPY)
        .tip(&tip)
        .draw(pen.out, pen.atlas, pen.theme);
    pen.hits.push((rect, Action::Copy(n)));
}
