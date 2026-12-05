//! How to start a flow, in four steps: on the page while there are no
//! runs, and under the runs while none is chosen. Its buttons copy the
//! guide's example flow and run command, and open the guide.

use super::Action;
use super::page::Pen;
use crate::project::icons;
use crate::render::layout::{self, Tone, Viewport};

/// A step's row: its title, and a line under it.
const ROW: f32 = 52.0;

/// A button of a step: its label, and what a press does.
type Press = (&'static str, Action);

/// Each step: its title, a line on it, and the button it has.
const STEPS: [(&str, &str, Option<Press>); 4] = [
    (
        "Name your accounts",
        "Profiles in ~/.config/crc/profiles.toml, checked with crc --flow probe.",
        None,
    ),
    (
        "Write a flow file",
        "Save the example as ~/.config/crc/flows/small-change.toml and change it to fit.",
        Some(("Copy Example Flow", Action::CopyExample)),
    ),
    (
        "Run it in a terminal",
        "Give it a task, an account for each role and the repository.",
        Some(("Copy Run Command", Action::CopyRunCommand)),
    ),
    (
        "Follow it here",
        "Runs show in this list. What waits for you is approved or rejected on its page.",
        None,
    ),
];

/// Draws it from `y`, as the page's own title when `alone`, else as a
/// section under the runs. Where it ends.
pub fn draw(pen: &mut Pen, y: f32, alone: bool) -> f32 {
    let theme = pen.theme;
    // The title, and the guide's button at the end of its row.
    let guide = layout::Button::new(Viewport {
        x: 0.0,
        y,
        width: 0.0,
        height: layout::UI_CONTROL,
    })
    .label("Read the Guide")
    .tone(if alone {
        Tone::Primary
    } else {
        Tone::Secondary
    })
    .tip("Open the guide to flows in the browser");
    let guide_w = guide.content_width(pen.atlas, layout::UI_INSET).round();
    let room = (pen.width - guide_w - layout::UI_GAP * 2.0).max(0.0);
    if pen.shows(y, layout::UI_CONTROL) {
        let title = "Start a flow";
        if alone {
            layout::push_page_title(pen.out, pen.atlas, pen.x, y, title, theme.text, room);
        } else {
            let (_, ch) = pen.atlas.cell_size();
            let top = y + ((layout::UI_CONTROL - ch) * 0.5).floor();
            layout::push_heading(pen.out, pen.atlas, pen.x, top, title, theme.text, room);
        }
        let rect = Viewport {
            // Its end in line with the steps' buttons.
            x: pen.x + pen.width - 8.0 - guide_w,
            width: guide_w.min(pen.width),
            ..guide.rect
        };
        layout::Button { rect, ..guide }.draw(pen.out, pen.atlas, theme);
        pen.hits.push((rect, Action::OpenGuide));
    }
    let mut y = y + layout::UI_CONTROL + 2.0;
    y = pen.line(
        y,
        "A flow is a file of steps: agents, checks and commits that wait for your approval.",
        theme.status_text,
    ) + 12.0;
    hairline(pen, y, theme.hairline);
    for (n, (title, hint, button)) in STEPS.iter().enumerate() {
        if pen.shows(y, ROW) {
            step(pen, y, n + 1, title, hint, button.as_ref());
        }
        y += ROW;
        if n + 1 < STEPS.len() {
            hairline(pen, y - 1.0, layout::faded(theme.hairline, 0.6));
        }
    }
    y
}

fn step(pen: &mut Pen, y: f32, n: usize, title: &str, hint: &str, button: Option<&(&str, Action)>) {
    let theme = pen.theme;
    let row = pen.row(y, ROW);
    // The button keeps its room; the words give way to it.
    let mut right = row.x + row.width - 8.0;
    if let Some((label, action)) = button {
        let b = layout::Button::new(Viewport {
            x: 0.0,
            y: y + ((ROW - layout::UI_CONTROL_SM) * 0.5).round(),
            width: 0.0,
            height: layout::UI_CONTROL_SM,
        })
        .label(label)
        .icon(icons::COPY);
        let w = b
            .content_width(pen.atlas, layout::UI_INSET)
            .round()
            .min(row.width * 0.5);
        let rect = Viewport {
            x: right - w,
            width: w,
            ..b.rect
        };
        layout::Button { rect, ..b }.draw(pen.out, pen.atlas, theme);
        pen.hits.push((rect, action.clone()));
        right = rect.x - layout::UI_INSET;
    }
    let mark = Viewport {
        x: row.x + 8.0,
        y: y + 8.0,
        width: 24.0,
        height: super::LINE,
    };
    layout::push_count(pen.out, pen.atlas, mark.x, mark, n, theme);
    let x = mark.x + mark.width + 8.0;
    let words = |top: f32| Viewport {
        x,
        y: y + top,
        width: (right - x).max(0.0),
        height: super::LINE,
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, words(8.0), title, theme.text);
    layout::push_ui_text_elided(pen.out, pen.atlas, words(26.0), hint, theme.status_text);
}

fn hairline(pen: &mut Pen, y: f32, colour: [f32; 4]) {
    if pen.shows(y, 1.0) {
        layout::push_rect(
            pen.out,
            pen.atlas,
            [pen.x + 8.0, y],
            [(pen.width - 16.0).max(0.0), 1.0],
            colour,
        );
    }
}
