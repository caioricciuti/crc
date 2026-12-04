//! A strict reader for the part of TOML crc's own files use: tables, arrays
//! of tables, strings of all four kinds, whole numbers, booleans and arrays.
//!
//! Dates, floats, inline tables and dotted keys are refused by name rather
//! than half read. Everything keeps its line, so what reads the result can
//! say where a wrong value is. The settings file has a reader of its own,
//! which forgives; this one is for files that decide what may run.

use std::fmt;

/// How deep arrays may nest, which bounds the recursion.
const DEPTH: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    /// From 1.
    pub line: usize,
    pub message: String,
}

impl Error {
    pub fn new(line: usize, message: impl Into<String>) -> Error {
        Error {
            line,
            message: message.into(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(String),
    Int(i64),
    Bool(bool),
    List(Vec<Value>),
    Table(Table),
    /// `[[name]]`, once for each.
    Tables(Vec<Table>),
}

impl Value {
    fn kind(&self) -> &'static str {
        match self {
            Value::Text(_) => "text",
            Value::Int(_) => "a number",
            Value::Bool(_) => "true or false",
            Value::List(_) => "a list",
            Value::Table(_) => "a table",
            Value::Tables(_) => "an array of tables",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub line: usize,
    pub value: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Table {
    /// Its header's line; 0 for the file itself.
    pub line: usize,
    /// In file order.
    pub entries: Vec<Entry>,
    /// Whether it had a header, or is only on the way to one that did.
    explicit: bool,
}

impl Table {
    pub fn entry(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.key == key)
    }

    fn typed<'a, T>(
        &'a self,
        key: &str,
        wanted: &str,
        take: impl FnOnce(&'a Value) -> Option<T>,
    ) -> Result<Option<T>, Error> {
        let Some(entry) = self.entry(key) else {
            return Ok(None);
        };
        take(&entry.value).map(Some).ok_or_else(|| {
            Error::new(
                entry.line,
                format!("{key} takes {wanted}, not {}", entry.value.kind()),
            )
        })
    }

    pub fn text(&self, key: &str) -> Result<Option<&str>, Error> {
        self.typed(key, "text in quotes", |v| match v {
            Value::Text(s) => Some(s.as_str()),
            _ => None,
        })
    }

    pub fn int(&self, key: &str) -> Result<Option<i64>, Error> {
        self.typed(key, "a whole number", |v| match v {
            Value::Int(n) => Some(*n),
            _ => None,
        })
    }

    pub fn bool(&self, key: &str) -> Result<Option<bool>, Error> {
        self.typed(key, "true or false", |v| match v {
            Value::Bool(b) => Some(*b),
            _ => None,
        })
    }

    /// A list whose every item is text.
    pub fn texts(&self, key: &str) -> Result<Option<Vec<&str>>, Error> {
        self.typed(key, "a list of text in quotes", |v| match v {
            Value::List(items) => items
                .iter()
                .map(|item| match item {
                    Value::Text(s) => Some(s.as_str()),
                    _ => None,
                })
                .collect(),
            _ => None,
        })
    }

    pub fn table(&self, key: &str) -> Result<Option<&Table>, Error> {
        self.typed(key, &format!("a table, [{key}]"), |v| match v {
            Value::Table(t) => Some(t),
            _ => None,
        })
    }

    /// Every `[[key]]`, none when there is none.
    pub fn tables(&self, key: &str) -> Result<&[Table], Error> {
        let found = self.typed(key, &format!("tables, [[{key}]]"), |v| match v {
            Value::Tables(t) => Some(t.as_slice()),
            _ => None,
        })?;
        Ok(found.unwrap_or_default())
    }

    /// One error for each key that is not in `known`: a misspelt limit must
    /// not read as no limit.
    pub fn unknown(&self, known: &[&str]) -> Vec<Error> {
        self.entries
            .iter()
            .filter(|e| !known.contains(&e.key.as_str()))
            .map(|e| Error::new(e.line, format!("nothing here is called {}", e.key)))
            .collect()
    }
}

/// The whole file as one table, or the first thing wrong with it.
pub fn parse(text: &str) -> Result<Table, Error> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut parser = Parser {
        rest: text,
        line: 1,
    };
    let mut root = Table {
        explicit: true,
        ..Table::default()
    };
    // The table the keys go into: the path of the last header.
    let mut at: Vec<String> = Vec::new();
    loop {
        parser.skip_blank()?;
        match parser.peek() {
            None => return Ok(root),
            Some('[') => {
                let line = parser.line;
                let (path, array) = parser.header()?;
                open(&mut root, &path, array, line)?;
                at = path;
            }
            Some(_) => {
                let line = parser.line;
                let key = parser.key()?;
                parser.skip_spaces();
                match parser.peek() {
                    Some('=') => parser.bump(),
                    Some('.') => {
                        return Err(Error::new(line, "dotted keys are not read; use a [table]"));
                    }
                    _ => return Err(Error::new(line, format!("expected = after {key}"))),
                };
                parser.skip_spaces();
                let value = parser.value(0)?;
                parser.end_of_line()?;
                let table = reach(&mut root, &at, line)?;
                if table.entry(&key).is_some() {
                    return Err(Error::new(line, format!("{key} is set twice")));
                }
                table.entries.push(Entry { key, line, value });
            }
        }
    }
}

/// The table at `path`, through the last of each array of tables on the
/// way, with the missing ones made.
fn reach<'a>(root: &'a mut Table, path: &[String], line: usize) -> Result<&'a mut Table, Error> {
    let mut table = root;
    for name in path {
        let at = match table.entries.iter().position(|e| e.key == *name) {
            Some(at) => at,
            None => {
                table.entries.push(Entry {
                    key: name.clone(),
                    line,
                    value: Value::Table(Table {
                        line,
                        ..Table::default()
                    }),
                });
                table.entries.len() - 1
            }
        };
        let wrong = || Error::new(line, format!("{name} is already a value, not a table"));
        table = match &mut table.entries[at].value {
            Value::Table(t) => t,
            Value::Tables(all) => all.last_mut().ok_or_else(wrong)?,
            _ => return Err(wrong()),
        };
    }
    Ok(table)
}

/// Makes the table a header names.
fn open(root: &mut Table, path: &[String], array: bool, line: usize) -> Result<(), Error> {
    let Some((name, parents)) = path.split_last() else {
        return Err(Error::new(line, "a table needs a name"));
    };
    let parent = reach(root, parents, line)?;
    let new = Table {
        line,
        explicit: true,
        entries: Vec::new(),
    };
    let Some(entry) = parent.entries.iter_mut().find(|e| e.key == *name) else {
        let value = if array {
            Value::Tables(vec![new])
        } else {
            Value::Table(new)
        };
        parent.entries.push(Entry {
            key: name.clone(),
            line,
            value,
        });
        return Ok(());
    };
    match &mut entry.value {
        Value::Tables(all) if array => all.push(new),
        // [a.b] before [a]: the one made on the way gets its header.
        Value::Table(t) if !array && !t.explicit => {
            t.explicit = true;
            t.line = line;
        }
        _ => return Err(Error::new(line, format!("{name} is already set"))),
    }
    Ok(())
}

struct Parser<'a> {
    rest: &'a str,
    line: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.rest.chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.rest = &self.rest[c.len_utf8()..];
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn eat(&mut self, what: &str) -> bool {
        let Some(rest) = self.rest.strip_prefix(what) else {
            return false;
        };
        self.line += what.matches('\n').count();
        self.rest = rest;
        true
    }

