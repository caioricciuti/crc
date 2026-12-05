//! The steps of a run as a timeline: in the order of the flow, a loop's
//! steps under a line for each pass, and the steps that may run at once,
//! those that need the same depth of steps before them, marked as one group.
//!
//! The depth of each step is worked out from the flow's own `needs`, as the
//! run's definition has them; the runner decides what runs, not this.

use super::page::{Pen, STEP, status_colour, took};
use super::{Action, LINE};
use crate::flow::api::StepLine;
use crate::flow::state::{Key, Status};
use crate::project::icons;
use crate::render::layout::{self, Viewport};
use std::collections::HashMap;

/// For each step by its id: the step or loop of the flow it is part of, and
/// how many steps or loops at the most come before that one, one needing
/// the next.
pub type Levels = HashMap<String, (String, u32)>;

/// A loop's pass, and a group of steps that may run at once, above them.
const HEADER: f32 = 24.0;
/// How far a loop's steps, and a group's, sit in from the rail.
const INDENT: f32 = 16.0;
/// Where the rail runs, from the column's left edge.
const RAIL: f32 = 14.0;

/// The levels of the steps of `nodes`, a flow's steps and loops.
pub fn levels(nodes: &[crate::flow::def::Node]) -> Levels {
    let mut at: HashMap<&str, u32> = HashMap::new();
    // A flow that parsed has no circle; one that had still ends here.
    for _ in 0..=nodes.len() {
        let mut moved = false;
        for node in nodes {
            let level = (node.needs().iter())
                .filter_map(|id| at.get(id.as_str()))
                .map(|l| l + 1)
                .max()
                .unwrap_or(0);
            if at.insert(node.id(), level) != Some(level) {
                moved = true;
            }
        }
        if !moved {
            break;
        }
    }
    let mut levels = Levels::new();
    for node in nodes {
        let level = at.get(node.id()).copied().unwrap_or(0);
        for step in node.steps() {
            levels.insert(step.id.clone(), (node.id().to_owned(), level));
        }
    }
    levels
}

/// One line of the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    /// So many steps or loops that may run at once follow.
    Together(usize),
    /// The pass of a loop that the step at this place on the page begins.
    Pass(usize),
    /// The step at this place on the page.
    Step(usize),
}

impl Entry {
    fn height(self) -> f32 {
        match self {
            Entry::Step(_) => STEP,
            _ => HEADER,
        }
    }
}

/// The timeline's lines, each with whether it is in a group that runs at
/// once, and the steps' places on the page in the order shown.
#[derive(Debug, Default, PartialEq)]
pub struct Plan {
    pub entries: Vec<(Entry, bool)>,
    pub order: Vec<usize>,
}

/// The steps by level, a loop's passes kept together, each level in the
/// order the page has them. Without the level of every step, the page's
/// order as it is, and nothing marked as at once.
pub fn plan(steps: &[StepLine], levels: &Levels) -> Plan {
    let known = steps.iter().all(|s| levels.contains_key(&s.key.step));
    // Each step or loop of the flow, with its steps on the page.
    let mut units: Vec<(String, u32, Vec<usize>)> = Vec::new();
    for (n, step) in steps.iter().enumerate() {
        let (unit, level) = match levels.get(&step.key.step) {
            Some((unit, level)) if known => (unit.clone(), *level),
            _ => (format!("{n}"), n as u32),
        };
        match units.iter_mut().find(|(u, _, _)| *u == unit) {
            Some((_, _, of)) => of.push(n),
            None => units.push((unit, level, vec![n])),
        }
    }
    units.sort_by_key(|(_, level, _)| *level);
    let mut plan = Plan::default();
    let mut at = 0;
    while at < units.len() {
        let level = units[at].1;
        let count = units[at..].iter().take_while(|u| u.1 == level).count();
        let together = count > 1;
        if together {
            plan.entries.push((Entry::Together(count), true));
        }
        for (_, _, of) in &units[at..at + count] {
            for &n in of {
                if steps[n].round.is_some() {
                    plan.entries.push((Entry::Pass(n), together));
                }
                plan.entries.push((Entry::Step(n), together));
                plan.order.push(n);
            }
        }
        at += count;
    }
    plan
}

