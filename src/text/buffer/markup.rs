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
    /// value or a `{}` expression, where a `>` is not the tag's.
    Open { inside: bool, last: Option<char> },
    /// An operator where attributes go: script, not a tag.
    Script,
}

fn attributes(text: &str, from: usize) -> Attributes {
    let mut quote = None;
    let mut depth = 0usize;
    let mut last = None;
    for (i, c) in text[from..].char_indices() {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'' | '`') => quote = Some(c),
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

#[cfg(test)]
mod tests {
    use super::*;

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