    fn error<T>(&self, message: impl Into<String>) -> Result<T, Error> {
        Err(Error::new(self.line, message))
    }

    fn skip_spaces(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t']);
    }

    fn skip_comment(&mut self) {
        if self.peek() == Some('#') {
            let end = self.rest.find('\n').unwrap_or(self.rest.len());
            self.rest = &self.rest[end..];
        }
    }

    fn newline(&mut self) -> bool {
        self.eat("\r\n") || self.eat("\n")
    }

    /// Spaces, comments and line ends.
    fn skip_blank(&mut self) -> Result<(), Error> {
        loop {
            self.skip_spaces();
            self.skip_comment();
            if !self.newline() {
                return Ok(());
            }
        }
    }

    fn end_of_line(&mut self) -> Result<(), Error> {
        self.skip_spaces();
        self.skip_comment();
        if self.rest.is_empty() || self.newline() {
            return Ok(());
        }
        self.error("expected the end of the line")
    }

    fn header(&mut self) -> Result<(Vec<String>, bool), Error> {
        let array = self.eat("[[");
        if !array {
            self.eat("[");
        }
        let mut path = Vec::new();
        loop {
            self.skip_spaces();
            path.push(self.key()?);
            self.skip_spaces();
            if !self.eat(".") {
                break;
            }
        }
        if !self.eat(if array { "]]" } else { "]" }) {
            return self.error("the table's name is not closed");
        }
        self.end_of_line()?;
        Ok((path, array))
    }

