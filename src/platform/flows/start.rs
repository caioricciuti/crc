//! Built-in flows as outcomes. Examples are drafts, never commands to execute.
use super::{Action, page::Pen};
use crate::flow::builtin::Builtin;
use crate::project::icons;
use crate::render::layout::{self, Tone, Viewport};

pub fn example(kind: Builtin) -> &'static str {
    match kind {
        Builtin::Change => {
            "Add a Quick Start section to the README with the commands to install, run and test this project. Check them against the source."
        }
        Builtin::Fix => {
            "Reproduce the first failing test, fix its root cause and add a regression test. If the suite passes, leave the code unchanged."
        }
        Builtin::Review => {
            "Review the most recent changes for regressions and missing tests. Rank findings by impact and cite the file and line for each one."
        }
    }
}

pub fn plan(kind: Builtin, check: bool) -> &'static str {
    match (kind, check) {
        (Builtin::Review, _) => "Read files  →  Report findings  ·  No edits",
        (Builtin::Change, true) => "Build  →  Run tests  →  Review  →  Your approval",
        (Builtin::Change, false) => "Build  →  Review  →  Your approval",
        (Builtin::Fix, true) => "Fix  →  Run tests  →  Review  →  Your approval",
        (Builtin::Fix, false) => "Fix  →  Review  →  Your approval",
    }
}

/// Keep the guide available even when a short window clips the bottom of the form.
pub fn heading(pen: &mut Pen, y: f32) -> f32 {
    let theme = pen.theme;
    let header = pen.row(y, layout::UI_CONTROL);
    if pen.shows(y, header.height) {
        let w = 76.0_f32.min(header.width * 0.4);
        layout::push_page_title(
            pen.out,
            pen.atlas,
            pen.x,
            y,
            "New flow",
            theme.text,
            (pen.width - w - 6.0).max(0.0),
        );
        let guide = Viewport {
            x: header.x + header.width - w,
            width: w,
            ..header
        };
        layout::Button::new(guide)
            .label("Guide")
            .tone(Tone::Ghost)
            .tip("Open the Flows guide in your browser")
            .draw(pen.out, pen.atlas, theme);
        pen.hits.push((guide, Action::OpenGuide));
    }
    let intro = "Give an agent a task. Review its work here and decide what gets committed.";
    let lines = layout::wrap_words(pen.atlas, intro, pen.width);
    pen.lines(y + header.height + 2.0, &lines, theme.status_text) + 16.0
}

pub fn kinds(pen: &mut Pen, y: f32, selected: Builtin) -> f32 {
    let theme = pen.theme;
    let wide = pen.width >= 600.0;
    let gap = if wide { 10.0 } else { 6.0 };
    let width = if wide {
        ((pen.width - 2.0 * gap) / 3.0).floor()
    } else {
        pen.width
    };
    let height = if wide { 76.0 } else { 54.0 };
    for (i, kind) in Builtin::ALL.into_iter().enumerate() {
        let (icon, title, caption, ink) = match kind {
            Builtin::Change => (
                icons::EDIT,
                "Make a change",
                "Get a patch to review",
                theme.syn_function,
            ),
            Builtin::Fix => (
                icons::WARNING,
                "Fix a bug",
                "Reproduce and repair",
                theme.diff_modified,
            ),
            Builtin::Review => (
                icons::SEARCH,
                "Review only",
                "Find issues without edits",
                theme.diff_added,
            ),
        };
        let row = Viewport {
            x: pen.x + if wide { i as f32 * (width + gap) } else { 0.0 },
            y: y + if wide { 0.0 } else { i as f32 * (height + gap) },
            width,
            height,
        };
        if !pen.shows(row.y, height) {
            continue;
        }
        let active = kind == selected;
        let edge = if active {
            theme.accent
        } else if layout::hovered(row) {
            theme.palette_border
        } else {
            theme.divider
        };
        let fill = if layout::pressed(row) {
            theme.control_pressed
        } else if active {
            layout::mixed(theme.sidebar_background, theme.accent, 0.12)
        } else if layout::hovered(row) {
            theme.tab_hover
        } else {
            theme.sidebar_background
        };
        layout::push_surface(pen.out, row, layout::UI_RADIUS_LG, edge, fill);
        let icon_rect = Viewport {
            x: row.x + 10.0,
            y: row.y + if wide { 12.0 } else { 4.0 },
            width: 22.0,
            height: 22.0,
        };
        layout::push_icon_centered(pen.out, pen.atlas, icon_rect, icon, ink);
        if active {
            layout::push_icon_centered(
                pen.out,
                pen.atlas,
                Viewport {
                    x: row.x + width - 32.0,
                    ..icon_rect
                },
                icons::CHECK,
                theme.accent,
            );
        }
        let name = Viewport {
            x: row.x + 38.0,
            width: (width - 70.0).max(0.0),
            ..icon_rect
        };
        layout::push_strong(pen.out, pen.atlas, name, title, theme.text);
        let detail = Viewport {
            x: row.x + if wide { 14.0 } else { 38.0 },
            y: row.y + if wide { 38.0 } else { 25.0 },
            width: (width - if wide { 24.0 } else { 44.0 }).max(0.0),
            height: 22.0,
        };
        layout::push_ui_text_elided(pen.out, pen.atlas, detail, caption, theme.status_text);
        pen.hit(row, Action::Kind(kind), Some(caption));
    }
    y + if wide {
        height
    } else {
        height * 3.0 + gap * 2.0
    }
}

pub fn task_label(pen: &mut Pen, y: f32, kind: Builtin, empty: bool) -> f32 {
    let label = match kind {
        Builtin::Change => "What should change?",
        Builtin::Fix => "What went wrong?",
        Builtin::Review => "What should the agent review?",
    };
    let row = pen.row(y, layout::UI_CONTROL);
    if pen.shows(y, row.height) {
        let room = if empty {
            124.0_f32.min(row.width * 0.5)
        } else {
            0.0
        };
        layout::push_strong(
            pen.out,
            pen.atlas,
            Viewport {
                width: (row.width - room).max(0.0),
                ..row
            },
            label,
            pen.theme.text,
        );
        if empty {
            let rect = Viewport {
                x: row.x + row.width - room,
                width: room,
                ..row
            };
            layout::Button::new(rect)
                .label("Use example")
                .icon(icons::LIGHTBULB)
                .tone(Tone::Ghost)
                .tip(example(kind))
                .draw(pen.out, pen.atlas, pen.theme);
            pen.hits.push((rect, Action::Example));
        }
    }
    y + row.height + 6.0
}
