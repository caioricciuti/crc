//! Colours: the dark and light tables and what the window draws with.

use super::*;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub background: [f64; 4],
    pub(crate) terminal: Option<&'static [[f32; 4]; 16]>,
    pub text: [f32; 4],
    pub gutter_text: [f32; 4],
    pub cursor: [f32; 4],
    pub current_line: [f32; 4],
    pub selection: [f32; 4],
    /// The hairline at each indent level in a line's leading whitespace.
    pub indent_guide: [f32; 4],
    /// The wash behind a bracket at the caret and its partner.
    pub bracket_match: [f32; 4],
    pub sidebar_background: [f32; 4],
    pub sidebar_text: [f32; 4],
    pub sidebar_directory: [f32; 4],
    pub sidebar_selected: [f32; 4],
    pub divider: [f32; 4],
    pub find_background: [f32; 4],
    pub find_match: [f32; 4],
    /// The match the find bar is on, stronger than the rest.
    pub find_current: [f32; 4],
    pub palette_background: [f32; 4],
    pub palette_selected: [f32; 4],
    pub palette_hit: [f32; 4],
    pub palette_border: [f32; 4],
    /// Dims the editor behind a floating panel. Without it the palette reads
    /// as a rectangle that fell on the screen rather than as a modal.
    pub scrim: [f32; 4],
    /// The soft shadow under a floating panel, at its darkest: the palette,
    /// the find bar, a peek, the completion list.
    pub shadow: [f32; 4],
    pub status_background: [f32; 4],
    pub status_text: [f32; 4],
    /// The current line's own number, which is the one you actually read.
    pub gutter_text_active: [f32; 4],
    /// A control's resting fill: buttons, menu boxes, the tab under the
    /// pointer.
    pub tab_hover: [f32; 4],
    /// A control under the pointer, and one held down.
    pub control_hover: [f32; 4],
    pub control_pressed: [f32; 4],
    /// The wash behind a list row under the pointer.
    pub row_hover: [f32; 4],
    pub tab_dirty: [f32; 4],
    /// One device pixel. AppKit never draws a two-pixel hairline.
    pub hairline: [f32; 4],
    /// Focus, primary actions and selected labels.
    pub accent: [f32; 4],

    // Source control. A diff was previously coloured with `syn_string` for
    // additions and `syn_constant` for removals; the latter is the tan used
    // for constants, which in this palette reads as another shade of green.
    // Added and removed have to be told apart at a glance, so they get their
    // own pair, plus the bands behind them that carry the shape of the change
    // even where the text is short.
    pub diff_added: [f32; 4],
    pub diff_removed: [f32; 4],
    /// Gutter mark for a line that differs from HEAD without being new.
    pub diff_modified: [f32; 4],
    pub diff_added_band: [f32; 4],
    pub diff_removed_band: [f32; 4],
    /// The incoming side of a merge conflict; the current side is drawn in
    /// `diff_added`, the way Git's own tools pair them.
    pub conflict_incoming: [f32; 4],
    /// The blame heat strip beside the change bars, faded by age. Keep its hue
    /// separate from focus and from the three change marks.
    pub blame_heat: [f32; 4],
    pub tab_bar: [f32; 4],
    pub tab_active: [f32; 4],
    pub tab_text: [f32; 4],
    pub tab_text_inactive: [f32; 4],

    // Syntax. One colour per highlight kind, so adding a kind is a compile
    // error here rather than a silently black token.
    pub syn_keyword: [f32; 4],
    pub syn_function: [f32; 4],
    pub syn_type: [f32; 4],
    pub syn_string: [f32; 4],
    pub syn_number: [f32; 4],
    pub syn_comment: [f32; 4],
    pub syn_constant: [f32; 4],
    pub syn_attribute: [f32; 4],
    pub syn_operator: [f32; 4],
    pub syn_punctuation: [f32; 4],
    pub syn_variable: [f32; 4],
    pub syn_property: [f32; 4],

    // Markdown preview
    pub md_heading: [f32; 4],
    pub md_code_background: [f32; 4],
    pub md_quote_bar: [f32; 4],
    pub md_rule: [f32; 4],
}