    fn key(&mut self) -> Result<String, Error> {
        match self.peek() {
            Some('"') => {
                self.bump();
                self.basic()
            }
            Some('\'') => {
                self.bump();
                self.literal()
            }
            _ => {
                let bare = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
                let end = self.rest.find(|c| !bare(c)).unwrap_or(self.rest.len());
                if end == 0 {
                    return self.error("expected a name");
                }
                let key = self.rest[..end].to_owned();
                self.rest = &self.rest[end..];
                Ok(key)
            }
        }
    }

    fn value(&mut self, depth: usize) -> Result<Value, Error> {
        if self.eat("\"\"\"") {
            return self.long_basic().map(Value::Text);
        }
        if self.eat("'''") {
            return self.long_literal().map(Value::Text);
        }
        match self.peek() {
            Some('"') => {
                self.bump();
                self.basic().map(Value::Text)
            }
            Some('\'') => {
                self.bump();
                self.literal().map(Value::Text)
            }
            Some('[') => {
                self.bump();
                self.list(depth)
            }
            Some('{') => self.error("inline tables are not read; use a [table]"),
            _ => self.word(),
        }
    }

    fn list(&mut self, depth: usize) -> Result<Value, Error> {
        if depth >= DEPTH {
            return self.error("lists are nested too deep");
        }
        let mut items = Vec::new();
        loop {
            self.skip_blank()?;
            if self.eat("]") {
                return Ok(Value::List(items));
            }
            items.push(self.value(depth + 1)?);
            self.skip_blank()?;
            if !self.eat(",") && self.peek() != Some(']') {
                return self.error("expected , or ] in the list");
            }
        }
    }

    /// A number or a boolean.
    fn word(&mut self) -> Result<Value, Error> {
        let ends = |c: char| c.is_whitespace() || matches!(c, ',' | ']' | '#');
        let end = self.rest.find(ends).unwrap_or(self.rest.len());
        let word = &self.rest[..end];
        let value = match word {
            "" => return self.error("expected a value"),
            "true" => Value::Bool(true),
            "false" => Value::Bool(false),
            _ => {
                let digits = word.strip_prefix(['+', '-']).unwrap_or(word);
                let whole = !digits.is_empty()
                    && digits
                        .split('_')
                        .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
                    && (digits == "0" || !digits.starts_with('0'));
                let number = whole.then(|| word.replace('_', "").parse().ok()).flatten();
                match number {
                    Some(n) => Value::Int(n),
                    None if digits.starts_with(|c: char| c.is_ascii_digit()) => {
                        return self.error(format!("{word} is not a whole number crc can read"));
                    }
                    None => return self.error(format!("{word} needs quotes around it")),
                }
            }
        };
        self.rest = &self.rest[end..];
        Ok(value)
    }

    /// The next character of a string, or an error for one TOML does not
    /// allow in it as it is.
    fn char_in_string(&mut self, long: bool) -> Result<char, Error> {
        match self.peek() {
            None => self.error("the text is not closed"),
            Some('\n') if !long => self.error("the text is not closed on its line"),
            // A line end in long text is one \n, however the file has it.
            Some('\r') if long && self.eat("\r\n") => Ok('\n'),
            Some(c) if c.is_control() && c != '\t' && c != '\n' => {
                self.error(format!("text cannot hold the character U+{:04X}", c as u32))
            }
            Some(c) => {
                self.bump();
                Ok(c)
            }
        }
    }

    fn basic(&mut self) -> Result<String, Error> {
        let mut out = String::new();
        loop {
            match self.char_in_string(false)? {
                '"' => return Ok(out),
                '\\' => out.push(self.escape()?),
                c => out.push(c),
            }
        }
    }

    fn literal(&mut self) -> Result<String, Error> {
        let mut out = String::new();
        loop {
            match self.char_in_string(false)? {
                '\'' => return Ok(out),
                c => out.push(c),
            }
        }
    }

    fn long_basic(&mut self) -> Result<String, Error> {
        // A line end right after the quotes is not part of the text.
        self.newline();
        let mut out = String::new();
        loop {
            if let Some(quotes) = self.closing('"') {
                out.push_str(quotes);
                return Ok(out);
            }
            match self.char_in_string(true)? {
                '\\' => {
                    // At the end of a line it joins the next one to it.
                    let after = self.rest.trim_start_matches([' ', '\t']);
                    if after.starts_with('\n') || after.starts_with("\r\n") {
                        while self.peek().is_some_and(|c| " \t\r\n".contains(c)) {
                            self.bump();
                        }
                    } else {
                        out.push(self.escape()?);
                    }
                }
                c => out.push(c),
            }
        }
    }

