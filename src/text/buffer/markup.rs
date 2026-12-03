//! Reading tags out of markup as it is typed: enough to close the tag a
//! `>` completes and to name the one a `</` ends. A scan over text, not a
//! parse: what it cannot tell, it leaves alone.

/// How far back from the caret a typed `>` looks for the `<` it closes.
pub(super) const TAG_REACH: usize = 8 * 1024;
/// How far back a typed `</` looks for the tag it ends.
pub(super) const CLOSE_REACH: usize = 256 * 1024;

/// Which markup a document holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Markup {
    /// HTML, and what is written like it: Svelte and Vue.
    Html,
    /// Tags inside JavaScript or TypeScript, where `<` is also less-than
    /// and the opener of a generic's arguments.
    Jsx,
}

/// Elements that have no content, so no closing tag.
const VOID: [&str; 13] = [
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

fn is_void(name: &str) -> bool {
    VOID.iter().any(|v| v.eq_ignore_ascii_case(name))
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')
}

/// The name of the tag that opens at the `<` at `lt`, if one does. Not a
/// closing tag, a comment, a doctype or `<?`: a name starts with a letter.
fn tag_name(text: &str, lt: usize, markup: Markup) -> Option<&str> {
    // `Vec<T>`, `a<b` and `f()<g`: after a name or a closing bracket, a
    // `<` in script is an operator, not a tag.
    if markup == Markup::Jsx
        && text[..lt]
            .chars()
            .next_back()
            .is_some_and(|c| crate::complete::is_word_char(c) || matches!(c, ')' | ']'))
    {
        return None;
    }
    let rest = &text[lt + 1..];
    if !rest.starts_with(char::is_alphabetic) {
        return None;
    }
    let len = rest.find(|c| !is_name_char(c)).unwrap_or(rest.len());
    // `<n;` and `<T,` are not tags: attributes, `/` or `>` follow a name.
    match rest[len..].chars().next() {
        None => {}
        Some(c) if c.is_whitespace() || matches!(c, '/' | '>') => {}
        Some(_) => return None,
    }
    Some(&rest[..len])
}

/// Where the attributes that start at `from` lead.
enum Attributes {
    /// The tag ends with the `>` at this offset.
    Closed { at: usize, self_closing: bool },
    /// The text ran out first. `inside` when it did so within a quoted
    /// value or a `{}` expression, where a `>` is not the tag's; `value` is
    /// where that quoted value starts, after its quote.
    Open {
        inside: bool,
        last: Option<char>,
        value: Option<usize>,
    },
    /// An operator where attributes go: script, not a tag.
    Script,
}

fn attributes(text: &str, from: usize) -> Attributes {
    let mut quote = None;
    let mut depth = 0usize;
    let mut last = None;
    let mut value = None;
    for (i, c) in text[from..].char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => {
                quote = None;
                value = None;
            }
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => {
                quote = Some(c);
                value = (depth == 0).then_some(from + i + 1);
            }
            (None, '{') => depth += 1,
            (None, '}') => depth = depth.saturating_sub(1),
            (None, '&' | '|' | ';' | '<' | ',' | '+') if depth == 0 => return Attributes::Script,
            (None, '>') if depth == 0 => {
                return Attributes::Closed {
                    at: from + i,
                    self_closing: last == Some('/'),
                };
            }
            _ => {}
        }
        last = Some(c);
    }
    Attributes::Open {
        inside: quote.is_some() || depth > 0,
        last,
        value,
    }
}

/// Whether the end of `before` is inside a `<!-- -->` comment.
fn in_comment(before: &str) -> bool {
    before
        .rfind("<!--")
        .is_some_and(|open| !before[open + 4..].contains("-->"))
}

/// The name of the opening tag a `>` typed after `before` would complete,
/// when that tag wants a closing one. Nothing for a void element, a
/// self-closing `/>`, a `>` inside an attribute's value, or anything that
/// is not an opening tag.
pub(super) fn opened_tag(before: &str, markup: Markup) -> Option<&str> {
    if in_comment(before) {
        return None;
    }
    let lt = before.rfind('<')?;
    let name = tag_name(before, lt, markup)?;
    match attributes(before, lt + 1 + name.len()) {
        // The `=` is the first half of an arrow, not an attribute's.
        Attributes::Open {
            inside: false,
            last,
            ..
        } if !matches!(last, Some('/' | '=')) && !is_void(name) => Some(name),
        _ => None,
    }
}