impl Theme {
    /// Colour for a highlight kind.
    pub fn syntax(&self, kind: Kind) -> [f32; 4] {
        match kind {
            Kind::Keyword => self.syn_keyword,
            Kind::Function => self.syn_function,
            Kind::Type => self.syn_type,
            Kind::String => self.syn_string,
            Kind::Number => self.syn_number,
            Kind::Comment => self.syn_comment,
            Kind::Constant => self.syn_constant,
            Kind::Attribute => self.syn_attribute,
            Kind::Operator => self.syn_operator,
            Kind::Punctuation => self.syn_punctuation,
            Kind::Variable => self.syn_variable,
            Kind::Property => self.syn_property,
            // Markdown: the syntax faint, what it makes in the text's own
            // colour with the weight doing the work, and the few things
            // that are not prose (code, links, list markers) set apart.
            Kind::MdMarker | Kind::MdUrl | Kind::MdStrike => self.gutter_text,
            Kind::MdHeading | Kind::MdList => self.accent,
            Kind::MdStrong
            | Kind::MdEmphasis
            | Kind::MdStrongEmphasis
            | Kind::MdCodeBlock
            | Kind::MdTableHeader => self.text,
            Kind::MdCode => self.syn_string,
            Kind::MdLink => self.syn_function,
            Kind::MdQuote => self.syn_comment,
            Kind::MdRule => self.md_rule,
        }
    }
}

impl Theme {
    /// The window background as the other colours are given, for a field
    /// drawn in it.
    pub fn background_f32(&self) -> [f32; 4] {
        self.background.map(|c| c as f32)
    }

    /// The dark appearance, which is also the default.
    pub fn dark() -> Theme {
        Theme::default()
    }

    /// Whether this is the dark table, for anything that has to say so.
    pub fn is_dark(&self) -> bool {
        self.background[0] < 0.5
    }

    /// The ink of a label on a solid accent or signal fill: near black on
    /// the dark table's bright fills, white on the light table's deep ones.
    pub fn ink_on_solid(&self) -> [f32; 4] {
        if self.is_dark() {
            rgb(0x12152b)
        } else {
            [1.0, 1.0, 1.0, 1.0]
        }
    }

    pub fn light() -> Theme {
        Self::palette(false)
    }

    pub fn forest() -> Self {
        Self::tinted(
            true,
            0x101d1c,
            0x80e0b7,
            [0xe8b6ff, 0x91d5f3, 0xd7e895, 0xfeb987],
        )
    }

    pub fn ember() -> Self {
        Self::tinted(
            true,
            0x21191c,
            0xffb284,
            [0xff91a9, 0xffd18c, 0xbdda99, 0xb4c9ff],
        )
    }

    /// Adapted from draculatheme.com/contribute. Brighter comments and
    /// neutral labels keep small text readable on the elevated panels.
    pub fn dracula() -> Self {
        let mut t = Self::tinted(
            true,
            0x282a36,
            0xd1afff,
            [0xff79c6, 0x50fa7b, 0xf1fa8c, 0xbd93f9],
        );
        t.set_editor_inks(0xf8f8f2, 0x8be9fd, 0xffb86c, 0xff79c6, 0xabb7df);
        t.sidebar_background = rgb(0x21222c);
        t.tab_bar = t.sidebar_background;
        t.status_background = rgb(0x191a21);
        t.selection = rgb(0x44475a);
        t.current_line = faded(rgb(0x6272a4), 0.18);
        const ANSI: [[f32; 4]; 16] = [
            rgb(0x21222c),
            rgb(0xff5555),
            rgb(0x50fa7b),
            rgb(0xf1fa8c),
            rgb(0xbd93f9),
            rgb(0xff79c6),
            rgb(0x8be9fd),
            rgb(0xf8f8f2),
            rgb(0xabb7df),
            rgb(0xff6e6e),
            rgb(0x69ff94),
            rgb(0xffffa5),
            rgb(0xd6acff),
            rgb(0xff92df),
            rgb(0xa4ffff),
            rgb(0xffffff),
        ];
        t.terminal = Some(&ANSI);
        t
    }