    fn long_literal(&mut self) -> Result<String, Error> {
        self.newline();
        let mut out = String::new();
        loop {
            if let Some(quotes) = self.closing('\'') {
                out.push_str(quotes);
                return Ok(out);
            }
            out.push(self.char_in_string(true)?);
        }
    }

    /// Past the three quotes that close long text, with the one or two
    /// before them that belong to it.
    fn closing(&mut self, quote: char) -> Option<&'a str> {
        let rest = self.rest;
        let run = rest.len() - rest.trim_start_matches(quote).len();
        if run < 3 {
            return None;
        }
        let own = (run - 3).min(2);
        self.rest = &rest[own + 3..];
        Some(&rest[..own])
    }

    fn escape(&mut self) -> Result<char, Error> {
        let Some(c) = self.bump() else {
            return self.error("the text is not closed");
        };
        let digits = match c {
            'b' => return Ok('\u{8}'),
            't' => return Ok('\t'),
            'n' => return Ok('\n'),
            'f' => return Ok('\u{c}'),
            'r' => return Ok('\r'),
            '"' | '\\' => return Ok(c),
            'u' => 4,
            'U' => 8,
            _ => return self.error(format!("\\{c} means nothing; write \\\\ for a backslash")),
        };
        let code = self
            .rest
            .get(..digits)
            .filter(|hex| hex.bytes().all(|b| b.is_ascii_hexdigit()))
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .and_then(char::from_u32);
        match code {
            Some(c) => {
                self.rest = &self.rest[digits..];
                Ok(c)
            }
            None => self.error(format!("\\{c} needs {digits} hex digits of a character")),
        }
    }
}

