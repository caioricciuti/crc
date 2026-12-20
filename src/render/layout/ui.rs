//! The shared controls: one button, its states, and the register of what
//! the pointer can land on in the frame being drawn.
//!
//! Every panel used to draw its own buttons: a rounded rectangle, then a
//! label centred by hand, at its own height, radius and inset. Twenty-odd
//! call sites settled on six control heights, seven radii and no hover or
//! pressed state anywhere but the editor tabs. A control drawn through
//! [`Button`] looks like every other one, reacts to the pointer, and leaves
//! a [`Hotspot`] behind, from which the window builds its cursor rectangles
//! and tooltips. What is drawn and what is clickable cannot drift apart,
//! because they are the same rectangle.

use super::*;
use std::cell::{Cell, RefCell};

// ---- sizes ----------------------------------------------------------------
// One scale for the whole window. A control is 28 tall, or 22 where it
// sits inside a row; panels inset their content by 12; things in a row are
// 6 apart.

/// A button, field or menu box.
pub const UI_CONTROL: f32 = 28.0;
/// A control inside a list row or a dense strip.
pub const UI_CONTROL_SM: f32 = 22.0;
/// The corner of a control.
pub const UI_RADIUS: f32 = 8.0;
/// The corner of a small control or a row highlight.
pub const UI_RADIUS_SM: f32 = 5.0;
/// The corner of a card or a tile: a surface things sit on, not a control.
pub const UI_RADIUS_LG: f32 = 12.0;
/// A page's title, in points: a step above a heading, two above the
/// sidebar's section names, and no display face.
pub const UI_TITLE: f32 = 17.0;
/// A heading inside a page: a group of settings, a section of facts.
pub const UI_HEADING: f32 = 14.0;
/// How far a segment sits inside its track.
pub const UI_SEGMENT_INSET: f32 = 2.0;
/// A panel's content inset from its edges.
pub const UI_INSET: f32 = 12.0;
/// The space between neighbouring controls.
pub const UI_GAP: f32 = 6.0;
/// The space between an icon and its label inside one control.
pub const UI_ICON_GAP: f32 = 6.0;

// ---- the pointer ------------------------------------------------------------

/// What a hotspot does to the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cursor {
    /// Clickable: the pointing hand.
    Pointing,
    /// Text to type into.
    Text,
    /// Nothing to click, but something to say: a tooltip alone.
    Arrow,
}

/// A rectangle of the last frame the pointer can do something with.
#[derive(Clone, Debug, PartialEq)]
pub struct Hotspot {
    pub rect: Viewport,
    pub cursor: Cursor,
    /// Shown after the pointer rests on it. Icon-only buttons always have
    /// one; a button that says what it does in words does not need it.
    pub tip: Option<String>,
}

#[derive(Clone, Copy, Default)]
struct Pointer {
    at: Option<(f32, f32)>,
    /// Where the button went down, while it is down.
    down: Option<(f32, f32)>,
}

thread_local! {
    static POINTER: Cell<Pointer> = Cell::new(Pointer::default());
    static HOTSPOTS: RefCell<Vec<Hotspot>> = const { RefCell::new(Vec::new()) };
}

/// Where the pointer is, in view points; `None` once it leaves the window.
pub fn set_pointer(at: Option<(f32, f32)>) {
    POINTER.with(|p| {
        let mut v = p.get();
        v.at = at.filter(|(x, y)| x.is_finite() && y.is_finite());
        p.set(v);
    });
}

/// Where the mouse button went down, or `None` once it is up again.
pub fn set_pressed(at: Option<(f32, f32)>) {
    POINTER.with(|p| {
        let mut v = p.get();
        v.down = at;
        p.set(v);
    });
}

/// Where the pointer is, while it is in the window: for a control whose
/// parts are finer than its hotspots, such as a timeline's slots.
pub fn pointer() -> Option<(f32, f32)> {
    POINTER.with(|p| p.get().at)
}

/// Whether the pointer is over `rect`.
pub fn hovered(rect: Viewport) -> bool {
    POINTER.with(|p| p.get().at.is_some_and(|(x, y)| rect.contains(x, y)))
}

/// Whether `rect` is being held down: the press started in it and the
/// pointer is still over it.
pub fn pressed(rect: Viewport) -> bool {
    POINTER.with(|p| {
        let v = p.get();
        v.down.is_some_and(|(x, y)| rect.contains(x, y))
            && v.at.is_none_or(|(x, y)| rect.contains(x, y))
    })
}

/// Starts a frame's register of hotspots.
pub fn begin_frame() {
    HOTSPOTS.with(|h| h.borrow_mut().clear());
}

/// Adds a hotspot to the frame being drawn.
pub fn hotspot(rect: Viewport, cursor: Cursor, tip: Option<&str>) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    HOTSPOTS.with(|h| {
        h.borrow_mut().push(Hotspot {
            rect,
            cursor,
            tip: tip.map(str::to_owned),
        })
    });
}

/// How many hotspots the frame has so far: the mark for
/// [`clip_hotspots`].
pub fn hotspots_len() -> usize {
    HOTSPOTS.with(|h| h.borrow().len())
}

/// Cuts the hotspots added since `from` to `rect`, for a surface that
/// scrolls: a row drawn past the pane's edge is clipped away, so it must
/// not keep the pointer either. Those left wholly outside go.
pub fn clip_hotspots(from: usize, rect: Viewport) {
    let (top, bottom) = (rect.y, rect.y + rect.height);
    HOTSPOTS.with(|h| {
        let mut h = h.borrow_mut();
        let from = from.min(h.len());
        let kept: Vec<Hotspot> = h
            .drain(from..)
            .filter_map(|mut spot| {
                let y0 = spot.rect.y.max(top);
                let y1 = (spot.rect.y + spot.rect.height).min(bottom);
                (y1 > y0).then(|| {
                    spot.rect.y = y0;
                    spot.rect.height = y1 - y0;
                    spot
                })
            })
            .collect();
        h.extend(kept);
    });
}

/// The hotspots of the frame just drawn, in drawing order.
pub fn hotspots() -> Vec<Hotspot> {
    HOTSPOTS.with(|h| h.borrow().clone())
}

/// Which of `spots` the point is over: the last drawn wins, as it is on
/// top.
pub fn hotspot_at(spots: &[Hotspot], x: f32, y: f32) -> Option<usize> {
    spots.iter().rposition(|s| s.rect.contains(x, y))
}

// ---- colour -----------------------------------------------------------------

/// `colour` with its alpha multiplied by `alpha`.
pub fn faded([r, g, b, a]: [f32; 4], alpha: f32) -> [f32; 4] {
    [r, g, b, a * alpha]
}

/// `colour` moved `amount` of the way toward `toward`.
pub fn mixed(colour: [f32; 4], toward: [f32; 4], amount: f32) -> [f32; 4] {
    std::array::from_fn(|i| {
        if i == 3 {
            colour[3]
        } else {
            colour[i] + (toward[i] - colour[i]) * amount
        }
    })
}

// ---- the button -------------------------------------------------------------

/// How much a button stands out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    /// The one action a panel exists for: Commit, Install.
    Primary,
    /// A filled control: most buttons.
    Secondary,
    /// No fill until the pointer is over it: icon buttons in a header or a
    /// row, which would otherwise read as a row of boxes.
    Ghost,
    /// Something that throws work away.
    Danger,
}

/// Fill and ink of a button that cannot act, whatever its tone: the
/// control's resting fill (none for a ghost) and the label in the muted
/// colour, so it reads as there but not now. No accent: a washed-out
/// primary read as a faded call to action, and the gutter grey left a
/// disabled Pull nearly invisible.
pub fn disabled_colours(tone: Tone, theme: &Theme) -> ([f32; 4], [f32; 4]) {
    let ink = theme.status_text;
    match tone {
        Tone::Ghost => ([0.0, 0.0, 0.0, 0.0], ink),
        _ => (theme.tab_hover, ink),
    }
}

/// One control. Build it, then [`Button::draw`] it.
#[derive(Clone, Copy, Debug)]
pub struct Button<'a> {
    pub rect: Viewport,
    pub label: &'a str,
    pub icon: Option<char>,
    pub tone: Tone,
    pub enabled: bool,
    /// A toggle that is on, or the menu whose list is open.
    pub on: bool,
    pub tip: Option<&'a str>,
    /// A trailing hint in the label's dimmer colour: a shortcut, a count.
    pub hint: Option<&'a str>,
    /// Lays the content out from the left edge instead of the centre, the
    /// way a menu box or a field reads.
    pub leading: bool,
    /// A chevron at the trailing edge: the button opens a menu.
    pub menu: bool,
    pub radius: f32,
}

impl<'a> Button<'a> {
    pub fn new(rect: Viewport) -> Self {
        Self {
            rect,
            label: "",
            icon: None,
            tone: Tone::Secondary,
            enabled: true,
            on: false,
            tip: None,
            hint: None,
            leading: false,
            menu: false,
            radius: if rect.height <= UI_CONTROL_SM {
                UI_RADIUS_SM
            } else {
                UI_RADIUS
            },
        }
    }
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = label;
        self
    }
    pub fn icon(mut self, icon: char) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = Some(tip);
        self
    }
    pub fn hint(mut self, hint: &'a str) -> Self {
        self.hint = Some(hint);
        self
    }
    pub fn leading(mut self) -> Self {
        self.leading = true;
        self
    }
    pub fn menu(mut self) -> Self {
        self.menu = true;
        self.leading = true;
        self
    }
    pub fn radius(mut self, radius: f32) -> Self {
        self.radius = radius;
        self
    }

    /// The width this button needs for its content, `pad` on each side.
    pub fn content_width(&self, atlas: &mut Atlas, pad: f32) -> f32 {
        let icon = self.icon.map_or(0.0, |g| icon_width(atlas, g));
        let label = if self.label.is_empty() {
            0.0
        } else {
            ui_text_width(atlas, self.label)
        };
        let gap = if icon > 0.0 && label > 0.0 {
            UI_ICON_GAP
        } else {
            0.0
        };
        let hint = self
            .hint
            .map_or(0.0, |h| ui_text_width(atlas, h) + UI_ICON_GAP);
        icon + gap + label + hint + pad * 2.0
    }

    /// Fill and ink for the state the pointer leaves it in.
    fn colours(&self, theme: &Theme) -> ([f32; 4], [f32; 4]) {
        let hover = self.enabled && hovered(self.rect);
        let down = self.enabled && pressed(self.rect);
        let clear = [0.0, 0.0, 0.0, 0.0];
        if !self.enabled {
            return disabled_colours(self.tone, theme);
        }
        if self.on {
            let fill = if down {
                faded(theme.accent, 0.30)
            } else if hover {
                faded(theme.accent, 0.22)
            } else {
                theme.palette_selected
            };
            return (fill, theme.accent);
        }
        match self.tone {
            Tone::Primary => {
                let lift = if theme.is_dark() {
                    [1.0, 1.0, 1.0, 1.0]
                } else {
                    [0.0, 0.0, 0.0, 1.0]
                };
                let fill = if down {
                    mixed(theme.accent, [0.0, 0.0, 0.0, 1.0], 0.18)
                } else if hover {
                    mixed(theme.accent, lift, 0.12)
                } else {
                    theme.accent
                };
                (fill, theme.ink_on_solid())
            }
            Tone::Secondary => {
                let fill = if down {
                    theme.control_pressed
                } else if hover {
                    theme.control_hover
                } else {
                    theme.tab_hover
                };
                (fill, theme.text)
            }
            Tone::Ghost => {
                let fill = if down {
                    theme.control_pressed
                } else if hover {
                    theme.control_hover
                } else {
                    clear
                };
                (fill, if hover { theme.text } else { theme.status_text })
            }
            Tone::Danger => {
                let fill = if down {
                    faded(theme.diff_removed, 0.30)
                } else if hover {
                    faded(theme.diff_removed, 0.20)
                } else {
                    theme.tab_hover
                };
                (fill, theme.diff_removed)
            }
        }
    }

    /// Draws the button and registers it with the frame.
    pub fn draw(self, out: &mut Vec<GlyphInstance>, atlas: &mut Atlas, theme: &Theme) {
        let (fill, ink) = self.colours(theme);
        self.paint(out, atlas, theme, fill, ink);
    }

    fn paint(
        self,
        out: &mut Vec<GlyphInstance>,
        atlas: &mut Atlas,
        theme: &Theme,
        fill: [f32; 4],
        ink: [f32; 4],
    ) {
        let rect = self.rect;
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return;
        }
        if fill[3] > 0.0 {
            let face = if self.enabled && pressed(rect) {
                rect.inset(0.5, 0.5)
            } else {
                rect
            };
            if self.enabled
                && !self.on
                && matches!(self.tone, Tone::Secondary | Tone::Danger)
                && fill[3] == 1.0
            {
                push_surface(out, face, self.radius, mixed(fill, theme.text, 0.16), fill);
            } else {
                push_rounded_rect(out, face, self.radius, fill);
            }
        }
        let pad = if self.leading { 8.0 } else { 0.0 };
        let icon_w = self.icon.map_or(0.0, |glyph| icon_width(atlas, glyph));
        // A menu button too narrow for its icon and the chevron both keeps
        // the icon: the chevron would be drawn over it.
        let chevron = if self.menu {
            let w = icon_width(atlas, icons::CHEVRON_DOWN);
            if rect.width >= pad * 2.0 + icon_w + 2.0 + w {
                w
            } else {
                0.0
            }
        } else {
            0.0
        };
        let inner = Viewport {
            x: rect.x + pad,
            width: (rect.width - pad * 2.0 - if chevron > 0.0 { chevron + 2.0 } else { 0.0 })
                .max(0.0),
            ..rect
        };
        let content = Button {
            menu: false,
            ..self
        }
        .content_width(atlas, 0.0);
        // A centred label too long for the button keeps a gap from both
        // edges and ends in an ellipsis, rather than starting on the edge
        // and being cut by the other.
        let tight = !self.leading && !self.label.is_empty() && content > inner.width;
        let edge = if tight {
            UI_GAP.min(inner.width * 0.5)
        } else {
            0.0
        };
        // Less room than this after its icon, and a label is an ellipsis
        // and little more: the icon stands alone, in the button's middle.
        const LABEL_MIN: f32 = 16.0;
        let lone = icon_w > 0.0
            && !self.label.is_empty()
            && inner.width - edge * 2.0 - icon_w - UI_ICON_GAP
                < LABEL_MIN.min(ui_text_width(atlas, self.label));
        let mut x = if lone {
            rect.x + ((rect.width - icon_w) * 0.5).max(0.0)
        } else if self.leading {
            inner.x
        } else {
            inner.x + ((inner.width - content) * 0.5).max(edge)
        };
        let right = inner.x + inner.width - edge;
        if let Some(glyph) = self.icon {
            let w = icon_width(atlas, glyph);
            push_icon_centered(
                out,
                atlas,
                Viewport {
                    x,
                    width: w,
                    ..rect
                },
                glyph,
                ink,
            );
            x += w + if self.label.is_empty() {
                0.0
            } else {
                UI_ICON_GAP
            };
        }
        if !self.label.is_empty() && !lone {
            let hint_w = self
                .hint
                .map_or(0.0, |h| ui_text_width(atlas, h) + UI_ICON_GAP);
            // The hint keeps its room; the label gives way to it.
            let drawn = push_ui_text_elided(
                out,
                atlas,
                Viewport {
                    x,
                    width: (right - x - hint_w).max(0.0),
                    ..rect
                },
                self.label,
                ink,
            );
            if let Some(hint) = self.hint {
                let w = ui_text_width(atlas, hint);
                let at = if self.leading {
                    right - w
                } else {
                    x + drawn + UI_ICON_GAP
                };
                push_ui_text(
                    out,
                    atlas,
                    Viewport {
                        x: at,
                        width: w + 1.0,
                        ..rect
                    },
                    hint,
                    faded(ink, 0.6),
                );
            }
        }
        if chevron > 0.0 {
            push_icon_centered(
                out,
                atlas,
                Viewport {
                    x: rect.x + rect.width - pad - chevron,
                    width: chevron,
                    ..rect
                },
                icons::CHEVRON_DOWN,
                faded(ink, 0.7),
            );
        }
        hotspot(
            rect,
            if self.enabled {
                Cursor::Pointing
            } else {
                Cursor::Arrow
            },
            self.tip,
        );
    }
}

