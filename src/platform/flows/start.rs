//! How flows keep you in charge, in one muted line beside the composer's
//! Start, with the guide a press away.

use super::Action;
use super::page::Pen;
use crate::render::font::Atlas;
use crate::render::layout::{self, Tone, Viewport};

const SAID: &str =
    "Flows run in a sandbox and wait for your approval before anything is committed.";
const GUIDE: &str = "Read the Guide";

fn guide(rect: Viewport) -> layout::Button<'static> {
    layout::Button::new(rect)
        .label(GUIDE)
        .tone(Tone::Ghost)
        .tip("Open the guide to flows in the browser")
}

/// The room the line and its button take, whole.
pub fn width(atlas: &mut Atlas) -> f32 {
    let button = guide(Viewport::new(0.0, layout::UI_CONTROL)).content_width(atlas, 8.0);
    (layout::ui_text_width(atlas, SAID) + layout::UI_GAP + button).ceil()
}

/// Draws it at `y` in the first `room` of the pen's width: the words give
/// way to the button.
pub fn draw(pen: &mut Pen, y: f32, room: f32) {
    if !pen.shows(y, layout::UI_CONTROL) {
        return;
    }
    let theme = pen.theme;
    let row = Viewport {
        width: room.max(0.0),
        ..pen.row(y, layout::UI_CONTROL)
    };
    let button = guide(row);
    let button_w = button.content_width(pen.atlas, 8.0).round().min(row.width);
    let words = Viewport {
        width: (row.width - button_w - layout::UI_GAP).max(0.0),
        ..row
    };
    let drawn = layout::push_ui_text_elided(pen.out, pen.atlas, words, SAID, theme.status_text);
    if drawn < layout::ui_text_width(pen.atlas, SAID) {
        layout::hotspot(words, layout::Cursor::Arrow, Some(SAID));
    }
    let rect = Viewport {
        x: row.x + drawn + if drawn > 0.0 { layout::UI_GAP } else { 0.0 },
        width: button_w,
        ..row
    };
    layout::Button { rect, ..button }.draw(pen.out, pen.atlas, theme);
    pen.hits.push((rect, Action::OpenGuide));
}
