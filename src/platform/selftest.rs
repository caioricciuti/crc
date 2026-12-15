//! A script of input events, played into the real window.
//!
//! Everything in `window.rs` sits behind AppKit, where a unit test cannot go,
//! and that is where the bugs have been: a green suite sat on top of clicks
//! that landed two rows low. This is the way in. Set `CRC_SELFTEST` to a
//! script and the app plays it after launch, as real `NSEvent`s sent through
//! the window's own `sendEvent:`, so they take the path a person's keys and
//! clicks take: the responder chain, `keyDown:`, the input system, hit
//! testing. Then it writes down what it sees.
//!
//! One command per line, `#` for comments:
//!
//! ```text
//! key <code> [mods] [chars]   a key press; mods are any of cmd,shift,opt,ctrl
//!                             or `-`; chars is what the key types, if anything
//! text <string>               one key press per character of <string>
//! click <x> <y> [count]       a left click at a point in the view, in points
//! click @<region> [count]     a left click on the centre of a named region
//!                             of the last frame (`sidebar.action.0`,
//!                             `tab.close.1`, `response.segment.2`)
//! down <x> <y> [count]        press and hold, for a drag that follows
//! clickin @<region> <dx> <dy> [count] [mods]
//!                             a click at an offset from a region's top-left
//!                             corner, with modifiers as for `key`
//! down @<region>              press and hold on the centre of a region
//! movein @<region> <dx> <dy> [mods]
//!                             the pointer moved, no button down, to an
//!                             offset into a region, with modifiers held
//! flags <mods>                the modifiers held changed, the pointer still
//! drag <x> <y>                a drag to a point, mouse still down
//! dragby <dx> <dy>            a drag to a point relative to the press
//! up <x> <y>                  release
//! upby <dx> <dy>              release relative to the press
//! clickat|downat|dragat|upat @<region> <fx> <fy> [mods]
//!                             a click, press, drag or release at a fraction
//!                             of a region's width and height, with modifiers
//!                             as for `key`; `cell.<line>.<column>` is a cell
//!                             of the text, line from 1, column from 0
//! menuat @<region> <fx> <fy>  a right-click there, as far as the menu it
//!                             would open: the next dump's `message:` lists
//!                             the menu's enabled items
//! trackpad <x> <y> <dy> [dx]  a trackpad scroll of <dy> (and <dx>) points at
//!                             a point; negative moves the text up or left
//! wheelat @<region> <fx> <fy> <dy>
//!                             a trackpad scroll of <dy> points at a fraction
//!                             of a region, as for `clickat`
//! resize <width> <height>     resize the native window in points
//! touch <file>                create a file without notifying the project UI
//! write <file> <text>         overwrite a file, as another program would
//! pasteboard <file>[|<file>]  put files on the clipboard as a copy in
//!                             another app does: their URLs and nothing else
//! dragfiles <file>[|<file>]   the files a drag from another app carries,
//!                             for the `dragover` and `dropat` after it
//! dragtext <text>             text carried by such a drag instead
//! dragover|dropat @<region> <fx> <fy>
//!                             that drag over a point, or let go there,
//!                             placed as for `clickat`; the next dump's
//!                             `file_drag:` says what the window answered
//! dragout                     that drag leaves the window
//! dump <file>                 write the state of the active document
//! project-folder <n>          choose the Nth Agents folder in the project menu
//! action <selector>           a menu item's action sent to the view, as
//!                             choosing the item does: for the items of a
//!                             context menu, which have no key
//! fade <ms>                   hold File History's fade <ms> in, for frames
//! quit
//! ```
//!
//! Key codes are the hardware ones (`kVK_*`), since that is what the input
//! system reads to decide what a dead key is. This module is only the
//! parsing and the report; the part that touches AppKit is in `window.rs`.

