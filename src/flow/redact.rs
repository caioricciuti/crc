//! Takes credentials out of text before a run keeps it: an agent's answer,
//! why a step failed, what a command printed.
//!
//! It goes by how credentials look, so it is a net and not a wall. One of no
//! known form gets through. What keeps credentials from a step is the
//! sandbox; this keeps the ones it came by from staying on disk.

use crate::json::Value;

/// What is left in the place of one.
pub const GONE: &str = "[removed]";

/// How tokens begin, how many characters follow at least, and whether those
/// may be `-` and `_` too. With them, a name like `npm_config_registry`
/// would pass for a token.
const TOKENS: [(&str, usize, bool); 27] = [
    ("ghp_", 30, false),
    ("gho_", 30, false),
    ("ghu_", 30, false),
    ("ghs_", 30, false),
    ("ghr_", 30, false),
    ("github_pat_", 30, true),
    ("glpat-", 18, true),
    ("sk-ant-", 20, true),
    ("sk-proj-", 20, true),
    ("sk-", 32, false),
    ("sk_live_", 16, false),
    ("sk_test_", 16, false),
    ("rk_live_", 16, false),
    ("whsec_", 20, false),
    ("xoxb-", 20, true),
    ("xoxp-", 20, true),
    ("xoxa-", 20, true),
    ("xoxs-", 20, true),
    ("xapp-", 20, true),
    ("npm_", 30, false),
    ("pypi-", 40, true),
    ("hf_", 30, false),
    ("dop_v1_", 40, false),
    ("shpat_", 30, false),
    ("AKIA", 16, false),
    ("ASIA", 16, false),
    ("AIza", 30, true),
];

/// What the name of a variable or a field with a credential has in it.
const NAMES: [&str; 9] = [
    "password",
    "passwd",
    "secret",
    "token",
    "api_key",
    "apikey",
    "api-key",
    "access_key",
    "private_key",
];

/// Whether something called `name` is a credential by its name.
pub fn is_secret_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    NAMES.iter().any(|part| name.contains(part))
}

/// `text` without credentials, and without the control characters that
/// would do something to a terminal it is shown in. `known` are credentials
/// the step was given.
pub fn clean(text: &str, known: &[String]) -> String {
    // First: a colour in the middle of a token would hide it.
    let mut text = plain(text);
    for secret in known.iter().filter(|s| s.len() >= 6) {
        text = text.replace(secret.as_str(), GONE);
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        if let Some((start, end)) = credential(&text, at) {
            out.push_str(&text[at..start]);
            out.push_str(GONE);
            at = end;
        } else {
            let next = text[at..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[at..at + next]);
            at += next;
        }
    }
    out
}

/// Whether [`clean`] would take a credential out of `text`.
pub fn has_credential(text: &str) -> bool {
    clean(text, &[]).matches(GONE).count() > text.matches(GONE).count()
}

/// [`clean`] for every text in an answer. The names of its fields are the
/// flow's own.
pub fn clean_value(value: Value, known: &[String]) -> Value {
    match value {
        Value::String(text) => Value::String(clean(&text, known)),
        Value::Array(items) => {
            Value::Array(items.into_iter().map(|v| clean_value(v, known)).collect())
        }
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .map(|(name, v)| (name, clean_value(v, known)))
                .collect(),
        ),
        other => other,
    }
}

/// Without escape sequences, control characters but tabs and line ends, and
/// the marks that show text in another order than it has.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\t' => out.push(c),
            '\u{1b}' => match chars.next() {
                // To its last byte; the ones before are below `@`.
                Some('[') => while chars.next().is_some_and(|c| !('@'..='~').contains(&c)) {},
                // A title or a link: to the bell, or to escape and backslash.
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || c == '\n' {
                            break;
                        }
                        if c == '\u{1b}' {
                            chars.next_if_eq(&'\\');
                            break;
                        }
                    }
                }
                _ => {}
            },
            c if c.is_control() => {}
            '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => {}
            c => out.push(c),
        }
    }
    out
}