/// The height the timeline takes, its title and the decision's line too.
pub fn height(plan: &Plan, gate: bool) -> f32 {
    let lines: f32 = plan.entries.iter().map(|(e, _)| e.height()).sum();
    LINE + 4.0 + if gate { STEP + 8.0 } else { 0.0 } + lines
}

/// What the timeline shows as chosen: the decision, or a step.
pub enum Chosen<'a> {
    Gate,
    Step(Option<&'a Key>),
}

/// Draws the timeline from `y`. Where it ends, and where each step's row
/// is, by its place on the page.
pub fn draw(
    pen: &mut Pen,
    y: f32,
    steps: &[StepLine],
    plan: &Plan,
    gate: Option<&str>,
    chosen: Chosen,
    now: i64,
) -> (f32, Vec<(usize, f32)>) {
    let theme = pen.theme;
    let mut y = pen.title(y, "Steps");
    if let Some(headline) = gate {
        let row = pen.row(y, STEP);
        if pen.shows(y, STEP) {
            let on = matches!(chosen, Chosen::Gate);
            if on {
                layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.sidebar_selected);
            } else if layout::hovered(row) {
                layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.row_hover);
            }
            let mark = Viewport {
                x: row.x + RAIL - layout::ROW_MARK * 0.5,
                width: layout::ROW_MARK,
                ..row
            };
            layout::push_icon_scaled(
                pen.out,
                pen.atlas,
                mark,
                icons::WARNING,
                theme.diff_modified,
                0.85,
            );
            let text = Viewport {
                x: row.x + RAIL * 2.0 + 4.0,
                width: (row.width - RAIL * 2.0 - 12.0).max(0.0),
                ..row
            };
            layout::push_ui_text_elided(pen.out, pen.atlas, text, headline, theme.text);
        }
        pen.hit(row, Action::Gate, None);
        y += STEP + 8.0;
    }
    let chosen = match chosen {
        Chosen::Step(key) => key,
        Chosen::Gate => None,
    };
    let behind = pen.out.len();
    let mut rows = Vec::new();
    // The rail runs from the first step's mark to the last's.
    let mut ends: Option<(f32, f32)> = None;
    let rail = pen.x + RAIL;
    let mut group: Option<f32> = None;
    for (n, (entry, together)) in plan.entries.iter().enumerate() {
        let height = entry.height();
        let inset = if *together { INDENT } else { 0.0 };
        match *entry {
            Entry::Together(count) => {
                if pen.shows(y, height) {
                    let said = format!("{count} at once");
                    let row = Viewport {
                        x: rail + INDENT + 4.0,
                        y: y + 4.0,
                        width: (pen.width - RAIL - INDENT - 12.0).max(0.0),
                        height: height - 4.0,
                    };
                    layout::push_ui_text_elided(pen.out, pen.atlas, row, &said, theme.status_text);
                }
                group = Some(y + height * 0.5 + 2.0);
            }
            Entry::Pass(at) => {
                let step = &steps[at];
                if let Some(round) = &step.round
                    && pen.shows(y, height)
                {
                    // How the loop stands is said on its last pass.
                    let last = !steps.iter().any(|s| {
                        s.round.as_ref().is_some_and(|r| r.id == round.id)
                            && s.key.pass > step.key.pass
                    });
                    let mut said = format!(
                        "{} \u{b7} pass {} of {}",
                        round.id, step.key.pass, round.passes
                    );
                    if last && !round.word.is_empty() {
                        said = format!("{said} \u{b7} {}", round.word);
                    }
                    let x = rail + inset + INDENT + 4.0;
                    let row = Viewport {
                        x,
                        y: y + 4.0,
                        width: (pen.x + pen.width - x - 8.0).max(0.0),
                        height: height - 4.0,
                    };
                    layout::push_ui_text_elided(pen.out, pen.atlas, row, &said, theme.status_text);
                }
            }
            Entry::Step(at) => {
                let step = &steps[at];
                let row = pen.row(y, STEP);
                let centre = y + STEP * 0.5;
                ends = Some((ends.map_or(centre, |e| e.0), centre));
                if pen.shows(y, STEP) {
                    let indent = inset + if step.key.pass > 0 { INDENT } else { 0.0 };
                    step_row(pen, row, indent, step, chosen == Some(&step.key), now);
                }
                pen.hit(row, Action::Step(at), None);
                rows.push((at, y));
            }
        }
        y += height;
        // A group ends at its last step: a line beside its steps.
        let ends_group = plan.entries.get(n + 1).is_none_or(|(_, t)| !t);
        if *together
            && ends_group
            && let Some(from) = group.take()
        {
            let line = Viewport {
                x: rail + INDENT * 0.5 + 2.0,
                y: from,
                width: 2.0,
                height: (y - STEP * 0.5 - from).max(0.0),
            };
            if pen.shows(line.y, line.height) {
                let ink = layout::faded(theme.status_text, 0.45);
                layout::push_rounded_rect(pen.out, line, 1.0, ink);
            }
        }
    }
    if let Some((from, to)) = ends
        && to > from
        && pen.shows(from, to - from)
    {
        // Under the marks, which are drawn over it.
        let line = Viewport {
            x: rail - 0.5,
            y: from,
            width: 1.0,
            height: to - from,
        };
        let at = pen.out.len();
        layout::push_rect(
            pen.out,
            pen.atlas,
            [line.x, line.y],
            [line.width, line.height],
            theme.hairline,
        );
        // Behind every row: the first thing the steps drew.
        let quad = pen.out.remove(at);
        pen.out.insert(behind, quad);
    }
    (y + 20.0, rows)
}