/// The width an icon-font glyph draws at.
pub fn icon_width(atlas: &mut Atlas, glyph: char) -> f32 {
    let (cell_w, _) = atlas.cell_size();
    atlas
        .slot_for(glyph)
        .map_or(cell_w * 2.0, |slot| cell_w * slot.cells as f32)
}

/// A selected multi-line row gets a short marker in its leading inset
/// so it remains recognisable independently of the colour of the fill.
pub fn push_selection(out: &mut Vec<GlyphInstance>, rect: Viewport, theme: &Theme) {
    push_rounded_rect(out, rect, UI_RADIUS, theme.sidebar_selected);
    let height = (rect.height - 16.0).clamp(0.0, 24.0);
    push_rounded_rect(
        out,
        Viewport {
            x: rect.x + 2.0,
            y: rect.y + (rect.height - height) * 0.5,
            width: 2.5,
            height,
        },
        1.25,
        theme.accent,
    );
}

/// A row the pointer is over gets a faint wash, so a list reads as a list
/// of things to click. Registers the row as clickable.
pub fn push_row_hover(out: &mut Vec<GlyphInstance>, row: Viewport, theme: &Theme) {
    let inset = Viewport {
        x: row.x + 6.0,
        y: row.y + 1.0,
        width: (row.width - 12.0).max(0.0),
        height: (row.height - 2.0).max(0.0),
    };
    if hovered(row) {
        push_rounded_rect(out, inset, UI_RADIUS_SM, theme.row_hover);
    }
    hotspot(row, Cursor::Pointing, None);
}

// ---- a drag -----------------------------------------------------------------
// What a thing dragged shows while it is held: where it would land, and
// what it is, by the pointer.

/// Where something dragged lands if let go here: `rect` washed in the
/// accent with a thin line of it round the edge, over whatever is there,
/// which shows through.
pub fn push_drop_zone(out: &mut Vec<GlyphInstance>, atlas: &Atlas, rect: Viewport, theme: &Theme) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    let Viewport {
        x,
        y,
        width,
        height,
    } = rect;
    let wash = faded(theme.accent, 0.14);
    push_rect(out, atlas, [x, y], [width, height], wash);
    let line = faded(theme.accent, 0.75);
    let upright = (height - 2.0).max(0.0);
    push_rect(out, atlas, [x, y], [width, 1.0], line);
    push_rect(out, atlas, [x, y + height - 1.0], [width, 1.0], line);
    push_rect(out, atlas, [x, y + 1.0], [1.0, upright], line);
    push_rect(out, atlas, [x + width - 1.0, y + 1.0], [1.0, upright], line);
}

/// The widest a [`push_drag_chip`] gets: a longer name ends in an ellipsis.
const DRAG_CHIP_MAX: f32 = 220.0;

/// What is being dragged, by the pointer at `at`: its name on a small
/// floating panel under and to the right of the pointer, kept inside
/// `bounds`. It hangs 12 across and 16 down from the pointer, and what
/// is drawn beside it (see [`push_copy_mark`]) counts on that.
pub fn push_drag_chip(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    at: (f32, f32),
    bounds: Viewport,
    label: &str,
    theme: &Theme,
) {
    const PAD: f32 = 8.0;
    let width = (ui_text_width(atlas, label) + PAD * 2.0)
        .ceil()
        .min(DRAG_CHIP_MAX)
        .min(bounds.width);
    let chip = Viewport {
        x: (at.0 + 12.0)
            .min(bounds.x + bounds.width - width)
            .max(bounds.x),
        y: (at.1 + 16.0)
            .min(bounds.y + bounds.height - UI_CONTROL_SM)
            .max(bounds.y),
        width,
        height: UI_CONTROL_SM,
    };
    push_panel(out, chip, UI_RADIUS_SM, theme);
    push_ui_text_elided(
        out,
        atlas,
        Viewport {
            x: chip.x + PAD,
            width: (chip.width - PAD * 2.0).max(0.0),
            ..chip
        },
        label,
        theme.tab_text,
    );
}

// ---- the segmented control ----------------------------------------------
// A track with the choices side by side and the chosen one lit: Grid or
// Text over a table, Editor or Agents in the toolbar, the steps and the
// filter over a file's history. One shape for every row of related
// choices, so a row of them never reads as a row of unrelated buttons.

/// One choice of a segmented control. Its `rect` is the cell in the
/// track; the segment is drawn [`UI_SEGMENT_INSET`] inside it.
#[derive(Clone, Copy, Debug)]
pub struct Segment<'a> {
    pub rect: Viewport,
    pub label: &'a str,
    pub icon: Option<char>,
    /// The chosen one, lit with the accent.
    pub on: bool,
    pub enabled: bool,
    pub tip: Option<&'a str>,
}

impl<'a> Segment<'a> {
    pub fn new(rect: Viewport, label: &'a str) -> Self {
        Self {
            rect,
            label,
            icon: None,
            on: false,
            enabled: true,
            tip: None,
        }
    }
    pub fn icon(mut self, icon: char) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn tip(mut self, tip: &'a str) -> Self {
        self.tip = Some(tip);
        self
    }
}