    /// Enkia's Tokyo Night palette, with a higher contrast focus colour.
    pub fn tokyo_night() -> Self {
        let mut t = Self::tinted(
            true,
            0x1a1b26,
            0x7dcfff,
            [0xbb9af7, 0x7aa2f7, 0x9ece6a, 0xff9e64],
        );
        t.set_editor_inks(0xc0caf5, 0x2ac3de, 0xe0af68, 0x7dcfff, 0x959cbd);
        t.sidebar_background = rgb(0x16161e);
        t.tab_bar = t.sidebar_background;
        t.status_background = rgb(0x12121a);
        t.selection = rgb(0x33467c);
        t.current_line = faded(rgb(0x414868), 0.32);
        const ANSI: [[f32; 4]; 16] = [
            rgb(0x15161e),
            rgb(0xf7768e),
            rgb(0x9ece6a),
            rgb(0xe0af68),
            rgb(0x7aa2f7),
            rgb(0xbb9af7),
            rgb(0x7dcfff),
            rgb(0xc0caf5),
            rgb(0x959cbd),
            rgb(0xff93ad),
            rgb(0xb9f27c),
            rgb(0xffcf81),
            rgb(0x9ab8ff),
            rgb(0xd5b7ff),
            rgb(0xa4e5ff),
            rgb(0xffffff),
        ];
        t.terminal = Some(&ANSI);
        t
    }

    fn set_editor_inks(&mut self, text: u32, ty: u32, constant: u32, property: u32, comment: u32) {
        self.text = rgb(text);
        self.tab_text = self.text;
        self.syn_variable = self.text;
        self.md_heading = self.text;
        self.syn_type = rgb(ty);
        self.syn_constant = rgb(constant);
        self.syn_property = rgb(property);
        self.syn_comment = rgb(comment);
        self.gutter_text = self.syn_comment;
    }

    pub fn sand() -> Self {
        Self::tinted(
            false,
            0xfff9ec,
            0x944021,
            [0x953467, 0x275779, 0x48681c, 0x984007],
        )
    }

    pub fn glacier() -> Self {
        Self::tinted(
            false,
            0xf4faff,
            0x15588d,
            [0x6144a0, 0x005888, 0x096544, 0x9c3d25],
        )
    }

    /// Build the neutral surfaces from the page itself, preserving the
    /// light/dark defaults for semantic colours such as errors and diffs.
    fn tinted(dark: bool, page: u32, accent: u32, syntax: [u32; 4]) -> Self {
        let mut t = Self::palette(dark);
        let page = rgb(page);
        let accent = rgb(accent);
        let neutral = if dark { rgb(0xfffaf4) } else { rgb(0x151d27) };
        let shade = |amount| mixed(page, neutral, amount);
        t.background = page.map(f64::from);
        t.tab_active = page;
        t.sidebar_background = shade(0.04);
        t.tab_bar = t.sidebar_background;
        t.find_background = t.sidebar_background;
        t.status_background = shade(0.025);
        t.palette_background = if dark { shade(0.07) } else { page };
        t.tab_hover = shade(0.085);
        t.control_hover = shade(0.13);
        t.control_pressed = shade(0.21);
        t.divider = shade(0.155);
        t.hairline = shade(0.125);
        t.palette_border = shade(0.24);
        t.text = shade(0.92);
        t.sidebar_directory = t.text;
        t.tab_text = t.text;
        t.sidebar_text = shade(0.82);
        t.status_text = shade(0.69);
        t.tab_text_inactive = t.status_text;
        t.gutter_text = shade(0.63);
        t.row_hover = faded(t.text, 0.065);
        t.accent = accent;
        t.cursor = accent;
        t.gutter_text_active = accent;
        t.palette_hit = accent;
        t.current_line = faded(accent, 0.068);
        t.selection = faded(accent, if dark { 0.25 } else { 0.18 });
        t.bracket_match = faded(accent, 0.28);
        t.indent_guide = faded(t.status_text, 0.18);
        t.sidebar_selected = faded(accent, if dark { 0.17 } else { 0.11 });
        t.palette_selected = faded(accent, if dark { 0.16 } else { 0.10 });
        [t.syn_keyword, t.syn_function, t.syn_string, t.syn_number] = syntax.map(rgb);
        t.syn_variable = t.text;
        t.syn_punctuation = t.status_text;
        t.syn_comment = t.gutter_text;
        t.md_heading = t.text;
        t.md_quote_bar = t.palette_border;
        t.md_rule = t.divider;
        t
    }