/// The credential that something at byte `at` of `text` gives away: where it
/// is, which can be after the name that does.
fn credential(text: &str, at: usize) -> Option<(usize, usize)> {
    let rest = &text[at..];
    let before = text[..at].chars().next_back();
    let first = *rest.as_bytes().first()?;

    if first == b'-' && rest.starts_with("-----BEGIN ") {
        let line = rest.lines().next()?;
        if line.contains("PRIVATE KEY") {
            let end = rest.find("-----END ").map_or(rest.len(), |end| {
                let close = rest[end + 9..].find("-----");
                close.map_or(rest.len(), |n| end + 9 + n + 5)
            });
            return Some((at, at + end));
        }
    }
    if first == b':' && rest.starts_with("://") {
        // The password in scheme://name:password@host.
        let part = &rest[3..];
        let end = part
            .find(|c: char| c.is_whitespace() || "/?#\"'<>".contains(c))
            .unwrap_or(part.len());
        let name_end = part[..end].find(':')?;
        let host = part[..end].rfind('@')?;
        if name_end + 1 < host {
            return Some((at + 3 + name_end + 1, at + 3 + host));
        }
        return None;
    }
    // The rest are words, and begin where one does.
    if !first.is_ascii_alphanumeric() || before.is_some_and(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    for (prefix, least, dashes) in TOKENS {
        if let Some(tail) = rest.strip_prefix(prefix) {
            let n = run(tail, |c| {
                c.is_ascii_alphanumeric() || (dashes && matches!(c, b'-' | b'_'))
            });
            if n >= least {
                return Some((at, at + prefix.len() + n));
            }
        }
    }
    if rest.starts_with("eyJ") {
        // A signed token: three parts with dots between.
        let n = run(rest, |c| {
            c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.')
        });
        let parts: Vec<&str> = rest[..n].trim_end_matches('.').split('.').collect();
        if parts.len() >= 3 && parts[..2].iter().all(|p| p.len() >= 10) {
            return Some((at, at + n));
        }
    }
    let starts = |word: &str| {
        rest.get(..word.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(word))
    };
    if starts("bearer ") || starts("basic ") {
        let word = rest.find(' ')? + 1;
        let n = run(&rest[word..], |c| {
            c.is_ascii_alphanumeric() || b"-_.~+/=".contains(&c)
        });
        // Sixteen letters and more are also how a sentence goes on.
        if n >= 16 && rest[word..word + n].bytes().any(|c| c.is_ascii_digit()) {
            return Some((at + word, at + word + n));
        }
    }
    assigned(text, at)
}

/// The value in `NAME=value`, `"name": "value"` and the like, when the name
/// is one of a credential and the value is no word and no code.
fn assigned(text: &str, at: usize) -> Option<(usize, usize)> {
    // From the start of the whole name.
    if text[..at].ends_with(['_', '-']) {
        return None;
    }
    let rest = &text[at..];
    let n = run(rest, |c| {
        c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')
    });
    if !is_secret_name(&rest[..n]) {
        return None;
    }
    let after = rest[n..]
        .trim_start_matches(['"', '\''])
        .trim_start_matches(' ');
    let value = after
        .strip_prefix([':', '='])?
        .trim_start_matches(' ')
        .trim_start_matches(['"', '\'']);
    let start = at + (rest.len() - value.len());
    let n = run(value, |c| {
        c.is_ascii_alphanumeric() || b"-_.~+/=!@#%^&*".contains(&c)
    });
    let found = &value[..n];
    let digit = found.bytes().any(|c| c.is_ascii_digit());
    let letter = found.bytes().any(|c| c.is_ascii_alphabetic());
    // A call goes on with a bracket.
    let code = value[n..].starts_with(['(', '[', '{', ':']);
    (n >= 12 && digit && letter && !code).then_some((start, start + n))
}

/// How many bytes `text` begins with that are all `fit`, which only ASCII
/// may be.
fn run(text: &str, fit: impl Fn(u8) -> bool) -> usize {
    text.bytes()
        .position(|c| !c.is_ascii() || !fit(c))
        .unwrap_or(text.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cleaned(text: &str) -> String {
        clean(text, &[])
    }

    /// Put together here, so that no file has the form of a credential.
    fn made(prefix: &str, n: usize) -> String {
        prefix.to_owned() + &"a1B2".repeat(n.div_ceil(4))
    }

    #[test]
    fn credentials_go_and_what_is_around_them_stays() {
        for (prefix, least, _) in TOKENS {
            let text = format!("use {} now", made(prefix, least));
            assert_eq!(cleaned(&text), "use [removed] now", "{prefix}");
        }
        let part = made("eyJ", 20);
        for (text, left) in [
            (format!("a {part}.{part}.{part} b"), "a [removed] b"),
            (
                format!("Authorization: Bearer {}\nnext", made("", 20)),
                "Authorization: Bearer [removed]\nnext",
            ),
            (
                "postgres://me:hunter2@db.example.com/x".into(),
                "postgres://me:[removed]@db.example.com/x",
            ),
            (
                format!("MY_API_KEY={}\n", made("", 16)),
                "MY_API_KEY=[removed]\n",
            ),
            (
                format!("{{\"clientSecret\": \"{}\"}}", made("", 16)),
                "{\"clientSecret\": \"[removed]\"}",
            ),
            (
                format!(
                    "k:\n-----BEGIN {0} KEY-----\nabc\n-----END {0} KEY-----\nafter",
                    "PRIVATE"
                ),
                "k:\n[removed]\nafter",
            ),
            (
                format!("-----BEGIN {} KEY-----\nabc", "PRIVATE"),
                "[removed]",
            ),
        ] {
            assert_eq!(cleaned(&text), left);
        }
    }

    #[test]
    fn what_people_and_programs_write_stays() {
        for text in [
            "password = hash(input)",
            "let token = parser.next_token2();",
            "the password: at least 12 characters",
            "npm_config_registry_and_a_long_name_after_it",
            "risk-assessment-for-the-whole-of-the-team",
            "https://example.com:8080/a@b",
            "git@github.com:someone/something.git",
            "bearer of responsibilities",
            "commit 2606131a8c9d0e1f2a3b4c5d6e7f8091a2b3c4d5",
            "token: String,",
            "1697 passed; 0 failed \u{e9}\u{4e2d}\u{1f600}",
        ] {
            assert_eq!(cleaned(text), text);
        }
    }

    #[test]
    fn a_colour_hides_nothing_and_no_control_is_left() {
        let token = made("ghp_", 36);
        let (a, b) = token.split_at(10);
        assert_eq!(
            cleaned(&format!("{a}\u{1b}[31m{b}\u{1b}[0m!")),
            "[removed]!"
        );
        assert_eq!(
            cleaned("a\u{1b}]0;title\u{7}b\u{1b}]8;;x\u{1b}\\c\r\nd\u{8}\u{9b}"),
            "abc\nd"
        );
        assert_eq!(cleaned("a\u{1b}"), "a");
    }

    #[test]
    fn what_the_step_was_given_goes_whatever_its_form() {
        let known = ["open sesame".to_owned(), "x".to_owned()];
        assert_eq!(clean("say open sesame, x", &known), "say [removed], x");
    }

    #[test]
    fn every_text_in_an_answer_is_cleaned() {
        let token = made("ghp_", 36);
        let text = format!("{{\"a\":[1,{{\"b\":\"x {token}\"}}],\"c\":true}}");
        let value = clean_value(crate::json::parse(&text).unwrap(), &[]);
        assert_eq!(
            crate::json::compact(&value),
            "{\"a\":[1,{\"b\":\"x [removed]\"}],\"c\":true}"
        );
    }

    /// Any text at all, cut anywhere.
    #[test]
    fn no_text_is_too_odd() {
        let text = format!(
            "\u{e9}://\u{e9}:\u{4e2d}@ password=\u{1f600} {} -----BEGIN PRIVATE KEY",
            made("sk-ant-", 30)
        );
        for (start, _) in text.char_indices() {
            for (end, _) in text[start..].char_indices() {
                cleaned(&text[start..start + end]);
            }
        }
    }
}