/// The track under a row of segments: from the first cell to the last.
pub fn segmented_track(segments: &[Segment<'_>]) -> Option<Viewport> {
    let (first, last) = (segments.first()?.rect, segments.last()?.rect);
    Some(Viewport {
        width: (last.x + last.width - first.x).max(0.0),
        ..first
    })
}

/// A recessed track and a raised selection. Only the selection moves.
pub(super) fn segment_track(
    out: &mut Vec<GlyphInstance>,
    track: Viewport,
    selected: Option<Viewport>,
    theme: &Theme,
) {
    let radius = if track.height <= UI_CONTROL_SM {
        UI_RADIUS_SM + 1.0
    } else {
        track.height * 0.32
    };
    let bed = if theme.is_dark() {
        mixed(theme.tab_active, [0.0; 4], 0.18)
    } else {
        theme.tab_hover
    };
    push_surface(out, track, radius, theme.divider, bed);
    if let Some(selected) = selected {
        let inset = if track.height > UI_CONTROL {
            3.0
        } else {
            UI_SEGMENT_INSET
        };
        let face = motion::slide(track, selected.inset(inset, inset));
        let fill = if theme.is_dark() {
            mixed(theme.tab_hover, theme.accent, 0.14)
        } else {
            theme.palette_background
        };
        push_rounded_rect(
            out,
            Viewport {
                y: face.y + 1.0,
                ..face
            },
            radius - inset,
            faded(theme.shadow, 0.55),
        );
        push_surface(
            out,
            face,
            radius - inset,
            mixed(fill, theme.accent, 0.32),
            fill,
        );
    }
}

pub fn push_segmented(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    segments: &[Segment<'_>],
    theme: &Theme,
) {
    let Some(track) = segmented_track(segments) else {
        return;
    };
    segment_track(
        out,
        track,
        segments.iter().find(|s| s.on).map(|s| s.rect),
        theme,
    );
    for segment in segments {
        let inner = segment.rect.inset(UI_SEGMENT_INSET, UI_SEGMENT_INSET);
        let mut button = Button::new(inner)
            .label(segment.label)
            .tone(Tone::Ghost)
            .radius(UI_RADIUS_SM)
            .enabled(segment.enabled);
        if let Some(icon) = segment.icon {
            button = button.icon(icon);
        }
        if let Some(tip) = segment.tip {
            button = button.tip(tip);
        }
        if segment.on && segment.enabled {
            button.paint(out, atlas, theme, [0.0; 4], theme.accent);
        } else {
            button.draw(out, atlas, theme);
        }
    }
}

// ---- the toggle and the stepper -------------------------------------------
// A switch for a setting that is on or off, and a number between two
// bounds with a step down and a step up. Both sit on a row at the row's
// control height, in the control ramp's fills; a toggle's on and off
// differ by the accent alone.

/// A toggle's track: as tall as a control in a row, a little wider than
/// two of its knobs.
pub const UI_TOGGLE: [f32; 2] = [38.0, UI_CONTROL_SM];
/// A stepper's parts: each step button, and the value between them.
pub const UI_STEP: f32 = 26.0;
pub const UI_STEP_VALUE: f32 = 52.0;

/// The rect a toggle takes with its top right corner at `(right, y)`.
pub fn toggle_rect(right: f32, y: f32) -> Viewport {
    Viewport {
        x: right - UI_TOGGLE[0],
        y,
        width: UI_TOGGLE[0],
        height: UI_TOGGLE[1],
    }
}

/// Draws a toggle in `rect` and registers it: the track in the pressed
/// control fill when off and the accent when on, the knob at the end it
/// is at.
pub fn push_toggle(
    out: &mut Vec<GlyphInstance>,
    rect: Viewport,
    on: bool,
    theme: &Theme,
    tip: Option<&str>,
) {
    let hover = hovered(rect);
    let down = pressed(rect);
    let track = match (on, down, hover) {
        (true, true, _) => mixed(theme.accent, [0.0, 0.0, 0.0, 1.0], 0.18),
        (true, false, true) => mixed(
            theme.accent,
            if theme.is_dark() {
                [1.0, 1.0, 1.0, 1.0]
            } else {
                [0.0, 0.0, 0.0, 1.0]
            },
            0.12,
        ),
        (true, false, false) => theme.accent,
        // Off sits a step darker than a button's resting fill: a toggle is
        // drawn on a card, where that fill all but vanished in the light
        // table.
        (false, true, _) => mixed(theme.control_pressed, theme.text, 0.2),
        (false, false, true) => mixed(theme.control_pressed, theme.text, 0.1),
        (false, false, false) => theme.control_pressed,
    };
    push_rounded_rect(out, rect, rect.height * 0.5, track);
    let knob = rect.height - UI_SEGMENT_INSET * 2.0;
    let knob_rect = Viewport {
        x: if on {
            rect.x + rect.width - UI_SEGMENT_INSET - knob
        } else {
            rect.x + UI_SEGMENT_INSET
        },
        y: rect.y + UI_SEGMENT_INSET,
        width: knob,
        height: knob,
    };
    let knob_rect = motion::slide(rect, knob_rect);
    // White on the light table, the text colour on the dark one: a knob
    // that reads on both the resting fill and the accent.
    let ink = if theme.is_dark() {
        theme.text
    } else {
        theme.palette_background
    };
    // A ring of the theme's shadow under it keeps its edge on either fill.
    let ring = Viewport {
        x: knob_rect.x - 0.5,
        y: knob_rect.y - 0.5,
        width: knob + 1.0,
        height: knob + 1.0,
    };
    push_rounded_rect(out, ring, ring.height * 0.5, theme.shadow);
    push_rounded_rect(out, knob_rect, knob * 0.5, ink);
    hotspot(rect, Cursor::Pointing, tip);
}

/// Where a stepper's parts go with its right edge at `right`: the step
/// down, the value, the step up.
pub fn stepper_rects(right: f32, y: f32, height: f32) -> [Viewport; 3] {
    let x = right - UI_STEP * 2.0 - UI_STEP_VALUE;
    let at = |x: f32, width: f32| Viewport {
        x,
        y,
        width,
        height,
    };
    [
        at(x, UI_STEP),
        at(x + UI_STEP, UI_STEP_VALUE),
        at(x + UI_STEP + UI_STEP_VALUE, UI_STEP),
    ]
}

/// Draws a stepper: the track in the resting fill, a ghost minus and plus
/// that are greyed at their bound, and the value in the middle.
pub fn push_stepper(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rects: [Viewport; 3],
    value: &str,
    can: [bool; 2],
    theme: &Theme,
) {
    let [less, middle, more] = rects;
    let track = Viewport {
        width: more.x + more.width - less.x,
        ..less
    };
    let radius = if track.height <= UI_CONTROL_SM {
        UI_RADIUS_SM
    } else {
        UI_RADIUS
    };
    push_rounded_rect(out, track, radius, theme.tab_hover);
    for (rect, glyph, enabled, tip) in [
        (less, icons::REMOVE, can[0], "Smaller"),
        (more, icons::ADD, can[1], "Larger"),
    ] {
        // A ghost at rest and a disabled one share their ink, so the step
        // past a bound is drawn fainter by hand.
        if !enabled {
            push_icon_centered(out, atlas, rect, glyph, faded(theme.status_text, 0.4));
            continue;
        }
        Button::new(Viewport {
            x: rect.x + UI_SEGMENT_INSET,
            y: rect.y + UI_SEGMENT_INSET,
            width: rect.width - UI_SEGMENT_INSET * 2.0,
            height: rect.height - UI_SEGMENT_INSET * 2.0,
        })
        .icon(glyph)
        .tone(Tone::Ghost)
        .radius(UI_RADIUS_SM)
        .tip(tip)
        .draw(out, atlas, theme);
    }
    push_ui_text_centered(out, atlas, middle, value, theme.text);
}

/// A small rounded count beside a heading: `Changes (3)` without the
/// brackets. Drawn at `x`, or as far left of it as keeps the pill inside
/// `row`; the width it took.
pub fn push_count(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    row: Viewport,
    count: usize,
    theme: &Theme,
) -> f32 {
    count_pill(
        out,
        atlas,
        x,
        row,
        count,
        (theme.tab_hover, theme.status_text),
    )
}

/// [`push_count`] filled with `fill`, for a count that asks for a look:
/// the same pill, cap and clamp, in ink that reads on a solid colour.
pub fn push_count_solid(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    row: Viewport,
    count: usize,
    fill: [f32; 4],
    theme: &Theme,
) -> f32 {
    count_pill(out, atlas, x, row, count, (fill, theme.ink_on_solid()))
}

/// The count pill in `fill` and `ink`.
fn count_pill(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    row: Viewport,
    count: usize,
    (fill, ink): ([f32; 4], [f32; 4]),
) -> f32 {
    let label = count_label(count);
    let w = count_width(atlas, count);
    let right = row.x + row.width;
    // A row too narrow for the pill goes without it.
    if w > row.width {
        return 0.0;
    }
    let pill = Viewport {
        x: x.min(right - w).max(row.x),
        y: row.y + ((row.height - COUNT_HEIGHT) * 0.5).round(),
        width: w,
        height: COUNT_HEIGHT,
    };
    push_rounded_rect(out, pill, COUNT_HEIGHT * 0.5, fill);
    // Digits have no descenders: their ink is what is centred, not the
    // cell, whose descent and the code size's taller cell put it low.
    let scale = count_scale(atlas);
    let (top, bottom) = atlas.ui_cap_ink();
    let y0 = pill.y + pill.height * 0.5 - (top + bottom) * 0.5 * scale;
    let glyphs = out.len();
    push_ui_text_scaled_at(out, atlas, pill, y0, &label, ink, scale);
    // The quads are whole cells, taller and wider than the pill at a large
    // code size; the pill is where they end.
    for quad in &mut out[glyphs..] {
        clip_horizontal(quad, pill.x, pill.x + pill.width);
        clip_vertical(quad, pill.y, pill.y + pill.height);
    }
    w
}

/// The space between a heading and its count.
pub const COUNT_GAP: f32 = 8.0;
/// Height of a count pill; one digit makes it a circle.
const COUNT_HEIGHT: f32 = 16.0;
/// Room either side of a count's label.
const COUNT_PAD: f32 = 5.0;
/// How tall a count's digits are, in points, whatever the UI size: about
/// half the pill, as a system badge sets them.
const COUNT_INK: f32 = 8.0;

/// The share of the UI size a count's label is drawn at.
fn count_scale(atlas: &Atlas) -> f32 {
    let (top, bottom) = atlas.ui_cap_ink();
    (COUNT_INK / (bottom - top).max(1.0)).min(1.0)
}

/// What a count pill says: the number, and `999+` past that.
fn count_label(count: usize) -> String {
    if count > 999 {
        "999+".to_owned()
    } else {
        count.to_string()
    }
}

/// How wide [`push_count`] draws `count`: for what is laid out beside it.
pub fn count_width(atlas: &mut Atlas, count: usize) -> f32 {
    if count < 10 {
        return COUNT_HEIGHT;
    }
    let text = ui_text_width(atlas, &count_label(count)) * count_scale(atlas);
    (text + COUNT_PAD * 2.0).ceil().max(COUNT_HEIGHT)
}

/// A section heading in a sidebar list: chevron, title and its count, on
/// the same baseline as the rows under it.
#[allow(clippy::too_many_arguments)]
pub fn push_section_heading(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    row: Viewport,
    title: &str,
    count: Option<usize>,
    expanded: bool,
    colour: [f32; 4],
    theme: &Theme,
) {
    let chevron = if expanded {
        icons::CHEVRON_DOWN
    } else {
        icons::CHEVRON_RIGHT
    };
    let cw = icon_width(atlas, chevron);
    push_icon_centered(
        out,
        atlas,
        Viewport {
            x: row.x + 8.0,
            width: cw,
            ..row
        },
        chevron,
        theme.gutter_text,
    );
    let x = row.x + 8.0 + cw + 2.0;
    push_counted_heading(
        out,
        atlas,
        Viewport {
            x,
            width: (row.x + row.width - x).max(0.0),
            ..row
        },
        title,
        count,
        colour,
        theme,
    );
}

/// Short headings use the system bold face. Fall back to the normal
/// eliding path if the available width or atlas cell is too small.
pub fn push_strong(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    title: &str,
    colour: [f32; 4],
) -> f32 {
    if atlas.max_prose_pt() >= 13.0
        && let Some(line) = atlas.shape_prose(title, 13.0, Face::Bold)
    {
        let w = line.caret_offset(usize::MAX);
        if w <= rect.width {
            push_shaped(out, atlas, rect, &line, colour);
            return w;
        }
    }
    push_ui_text_elided(out, atlas, rect, title, colour)
}

/// A panel title or section heading.
pub fn push_section_title(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    title: &str,
    theme: &Theme,
) -> f32 {
    push_strong(out, atlas, rect, title, theme.text)
}

/// A heading from `row`'s left edge and, right after it, its count. The
/// count keeps its room at the end of the row; the title is what gives
/// way, with an ellipsis, so neither leaves the row. The width the title
/// drew at.
pub fn push_counted_heading(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    row: Viewport,
    title: &str,
    count: Option<usize>,
    colour: [f32; 4],
    theme: &Theme,
) -> f32 {
    let count_room = count.map_or(0.0, |count| count_width(atlas, count) + COUNT_GAP);
    let w = push_strong(
        out,
        atlas,
        Viewport {
            width: (row.width - count_room).max(0.0),
            ..row
        },
        title,
        colour,
    );
    if let Some(count) = count {
        push_count(out, atlas, row.x + w + COUNT_GAP, row, count, theme);
    }
    w
}

/// A UI label at `scale` times the UI size, centred in `rect`: badges and
/// counts, where the 13pt UI face crowds a 16pt pill. Drawn from the same
/// atlas glyphs, scaled, so it costs nothing new.
pub fn push_ui_text_scaled(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    text: &str,
    color: [f32; 4],
    scale: f32,
) {
    let y0 = ui_top(atlas, rect, scale);
    push_ui_text_scaled_at(out, atlas, rect, y0, text, color, scale);
}

/// [`push_ui_text_scaled`] centred across `rect`, with the glyph quads'
/// top at `y0`.
fn push_ui_text_scaled_at(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    y0: f32,
    text: &str,
    color: [f32; 4],
    scale: f32,
) {
    let Some(line) = atlas.shape_ui(text) else {
        return;
    };
    let m = atlas.metrics;
    let (cw, ch) = atlas.cell_size();
    let width = ui_text_width(atlas, text) * scale;
    #[cfg(test)]
    note_cut(text, width, rect.width);
    let x0 = rect.x + (rect.width - width) * 0.5;
    let y0 = m.snap(y0);
    for glyph in &line.glyphs {
        let Some(slot) = atlas.slot_for_shaped(&line, glyph) else {
            continue;
        };
        out.push(GlyphInstance {
            pos: [x0 + (glyph.x + slot.dx) * scale, y0],
            size: [cw * slot.cells as f32 * scale, ch * scale],
            uv: slot.uv,
            flags: slot.flags(),
            color,
            ..Default::default()
        });
    }
}

/// Height of a count badge's pill; a single digit makes it a circle.
pub const BADGE_HEIGHT: f32 = 15.0;
/// Width of the ring that cuts a badge out of what it sits on.
pub const BADGE_RING: f32 = 2.0;
/// How far inside the icon's square the ring stops, at the right and at the
/// bottom: a hairline along the square's edge keeps two points of ground.
pub const BADGE_INSET: f32 = 3.0;
/// Room either side of a badge's label.
const BADGE_PAD: f32 = 3.0;
/// A badge's label, as a share of the UI size.
const BADGE_TEXT: f32 = 0.78;
/// The same two for the capped label, `99+`: set tighter and smaller, so
/// three characters hide little more of the icon than two digits do.
const BADGE_PAD_CAPPED: f32 = 2.0;
const BADGE_TEXT_CAPPED: f32 = 0.65;

/// A count on an icon: a small accent pill in the bottom right corner of
/// the icon's square, cut out of the icon by a ring in `ground`, the
/// surface it sits on.
///
/// The pill hangs from that corner and grows to the left, and no wider
/// than the square allows: a long label is drawn smaller instead, so the
/// pill and its ring never leave the square whatever the count or the
/// size of the UI face.
pub fn push_badge(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    icon: Viewport,
    count: usize,
    ground: [f32; 4],
    theme: &Theme,
) {
    if count == 0 {
        return;
    }
    let (label, size, pad) = if count > 99 {
        ("99+".to_owned(), BADGE_TEXT_CAPPED, BADGE_PAD_CAPPED)
    } else {
        (count.to_string(), BADGE_TEXT, BADGE_PAD)
    };
    let edge = BADGE_INSET + BADGE_RING;
    let text = ui_text_width(atlas, &label);
    let widest = (icon.width - edge * 2.0).max(BADGE_HEIGHT);
    // One digit is always a circle.
    let width = if count < 10 {
        BADGE_HEIGHT
    } else {
        (text * size + pad * 2.0).ceil().clamp(BADGE_HEIGHT, widest)
    };
    let pill = Viewport {
        x: (icon.x + icon.width - edge).round() - width,
        y: (icon.y + icon.height - edge).round() - BADGE_HEIGHT,
        width,
        height: BADGE_HEIGHT,
    };
    push_rounded_rect(
        out,
        Viewport {
            x: pill.x - BADGE_RING,
            y: pill.y - BADGE_RING,
            width: pill.width + BADGE_RING * 2.0,
            height: pill.height + BADGE_RING * 2.0,
        },
        BADGE_HEIGHT * 0.5 + BADGE_RING,
        ground,
    );
    push_rounded_rect(out, pill, BADGE_HEIGHT * 0.5, theme.accent);
    let ink = theme.ink_on_solid();
    // As large as the pill's padding leaves room for, and no larger than
    // a badge's label is.
    let scale = ((pill.width - pad * 2.0) / text.max(1.0)).min(size);
    let glyphs = out.len();
    push_ui_text_scaled(out, atlas, pill, &label, ink, scale);
    // A glyph's quad is as wide as its cell, which follows the code size
    // and can be wider than the pill; the pill is where it ends.
    for quad in &mut out[glyphs..] {
        clip_horizontal(quad, pill.x, pill.x + pill.width);
    }
}

/// A placeholder for a list row that is on its way: an icon square and
/// two bars, breathing, so a list being fetched has a shape before it has
/// content. `two_lines` for rows with a title and a detail.
pub fn push_skeleton_row(
    out: &mut Vec<GlyphInstance>,
    row: Viewport,
    icon: f32,
    widths: (f32, f32),
    two_lines: bool,
    theme: &Theme,
) {
    // A whole sine, so the breath eases in and out at both ends; folding
    // half of it with abs() put a kink at every turn.
    let t = phase(1.6);
    let breathe = 0.55 + 0.45 * (0.5 - 0.5 * (t * std::f32::consts::TAU).cos());
    let fill = faded(theme.control_hover, breathe);
    let mut x = row.x;
    if icon > 0.0 {
        push_rounded_rect(
            out,
            Viewport {
                x,
                y: row.y + ((row.height - icon) * 0.5).round(),
                width: icon,
                height: icon,
            },
            UI_RADIUS_SM,
            fill,
        );
        x += icon + 10.0;
    }
    let room = (row.x + row.width - x).max(0.0);
    let bar = |out: &mut Vec<GlyphInstance>, y: f32, w: f32, h: f32| {
        push_rounded_rect(
            out,
            Viewport {
                x,
                y,
                width: (room * w).max(12.0).min(room),
                height: h,
            },
            h * 0.5,
            fill,
        )
    };
    if two_lines {
        bar(out, row.y + row.height * 0.5 - 10.0, widths.0, 8.0);
        bar(out, row.y + row.height * 0.5 + 3.0, widths.1, 7.0);
    } else {
        bar(
            out,
            row.y + ((row.height - 8.0) * 0.5).round(),
            widths.0,
            8.0,
        );
    }
    if !motion::reduced() {
        keep_animating();
    }
}

/// A run of values as at most `bars` bars, in order: a run longer than
/// that averaged in groups as even as they come.
pub fn spark_buckets(values: &[f32], bars: usize) -> Vec<f32> {
    if values.len() <= bars {
        return values.to_vec();
    }
    (0..bars)
        .map(|b| {
            let group = &values[values.len() * b / bars..values.len() * (b + 1) / bars];
            group.iter().sum::<f32>() / group.len() as f32
        })
        .collect()
}

/// The top of a sparkline's scale: the smallest of a quarter, a half and
/// the whole that holds the highest of `values`, so a quiet run fills the
/// chart and a busy one still fits.
pub fn spark_ceiling(values: &[f32]) -> f32 {
    let peak = values.iter().copied().fold(0.0, f32::max);
    [0.25, 0.5].into_iter().find(|c| peak <= *c).unwrap_or(1.0)
}

/// A sparkline: `values` from 0 to 1, oldest first, as a filled line
/// across a faint well, the newest at its right edge. The run is spread
/// over the whole width, so a short history already reads as a line; one
/// longer than `slots` is averaged down to that many points. The scale
/// tops out at [`spark_ceiling`], so a quiet run still has a shape; the
/// figure beside the chart says how much, and no scale word is drawn in
/// the well, where the line would cross it. The well's floor is a
/// hairline. Where the line is over `hot.0` it is drawn in `hot.1`.
/// With no values the well alone is drawn, which is the chart's skeleton.
#[allow(clippy::too_many_arguments)]
pub fn push_sparkline(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    values: &[f32],
    slots: usize,
    colour: [f32; 4],
    hot: (f32, [f32; 4]),
    theme: &Theme,
) {
    const INSET: f32 = 3.0;
    /// The width of one column of the area: two points keeps a sidebar's
    /// chart near a hundred columns.
    const STEP: f32 = 2.0;
    /// The line along the area's top.
    const STROKE: f32 = 1.5;
    // The well is the card's tone stepped toward the sidebar under it:
    // sunk in dark, lifted in light, either way a place of its own.
    push_rounded_rect(
        out,
        rect,
        UI_RADIUS_SM,
        faded(theme.sidebar_background, 0.6),
    );
    let plot = Viewport {
        x: rect.x + INSET,
        y: rect.y + INSET,
        width: (rect.width - 2.0 * INSET).max(0.0),
        height: (rect.height - 2.0 * INSET).max(0.0),
    };
    let levels = spark_buckets(values, slots.max(1));
    if levels.is_empty() || plot.width < 1.0 || plot.height <= STROKE {
        return;
    }
    let ceiling = spark_ceiling(&levels);
    let bottom = plot.y + plot.height;
    // The floor, under the area.
    push_rect(
        out,
        atlas,
        [plot.x, bottom - 1.0],
        [plot.width, 1.0],
        theme.hairline,
    );
    // The level a share of the way across, between the two points it
    // falls between; one point is level all the way across.
    let level_at = |t: f32| -> f32 {
        if levels.len() == 1 {
            return levels[0];
        }
        let p = t.clamp(0.0, 1.0) * (levels.len() - 1) as f32;
        let i = (p.floor() as usize).min(levels.len() - 2);
        levels[i] + (levels[i + 1] - levels[i]) * (p - i as f32)
    };
    // The top of the line at a level: the ceiling at the plot's top, idle
    // on the floor.
    let top_at =
        |level: f32| bottom - STROKE - (level / ceiling).clamp(0.0, 1.0) * (plot.height - STROKE);
    let right = plot.x + plot.width;
    let mut x = plot.x;
    while x < right {
        let next = (x + STEP).min(right);
        let (a, b) = (
            level_at((x - plot.x) / plot.width),
            level_at((next - plot.x) / plot.width),
        );
        let ink = if a.max(b) > hot.0 { hot.1 } else { colour };
        let (high, low) = (top_at(a).min(top_at(b)), top_at(a).max(top_at(b)));
        let fill_top = low + STROKE;
        if fill_top < bottom {
            push_rect(
                out,
                atlas,
                [x, fill_top],
                [next - x, bottom - fill_top],
                faded(ink, 0.22),
            );
        }
        push_rect(out, atlas, [x, high], [next - x, low - high + STROKE], ink);
        x = next;
    }
}

/// A meter: `fraction` of a rounded track filled in `colour` from the
/// left, for a share such as memory in use.
pub fn push_meter(
    out: &mut Vec<GlyphInstance>,
    rect: Viewport,
    fraction: f32,
    colour: [f32; 4],
    theme: &Theme,
) {
    let radius = rect.height * 0.5;
    push_rounded_rect(out, rect, radius, theme.control_hover);
    let fill = (rect.width * fraction.clamp(0.0, 1.0)).round();
    if fill > 0.0 {
        push_rounded_rect(
            out,
            Viewport {
                width: fill.max(rect.height),
                ..rect
            },
            radius,
            colour,
        );
    }
}

// ---- a field's note and a row's mark ----------------------------------------
// What a one-line field says about the text in it, and the small mark a
// list row carries at its trailing edge.

/// How a field's note reads: something that stops the field, or something
/// worth a second look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoteTone {
    Error,
    Warning,
}

impl NoteTone {
    /// The tone's colour: a failure's red, or the amber of a change.
    pub fn colour(self, theme: &Theme) -> [f32; 4] {
        match self {
            NoteTone::Error => theme.diff_removed,
            NoteTone::Warning => theme.diff_modified,
        }
    }
}

/// What a field says about the text in it, in one line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldNote<'a> {
    pub text: &'a str,
    pub tone: NoteTone,
}