use crate::text::buffer::Buffer;

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Key {
        code: u16,
        mods: Mods,
        chars: String,
    },
    Click {
        x: f64,
        y: f64,
        count: isize,
    },
    /// A click on a named region, resolved against the frame when it runs.
    ClickNamed {
        name: String,
        count: isize,
    },
    Down {
        x: f64,
        y: f64,
        count: isize,
    },
    /// A click at an offset into a named region, with modifiers.
    ClickIn {
        name: String,
        dx: f64,
        dy: f64,
        count: isize,
        mods: Mods,
    },
    /// A press on a named region, resolved when it runs.
    DownNamed {
        name: String,
    },
    /// The pointer moved to an offset into a named region, with modifiers.
    MoveIn {
        name: String,
        dx: f64,
        dy: f64,
        mods: Mods,
    },
    /// The modifiers held changed, the pointer where it last moved.
    Flags(Mods),
    /// A drag or release relative to where the last press was.
    DragBy {
        dx: f64,
        dy: f64,
    },
    UpBy {
        dx: f64,
        dy: f64,
    },
    /// A click, press, drag or release at a fraction of a named region's
    /// width and height, resolved when it runs: `0 0.5` is the middle of
    /// its left edge, `1 0.5` of its right, kept just inside it. With
    /// modifiers held.
    At {
        mouse: Mouse,
        name: String,
        fx: f64,
        fy: f64,
        mods: Mods,
    },
    Drag {
        x: f64,
        y: f64,
    },
    Up {
        x: f64,
        y: f64,
    },
    Resize {
        width: f64,
        height: f64,
    },
    Touch(String),
    Write(String, String),
    /// Files put on the clipboard as another app's copy leaves them.
    Pasteboard(Vec<String>),
    /// The files a drag from another app carries: what [`Mouse::Over`] and
    /// [`Mouse::Drop`] play, on a pasteboard of the instance's own.
    DragFiles(Vec<String>),
    /// Text carried by such a drag instead of files.
    DragText(String),
    /// That drag leaves the window without a drop.
    DragOut,
    /// A mouse-wheel delta in notches, as `scrollingDeltaY` reports them.
    /// Only the palette is driven this way.
    Wheel(f64),
    /// A trackpad scroll at a point, `dy` in points as `scrollingDeltaY`
    /// reports them with precise deltas: positive moves the text down.
    /// `dx` likewise sideways, positive moving the text right.
    Trackpad {
        x: f64,
        y: f64,
        dy: f64,
        dx: f64,
    },
    /// A trackpad scroll at a fraction of a named region, as [`Step::At`]
    /// places a click.
    WheelAt {
        name: String,
        fx: f64,
        fy: f64,
        dy: f64,
    },
    Dump(String),
    /// The window's frame, drawn again offscreen, as a BMP at this path.
    Frame(String),
    /// Holds the fade of the last step through File History this many
    /// milliseconds in, so a frame can show it there.
    Fade(u64),
    /// A real panic, so the crash hook and recovery run end to end.
    Panic,
    Wait(u64),
    /// Waits without blocking: the run loop keeps turning, so work that
    /// answers through it (WebKit above all) gets its answers in.
    Idle(u64),
    /// Poll the Git worker for up to this many turns of the event loop.
    WaitGit(u32),
    /// Evaluates an expression in the preview page; the next dump's
    /// `preview:` line carries the answer.
    WebJs(String),
    /// crc as the active app with its window in sight (`front on`), or
    /// behind another app (`front off`); a test instance is never really
    /// either, and counts as in front until this says.
    Front(bool),
    /// The menu bar item's menu, made as it opens, and its Nth workspace
    /// row (from 1) chosen. A test instance has no item; this is its path.
    MenuBar(usize),
    ProjectFolder(usize),
    /// A new session asked for as a phone client asks, in the Nth
    /// workspace of the list (from 1): an agent, or with `shell` after
    /// the number a plain terminal. The answer is the next dump's
    /// `message:`. A test instance has no phone server; this is its path.
    PhoneNew(usize, crate::phone::Kind),
    /// A menu item's action, by its selector, sent to the view as choosing
    /// the item does. A context menu's items have no key to send instead.
    Action(String),
    /// A notification of the Nth session (from 1) answered, through the
    /// path the system's callback takes: a reply with the text, or a
    /// click without. A test instance posts none; this is its path.
    Notify(usize, Option<String>),
    /// The same, for the Nth run of the flows list: a click, or a reply,
    /// which must decide nothing.
    NotifyFlow(usize, Option<String>),
    /// Holds the state, as a caller up the stack would, and drives the entry
    /// points AppKit can re-enter through: each must skip, none may abort.
    Reenter,
    Quit,
}

