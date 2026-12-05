//! The runs across the whole page while none is chosen: a table of each
//! run's task, how it stands, its repository, flow and age, grouped as the
//! list beside it is. A press opens one.

use super::page::Pen;
use super::{Action, GROUPS, HOW, LINE};
use crate::flow::api::Row;
use crate::render::layout::{self, Viewport};

/// A run's row, and a group's heading.
const ROW: f32 = 36.0;
const HEADING: f32 = 36.0;
/// The columns that give way first on a narrower page.
const STATE: f32 = 190.0;
const PLACE: f32 = 200.0;
const FLOW: f32 = 180.0;
const AGE: f32 = 70.0;

/// The columns, by where each starts and how wide it is.
struct Columns {
    task: (f32, f32),
    state: (f32, f32),
    place: Option<(f32, f32)>,
    flow: Option<(f32, f32)>,
    age: (f32, f32),
}

fn columns(x: f32, width: f32) -> Columns {
    let gap = 16.0;
    let place = width >= 720.0;
    let flow = width >= 960.0;
    let mut right = x + width - 8.0;
    let age = (right - AGE, AGE);
    right = age.0 - gap;
    let flow = flow.then(|| {
        right -= FLOW;
        let at = (right, FLOW);
        right -= gap;
        at
    });
    let place = place.then(|| {
        right -= PLACE;
        let at = (right, PLACE);
        right -= gap;
        at
    });
    let task_x = x + 8.0;
    let task = (task_x, (right - STATE - gap - task_x).max(0.0));
    let state = (task.0 + task.1 + gap, STATE);
    Columns {
        task,
        state,
        place,
        flow,
        age,
    }
}

/// Draws the table from `y`; where it ends.
pub fn draw(pen: &mut Pen, y: f32, rows: &[Row], now: u64) -> f32 {
    let theme = pen.theme;
    if pen.shows(y, layout::UI_CONTROL) {
        layout::push_page_title(pen.out, pen.atlas, pen.x, y, "Runs", theme.text, pen.width);
    }
    let mut y = y + layout::UI_CONTROL + 2.0;
    y = pen.line(
        y,
        &format!("Choose one to see its steps. {HOW}"),
        theme.status_text,
    ) + 16.0;
    let cols = columns(pen.x, pen.width);
    // The columns' names, over a hairline.
    if pen.shows(y, LINE) {
        let mut name = |(x, w): (f32, f32), text: &str, right: bool| {
            let at = Viewport {
                x,
                y,
                width: w,
                height: LINE,
            };
            if right {
                layout::push_ui_text_right(pen.out, pen.atlas, at, text, theme.status_text);
            } else {
                layout::push_ui_text_elided(pen.out, pen.atlas, at, text, theme.status_text);
            }
        };
        name(cols.task, "Task", false);
        name(cols.state, "State", false);
        if let Some(at) = cols.place {
            name(at, "Repository", false);
        }
        if let Some(at) = cols.flow {
            name(at, "Flow", false);
        }
        name(cols.age, "Began", true);
    }
    y += LINE + 6.0;
    hairline(pen, y);
    for (group, title) in GROUPS {
        let of = |r: &&Row| r.standing.group() == group;
        let count = rows.iter().filter(of).count();
        if count == 0 {
            continue;
        }
        if pen.shows(y, HEADING) {
            let row = Viewport {
                x: pen.x + 8.0,
                y: y + 8.0,
                width: (pen.width - 16.0).max(0.0),
                height: HEADING - 8.0,
            };
            layout::push_counted_heading(
                pen.out,
                pen.atlas,
                row,
                title,
                Some(count),
                theme.status_text,
                theme,
            );
        }
        y += HEADING;
        for (n, run) in rows.iter().enumerate().filter(|(_, r)| of(r)) {
            let row = pen.row(y, ROW);
            if pen.shows(y, ROW) {
                draw_row(pen, row, run, &cols, now);
            }
            let tip = (layout::ui_text_width(pen.atlas, &run.title) > cols.task.1)
                .then_some(run.title.as_str());
            pen.hit(row, Action::Select(n), tip);
            y += ROW;
        }
        y += 8.0;
    }
    y
}

fn hairline(pen: &mut Pen, y: f32) {
    if pen.shows(y, 1.0) {
        layout::push_rect(
            pen.out,
            pen.atlas,
            [pen.x, y],
            [pen.width, 1.0],
            pen.theme.hairline,
        );
    }
}

fn draw_row(pen: &mut Pen, row: Viewport, run: &Row, cols: &Columns, now: u64) {
    let theme = pen.theme;
    if layout::hovered(row) {
        layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.row_hover);
    } else {
        // Between rows, not under the one the pointer is on.
        let line = Viewport {
            y: row.y + row.height - 1.0,
            height: 1.0,
            ..row
        };
        layout::push_rect(
            pen.out,
            pen.atlas,
            [line.x + 8.0, line.y],
            [(line.width - 16.0).max(0.0), 1.0],
            layout::faded(theme.hairline, 0.6),
        );
    }
    let cell = |(x, w): (f32, f32)| Viewport { x, width: w, ..row };
    layout::push_ui_text_elided(pen.out, pen.atlas, cell(cols.task), &run.title, theme.text);
    let (word, colour) = super::header::standing(run.standing, None, theme);
    let state = cell(cols.state);
    layout::push_tag(pen.out, pen.atlas, state.x, state, word, colour);
    if let Some(at) = cols.place {
        layout::push_ui_text_elided(pen.out, pen.atlas, cell(at), &run.place, theme.status_text);
    }
    if let Some(at) = cols.flow {
        layout::push_ui_text_elided(pen.out, pen.atlas, cell(at), &run.flow, theme.status_text);
    }
    let age = super::age(run, now);
    layout::push_ui_text_right(pen.out, pen.atlas, cell(cols.age), &age, theme.gutter_text);
}