/// The height of a [`push_field_note`].
pub const FIELD_NOTE: f32 = UI_CONTROL_SM;

/// Where the note of `field` goes: right under it and as wide, or right
/// above it where `bounds` has no room left under it. A note that wants
/// more than the field's width (`wants`, its line with the padding) grows
/// to the left for it, as far as `bounds` goes, and still ends where the
/// field ends.
pub fn field_note_rect(field: Viewport, bounds: Viewport, wants: f32) -> Viewport {
    const GAP: f32 = 2.0;
    let under = field.y + field.height + GAP;
    let y = if under + FIELD_NOTE <= bounds.y + bounds.height {
        under
    } else {
        field.y - GAP - FIELD_NOTE
    };
    let right = field.x + field.width;
    let x = (right - wants.max(field.width))
        .max(bounds.x + UI_GAP)
        .min(field.x);
    Viewport {
        x,
        y,
        width: right - x,
        height: FIELD_NOTE,
    }
}

/// The note of `field`, over whatever is next to it: one line in the
/// tone's colour on a small panel outlined in it, cut with an ellipsis
/// where even `bounds` is too narrow for it, and said whole to a pointer
/// resting on it. Draw it after what it covers. The rectangle it took.
pub fn push_field_note(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    field: Viewport,
    bounds: Viewport,
    note: FieldNote<'_>,
    theme: &Theme,
) -> Viewport {
    let wants = (ui_text_width(atlas, note.text) + UI_GAP * 2.0).ceil();
    let rect = field_note_rect(field, bounds, wants);
    if rect.width <= 0.0 {
        return rect;
    }
    let colour = note.tone.colour(theme);
    push_rounded_rect(out, rect, UI_RADIUS_SM, colour);
    let inner = Viewport {
        x: rect.x + 1.0,
        y: rect.y + 1.0,
        width: (rect.width - 2.0).max(0.0),
        height: rect.height - 2.0,
    };
    // Opaque first: the rows under it must not show through the wash.
    push_rounded_rect(out, inner, UI_RADIUS_SM - 1.0, theme.palette_background);
    push_rounded_rect(out, inner, UI_RADIUS_SM - 1.0, faded(colour, 0.12));
    push_ui_text_elided(
        out,
        atlas,
        Viewport {
            x: rect.x + UI_GAP,
            width: (rect.width - UI_GAP * 2.0).max(0.0),
            ..rect
        },
        note.text,
        colour,
    );
    hotspot(rect, Cursor::Arrow, Some(note.text));
    rect
}

/// The room a [`push_row_mark`] takes at a row's trailing edge.
pub const ROW_MARK: f32 = 14.0;

/// A row's mark in `slot`, [`ROW_MARK`] wide: one letter, centred, or a
/// small dot where there is none. The letter is a constant and its shaping
/// is cached, so a mark costs a frame no allocation.
pub fn push_row_mark(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    slot: Viewport,
    letter: Option<&'static str>,
    colour: [f32; 4],
) {
    const DOT: f32 = 6.0;
    let Some(letter) = letter else {
        push_rounded_rect(
            out,
            Viewport {
                x: slot.x + ((slot.width - DOT) * 0.5).round(),
                y: slot.y + ((slot.height - DOT) * 0.5).round(),
                width: DOT,
                height: DOT,
            },
            DOT * 0.5,
            colour,
        );
        return;
    };
    let Some(line) = atlas.shape_ui(letter) else {
        return;
    };
    let inset = ((slot.width - line.caret_offset(usize::MAX)) * 0.5).max(0.0);
    push_shaped(
        out,
        atlas,
        Viewport {
            x: slot.x + inset,
            width: (slot.width - inset).max(0.0),
            ..slot
        },
        &line,
        colour,
    );
}

/// The scale of a [`push_tag`]'s label.
const TAG_SCALE: f32 = 0.78;

/// The room either side of a [`push_tag`]'s label, together.
const TAG_PAD: f32 = 10.0;

/// How wide [`push_tag`] draws `label`, given the room.
pub fn tag_width(atlas: &mut Atlas, label: &str) -> f32 {
    (ui_text_width(atlas, label) * TAG_SCALE + TAG_PAD).round()
}

/// `label` as a [`push_tag`] no wider than `room` shows it, and that
/// width: the whole word where it fits, cut with an ellipsis where it does
/// not, and nothing where not even that fits.
pub fn tag_fit(atlas: &mut Atlas, label: &str, room: f32) -> (String, f32) {
    let whole = tag_width(atlas, label);
    if whole <= room {
        return (label.to_owned(), whole);
    }
    let cut = elide_end(atlas, label, (room - TAG_PAD - 1.0).max(0.0) / TAG_SCALE);
    if cut.is_empty() {
        return (cut, 0.0);
    }
    let width = tag_width(atlas, &cut).min(room);
    (cut, width)
}

/// A word that flags a value, such as a state that needs a look: a small
/// pill tinted with `colour` and the word in it, at `x` on `row`'s centre.
/// The pill ends where `row` does: a word too long for the room left is
/// cut with an ellipsis. Its width.
pub fn push_tag(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    row: Viewport,
    label: &str,
    colour: [f32; 4],
) -> f32 {
    const H: f32 = 16.0;
    let (label, width) = tag_fit(atlas, label, row.x + row.width - x);
    if width <= 0.0 {
        return 0.0;
    }
    let pill = Viewport {
        x,
        y: row.y + ((row.height - H) * 0.5).round(),
        width,
        height: H,
    };
    push_rounded_rect(out, pill, UI_RADIUS_SM, faded(colour, 0.18));
    let glyphs = out.len();
    push_ui_text_scaled(out, atlas, pill, &label, colour, TAG_SCALE);
    // A glyph's quad is as wide as its cell; the pill is where it ends.
    for quad in &mut out[glyphs..] {
        clip_horizontal(quad, pill.x, pill.x + pill.width);
    }
    pill.width
}