/// What an [`Step::At`] does with the left button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mouse {
    Click,
    Down,
    Drag,
    Up,
    /// The right button: the context menu is made, not shown.
    Menu,
    /// No button of ours: a drag from another app is over the point.
    Over,
    /// That drag let go at the point.
    Drop,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mods {
    pub command: bool,
    pub shift: bool,
    pub option: bool,
    pub control: bool,
}

impl Mods {
    /// `cmd,shift`, `opt` or `-` for none.
    fn parse(spec: &str) -> Option<Mods> {
        let mut mods = Mods::default();
        for name in spec.split(',') {
            match name {
                "cmd" => mods.command = true,
                "shift" => mods.shift = true,
                "opt" => mods.option = true,
                "ctrl" => mods.control = true,
                "-" | "" => {}
                _ => return None,
            }
        }
        Some(mods)
    }
}

/// Hardware key codes for the characters `text` knows how to type, on any
/// ANSI layout. Letters, digits, space and a little punctuation: enough to
/// write a test, not a keyboard driver.
fn key_for(ch: char) -> Option<(u16, bool)> {
    const LETTERS: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u16; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    Some(match ch {
        'a'..='z' => (LETTERS[ch as usize - 'a' as usize], false),
        'A'..='Z' => (LETTERS[ch as usize - 'A' as usize], true),
        '0'..='9' => (DIGITS[ch as usize - '0' as usize], false),
        ' ' => (49, false),
        '.' => (47, false),
        '>' => (47, true),
        '/' => (44, false),
        ':' => (41, true),
        ',' => (43, false),
        '<' => (43, true),
        '!' => (18, true),
        ';' => (41, false),
        '=' => (24, false),
        '-' => (27, false),
        '(' => (25, true),
        ')' => (29, true),
        '@' => (19, true),
        '*' => (28, true),
        '#' => (20, true),
        '$' => (21, true),
        '_' => (27, true),
        '{' => (33, true),
        '}' => (30, true),
        '\'' => (39, false),
        '"' => (39, true),
        _ => return None,
    })
}

/// The words after a step's command, read in order.
struct Args<'a>(std::iter::Peekable<std::str::SplitWhitespace<'a>>);

impl<'a> Args<'a> {
    fn word(&mut self) -> Option<&'a str> {
        self.0.next()
    }

    fn num(&mut self) -> Option<f64> {
        self.word().and_then(|w| w.parse().ok())
    }

    /// A number if the next word is one; otherwise nothing is taken.
    fn opt_num(&mut self) -> Option<f64> {
        let value = self.0.peek()?.parse().ok()?;
        self.0.next();
        Some(value)
    }

    fn done(&mut self) -> bool {
        self.0.peek().is_none()
    }
}