/// `text` as a basic string, which reads back as it was.
pub fn quote(text: &str) -> String {
    let mut out = String::from('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrong(text: &str) -> String {
        parse(text).unwrap_err().to_string()
    }

    #[test]
    fn a_flow_reads_with_its_steps_under_the_right_loop() {
        let root = parse(
            r#"
# a comment
version = 1
name = "feature"   # after a value

[inputs.task]
required = true

[[step]]
id = "plan"
needs = []

[[loop]]
id = "fix"
max = 3

  [[loop.step]]
  id = "review"

  [[loop.step]]
  id = "fix"
  run = [
    "make",   # with a comment
    "test",
  ]

[[loop]]
id = "second"
  [[loop.step]]
  id = "other"
"#,
        )
        .unwrap();
        assert_eq!(root.int("version"), Ok(Some(1)));
        assert_eq!(root.text("name"), Ok(Some("feature")));
        let inputs = root.table("inputs").unwrap().unwrap();
        let task = inputs.table("task").unwrap().unwrap();
        assert_eq!(task.bool("required"), Ok(Some(true)));
        assert_eq!(root.tables("step").unwrap().len(), 1);
        let loops = root.tables("loop").unwrap();
        let ids = |t: &Table| -> Vec<String> {
            t.tables("step")
                .unwrap()
                .iter()
                .map(|s| s.text("id").unwrap().unwrap().to_owned())
                .collect()
        };
        assert_eq!(ids(&loops[0]), ["review", "fix"]);
        assert_eq!(ids(&loops[1]), ["other"]);
        let fix = &loops[0].tables("step").unwrap()[1];
        assert_eq!(fix.texts("run"), Ok(Some(vec!["make", "test"])));
        assert_eq!(fix.line, 20);
    }

    #[test]
    fn the_four_kinds_of_text() {
        let root = parse(concat!(
            "a = \"tab\\t quote\\\" \\u00e9 \\U0001F600\"\n",
            "b = 'C:\\new'\n",
            "c = \"\"\"\nfirst\nsecond \\\n   joined \"quoted\" \"\"\"\"\n",
            "d = '''\r\nas\\n is\r\nit'''\n",
            "e = \"\"\n",
        ))
        .unwrap();
        assert_eq!(root.text("a"), Ok(Some("tab\t quote\" \u{e9} \u{1F600}")));
        assert_eq!(root.text("b"), Ok(Some("C:\\new")));
        assert_eq!(
            root.text("c"),
            Ok(Some("first\nsecond joined \"quoted\" \""))
        );
        assert_eq!(root.text("d"), Ok(Some("as\\n is\nit")));
        assert_eq!(root.text("e"), Ok(Some("")));
    }

    #[test]
    fn quoted_text_reads_back() {
        let odd = "a \"b\" \\c\n\t\u{1}\u{7f} \u{e9}";
        let root = parse(&format!("a = {}", quote(odd))).unwrap();
        assert_eq!(root.text("a"), Ok(Some(odd)));
    }

    #[test]
    fn a_line_after_long_text_keeps_its_number() {
        assert_eq!(
            wrong("a = \"\"\"\none\ntwo \\\n three\n\"\"\"\nb = oops\n"),
            "line 6: oops needs quotes around it"
        );
        assert_eq!(
            wrong("a = [\n1,\n2\n]\r\n\r\nb ="),
            "line 6: expected a value"
        );
    }

    #[test]
    fn what_is_not_read_is_refused_by_name() {
        for (text, said) in [
            ("a = 1.5", "1.5 is not a whole number"),
            ("a = 2026-12-04", "2026-12-04 is not a whole number"),
            ("a = 007", "007 is not a whole number"),
            ("a = 1__0", "1__0 is not a whole number"),
            ("a = 99999999999999999999", "is not a whole number"),
            ("a = { b = 1 }", "inline tables are not read"),
            ("a.b = 1", "dotted keys are not read"),
            ("a = yes", "yes needs quotes"),
            ("a = \"x\\q\"", "\\q means nothing"),
            ("a = \"\\ud800\"", "needs 4 hex digits"),
            ("a = \"open", "the text is not closed"),
            ("a = \"open\nb = 1", "not closed on its line"),
            ("a = \"\"\"open", "the text is not closed"),
            ("a = \"\u{1b}\"", "U+001B"),
            ("a = [1", "expected , or ]"),
            ("a = 1 2", "expected the end of the line"),
            ("a", "expected = after a"),
            ("= 1", "expected a name"),
            ("[a", "is not closed"),
            ("[[a]", "is not closed"),
            ("[]", "expected a name"),
        ] {
            let error = wrong(text);
            assert!(error.contains(said), "{text:?}: {error}");
        }
        assert!(wrong(&format!("a = {}", "[".repeat(100))).contains("too deep"));
    }

    #[test]
    fn nothing_is_set_twice() {
        assert_eq!(wrong("a = 1\na = 2"), "line 2: a is set twice");
        assert_eq!(wrong("[a]\n[a]"), "line 2: a is already set");
        assert_eq!(wrong("[a]\n[[a]]"), "line 2: a is already set");
        assert_eq!(wrong("[[a]]\n[a]"), "line 2: a is already set");
        assert!(wrong("a = 1\n[a.b]").contains("already a value"));
        // [a] after [a.b] is the same table, once.
        let root = parse("[a.b]\nx = 1\n[a]\ny = 2").unwrap();
        let a = root.table("a").unwrap().unwrap();
        assert_eq!(a.int("y"), Ok(Some(2)));
        assert_eq!(a.table("b").unwrap().unwrap().int("x"), Ok(Some(1)));
        assert!(parse("[a.b]\n[a]\n[a]").is_err());
    }

    #[test]
    fn a_wrong_kind_and_an_unknown_key_say_their_line() {
        let root = parse("max = \"3\"\nneeds = [\"a\", 1]\nmaxx = 3").unwrap();
        assert_eq!(
            root.int("max").unwrap_err().to_string(),
            "line 1: max takes a whole number, not text"
        );
        assert_eq!(root.texts("needs").unwrap_err().line, 2);
        assert_eq!(root.text("none"), Ok(None));
        let unknown = root.unknown(&["max", "needs"]);
        assert_eq!(unknown.len(), 1);
        assert_eq!(
            unknown[0].to_string(),
            "line 3: nothing here is called maxx"
        );
    }

    /// Cut anywhere, it answers; it never panics or hangs.
    #[test]
    fn any_prefix_of_a_file_is_read_or_refused() {
        let text = "[a.\"b c\"]\nx = [\"\u{e9}\\u00e9\", 'l', [1, -2]]\n[[s]]\np = \"\"\"\r\nq\\\n r\"\"\"\"\"\nt = true # \u{1F600}\n";
        for (at, _) in text.char_indices() {
            let _ = parse(&text[..at]);
        }
        assert!(parse(text).is_ok());
    }
}