/// The name of the nearest tag still open at the end of `before`: what a
/// `</` typed there ends.
pub(super) fn unclosed_tag(before: &str, markup: Markup) -> Option<&str> {
    let mut open: Vec<&str> = Vec::new();
    let mut at = 0;
    while let Some(found) = before[at..].find('<') {
        let lt = at + found;
        let rest = &before[lt..];
        if rest.starts_with("<!--") {
            // Still inside the comment: nothing to end.
            at = lt + rest.find("-->")? + 3;
            continue;
        }
        if let Some(closing) = rest.strip_prefix("</") {
            let len = closing.find(|c| !is_name_char(c)).unwrap_or(closing.len());
            let name = &closing[..len];
            // A closer with no opener in reach ends nothing here.
            if let Some(depth) = open.iter().rposition(|n| n.eq_ignore_ascii_case(name)) {
                open.truncate(depth);
            }
            at = lt + 2 + len;
            continue;
        }
        let Some(name) = tag_name(before, lt, markup) else {
            at = lt + 1;
            continue;
        };
        match attributes(before, lt + 1 + name.len()) {
            Attributes::Closed {
                at: end,
                self_closing,
            } => {
                at = end + 1;
                if self_closing || is_void(name) {
                    continue;
                }
                open.push(name);
                // Script and style hold text, not tags, up to their closer.
                if markup == Markup::Html
                    && (name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style"))
                {
                    let closer = format!("</{}", name.to_ascii_lowercase());
                    match before[at..].to_ascii_lowercase().find(&closer) {
                        Some(found) => at += found,
                        None => break,
                    }
                }
            }
            // A `<` that never became a tag: a comparison in script.
            Attributes::Open { .. } | Attributes::Script => at = lt + 1,
        }
    }
    open.last().copied()
}

/// Where the end of `before` sits in HTML, for what can be completed
/// there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spot<'a> {
    /// In the name of an opening tag, `typed` so far.
    Name { typed: &'a str },
    /// Where an attribute of `tag` goes, `typed` of its name so far.
    Attribute { tag: &'a str, typed: &'a str },
    /// In the quoted value of `attribute`, `typed` since the quote or the
    /// last space.
    Value {
        tag: &'a str,
        attribute: &'a str,
        typed: &'a str,
    },
    /// In the text of a `<style>` element, which starts at `from`.
    Style { from: usize },
}

/// The name characters `text` ends with.
fn name_at_end(text: &str) -> &str {
    let len: usize = text
        .chars()
        .rev()
        .take_while(|c| is_name_char(*c))
        .map(char::len_utf8)
        .sum();
    &text[text.len() - len..]
}

/// The `<script>` or `<style>` whose text the end of `before` is in, and
/// where that text starts. Lower case only, as these are written.
fn raw_text(before: &str) -> Option<(&'static str, usize)> {
    [
        ("script", "<script", "</script"),
        ("style", "<style", "</style"),
    ]
    .into_iter()
    .filter_map(|(name, open, close)| {
        let lt = before.rfind(open)?;
        if tag_name(before, lt, Markup::Html) != Some(name) {
            return None;
        }
        let Attributes::Closed {
            at,
            self_closing: false,
        } = attributes(before, lt + open.len())
        else {
            return None;
        };
        (!before[at + 1..].contains(close)).then_some((name, at + 1))
    })
    .max_by_key(|(_, from)| *from)
}

/// What the end of `before` is part of, when that is a place with a known
/// set of names: a tag's name, one of its attributes, a quoted value, or
/// the text of a `<style>`. Nothing in text between tags, in a comment, a
/// closing tag, a script or a `{}` expression.
pub(crate) fn spot(before: &str) -> Option<Spot<'_>> {
    match raw_text(before) {
        Some(("style", from)) => return Some(Spot::Style { from }),
        Some(_) => return None,
        None => {}
    }
    if in_comment(before) {
        return None;
    }
    let lt = before.rfind('<')?;
    let rest = &before[lt + 1..];
    if rest.chars().all(is_name_char) {
        return (rest.is_empty() || rest.starts_with(char::is_alphabetic))
            .then_some(Spot::Name { typed: rest });
    }
    let tag = tag_name(before, lt, Markup::Html)?;
    match attributes(before, lt + 1 + tag.len()) {
        Attributes::Open { inside: false, .. } => {
            let typed = name_at_end(before);
            before[..before.len() - typed.len()]
                .ends_with(char::is_whitespace)
                .then_some(Spot::Attribute { tag, typed })
        }
        Attributes::Open {
            value: Some(from), ..
        } => {
            let attribute = name_at_end(before[..from - 1].strip_suffix('=')?);
            if attribute.is_empty() {
                return None;
            }
            let value = &before[from..];
            let typed = value
                .char_indices()
                .rev()
                .find(|(_, c)| c.is_whitespace())
                .map_or(value, |(at, c)| &value[at + c.len_utf8()..]);
            Some(Spot::Value {
                tag,
                attribute,
                typed,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_end_of_the_text_is_placed_in_a_tag_or_nowhere() {
        assert_eq!(spot("<"), Some(Spot::Name { typed: "" }));
        assert_eq!(spot("<p>one</p>\n<bu"), Some(Spot::Name { typed: "bu" }));
        assert_eq!(
            spot("<a "),
            Some(Spot::Attribute {
                tag: "a",
                typed: ""
            })
        );
        assert_eq!(
            spot("<input type=\"text\"\n  aria-la"),
            Some(Spot::Attribute {
                tag: "input",
                typed: "aria-la"
            })
        );
        assert_eq!(
            spot("<input type=\"che"),
            Some(Spot::Value {
                tag: "input",
                attribute: "type",
                typed: "che"
            })
        );
        assert_eq!(
            spot("<a rel='noopener no"),
            Some(Spot::Value {
                tag: "a",
                attribute: "rel",
                typed: "no"
            })
        );
        assert_eq!(
            spot("<head><style media=\"screen\">\nbody {"),
            Some(Spot::Style { from: 28 })
        );
        // Text, a closing tag, a comment, a script, an expression, and the
        // places in a tag where a name does not go.
        assert_eq!(spot("<p>one tw"), None);
        assert_eq!(spot("plain text"), None);
        assert_eq!(spot("</bu"), None);
        assert_eq!(spot("<!-- <bu"), None);
        assert_eq!(spot("<!-- note --><p cl"), spot("<p cl"));
        assert_eq!(spot("<script>if (a <b"), None);
        assert_eq!(
            spot("<script>a()</script><style>p {}</style><b"),
            spot("<b")
        );
        assert_eq!(spot("<button on:click={go"), None);
        assert_eq!(spot("<a href="), None);
        assert_eq!(spot("<a href=\"x\"cl"), None);
        assert_eq!(spot("<br /"), None);
        assert_eq!(spot("1 < 2 and"), None);
    }

    #[test]
    fn a_typed_bracket_completes_only_an_opening_tag() {
        let html = |before| opened_tag(before, Markup::Html);
        assert_eq!(html("<div"), Some("div"));
        assert_eq!(html("<p>one</p><a href=\"/notes\" class='x'"), Some("a"));
        assert_eq!(html("text<b"), Some("b"));
        assert_eq!(html("<my-card\n  title=\"a > b\""), Some("my-card"));
        // Void, self-closing, closing, comment, doctype, instruction.
        assert_eq!(html("<br"), None);
        assert_eq!(html("<IMG src=\"a.png\""), None);
        assert_eq!(html("<path d=\"M0 0\" /"), None);
        assert_eq!(html("</div"), None);
        assert_eq!(html("<!-- note --"), None);
        assert_eq!(html("<!-- <div"), None);
        assert_eq!(html("<!doctype html"), None);
        assert_eq!(html("<?xml version=\"1.0\"?"), None);
        // Inside a value or an expression the `>` is not the tag's.
        assert_eq!(html("<a title=\"a "), None);
        assert_eq!(html("<button on:click={() ="), None);
        // Already closed, or never a tag.
        assert_eq!(html("<div>a "), None);
        assert_eq!(html("if (a <b && c"), None);
        assert_eq!(html("1 < 2"), None);
    }

    #[test]
    fn script_reads_a_bracket_after_a_name_as_an_operator() {
        let jsx = |before| opened_tag(before, Markup::Jsx);
        assert_eq!(jsx("return <div className=\"row\""), Some("div"));
        assert_eq!(jsx("(<List.Item"), Some("List.Item"));
        assert_eq!(jsx("useState<string"), None);
        assert_eq!(jsx("const m: Map<string, number"), None);
        assert_eq!(jsx("i<n"), None);
        assert_eq!(jsx("<T,"), None);
        assert_eq!(jsx("<button onClick={() ="), None);
        assert_eq!(jsx("<button onClick={() => go()}"), Some("button"));
    }

    #[test]
    fn the_nearest_open_tag_is_the_one_to_end() {
        let html = |before| unclosed_tag(before, Markup::Html);
        assert_eq!(html("<html>\n<body>\n  <p>one</p>\n"), Some("body"));
        assert_eq!(html("<ul><li>a</li><li>b"), Some("li"));
        assert_eq!(html("<div><br><img src=\"a.png\"><hr/>"), Some("div"));
        assert_eq!(html("<p>done</p>"), None);
        assert_eq!(html("<main><!-- <section> -->"), Some("main"));
        assert_eq!(html("<main><!-- <section>"), None);
        assert_eq!(html("<a title=\"1 > 0\">link"), Some("a"));
        // What is in a script is not markup.
        assert_eq!(html("<body><script>if (a <b> c) {}</script>"), Some("body"));
        assert_eq!(html("<body><script>let t = '<p>';"), Some("script"));
        // A closer with no opener leaves the rest as it was.
        assert_eq!(html("<div></span>"), Some("div"));
        assert_eq!(
            unclosed_tag("const a: Array<string> = [];\nreturn (<Row>", Markup::Jsx),
            Some("Row")
        );
    }
}