    /// Paired swatches keep the same hierarchy in both appearances. The
    /// neutral rail frames the page. Controls and floating panels sit above
    /// it, and only interactive elements use the iris focus colour.
    fn palette(dark: bool) -> Theme {
        let pair = |night, day| rgb(if dark { night } else { day });
        let page = pair(0x14161f, 0xffffff);
        let rail = pair(0x1b1e2a, 0xf3f5fa);
        let text = pair(0xe4e7f2, 0x20243a);
        let dim = pair(0xadb4cc, 0x535e77);
        let accent = pair(0xb3b4ff, 0x4b46ba);
        let divider = pair(0x353a4e, 0xd7dceb);
        let border = pair(0x494f68, 0xbfc6db);
        let amber = pair(0xffc478, 0x915508);
        let green = pair(0x73ddad, 0x087350);
        let red = pair(0xff909c, 0xb93049);
        Theme {
            background: page.map(f64::from),
            terminal: None,
            sidebar_background: rail,
            find_background: rail,
            status_background: pair(0x191b26, 0xf7f8fc),
            palette_background: pair(0x222634, 0xffffff),
            tab_bar: rail,
            tab_active: page,
            tab_hover: pair(0x2c3041, 0xe9ecf5),
            control_hover: pair(0x383e53, 0xdfe4f1),
            control_pressed: pair(0x494f68, 0xc8d0e3),
            row_hover: faded(text, 0.065),
            divider,
            hairline: pair(0x303447, 0xdfe3ee),
            palette_border: border,

            accent,
            cursor: accent,
            diff_added: green,
            diff_removed: red,
            diff_modified: amber,
            diff_added_band: faded(green, 0.12),
            diff_removed_band: faded(red, 0.12),
            conflict_incoming: pair(0x78cfff, 0x1265a4),
            blame_heat: pair(0xf19df2, 0xa623a6),

            text,
            gutter_text: pair(0x9099b5, 0x626e87),
            gutter_text_active: accent,
            sidebar_text: pair(0xc9cee1, 0x39435c),
            sidebar_directory: text,
            status_text: dim,
            tab_text: text,
            tab_text_inactive: dim,
            tab_dirty: amber,
            palette_hit: accent,

            current_line: faded(accent, 0.068),
            selection: faded(accent, if dark { 0.25 } else { 0.18 }),
            indent_guide: faded(dim, 0.18),
            bracket_match: faded(accent, 0.28),
            find_match: faded(pair(0xffbd66, 0xf5ae36), 0.28),
            find_current: faded(pair(0xffbd66, 0xf5ae36), 0.58),
            sidebar_selected: faded(accent, if dark { 0.17 } else { 0.11 }),
            palette_selected: faded(accent, if dark { 0.16 } else { 0.10 }),
            scrim: faded(rgb(0x090b18), if dark { 0.54 } else { 0.23 }),
            shadow: faded(rgb(0x060817), if dark { 0.65 } else { 0.28 }),

            syn_keyword: pair(0xd2a6ff, 0x7d37bb),
            syn_function: pair(0x90bcff, 0x215eb4),
            syn_type: pair(0x71dacc, 0x00716d),
            syn_property: pair(0x91d9f9, 0x116c89),
            syn_string: pair(0xb2db8c, 0x427322),
            syn_number: pair(0xffaa80, 0xaf451a),
            syn_constant: amber,
            syn_attribute: pair(0xff9ec8, 0xaf3067),
            syn_variable: text,
            syn_operator: pair(0xbcc4df, 0x47506b),
            syn_punctuation: dim,
            syn_comment: pair(0x939db9, 0x647088),

            md_heading: text,
            md_code_background: faded(dim, 0.09),
            md_quote_bar: border,
            md_rule: divider,
        }
    }
}