/// The size of a [`push_copy_mark`].
pub const COPY_MARK: f32 = 14.0;

/// The mark of a copy on something dragged: a plus on a small disc in the
/// accent, centred on `at` and kept inside `bounds`, with a ring in
/// `ground` that cuts it out of what it sits on. Shown beside the pointer
/// while letting go would copy what is held instead of moving it.
pub fn push_copy_mark(
    out: &mut Vec<GlyphInstance>,
    at: (f32, f32),
    bounds: Viewport,
    ground: [f32; 4],
    theme: &Theme,
) {
    const RING: f32 = 1.5;
    let reach = COPY_MARK * 0.5 + RING;
    // A whole point to stand on between the two edges, or nothing.
    if bounds.width < reach * 2.0 + 1.0 || bounds.height < reach * 2.0 + 1.0 {
        return;
    }
    // On whole points, so the bars of the plus are not blurred.
    let whole = |at: f32, from: f32, size: f32| {
        at.round()
            .clamp((from + reach).ceil(), (from + size - reach).floor())
    };
    let cx = whole(at.0, bounds.x, bounds.width);
    let cy = whole(at.1, bounds.y, bounds.height);
    let disc = |size: f32| Viewport {
        x: cx - size * 0.5,
        y: cy - size * 0.5,
        width: size,
        height: size,
    };
    push_rounded_rect(out, disc(reach * 2.0), reach, ground);
    push_rounded_rect(out, disc(COPY_MARK), COPY_MARK * 0.5, theme.accent);
    let (arm, bar) = (4.0, 2.0);
    for (width, height) in [(arm * 2.0, bar), (bar, arm * 2.0)] {
        push_rounded_rect(
            out,
            Viewport {
                x: cx - width * 0.5,
                y: cy - height * 0.5,
                width,
                height,
            },
            bar * 0.5,
            theme.ink_on_solid(),
        );
    }
}

/// A heading in bold prose at `size` points, top-left at `(x, y)`; its
/// width. For page titles, which the 13pt UI face is too small for.
#[allow(clippy::too_many_arguments)]
pub fn push_title(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    y: f32,
    size: f32,
    text: &str,
    color: [f32; 4],
    limit: f32,
) -> f32 {
    super::prose::push_prose(out, atlas, x, y, size, Face::Bold, text, color, limit)
}

/// A page's title at [`UI_TITLE`]: the one size and weight every page
/// heads with. `y` is the top of the header row the title shares with
/// its buttons; the title is set on their centre.
pub fn push_page_title(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    y: f32,
    text: &str,
    color: [f32; 4],
    limit: f32,
) -> f32 {
    // Prose above the atlas's cap is drawn scaled up from the cap's cell.
    let (_, ch) = atlas.cell_size();
    let drawn = ch * (UI_TITLE / atlas.max_prose_pt()).max(1.0);
    let top = y + ((UI_CONTROL - drawn) * 0.5).floor();
    push_title(out, atlas, x, top, UI_TITLE, text, color, limit)
}

/// A heading inside a page at [`UI_HEADING`], top-left at `(x, y)`.
pub fn push_heading(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    x: f32,
    y: f32,
    text: &str,
    color: [f32; 4],
    limit: f32,
) -> f32 {
    push_title(out, atlas, x, y, UI_HEADING, text, color, limit)
}

/// A panel of grouped facts on a page: a faint rounded card.
pub fn push_card(out: &mut Vec<GlyphInstance>, rect: Viewport, theme: &Theme) {
    let fill = mixed(theme.tab_active, theme.sidebar_background, 0.75);
    push_surface(out, rect, UI_RADIUS_LG, theme.divider, fill);
}

/// What a status-line message is: news, a success, or a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    Info,
    Success,
    Failure,
}

/// Reads a status-line message for what kind it is. Messages are plain
/// sentences from all over the app; their wording is consistent enough to
/// tell a failure from a success, and a failure must not look like news.
pub fn feedback_of(text: &str) -> Feedback {
    let lower = text.to_lowercase();
    const FAILURE: [&str; 15] = [
        "fail",
        "could not",
        "couldn't",
        "error",
        "refused",
        "not committed",
        "cannot",
        "can't",
        "invalid",
        "no upstream",
        "not a git",
        "rejected",
        "fatal:",
        "did not",
        "not saved",
    ];
    const SUCCESS: [&str; 17] = [
        "saved",
        "committed",
        "pushed",
        "pulled",
        "fetched",
        "staged",
        "unstaged",
        "switched",
        "created",
        "deleted",
        "renamed",
        "copied",
        "installed",
        "removed",
        "moved",
        "replaced",
        "marked",
    ];
    if FAILURE.iter().any(|w| lower.contains(w)) {
        Feedback::Failure
    } else if SUCCESS.iter().any(|w| lower.starts_with(w)) {
        Feedback::Success
    } else {
        Feedback::Info
    }
}

/// A status-line message as it is shown: in sentence case, its first
/// letter a capital ("opened main.rs" shows "Opened main.rs"). Only when
/// its first word is a plain lowercase word of ours: a file name
/// (`main.rs`), a path, a commit (`cc2e7b0`), a flag or crc's own name
/// starts the line as it is spelled. The text the app keeps, and matches
/// messages by, is left as it was.
pub fn sentence_case(text: &str) -> std::borrow::Cow<'_, str> {
    let word = text
        .split(|c: char| c.is_whitespace() || matches!(c, ':' | ',' | ';' | '\u{2026}'))
        .next()
        .unwrap_or("");
    let plain = !word.is_empty()
        && word.chars().all(|c| c.is_ascii_lowercase() || c == '\'')
        && word.starts_with(|c: char| c.is_ascii_lowercase())
        && !matches!(word, "crc" | "git" | "gh" | "ssh" | "npm" | "cargo");
    if !plain {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    out.push(text.as_bytes()[0].to_ascii_uppercase() as char);
    out.push_str(&text[1..]);
    std::borrow::Cow::Owned(out)
}

/// How long a status-line message stays: a failure twice as long, since
/// it has to be read, not just noticed.
pub fn message_lasts(text: &str) -> std::time::Duration {
    message_lasts_for(feedback_of(text))
}

/// How long a message of `feedback` stays: a failure long enough to read.
pub fn message_lasts_for(feedback: Feedback) -> std::time::Duration {
    std::time::Duration::from_secs(match feedback {
        Feedback::Failure => 8,
        _ => 4,
    })
}

/// What a message is: as said by whoever set it (`kind`, when it is about
/// this very text), else as its wording reads.
pub fn feedback_for(text: &str, kind: Option<(&str, Feedback)>) -> Feedback {
    kind.filter(|(said, _)| *said == text)
        .map_or_else(|| feedback_of(text), |(_, kind)| kind)
}

/// How long a message that carries a button stays: long enough to reach
/// for it.
pub const MESSAGE_ACTION_LASTS: std::time::Duration = std::time::Duration::from_secs(10);

/// A message's last moment: it thins out over this long before it goes.
pub const MESSAGE_FADE: std::time::Duration = std::time::Duration::from_millis(300);

/// How opaque a message `elapsed` into the `lasts` it is given for is:
/// whole until its last [`MESSAGE_FADE`], then down to nothing.
pub fn message_alpha(elapsed: std::time::Duration, lasts: std::time::Duration) -> f32 {
    let left = lasts.saturating_sub(elapsed);
    if left >= MESSAGE_FADE {
        1.0
    } else {
        (left.as_secs_f32() / MESSAGE_FADE.as_secs_f32()).clamp(0.0, 1.0)
    }
}

/// Something that happens around a message and can make it stale.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dismissal {
    /// Editor to Agents or back: the message was about the other mode.
    ModeSwitch,
    /// A document closed: what was said about it is over.
    TabClosed,
}

/// Whether a message of `feedback` goes on `dismissal`. News and a
/// success are about the moment and the place, so a change of either
/// clears them; a failure stays until it has been read, whatever moves
/// around it.
pub fn message_clears_on(feedback: Feedback, dismissal: Dismissal) -> bool {
    match (feedback, dismissal) {
        (Feedback::Failure, _) => false,
        (Feedback::Info | Feedback::Success, Dismissal::ModeSwitch | Dismissal::TabClosed) => true,
    }
}

/// The time-based phase of anything animated, 0..1 over `period` seconds.
pub fn phase(period: f32) -> f32 {
    if motion::reduced() {
        return 0.5;
    }
    use std::time::{SystemTime, UNIX_EPOCH};
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() % 1_000_000) as f32;
    (ms / 1000.0 / period).fract()
}

/// A thin bar sliding along the top of `rect`: work under way whose length
/// is unknown. The window keeps redrawing while one is on screen.
pub fn push_progress(out: &mut Vec<GlyphInstance>, atlas: &Atlas, rect: Viewport, theme: &Theme) {
    let t = phase(1.4);
    let seg = (rect.width * 0.32).max(24.0);
    let x = rect.x - seg + (rect.width + seg) * t;
    let from = x.max(rect.x);
    let to = (x + seg).min(rect.x + rect.width);
    if to > from {
        push_rect(out, atlas, [from, rect.y], [to - from, 2.0], theme.accent);
    }
    if !motion::reduced() {
        keep_animating();
    }
}

/// Three dots pulsing in turn: a spinner for a status line or a button.
/// Returns the width taken.
pub fn push_spinner(out: &mut Vec<GlyphInstance>, x: f32, row: Viewport, colour: [f32; 4]) -> f32 {
    let t = phase(1.0);
    let size = 4.0;
    let cy = row.y + ((row.height - size) * 0.5).round();
    for i in 0..3 {
        let p = (t * 3.0 - i as f32).rem_euclid(3.0);
        let alpha = if p < 1.0 { 1.0 - p * 0.65 } else { 0.35 };
        push_rounded_rect(
            out,
            Viewport {
                x: x + i as f32 * (size + 3.0),
                y: cy,
                width: size,
                height: size,
            },
            size * 0.5,
            faded(colour, alpha),
        );
    }
    if !motion::reduced() {
        keep_animating();
    }
    3.0 * size + 6.0
}

// ---- the empty state --------------------------------------------------------
// What a surface says when it has nothing to show. Every panel used to say
// it in its own way, most as one grey line at the top left, which reads as
// a bug. This is the one way: an icon, a title, a line of hint and at most
// one button, centred in the room the panel has.

/// The row an empty state's icon sits in.
pub const UI_EMPTY_ICON: f32 = 40.0;

/// How much larger than a text glyph the icon of an empty state draws.
const EMPTY_ICON_SCALE: f32 = 1.8;

/// An empty state. Build it, then [`push_empty_state`] it.
#[derive(Clone, Copy, Debug)]
pub struct EmptyState<'a> {
    /// The glyph over the title. `None` is the small variant, for a block
    /// under a heading inside a list, where an icon would outweigh the
    /// rows around it.
    pub icon: Option<char>,
    pub title: &'a str,
    /// One line, wrapped to two at most where the column is narrow.
    pub hint: &'a str,
    /// The one action: its label and, when it has one, its icon.
    pub button: Option<(&'a str, Option<char>)>,
}

/// Where the parts of an [`EmptyState`] land.
#[derive(Clone, Debug, PartialEq)]
pub struct EmptyLayout {
    pub icon: Option<Viewport>,
    pub title: Viewport,
    /// The hint's lines, each with its row.
    pub hint: Vec<(String, Viewport)>,
    pub button: Option<Viewport>,
    /// The block itself: as tall as its parts, centred in the rect given.
    pub block: Viewport,
}

impl<'a> EmptyState<'a> {
    pub fn new(title: &'a str, hint: &'a str) -> Self {
        Self {
            icon: None,
            title,
            hint,
            button: None,
        }
    }
    pub fn icon(mut self, icon: char) -> Self {
        self.icon = Some(icon);
        self
    }
    pub fn button(mut self, label: &'a str, icon: Option<char>) -> Self {
        self.button = Some((label, icon));
        self
    }

    /// The height the block takes in a column `width` wide: for a panel
    /// that lays it out in the flow of a list rather than centred in a
    /// rect.
    pub fn height(&self, atlas: &mut Atlas, width: f32) -> f32 {
        self.layout(atlas, Viewport::new(width, 0.0)).block.height
    }