/// Parses a script. A line that does not parse is an error with its number,
/// because a test that silently skips a step passes for the wrong reason.
pub fn parse(script: &str) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    for (n, line) in script.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let bad = || format!("line {}: cannot read {line:?}", n + 1);
        let (command, rest) = line.split_once(' ').unwrap_or((line, ""));
        // A region name comes first, after an `@`.
        let mut args = Args(
            rest.strip_prefix('@')
                .unwrap_or(rest)
                .split_whitespace()
                .peekable(),
        );
        // Steps that take only numbers and names; anything left over is an
        // error, so a mistyped modifier cannot pass as nothing.
        let step = match command {
            "key" => {
                let code = args.word().and_then(|w| w.parse().ok()).ok_or_else(bad)?;
                let mods = Mods::parse(args.word().unwrap_or("-")).ok_or_else(bad)?;
                let chars = args.word().unwrap_or("").to_string();
                Some(Step::Key { code, mods, chars })
            }
            "click" if rest.starts_with('@') => {
                let name = args.word().ok_or_else(bad)?.to_string();
                let count = args.opt_num().map_or(1, |c| c as isize);
                Some(Step::ClickNamed { name, count })
            }
            "click" => {
                let (x, y) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let count = args.opt_num().map_or(1, |c| c as isize);
                Some(Step::Click { x, y, count })
            }
            "clickin" if rest.starts_with('@') => {
                let name = args.word().ok_or_else(bad)?.to_string();
                let (dx, dy) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let count = args.opt_num().map_or(1, |c| c as isize);
                let mods = Mods::parse(args.word().unwrap_or("-")).ok_or_else(bad)?;
                Some(Step::ClickIn {
                    name,
                    dx,
                    dy,
                    count,
                    mods,
                })
            }
            "movein" if rest.starts_with('@') => {
                let name = args.word().ok_or_else(bad)?.to_string();
                let (dx, dy) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let mods = Mods::parse(args.word().unwrap_or("-")).ok_or_else(bad)?;
                Some(Step::MoveIn { name, dx, dy, mods })
            }
            "flags" => Some(Step::Flags(
                Mods::parse(args.word().unwrap_or("-")).ok_or_else(bad)?,
            )),
            "down" if rest.starts_with('@') => Some(Step::DownNamed {
                name: args.word().ok_or_else(bad)?.to_string(),
            }),
            "dragby" => Some(Step::DragBy {
                dx: args.num().ok_or_else(bad)?,
                dy: args.num().ok_or_else(bad)?,
            }),
            "upby" => Some(Step::UpBy {
                dx: args.num().ok_or_else(bad)?,
                dy: args.num().ok_or_else(bad)?,
            }),
            "clickat" | "downat" | "dragat" | "upat" | "menuat" | "dragover" | "dropat"
                if rest.starts_with('@') =>
            {
                let mouse = match command {
                    "clickat" => Mouse::Click,
                    "downat" => Mouse::Down,
                    "dragat" => Mouse::Drag,
                    "menuat" => Mouse::Menu,
                    "dragover" => Mouse::Over,
                    "dropat" => Mouse::Drop,
                    _ => Mouse::Up,
                };
                let name = args.word().ok_or_else(bad)?.to_string();
                let (fx, fy) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let mods = Mods::parse(args.word().unwrap_or("-")).ok_or_else(bad)?;
                Some(Step::At {
                    mouse,
                    name,
                    fx,
                    fy,
                    mods,
                })
            }
            "wheelat" if rest.starts_with('@') => {
                let name = args.word().ok_or_else(bad)?.to_string();
                let (fx, fy) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let dy = args.num().ok_or_else(bad)?;
                Some(Step::WheelAt { name, fx, fy, dy })
            }
            "down" => {
                let (x, y) = (args.num().ok_or_else(bad)?, args.num().ok_or_else(bad)?);
                let count = args.opt_num().map_or(1, |c| c as isize);
                Some(Step::Down { x, y, count })
            }
            "drag" => Some(Step::Drag {
                x: args.num().ok_or_else(bad)?,
                y: args.num().ok_or_else(bad)?,
            }),
            "up" => Some(Step::Up {
                x: args.num().ok_or_else(bad)?,
                y: args.num().ok_or_else(bad)?,
            }),
            "resize" => Some(Step::Resize {
                width: args.num().ok_or_else(bad)?,
                height: args.num().ok_or_else(bad)?,
            }),
            "trackpad" => Some(Step::Trackpad {
                x: args.num().ok_or_else(bad)?,
                y: args.num().ok_or_else(bad)?,
                dy: args.num().ok_or_else(bad)?,
                dx: args.opt_num().unwrap_or(0.0),
            }),
            _ => None,
        };
        if let Some(step) = step {
            if !args.done() {
                return Err(bad());
            }
            steps.push(step);
            continue;
        }
        match command {
            "text" => {
                for ch in rest.chars() {
                    let (code, shift) = key_for(ch).ok_or_else(bad)?;
                    steps.push(Step::Key {
                        code,
                        mods: Mods {
                            shift,
                            ..Mods::default()
                        },
                        chars: ch.to_string(),
                    });
                }
            }
            "touch" if !rest.is_empty() => steps.push(Step::Touch(rest.to_string())),
            "write" if !rest.is_empty() => {
                let (file, text) = rest.split_once(' ').unwrap_or((rest, ""));
                steps.push(Step::Write(file.to_string(), text.to_string()));
            }
            "pasteboard" if !rest.is_empty() => steps.push(Step::Pasteboard(
                rest.split('|').map(str::to_string).collect(),
            )),
            "dragfiles" if !rest.is_empty() => steps.push(Step::DragFiles(
                rest.split('|').map(str::to_string).collect(),
            )),
            "dragtext" if !rest.is_empty() => steps.push(Step::DragText(rest.to_string())),
            "dragout" if rest.is_empty() => steps.push(Step::DragOut),
            "dump" if !rest.is_empty() => steps.push(Step::Dump(rest.to_string())),
            "frame" if !rest.is_empty() => steps.push(Step::Frame(rest.to_string())),
            "fade" => steps.push(Step::Fade(rest.parse().map_err(|_| bad())?)),
            "wait" => steps.push(Step::Wait(rest.parse().map_err(|_| bad())?)),
            "wait-git" => steps.push(Step::WaitGit(rest.parse().map_err(|_| bad())?)),
            "idle" => steps.push(Step::Idle(rest.parse().map_err(|_| bad())?)),
            "webjs" if !rest.is_empty() => steps.push(Step::WebJs(rest.to_string())),
            "wheel" => steps.push(Step::Wheel(rest.trim().parse().map_err(|_| bad())?)),
            "front" if rest == "on" || rest == "off" => steps.push(Step::Front(rest == "on")),
            "reenter" => steps.push(Step::Reenter),
            "menubar" => steps.push(Step::MenuBar(rest.parse().map_err(|_| bad())?)),
            "project-folder" => steps.push(Step::ProjectFolder(rest.parse().map_err(|_| bad())?)),
            "phone-new" => {
                let (number, kind) = match rest.split_once(' ') {
                    Some((number, "shell")) => (number, crate::phone::Kind::Shell),
                    Some(_) => return Err(bad()),
                    None => (rest, crate::phone::Kind::Agent),
                };
                steps.push(Step::PhoneNew(number.parse().map_err(|_| bad())?, kind));
            }
            "action" if rest.ends_with(':') && !rest.contains(' ') => {
                steps.push(Step::Action(rest.to_string()))
            }
            "notify" => {
                let (flow, rest) = match rest.strip_prefix("flow ") {
                    Some(rest) => (true, rest),
                    None => (false, rest),
                };
                let (number, reply) = match rest.split_once(' ') {
                    Some((number, reply)) => (number, Some(reply.to_string())),
                    None => (rest, None),
                };
                let number = number.parse().map_err(|_| bad())?;
                steps.push(match flow {
                    true => Step::NotifyFlow(number, reply),
                    false => Step::Notify(number, reply),
                });
            }
            "quit" => steps.push(Step::Quit),
            "panic" => steps.push(Step::Panic),
            _ => return Err(bad()),
        }
    }
    Ok(steps)
}