pub(crate) const fn rgb(hex: u32) -> [f32; 4] {
    [
        ((hex >> 16) & 255) as f32 / 255.0,
        ((hex >> 8) & 255) as f32 / 255.0,
        (hex & 255) as f32 / 255.0,
        1.0,
    ]
}

impl Default for Theme {
    fn default() -> Self {
        Self::palette(true)
    }
}

#[cfg(test)]
mod theme_tests {
    use super::*;

    fn luminance(c: [f32; 4]) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    #[test]
    fn small_text_and_primary_buttons_have_readable_contrast() {
        let light = |[r, g, b, _]: [f32; 4]| {
            let linear = |c: f32| {
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
        };
        let check = |ink, bg| {
            let (a, b) = (light(ink), light(bg));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{ink:?} on {bg:?} has contrast {ratio}");
        };
        for t in [
            Theme::light(),
            Theme::dark(),
            Theme::forest(),
            Theme::ember(),
            Theme::sand(),
            Theme::glacier(),
            Theme::dracula(),
            Theme::tokyo_night(),
        ] {
            for ink in [t.status_text, t.sidebar_text, t.accent, t.text] {
                for bg in [
                    t.tab_active,
                    t.sidebar_background,
                    t.palette_background,
                    t.tab_hover,
                ] {
                    check(ink, bg);
                }
            }
            check(t.syn_comment, t.tab_active);
            check(t.ink_on_solid(), t.accent);
        }
    }

    /// Every opaque foreground has to stand off its surface in both tables:
    /// a colour picked for graphite that vanishes on white is the kind of
    /// slip a screenshot finds after the release.
    #[test]
    fn both_tables_keep_text_and_syntax_off_the_background() {
        for theme in [Theme::dark(), Theme::light()] {
            let bg = luminance([
                theme.background[0] as f32,
                theme.background[1] as f32,
                theme.background[2] as f32,
                1.0,
            ]);
            let foregrounds = [
                theme.text,
                theme.gutter_text,
                theme.status_text,
                theme.sidebar_text,
                theme.accent,
                theme.syn_keyword,
                theme.syn_function,
                theme.syn_type,
                theme.syn_property,
                theme.syn_string,
                theme.syn_number,
                theme.syn_constant,
                theme.syn_attribute,
                theme.syn_operator,
                theme.syn_punctuation,
                theme.syn_comment,
                theme.diff_added,
                theme.diff_removed,
                theme.diff_modified,
                theme.conflict_incoming,
                theme.blame_heat,
            ];
            for fg in foregrounds {
                assert!(
                    (luminance(fg) - bg).abs() > 0.3,
                    "{fg:?} is too close to a background of luminance {bg}"
                );
            }
        }
        assert!(Theme::dark().is_dark());
        assert!(!Theme::light().is_dark());
    }

    /// The blame heat strip sits beside the change bars: its hue has to
    /// be far from every bar's, and from the accent, or a bright strip
    /// reads as one more bar.
    #[test]
    fn the_blame_heat_is_its_own_hue() {
        fn hue(c: [f32; 4]) -> f32 {
            let (r, g, b) = (c[0], c[1], c[2]);
            let max = r.max(g).max(b);
            let d = max - r.min(g).min(b);
            let h = if d == 0.0 {
                0.0
            } else if max == r {
                ((g - b) / d).rem_euclid(6.0)
            } else if max == g {
                (b - r) / d + 2.0
            } else {
                (r - g) / d + 4.0
            };
            h * 60.0
        }
        for theme in [Theme::dark(), Theme::light()] {
            for other in [
                theme.accent,
                theme.diff_added,
                theme.diff_modified,
                theme.diff_removed,
                theme.conflict_incoming,
            ] {
                let apart = (hue(theme.blame_heat) - hue(other)).abs();
                let apart = apart.min(360.0 - apart);
                assert!(
                    apart > 45.0,
                    "{:?} is {apart} degrees from {other:?}",
                    theme.blame_heat
                );
            }
        }
    }
}