    /// Lays the parts out in `rect`: centred in it when it is taller than
    /// the block, from its top when it is not.
    pub fn layout(&self, atlas: &mut Atlas, rect: Viewport) -> EmptyLayout {
        let x = rect.x + UI_INSET;
        let width = (rect.width - UI_INSET * 2.0).max(0.0);
        let lines: Vec<String> = if self.hint.is_empty() {
            Vec::new()
        } else {
            wrap_words(atlas, self.hint, width)
                .into_iter()
                .take(2)
                .collect()
        };
        let mut height = UI_CONTROL_SM;
        if self.icon.is_some() {
            height += UI_EMPTY_ICON + UI_GAP;
        }
        height += lines.len() as f32 * UI_CONTROL_SM;
        if self.button.is_some() {
            height += UI_INSET + UI_CONTROL;
        }
        let top = rect.y + ((rect.height - height) * 0.5).max(0.0).floor();
        let mut y = top;
        let row = |y: f32, height: f32| Viewport {
            x,
            y,
            width,
            height,
        };
        let icon = self.icon.map(|_| {
            let side = width.min(UI_EMPTY_ICON);
            let r = Viewport {
                x: x + ((width - side) * 0.5).floor(),
                width: side,
                ..row(y, UI_EMPTY_ICON)
            };
            y += UI_EMPTY_ICON + UI_GAP;
            r
        });
        let title = row(y, UI_CONTROL_SM);
        y += UI_CONTROL_SM;
        let hint = lines
            .into_iter()
            .map(|line| {
                let r = row(y, UI_CONTROL_SM);
                y += UI_CONTROL_SM;
                (line, r)
            })
            .collect();
        let button = self.button.map(|(label, icon)| {
            y += UI_INSET;
            let mut b = Button::new(row(y, UI_CONTROL)).label(label);
            if let Some(icon) = icon {
                b = b.icon(icon);
            }
            let w = b.content_width(atlas, UI_INSET).min(width).round();
            Viewport {
                x: (x + (width - w) * 0.5).floor(),
                y,
                width: w,
                height: UI_CONTROL,
            }
        });
        EmptyLayout {
            icon,
            title,
            hint,
            button,
            block: row(top, height),
        }
    }
}

/// Draws an empty state in `rect`. The button, when there is one, is
/// drawn as a [`Button`] and its rectangle returned for the caller to
/// act on.
pub fn push_empty_state(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    state: EmptyState,
    theme: &Theme,
) -> Option<Viewport> {
    if rect.width <= UI_INSET * 2.0 || rect.height <= 0.0 {
        return None;
    }
    let laid = state.layout(atlas, rect);
    if let (Some(glyph), Some(r)) = (state.icon, laid.icon) {
        push_rounded_rect(out, r, UI_RADIUS_LG, theme.palette_selected);
        push_icon_scaled(out, atlas, r, glyph, theme.accent, EMPTY_ICON_SCALE);
    }
    push_ui_text_centered(out, atlas, laid.title, state.title, theme.text);
    for (line, r) in &laid.hint {
        push_ui_text_centered(out, atlas, *r, line, theme.gutter_text);
    }
    if let (Some((label, icon)), Some(r)) = (state.button, laid.button) {
        let mut b = Button::new(r).label(label).tone(Tone::Primary);
        if let Some(icon) = icon {
            b = b.icon(icon);
        }
        b.draw(out, atlas, theme);
    }
    laid.button
}

// ---- shortcuts --------------------------------------------------------------

/// Modifier keys of a shortcut, for [`shortcut_text`]: or them together.
pub mod key_mods {
    pub const CONTROL: u8 = 1;
    pub const OPTION: u8 = 2;
    pub const SHIFT: u8 = 4;
    pub const COMMAND: u8 = 8;
}

/// A shortcut as macOS writes it: the modifiers in the menu's order
/// (⌃⌥⇧⌘), then the key. Every place crc shows a shortcut, the palette's
/// rows, Home's keys and tooltips, spells it through here so none of them
/// reads ⌘⇧O where the menu bar says ⇧⌘O.
pub fn shortcut_text(mods: u8, key: &str) -> String {
    let mut out = String::new();
    for (flag, glyph) in [
        (key_mods::CONTROL, '\u{2303}'),
        (key_mods::OPTION, '\u{2325}'),
        (key_mods::SHIFT, '\u{21e7}'),
        (key_mods::COMMAND, '\u{2318}'),
    ] {
        if mods & flag != 0 {
            out.push(glyph);
        }
    }
    out.push_str(key);
    out
}

// A key cap: how a keyboard shortcut is drawn wherever one is shown as
// a thing to press rather than a word in a sentence. The palette's "esc"
// and Home's Keys table share it.

/// The key's name draws at this share of the UI size inside its cap.
pub const KEY_CAP_TEXT: f32 = 0.85;

/// The width a cap for `text` wants: the name with air either side,
/// never narrower than a control is tall.
pub fn key_cap_width(atlas: &mut Atlas, text: &str) -> f32 {
    (ui_text_width(atlas, text) * KEY_CAP_TEXT + UI_INSET)
        .max(UI_CONTROL)
        .round()
}

/// A key cap in `rect`: a ring on the control ramp's pressed shade, the
/// surface it sits on (`ground`) inside it, and the key's name. An outline
/// rather than a fill, since a filled control vanishes on the fills the
/// palette and the pages use.
pub fn push_key_cap(
    out: &mut Vec<GlyphInstance>,
    atlas: &mut Atlas,
    rect: Viewport,
    text: &str,
    ground: [f32; 4],
    theme: &Theme,
) {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return;
    }
    push_rounded_rect(out, rect, UI_RADIUS_SM, theme.control_pressed);
    push_rounded_rect(
        out,
        Viewport {
            x: rect.x + 1.0,
            y: rect.y + 1.0,
            width: rect.width - 2.0,
            height: rect.height - 2.0,
        },
        UI_RADIUS_SM,
        ground,
    );
    push_ui_text_scaled(out, atlas, rect, text, theme.status_text, KEY_CAP_TEXT);
}

thread_local! {
    static ANIMATING: Cell<bool> = const { Cell::new(false) };
    /// Frames drawn so far, and when the overlay last seen was first seen.
    static FRAME: Cell<u64> = const { Cell::new(0) };
    static OVERLAY: Cell<Option<(u64, u64, std::time::Instant)>> = const { Cell::new(None) };
}

/// How long an overlay takes to come in.
pub const OVERLAY_FADE: std::time::Duration = std::time::Duration::from_millis(120);

/// Marks the frame being drawn as one more; the overlay fade counts them.
pub fn next_frame() {
    motion::begin();
    FRAME.with(|f| f.set(f.get() + 1));
}

/// How far in an overlay is, 0..1: the palette, a popover. `id` names
/// it; its fade starts the first frame it is drawn after a frame without
/// it, and the window keeps redrawing only until it is whole. Eased so
/// it settles rather than stops.
pub fn overlay_alpha(id: u64) -> f32 {
    if motion::reduced() {
        return 1.0;
    }
    let now = std::time::Instant::now();
    let frame = FRAME.with(Cell::get);
    let since = OVERLAY.with(|o| {
        let since = match o.get() {
            Some((seen, last, since)) if seen == id && last + 1 >= frame => since,
            _ => now,
        };
        o.set(Some((id, frame, since)));
        since
    });
    let t = now.duration_since(since).as_secs_f32() / OVERLAY_FADE.as_secs_f32();
    if t >= 1.0 {
        return 1.0;
    }
    ANIMATING.with(|a| a.set(true));
    let t = t.clamp(0.0, 1.0);
    t * (2.0 - t)
}

/// Thins everything drawn since `from` by `alpha`: the way a fade is
/// applied to an overlay already built.
pub fn fade_from(out: &mut [GlyphInstance], from: usize, alpha: f32) {
    if alpha >= 1.0 {
        return;
    }
    for glyph in out.iter_mut().skip(from) {
        glyph.color[3] *= alpha;
    }
}

/// Something drawn in this frame is still moving: the next one is wanted.
pub fn keep_animating() {
    ANIMATING.with(|a| a.set(true));
}