/// What a `dump` writes: enough to tell whether the keys and clicks did what
/// they were meant to, in a form a shell script can grep.
pub fn report(
    buffer: &Buffer,
    titles: &[String],
    active: usize,
    marked: Option<&str>,
    layout: &str,
    native_preview: bool,
) -> String {
    let (line, column) = buffer.cursor_position();
    let mut out = String::new();
    out.push_str(&format!("layout: {layout}\n"));
    out.push_str(&format!("tabs: {}\n", titles.join(" | ")));
    out.push_str(&format!("active: {active}\n"));
    out.push_str(&format!("native_preview: {native_preview}\n"));
    out.push_str(&format!("cursor: {}:{}\n", line + 1, column + 1));
    out.push_str(&format!("cursors: {}\n", buffer.cursor_count()));
    out.push_str(&format!("scroll: {}\n", buffer.scroll_line));
    out.push_str(&format!("scroll_fraction: {:.2}\n", buffer.scroll_fraction));
    out.push_str(&format!("scroll_x: {:.2}\n", buffer.scroll_x()));
    out.push_str(&format!(
        "folds: {}\n",
        buffer
            .folds
            .iter()
            .map(|(a, b)| format!("{}-{}", a + 1, b + 1))
            .collect::<Vec<_>>()
            .join(" ")
    ));
    out.push_str(&format!(
        "wrap: {} row {}\n",
        buffer.wrap.map_or("off".to_string(), |c| c.to_string()),
        buffer.scroll_row
    ));
    out.push_str(&format!(
        "selection: {:?}\n",
        buffer.selected_text().unwrap_or_default()
    ));
    out.push_str(&format!("marked: {:?}\n", marked.unwrap_or("")));
    out.push_str(&format!("dirty: {}\n", buffer.is_dirty()));
    out.push_str(&format!(
        "undo: {}/{}\n",
        buffer.undo_len(),
        buffer.redo_len()
    ));
    out.push_str("text:\n");
    out.push_str(&buffer.rope.to_string());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_optional_count_does_not_swallow_the_modifiers() {
        let steps =
            parse("clickin @terminal 30 24 cmd\nclickin @terminal 30 24 2 shift\n").unwrap();
        let mods: Vec<(isize, bool, bool)> = steps
            .iter()
            .map(|s| match s {
                Step::ClickIn { count, mods, .. } => (*count, mods.command, mods.shift),
                _ => panic!("{s:?}"),
            })
            .collect();
        assert_eq!(mods, vec![(1, true, false), (2, false, true)]);
        let at = parse("clickat @scrub.track 0 0.5\ndragat @scrub.track 0.25 0.5 opt\n").unwrap();
        assert_eq!(
            at[1],
            Step::At {
                mouse: Mouse::Drag,
                name: "scrub.track".into(),
                fx: 0.25,
                fy: 0.5,
                mods: Mods {
                    option: true,
                    ..Mods::default()
                },
            }
        );
        assert!(matches!(
            parse("menuat @sidebar.row.2 0.5 0.5\n").unwrap()[..],
            [Step::At {
                mouse: Mouse::Menu,
                ..
            }]
        ));
        assert_eq!(parse("fade 40\n").unwrap(), [Step::Fade(40)]);
        assert_eq!(
            parse("project-folder 2\n").unwrap(),
            [Step::ProjectFolder(2)]
        );
        assert_eq!(parse("menubar 2\n").unwrap(), [Step::MenuBar(2)]);
        use crate::phone::Kind;
        assert_eq!(
            parse("phone-new 2\n").unwrap(),
            [Step::PhoneNew(2, Kind::Agent)]
        );
        assert_eq!(
            parse("phone-new 1 shell\n").unwrap(),
            [Step::PhoneNew(1, Kind::Shell)]
        );
        assert!(parse("phone-new\n").is_err());
        assert!(parse("phone-new 1 editor\n").is_err());
        assert!(parse("phone-new shell\n").is_err());
        assert_eq!(
            parse("action closeOtherTerminalTabs:\n").unwrap(),
            [Step::Action("closeOtherTerminalTabs:".into())]
        );
        assert_eq!(
            parse("pasteboard /p/packing list.txt|/p/trips\n").unwrap(),
            [Step::Pasteboard(vec![
                "/p/packing list.txt".into(),
                "/p/trips".into()
            ])]
        );
        assert!(parse("pasteboard\n").is_err());
        assert_eq!(
            parse(
                "dragfiles /d/plots.txt|/d/old recipes\ndragtext a line of text\n\
                 dragover @sidebar.row.1 0.5 0.5\ndropat @sidebar 0.5 0.9\ndragout\n"
            )
            .unwrap(),
            [
                Step::DragFiles(vec!["/d/plots.txt".into(), "/d/old recipes".into()]),
                Step::DragText("a line of text".into()),
                Step::At {
                    mouse: Mouse::Over,
                    name: "sidebar.row.1".into(),
                    fx: 0.5,
                    fy: 0.5,
                    mods: Mods::default(),
                },
                Step::At {
                    mouse: Mouse::Drop,
                    name: "sidebar".into(),
                    fx: 0.5,
                    fy: 0.9,
                    mods: Mods::default(),
                },
                Step::DragOut,
            ]
        );
        for junk in [
            "dragfiles",
            "dragtext",
            "dragout now",
            "dropat sidebar 0.5 0.5",
        ] {
            assert!(parse(junk).is_err(), "{junk} should be refused");
        }
        assert!(parse("action\n").is_err());
        assert!(parse("action closeOtherTerminalTabs\n").is_err());
        assert!(parse("menubar\n").is_err());
        assert_eq!(parse("notify 2\n").unwrap(), [Step::Notify(2, None)]);
        assert_eq!(
            parse("notify flow 1 yes\n").unwrap(),
            [Step::NotifyFlow(1, Some("yes".into()))]
        );
        assert_eq!(
            parse("notify 1 echo hi there\n").unwrap(),
            [Step::Notify(1, Some("echo hi there".into()))]
        );
        assert!(parse("notify\n").is_err());
        assert_eq!(
            parse("wheelat @terminal 0.5 0.5 -40\n").unwrap(),
            [Step::WheelAt {
                name: "terminal".into(),
                fx: 0.5,
                fy: 0.5,
                dy: -40.0
            }]
        );
        let cmd = Mods {
            command: true,
            ..Mods::default()
        };
        assert_eq!(
            parse("movein @terminal 84 8 cmd\nflags -\n").unwrap(),
            [
                Step::MoveIn {
                    name: "terminal".into(),
                    dx: 84.0,
                    dy: 8.0,
                    mods: cmd
                },
                Step::Flags(Mods::default())
            ]
        );
        for junk in [
            "movein @terminal 84",
            "movein @terminal 84 8 hyper",
            "flags cmd 2",
            "clickat scrub.track 0 0.5",
            "upat @scrub.track 0",
            "menuat sidebar.row.2 0.5 0.5",
            "downat @scrub.track 0 0.5 2",
            "click 1 2 x",
            "click @tab 2 x",
            "resize 10 20 30",
            "key 36 - a b",
            "fade soon",
            "wheelat @terminal 0.5 0.5",
            "wheelat terminal 0.5 0.5 1",
        ] {
            assert!(parse(junk).is_err(), "{junk} should be refused");
        }
    }

    #[test]
    fn parses_every_command() {
        let steps = parse(
            "# a comment\n\nkey 14 opt\nkey 36\nkey 1 cmd,shift s\ntext aB 1\nclick 300.5 120 2\nclick @sidebar.action.0 2\ndrag 10 20\nup 10 20\ndump /tmp/out.txt\nquit\n",
        )
        .expect("parses");
        assert_eq!(
            steps[0],
            Step::Key {
                code: 14,
                mods: Mods {
                    option: true,
                    ..Mods::default()
                },
                chars: String::new()
            }
        );
        assert_eq!(
            steps[1],
            Step::Key {
                code: 36,
                mods: Mods::default(),
                chars: String::new()
            }
        );
        assert_eq!(
            steps[2],
            Step::Key {
                code: 1,
                mods: Mods {
                    command: true,
                    shift: true,
                    ..Mods::default()
                },
                chars: "s".into()
            }
        );
        // `text aB 1`: a, shifted b, space, 1.
        assert_eq!(
            steps[3],
            Step::Key {
                code: 0,
                mods: Mods::default(),
                chars: "a".into()
            }
        );
        assert_eq!(
            steps[4],
            Step::Key {
                code: 11,
                mods: Mods {
                    shift: true,
                    ..Mods::default()
                },
                chars: "B".into()
            }
        );
        assert_eq!(
            steps[7],
            Step::Click {
                x: 300.5,
                y: 120.0,
                count: 2
            }
        );
        assert_eq!(steps.last(), Some(&Step::Quit));
    }

    #[test]
    fn a_line_it_cannot_read_is_an_error_not_a_skipped_step() {
        assert!(parse("click 10").is_err());
        assert!(parse("key abc").is_err());
        assert!(parse("key 1 hyper").is_err());
        assert!(parse("text \u{e9}").is_err());
        assert!(parse("teleport 1 2").unwrap_err().contains("line 1"));
    }
}