fn step_row(pen: &mut Pen, row: Viewport, indent: f32, step: &StepLine, chosen: bool, now: i64) {
    let theme = pen.theme;
    if chosen {
        layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.sidebar_selected);
    } else if layout::hovered(row) {
        layout::push_rounded_rect(pen.out, row, layout::UI_RADIUS, theme.row_hover);
    }
    let colour = status_colour(&step.status, theme);
    // On the rail, cut out of it by the ground it sits on.
    let centre = row.x + RAIL;
    let ground = if chosen {
        theme.sidebar_selected
    } else {
        theme.tab_active
    };
    let ring = Viewport {
        x: centre - 6.0,
        y: row.y + row.height * 0.5 - 6.0,
        width: 12.0,
        height: 12.0,
    };
    // Over a row's own fill the rail is hidden already.
    if !chosen && !layout::hovered(row) {
        layout::push_rounded_rect(pen.out, ring, 6.0, ground);
    }
    let dot = match step.status {
        Status::Pending | Status::Skipped => 0.0,
        _ => 1.0,
    };
    let mark = Viewport {
        x: centre - 4.0,
        y: row.y + row.height * 0.5 - 4.0,
        width: 8.0,
        height: 8.0,
    };
    if dot > 0.0 {
        layout::push_rounded_rect(pen.out, mark, 4.0, colour);
    } else {
        // Not run: a ring, the step still to come or passed over.
        layout::push_rounded_rect(pen.out, mark, 4.0, colour);
        let hole = Viewport {
            x: mark.x + 1.5,
            y: mark.y + 1.5,
            width: 5.0,
            height: 5.0,
        };
        let inside = if chosen {
            theme.sidebar_selected
        } else {
            ground
        };
        layout::push_rounded_rect(pen.out, hole, 2.5, inside);
    }
    // What it is called and how it stands are never cut; who did it gives
    // way first, then how long it took.
    let mut x = row.x + RAIL * 2.0 + 4.0 + indent;
    let end = row.x + row.width - 10.0;
    let name = step.key.step.as_str();
    let name_w = layout::ui_text_width(pen.atlas, name).min((end - x).max(0.0));
    let text = Viewport {
        x,
        width: name_w,
        ..row
    };
    layout::push_ui_text_elided(pen.out, pen.atlas, text, name, theme.text);
    x += name_w + 8.0;
    let tag = Viewport {
        width: (end - x).max(0.0),
        ..row
    };
    x += layout::push_tag(
        pen.out,
        pen.atlas,
        x,
        Viewport { x, ..tag },
        step.status.word(),
        colour,
    );
    x += 10.0;
    let mut time = took(step, now);
    if step.attempts > 1 {
        time = format!("{time} \u{b7} {} attempts", step.attempts);
    }
    let time = time.trim_start_matches(" \u{b7} ");
    let time_w = layout::ui_text_width(pen.atlas, time);
    if x + time_w <= end {
        let right = Viewport {
            x,
            width: (end - x).max(0.0),
            ..row
        };
        layout::push_ui_text_right(pen.out, pen.atlas, right, time, theme.gutter_text);
        let who = Viewport {
            x,
            width: (end - time_w - 12.0 - x).max(0.0),
            ..row
        };
        layout::push_ui_text_elided(pen.out, pen.atlas, who, &step.who, theme.gutter_text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::api::Round;

    fn line(step: &str, pass: u32, round: bool) -> StepLine {
        StepLine {
            key: Key::new(step, pass),
            round: round.then(|| Round {
                id: "rounds".into(),
                passes: 2,
                word: String::new(),
            }),
            status: Status::Succeeded,
            who: String::new(),
            attempts: 1,
            began: None,
            ended: None,
        }
    }

    #[test]
    fn steps_that_need_as_much_before_them_are_one_group() {
        let flow = crate::flow::def::parse(
            "version = 1\nname = \"wide\"\n\
             [[step]]\nid = \"build\"\nkind = \"shell\"\nrun = [\"true\"]\n\
             [[step]]\nid = \"lint\"\nkind = \"shell\"\nneeds = [\"build\"]\nrun = [\"true\"]\n\
             [[loop]]\nid = \"rounds\"\nneeds = [\"build\"]\nmax = 2\nuntil = \"steps.review.status == 'skipped'\"\n\
             [[loop.step]]\nid = \"review\"\nkind = \"shell\"\nrun = [\"true\"]\n\
             [[step]]\nid = \"keep\"\nkind = \"shell\"\nneeds = [\"lint\", \"rounds\"]\nrun = [\"true\"]\n\
             [[step]]\nid = \"late\"\nkind = \"shell\"\nrun = [\"true\"]\n",
        )
        .expect("the flow");
        let levels = levels(&flow.nodes);
        assert_eq!(levels["review"], ("rounds".into(), 1));
        assert_eq!(levels["keep"], ("keep".into(), 2));
        assert_eq!(levels["late"], ("late".into(), 0));
        // As the page has them: in the order of the file, after all they need.
        let steps = [
            line("build", 0, false),
            line("lint", 0, false),
            line("review", 1, true),
            line("review", 2, true),
            line("keep", 0, false),
            line("late", 0, false),
        ];
        let plan = plan(&steps, &levels);
        use Entry::*;
        assert_eq!(
            plan.entries,
            [
                (Together(2), true),
                (Step(0), true),
                (Step(5), true),
                (Together(2), true),
                (Step(1), true),
                (Pass(2), true),
                (Step(2), true),
                (Pass(3), true),
                (Step(3), true),
                (Step(4), false),
            ]
        );
        assert_eq!(plan.order, [0, 5, 1, 2, 3, 4]);
        // Without the levels, the page's order and nothing at once.
        let plain = super::plan(&steps, &Levels::new());
        assert_eq!(plain.order, [0, 1, 2, 3, 4, 5]);
        assert!(plain.entries.iter().all(|(_, t)| !t));
    }
}