/// Whether the frame just drawn has something moving in it, and clears the
/// flag for the next one.
pub fn take_animating() -> bool {
    ANIMATING.with(|a| a.replace(false))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_and_press_follow_the_pointer() {
        let r = Viewport {
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 20.0,
        };
        set_pointer(Some((15.0, 15.0)));
        assert!(hovered(r));
        assert!(!pressed(r));
        set_pressed(Some((15.0, 15.0)));
        assert!(pressed(r));
        // Dragged off the button: no longer pressed, as AppKit's own.
        set_pointer(Some((50.0, 50.0)));
        assert!(!pressed(r));
        assert!(!hovered(r));
        set_pressed(None);
        set_pointer(None);
        assert!(!hovered(r));
    }

    #[test]
    fn a_sparkline_averages_a_long_run_into_its_bars() {
        assert_eq!(spark_buckets(&[0.1, 0.2], 5), vec![0.1, 0.2]);
        assert_eq!(spark_buckets(&[0.0, 1.0, 0.5, 0.5], 2), vec![0.5, 0.5]);
        // Thirty into seven: groups of four or five, every value in one.
        let run: Vec<f32> = (0..30).map(|i| i as f32).collect();
        let bars = spark_buckets(&run, 7);
        assert_eq!(bars.len(), 7);
        assert_eq!(bars[0], 1.5);
        assert_eq!(bars[6], 27.0);
        assert!(spark_buckets(&run, 0).is_empty());
    }

    #[test]
    fn a_sparkline_spreads_every_sample_across_the_well() {
        let mut out = Vec::new();
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::dark();
        // A well 3 in from each side: a plot from 3 to 103 across, 3 to 31
        // down.
        let rect = Viewport {
            x: 0.0,
            y: 0.0,
            width: 106.0,
            height: 34.0,
        };
        let (line, hot) = ([0.1, 0.2, 0.3, 1.0], [0.3, 0.2, 0.1, 1.0]);
        let draw = |out: &mut Vec<GlyphInstance>, atlas: &mut Atlas, values: &[f32]| {
            out.clear();
            push_sparkline(out, atlas, rect, values, 30, line, (0.8, hot), &theme);
        };
        // The stroke of the line: drawn in the colour itself, the fill
        // under it faded.
        let stroke = |out: &[GlyphInstance], ink: [f32; 4]| -> Vec<GlyphInstance> {
            out.iter().filter(|g| g.color == ink).copied().collect()
        };
        // Two samples fill the width, not the last two of thirty slots:
        // the oldest at the left edge, the newest at the right.
        draw(&mut out, &mut atlas, &[0.25, 0.0]);
        let s = stroke(&out, line);
        assert_eq!(s.first().map(|g| g.pos[0]), Some(3.0));
        let last = s.last().unwrap();
        assert_eq!(last.pos[0] + last.size[0], 103.0);
        // A quarter is the ceiling: the left starts at the plot's top, the
        // right sits on the floor.
        assert_eq!(s[0].pos[1], 3.0);
        assert_eq!(last.pos[1] + last.size[1], 31.0);
        // Every sample is drawn: a peak in the middle of five shows there.
        draw(&mut out, &mut atlas, &[0.0, 0.0, 0.25, 0.0, 0.0]);
        let s = stroke(&out, line);
        let peak = s
            .iter()
            .min_by(|a, b| a.pos[1].total_cmp(&b.pos[1]))
            .unwrap();
        assert!((peak.pos[0] - 53.0).abs() <= 2.0, "{}", peak.pos[0]);
        // No scale word for the line to cross.
        assert!(!out.iter().any(|g| g.color == theme.gutter_text));
        // One sample is level across the whole well.
        draw(&mut out, &mut atlas, &[0.1]);
        let s = stroke(&out, line);
        assert!(s.iter().all(|g| g.pos[1] == s[0].pos[1]));
        assert_eq!(s.len(), 50);
        // Over the hot mark, its own colour.
        draw(&mut out, &mut atlas, &[0.9, 0.9]);
        assert!(stroke(&out, line).is_empty());
        assert_eq!(stroke(&out, hot).len(), 50);
        // Nothing read: the well alone.
        draw(&mut out, &mut atlas, &[]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn a_sparkline_scale_is_the_smallest_ceiling_over_its_peak() {
        assert_eq!(spark_ceiling(&[]), 0.25);
        assert_eq!(spark_ceiling(&[0.05, 0.2]), 0.25);
        assert_eq!(spark_ceiling(&[0.25]), 0.25);
        assert_eq!(spark_ceiling(&[0.1, 0.26]), 0.5);
        assert_eq!(spark_ceiling(&[0.5, 0.2]), 0.5);
        assert_eq!(spark_ceiling(&[0.51]), 1.0);
        assert_eq!(spark_ceiling(&[1.4]), 1.0);
    }

    #[test]
    fn messages_are_told_apart_by_their_wording() {
        assert_eq!(
            feedback_of("could not start zsh: denied"),
            Feedback::Failure
        );
        assert_eq!(feedback_of("Not committed: leak.txt:1"), Feedback::Failure);
        assert_eq!(
            feedback_of("this branch has no upstream to pull from"),
            Feedback::Failure
        );
        assert_eq!(feedback_of("pushed: main -> main"), Feedback::Success);
        assert_eq!(feedback_of("staged 3 files"), Feedback::Success);
        assert_eq!(feedback_of("Folder opened"), Feedback::Info);
        assert_eq!(feedback_of("Fetching…"), Feedback::Info);
        assert!(message_lasts("push failed") > message_lasts("saved"));
    }

    #[test]
    fn news_clears_when_the_scene_changes_and_a_failure_stays() {
        use std::time::Duration;
        for dismissal in [Dismissal::ModeSwitch, Dismissal::TabClosed] {
            assert!(message_clears_on(Feedback::Info, dismissal));
            assert!(message_clears_on(Feedback::Success, dismissal));
            assert!(!message_clears_on(Feedback::Failure, dismissal));
        }
        // Whoever set the message outranks its wording.
        assert_eq!(
            feedback_for(
                "saved notes.md",
                Some(("saved notes.md", Feedback::Failure))
            ),
            Feedback::Failure
        );
        assert_eq!(
            feedback_for(
                "saved notes.md",
                Some(("something else", Feedback::Failure))
            ),
            Feedback::Success
        );
        // Whole until the last moment, then thinning out, then gone.
        let lasts = Duration::from_secs(4);
        assert_eq!(message_alpha(Duration::ZERO, lasts), 1.0);
        assert_eq!(message_alpha(lasts - MESSAGE_FADE, lasts), 1.0);
        let half = message_alpha(lasts - MESSAGE_FADE / 2, lasts);
        assert!((half - 0.5).abs() < 0.01, "{half}");
        assert_eq!(message_alpha(lasts, lasts), 0.0);
        assert_eq!(message_alpha(lasts * 2, lasts), 0.0);
    }

    #[test]
    fn an_empty_state_centres_its_block_and_stacks_the_button_last() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let rect = Viewport {
            x: 40.0,
            y: 100.0,
            width: 600.0,
            height: 400.0,
        };
        let state = EmptyState::new(
            "No servers yet",
            "Add servers to mcp.json to list them here.",
        )
        .icon('\u{eb50}')
        .button("Open mcp.json", Some('\u{ea73}'));
        let laid = state.layout(&mut atlas, rect);
        // Centred: as much room above the block as below it.
        let above = laid.block.y - rect.y;
        let below = rect.y + rect.height - (laid.block.y + laid.block.height);
        assert!((above - below).abs() <= 1.0, "{above} above, {below} below");
        assert_eq!(laid.block.height, state.height(&mut atlas, rect.width));
        // Icon, title, hint, button, each under the one before.
        let icon = laid.icon.expect("an icon row");
        assert_eq!(icon.y, laid.block.y);
        assert_eq!(icon.width, icon.height);
        assert_eq!(icon.x + icon.width / 2.0, rect.x + rect.width / 2.0);
        assert!(laid.title.y >= icon.y + icon.height);
        let (_, hint) = laid.hint.last().expect("a hint line");
        assert_eq!(laid.hint.len(), 1);
        assert!(hint.y >= laid.title.y + laid.title.height);
        let button = laid.button.expect("a button");
        assert!(button.y >= hint.y + hint.height);
        assert_eq!(button.y + button.height, laid.block.y + laid.block.height);
        assert_eq!(button.height, UI_CONTROL);
        // Sized to its label and centred on the column.
        let centre = rect.x + rect.width * 0.5;
        assert!((button.x + button.width * 0.5 - centre).abs() <= 1.0);
        assert!(button.width < rect.width * 0.5);
        // The small variant has no icon row and is shorter by it.
        let small = EmptyState::new("No recent folders", "Folders you open will be listed here.");
        let small_h = small.height(&mut atlas, rect.width);
        let full_h = EmptyState::new("No recent folders", "Folders you open will be listed here.")
            .icon('\u{ea83}')
            .height(&mut atlas, rect.width);
        assert_eq!(full_h - small_h, UI_EMPTY_ICON + UI_GAP);
        assert!(small.layout(&mut atlas, rect).icon.is_none());
        // A narrow column wraps the hint rather than clipping it.
        let narrow = state.layout(&mut atlas, Viewport::new(200.0, 400.0));
        assert_eq!(narrow.hint.len(), 2);
        // In the flow of a list: a rect of its own height starts at its top.
        let flow = Viewport {
            height: full_h,
            ..rect
        };
        assert_eq!(
            EmptyState::new("No recent folders", "Folders you open will be listed here.")
                .icon('\u{ea83}')
                .layout(&mut atlas, flow)
                .block
                .y,
            rect.y
        );
    }

    #[test]
    fn a_segmented_control_runs_one_track_under_its_cells() {
        let cell = |x: f32| Viewport {
            x,
            y: 10.0,
            width: 50.0,
            height: UI_CONTROL,
        };
        let segments = [
            Segment::new(cell(100.0), "Older"),
            Segment::new(cell(150.0), "Newer"),
            Segment::new(cell(200.0), "All").on(true),
        ];
        let track = segmented_track(&segments).expect("a track");
        assert_eq!((track.x, track.width), (100.0, 150.0));
        assert_eq!((track.y, track.height), (10.0, UI_CONTROL));
        assert!(segmented_track(&[]).is_none());
        // Drawn: the track, then a hotspot per segment inside its cell.
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let mut out = Vec::new();
        begin_frame();
        push_segmented(&mut out, &mut atlas, &segments, &Theme::dark());
        let spots = hotspots();
        assert_eq!(spots.len(), 3);
        assert_eq!(spots[0].rect.x, 100.0 + UI_SEGMENT_INSET);
        assert_eq!(spots[0].rect.height, UI_CONTROL - UI_SEGMENT_INSET * 2.0);
    }

    #[test]
    fn a_disabled_primary_drops_the_accent_and_an_overlay_fades_in_once() {
        let theme = Theme::dark();
        let rect = Viewport::new(80.0, UI_CONTROL);
        set_pointer(None);
        let primary = Button::new(rect).tone(Tone::Primary).enabled(false);
        let secondary = Button::new(rect).tone(Tone::Secondary).enabled(false);
        assert_eq!(primary.colours(&theme), secondary.colours(&theme));
        assert_ne!(primary.colours(&theme).0[..3], theme.accent[..3]);
        // An overlay: thin on its first frame, whole after the fade, and
        // asking for frames only until then.
        take_animating();
        next_frame();
        let first = overlay_alpha(7);
        assert!(first < 1.0, "{first}");
        assert!(take_animating());
        std::thread::sleep(OVERLAY_FADE + std::time::Duration::from_millis(20));
        next_frame();
        assert_eq!(overlay_alpha(7), 1.0);
        assert!(!take_animating());
        // Gone for a frame, then back: it fades in again.
        next_frame();
        next_frame();
        assert!(overlay_alpha(7) < 1.0);
        take_animating();
        let mut out = vec![GlyphInstance::default(); 2];
        out[0].color = [1.0, 1.0, 1.0, 1.0];
        out[1].color = [1.0, 1.0, 1.0, 0.5];
        fade_from(&mut out, 1, 0.5);
        assert_eq!((out[0].color[3], out[1].color[3]), (1.0, 0.25));
    }

    #[test]
    fn the_last_hotspot_drawn_is_the_one_on_top() {
        begin_frame();
        let big = Viewport::new(100.0, 100.0);
        let small = Viewport {
            x: 10.0,
            y: 10.0,
            width: 10.0,
            height: 10.0,
        };
        hotspot(big, Cursor::Arrow, None);
        hotspot(small, Cursor::Pointing, Some("Refresh"));
        let spots = hotspots();
        assert_eq!(hotspot_at(&spots, 12.0, 12.0), Some(1));
        assert_eq!(hotspot_at(&spots, 50.0, 50.0), Some(0));
        assert_eq!(hotspot_at(&spots, 150.0, 50.0), None);
        begin_frame();
        assert!(hotspots().is_empty());
    }

    #[test]
    fn a_badge_stays_in_the_bottom_right_of_its_square() {
        // The usual faces, a larger UI face, whose labels are wider, and a
        // zoomed code face, whose cells and so whose glyph quads are.
        let atlases = [
            (Atlas::build("SF Mono", 13.0, 2.0), true),
            (Atlas::build_with_ui("SF Mono", 13.0, 20.0, 2.0), false),
            (Atlas::build_with_ui("SF Mono", 28.0, 13.0, 2.0), true),
        ];
        // An icon's square in the activity strip, which draws a hairline
        // one point wide along its right edge.
        let square = Viewport {
            x: 0.0,
            y: 94.0,
            width: 44.0,
            height: 44.0,
        };
        let (right, bottom) = (square.x + square.width, square.y + square.height);
        let middle = square.y + square.height * 0.5;
        let ground = [0.2, 0.4, 0.6, 1.0];
        for (mut atlas, usual_ui) in atlases {
            for theme in [Theme::dark(), Theme::light()] {
                let mut out = Vec::new();
                push_badge(&mut out, &mut atlas, square, 0, ground, &theme);
                assert!(out.is_empty(), "nothing to count, nothing drawn");
                let mut two_digits = 0.0;
                for count in [1, 9, 25, 99, 150] {
                    out.clear();
                    push_badge(&mut out, &mut atlas, square, count, ground, &theme);
                    for quad in &out {
                        let (x0, x1) = (quad.pos[0], quad.pos[0] + quad.size[0]);
                        assert!(x0 >= square.x, "{count}: starts at {x0}");
                        assert!(x1 <= right - 2.0, "{count}: ends at {x1}");
                    }
                    let ring = out.iter().find(|q| q.color == ground).expect("a ring");
                    let pill = out
                        .iter()
                        .find(|q| q.color == theme.accent)
                        .expect("a pill");
                    // Hung from the bottom right corner, the ring two
                    // points short of the hairline.
                    assert_eq!(ring.pos[0] + ring.size[0], right - BADGE_INSET);
                    assert_eq!(ring.pos[1] + ring.size[1], bottom - BADGE_INSET);
                    assert!(ring.pos[0] + ring.size[0] <= right - 1.0 - 2.0);
                    assert_eq!(ring.pos[0], pill.pos[0] - BADGE_RING);
                    assert_eq!(ring.size[0], pill.size[0] + BADGE_RING * 2.0);
                    // Never on the upper half of the glyph.
                    assert!(pill.pos[1] >= middle, "{count}: top {}", pill.pos[1]);
                    assert!(ring.pos[1] >= middle, "{count}: top {}", ring.pos[1]);
                    assert_eq!(pill.size[1], BADGE_HEIGHT);
                    if count < 10 {
                        assert_eq!(pill.size[0], pill.size[1], "{count}: round");
                    } else {
                        assert!(pill.size[0] > pill.size[1], "{count}: a pill");
                    }
                    if count == 99 {
                        two_digits = pill.size[0];
                    }
                    // The capped label is set smaller: at the usual UI size
                    // its pill is about 20 points, a little wider than two
                    // digits, so it hides about as much of the icon.
                    if count > 99 && usual_ui {
                        let width = pill.size[0];
                        assert!(width > two_digits, "99+ is {width} wide");
                        assert!(width <= two_digits + 3.0, "99+ is {width} wide");
                        assert!(width <= 20.0, "99+ is {width} wide");
                    }
                    // The label stays on the pill.
                    let labels = out
                        .iter()
                        .filter(|q| q.color != ground && q.pos != pill.pos);
                    for glyph in labels {
                        assert!(glyph.pos[0] >= pill.pos[0]);
                        assert!(glyph.pos[0] + glyph.size[0] <= pill.pos[0] + pill.size[0]);
                    }
                }
                // Past 99 the count stops growing the pill.
                let capped = out
                    .iter()
                    .find(|q| q.color == theme.accent)
                    .map(|q| q.size[0]);
                out.clear();
                push_badge(&mut out, &mut atlas, square, 12_345, ground, &theme);
                let huge = out
                    .iter()
                    .find(|q| q.color == theme.accent)
                    .map(|q| q.size[0]);
                assert_eq!(capped, huge);
            }
        }
    }

    // ---- labels that outgrow their control --------------------------------

    fn row(width: f32) -> Viewport {
        Viewport {
            x: 30.0,
            y: 100.0,
            width,
            height: 24.0,
        }
    }

    #[test]
    fn a_button_label_too_long_for_it_ends_in_an_ellipsis() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::dark();
        for width in [22.0, 40.0, 64.0, 96.0, 400.0] {
            let rect = Viewport {
                height: UI_CONTROL,
                ..row(width)
            };
            let buttons = [
                Button::new(rect).label("Create Pull Request"),
                Button::new(rect).label("Merge\u{2026}").menu(),
                Button::new(rect).label("Commit").icon(icons::CHECK),
                Button::new(rect)
                    .label("balcony-garden-planner")
                    .icon(icons::FOLDER_OUTLINE)
                    .menu(),
                Button::new(rect).label("Rename").hint("F2").leading(),
            ];
            for (n, button) in buttons.into_iter().enumerate() {
                let label = button.label;
                let mut out = Vec::new();
                take_cut_labels();
                begin_frame();
                button.draw(&mut out, &mut atlas, &theme);
                assert_eq!(
                    frame_faults(&out, rect),
                    Vec::<String>::new(),
                    "button {n} at {width}"
                );
                // A centred label that does not fit keeps a gap from the
                // button's edges instead of starting on one.
                // Too narrow for an icon and a chevron: the icon alone.
                if n == 3 && width < 40.0 {
                    assert_eq!(
                        out.iter()
                            .filter(|q| q.flags & crate::render::metal::ROUNDED == 0)
                            .count(),
                        1,
                        "one icon at {width}"
                    );
                }
                if n == 0 && (40.0..100.0).contains(&width) {
                    let ink = out
                        .iter()
                        .filter(|q| q.flags & crate::render::metal::ROUNDED == 0)
                        .map(|q| q.pos[0])
                        .fold(f32::INFINITY, f32::min);
                    assert!(ink >= rect.x + UI_GAP - 1.0, "{label} starts at {ink}");
                }
            }
        }
    }

    #[test]
    fn shortcuts_read_in_the_menu_order() {
        use key_mods::*;
        assert_eq!(shortcut_text(COMMAND | SHIFT, "O"), "\u{21e7}\u{2318}O");
        assert_eq!(shortcut_text(COMMAND | OPTION, "G"), "\u{2325}\u{2318}G");
        assert_eq!(
            shortcut_text(COMMAND | SHIFT | OPTION | CONTROL, "K"),
            "\u{2303}\u{2325}\u{21e7}\u{2318}K"
        );
        assert_eq!(shortcut_text(COMMAND, "="), "\u{2318}=");
    }

    #[test]
    fn a_disabled_button_is_neutral_whatever_its_tone() {
        for theme in [Theme::dark(), Theme::light()] {
            let primary = Button::new(row(100.0)).tone(Tone::Primary);
            let (on_fill, _) = primary.colours(&theme);
            let off = |tone| {
                Button::new(row(100.0))
                    .tone(tone)
                    .enabled(false)
                    .colours(&theme)
            };
            let (fill, ink) = off(Tone::Primary);
            assert_ne!(fill, on_fill, "a disabled primary is not the accent");
            assert_eq!(fill, theme.tab_hover, "the control's resting fill");
            assert_ne!(ink, theme.ink_on_solid());
            // One look for every filled tone; a ghost stays unfilled.
            assert_eq!(off(Tone::Secondary), (fill, ink));
            assert_eq!(off(Tone::Danger), (fill, ink));
            assert_eq!(off(Tone::Ghost).0[3], 0.0);
            // Readable: the label is not the faint gutter grey.
            assert!(ink[3] > 0.5);
        }
    }

    #[test]
    fn a_message_starts_with_a_capital_unless_it_starts_with_a_name() {
        assert_eq!(sentence_case("opened main.rs"), "Opened main.rs");
        assert_eq!(sentence_case("save failed: full"), "Save failed: full");
        assert_eq!(sentence_case("Folder opened"), "Folder opened");
        for kept in [
            "main.rs saved",
            "cc2e7b0 reverted",
            "crc was updated on disk",
            "src/main.rs: no match",
            "--force refused",
            "",
        ] {
            assert_eq!(sentence_case(kept), kept);
        }
    }

    #[test]
    fn a_heading_gives_way_to_its_count() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::dark();
        let colour = theme.status_text;
        for width in [60.0, 100.0, 116.0, 216.0] {
            let row = row(width);
            let mut out = Vec::new();
            take_cut_labels();
            push_section_heading(
                &mut out,
                &mut atlas,
                row,
                "Changed by agents",
                Some(1234),
                true,
                colour,
                &theme,
            );
            assert_eq!(
                frame_faults(&out, row),
                Vec::<String>::new(),
                "the heading at {width}"
            );
            // A row with no room for the count after the chevron goes
            // without it; any wider one has it, inside the row.
            let Some(pill) = out.iter().find(|q| q.color == theme.tab_hover) else {
                assert!(width < 100.0, "no count at {width}");
                continue;
            };
            assert!(pill.pos[0] + pill.size[0] <= row.x + row.width + 0.01);
            // The title's glyphs end before the pill starts.
            for glyph in out.iter().filter(|q| q.color == colour) {
                let end = glyph.pos[0] + glyph.size[0];
                assert!(
                    end <= pill.pos[0] || glyph.pos[0] >= pill.pos[0],
                    "the title runs under the count at {width}"
                );
            }
        }
        // Wide enough for all of it: the count follows the whole title.
        let row = row(400.0);
        let mut out = Vec::new();
        let title = push_counted_heading(
            &mut out,
            &mut atlas,
            row,
            "Changes",
            Some(3),
            colour,
            &theme,
        );
        // Set as given, in sentence case, not in capitals.
        assert_eq!(
            title,
            atlas
                .shape_prose("Changes", 13.0, Face::Bold)
                .unwrap()
                .caret_offset(usize::MAX)
        );
        let pill = out.iter().find(|q| q.color == theme.tab_hover).unwrap();
        assert_eq!(pill.pos[0], row.x + title + COUNT_GAP);
    }

    #[test]
    fn a_count_is_capped_and_stays_in_its_row() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let theme = Theme::dark();
        let row = row(80.0);
        let right = row.x + row.width;
        assert_eq!(
            count_width(&mut atlas, 1000),
            count_width(&mut atlas, 98_765)
        );
        assert!(count_width(&mut atlas, 999) <= count_width(&mut atlas, 1000));
        for x in [row.x - 20.0, row.x, right - 10.0, right + 40.0] {
            let mut out = Vec::new();
            take_cut_labels();
            let w = push_count(&mut out, &mut atlas, x, row, 98_765, &theme);
            assert_eq!(w, count_width(&mut atlas, 98_765));
            assert_eq!(frame_faults(&out, row), Vec::<String>::new(), "at {x}");
            assert_eq!(out[0].size[0], w);
        }
        // Where it fits, it is where it was asked to be.
        let mut out = Vec::new();
        push_count(&mut out, &mut atlas, row.x + 8.0, row, 7, &theme);
        assert_eq!(out[0].pos[0], row.x + 8.0);
        // A row narrower than the pill goes without it.
        out.clear();
        let narrow = Viewport { width: 12.0, ..row };
        assert_eq!(
            push_count(&mut out, &mut atlas, row.x, narrow, 7, &theme),
            0.0
        );
        assert!(out.is_empty());
    }

    #[test]
    fn a_counts_digits_sit_in_the_middle_of_its_pill() {
        let theme = Theme::dark();
        let fill = theme.diff_modified;
        let ink = theme.ink_on_solid();
        // The UI size the app uses, under a code size that grows the cell
        // the label is drawn from; and a larger UI size.
        for (mut atlas, sizes) in [
            (Atlas::build("SF Mono", 13.0, 2.0), "13/13"),
            (Atlas::build_with_ui("SF Mono", 20.0, 13.0, 2.0), "20/13"),
            (Atlas::build_with_ui("SF Mono", 13.0, 20.0, 2.0), "13/20"),
        ] {
            for count in [1, 4, 12, 98_765] {
                let row = row(120.0);
                let mut out = Vec::new();
                let w = push_count_solid(&mut out, &mut atlas, row.x, row, count, fill, &theme);
                let pill = out.iter().find(|q| q.color == fill).unwrap();
                let (top, bottom) = (pill.pos[1], pill.pos[1] + pill.size[1]);
                if count < 10 {
                    assert_eq!(w, pill.size[1], "one digit is a circle at {sizes}");
                }
                let (aw, ah) = (atlas.width as f32, atlas.height as f32);
                let (mut ink_top, mut ink_bottom) = (f32::MAX, f32::MIN);
                for quad in out.iter().filter(|q| q.color == ink) {
                    assert!(
                        quad.pos[1] >= top - 0.01 && quad.pos[1] + quad.size[1] <= bottom + 0.01,
                        "{count} at {sizes}: a glyph from {} to {} leaves the pill ({top} to {bottom})",
                        quad.pos[1],
                        quad.pos[1] + quad.size[1],
                    );
                    let (x0, x1) = ((quad.uv[0] * aw) as u32, (quad.uv[2] * aw) as u32);
                    let (y0, y1) = (quad.uv[1] * ah, quad.uv[3] * ah);
                    for y in y0 as u32..y1 as u32 {
                        let inked = (x0..x1)
                            .any(|x| atlas.pixels[((y * atlas.width + x) * 4 + 3) as usize] > 32);
                        if inked {
                            let at = |py: f32| quad.pos[1] + (py - y0) / (y1 - y0) * quad.size[1];
                            ink_top = ink_top.min(at(y as f32));
                            ink_bottom = ink_bottom.max(at(y as f32 + 1.0));
                        }
                    }
                }
                assert!(ink_top < ink_bottom, "{count} at {sizes}: no ink");
                // Clipping keeps a low digit inside the pill by cutting it
                // off: the ink itself has to clear both edges, evenly.
                let (above, below) = (ink_top - top, bottom - ink_bottom);
                assert!(
                    above >= 2.0 && below >= 2.0 && (above - below).abs() <= 1.0,
                    "{count} at {sizes}: {above} above the digits, {below} below"
                );
            }
        }
    }

    // ---- pills -----------------------------------------------------------

    #[test]
    fn a_solid_count_is_the_count_pill_in_another_colour() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        for theme in [Theme::dark(), Theme::light()] {
            let row = row(80.0);
            let (mut plain, mut solid) = (Vec::new(), Vec::new());
            let w = push_count(&mut plain, &mut atlas, row.x + 90.0, row, 4321, &theme);
            let fill = theme.diff_modified;
            let v = push_count_solid(
                &mut solid,
                &mut atlas,
                row.x + 90.0,
                row,
                4321,
                fill,
                &theme,
            );
            assert_eq!(w, v);
            assert_eq!(plain.len(), solid.len());
            for (a, b) in plain.iter().zip(&solid) {
                assert_eq!((a.pos, a.size), (b.pos, b.size));
            }
            assert_eq!(solid[0].color, fill);
            assert_eq!(solid[1].color, theme.ink_on_solid());
            assert!(solid[0].pos[0] + solid[0].size[0] <= row.x + row.width);
        }
    }

    #[test]
    fn a_tag_ends_where_its_row_does() {
        let mut atlas = Atlas::build("SF Mono", 13.0, 2.0);
        let colour = Theme::dark().diff_added;
        let label = "needs-a-second-look-before-planting";
        let whole = tag_width(&mut atlas, label);
        // Room for all of it: the whole word, as wide as it measures.
        let mut out = Vec::new();
        take_cut_labels();
        assert_eq!(
            push_tag(&mut out, &mut atlas, 30.0, row(400.0), label, colour),
            whole
        );
        assert_eq!(frame_faults(&out, row(400.0)), Vec::<String>::new());
        // Less room: a shorter pill with a cut word in it, inside the row.
        for width in [120.0, 72.0, 40.0] {
            let row = row(width);
            out.clear();
            let w = push_tag(&mut out, &mut atlas, row.x, row, label, colour);
            assert!(w > 0.0 && w <= width, "{w} in {width}");
            assert_eq!(frame_faults(&out, row), Vec::<String>::new(), "at {width}");
            let (cut, fit) = tag_fit(&mut atlas, label, width);
            assert_eq!(fit, w);
            assert!(cut.ends_with('\u{2026}'), "{cut}");
        }
        // No room for even the mark: nothing.
        out.clear();
        assert_eq!(
            push_tag(&mut out, &mut atlas, 30.0, row(12.0), label, colour),
            0.0
        );
        assert!(out.is_empty());
        // A neighbour that takes the end of the row is not drawn over: the
        // tag is given the row up to it.
        let state = ui_text_width(&mut atlas, "Draft");
        let row = row(110.0);
        let left = Viewport {
            width: row.width - state - UI_GAP,
            ..row
        };
        out.clear();
        let w = push_tag(&mut out, &mut atlas, left.x, left, "#123456789012", colour);
        assert!(left.x + w <= row.x + row.width - state - UI_GAP + 0.01);
    }

    /// The mark of a copy stays whole at the edges of what it is drawn in.
    #[test]
    fn a_copy_mark_is_a_plus_on_a_disc_kept_inside_its_bounds() {
        let theme = Theme::dark();
        let window = Viewport {
            x: 0.0,
            y: 0.0,
            width: 600.0,
            height: 400.0,
        };
        for at in [(300.4, 200.6), (0.0, 0.0), (700.0, 500.0), (-20.0, 399.0)] {
            let mut out = Vec::new();
            push_copy_mark(&mut out, at, window, theme.palette_background, &theme);
            // The ring, the disc, and the two bars of the plus.
            assert_eq!(out.len(), 4, "at {at:?}");
            assert_eq!(frame_faults(&out, window), Vec::<String>::new());
            for quad in &out {
                assert!(quad.pos[1] >= 0.0 && quad.pos[1] + quad.size[1] <= 400.0);
                // Every edge on a whole or a half point: nothing blurred
                // on a display of two pixels to the point.
                for edge in [quad.pos[0], quad.pos[1], quad.size[0], quad.size[1]] {
                    assert_eq!((edge * 2.0).fract(), 0.0, "{quad:?}");
                }
            }
            // The disc is the accent's, and the plus is centred on it.
            assert_eq!(out[1].color, theme.accent);
            assert_eq!(out[1].size, [COPY_MARK, COPY_MARK]);
            let centre = |quad: &GlyphInstance| {
                (
                    quad.pos[0] + quad.size[0] * 0.5,
                    quad.pos[1] + quad.size[1] * 0.5,
                )
            };
            assert_eq!(centre(&out[2]), centre(&out[1]));
            assert_eq!(centre(&out[3]), centre(&out[1]));
        }
        // No room for it: nothing, not a mark cut by the edge.
        let mut out = Vec::new();
        let sliver = Viewport {
            height: 10.0,
            ..window
        };
        push_copy_mark(
            &mut out,
            (50.0, 5.0),
            sliver,
            theme.palette_background,
            &theme,
        );
        assert!(out.is_empty());
    }
}
