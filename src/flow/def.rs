//! A flow's definition: the TOML file, read and checked whole before
//! anything of it runs.
//!
//! Everything a run could trip over later that can be known now is an error
//! here, each with its line: a name that points nowhere, a circle, a loop
//! without an end, two steps that could write one tree at once. What is
//! left for the run is what only the run can know.

use crate::json::Value;
use crate::provider::Access;
use crate::toml::{self, Error, Table};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The format's version, the only one there is.
const VERSION: i64 = 1;

/// Bounds a file can only lower, so none can run away with a plan's limits.
const MAX_PARALLEL: i64 = 8;
const MAX_PASSES: i64 = 10;
const MAX_AGENT_RUNS: i64 = 100;
const MAX_MINUTES: i64 = 24 * 60;
const MAX_ATTEMPTS: i64 = 5;
/// Steps in one file, a loop's own included.
const MAX_STEPS: usize = 100;

#[derive(Clone, Debug, PartialEq)]
pub struct Flow {
    pub name: String,
    pub inputs: Vec<Input>,
    pub limits: Limits,
    /// In file order, loops after steps.
    pub nodes: Vec<Node>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Input {
    pub name: String,
    pub required: bool,
    pub default: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub parallel: u32,
    pub agent_runs: u32,
    pub wall_minutes: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Step(Step),
    Loop(Loop),
}

/// Steps run again until a condition holds, `max` times at most. Reaching
/// the end without it is a failure, or a question to the person.
#[derive(Clone, Debug, PartialEq)]
pub struct Loop {
    pub id: String,
    pub needs: Vec<String>,
    pub when: Option<Condition>,
    pub max: u32,
    pub until: Condition,
    /// Whether a person is asked how to go on when it is out of passes.
    pub asks: bool,
    pub steps: Vec<Step>,
    pub line: usize,
}

impl Loop {
    /// The steps that come after everything `until` looks at: whether a pass
    /// was the last is known before they start.
    pub fn after_until(&self) -> Vec<&Step> {
        let looks_at: BTreeSet<&str> = (self.until.parts.iter())
            .filter_map(|part| part.left.step())
            .collect();
        if looks_at.is_empty() {
            return Vec::new();
        }
        let after = |step: &&Step| {
            let mut before: BTreeSet<&str> = BTreeSet::new();
            let mut left: Vec<&str> = step.needs.iter().map(String::as_str).collect();
            while let Some(id) = left.pop() {
                if before.insert(id) {
                    let needs = self.steps.iter().filter(|s| s.id == id);
                    left.extend(needs.flat_map(|s| s.needs.iter().map(String::as_str)));
                }
            }
            looks_at.is_subset(&before)
        };
        self.steps.iter().filter(after).collect()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: String,
    pub needs: Vec<String>,
    pub when: Option<Condition>,
    /// How often it may be tried in all.
    pub attempts: u32,
    pub timeout_minutes: u32,
    /// Whether what needs it goes on when it fails.
    pub continue_on_failure: bool,
    /// Whether it starts again by itself after the run was cut off in it.
    pub retry_interrupted: bool,
    pub work: Work,
    pub line: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Work {
    Agent(Agent),
    Shell(Shell),
    /// A person says yes or no.
    Human {
        prompt: Template,
        /// Checks that must still hold for what is being approved.
        requires_fresh: Vec<String>,
    },
    /// Done by crc itself; see [`Step::asks_first`].
    Git(Git),
}

/// What crc does with the files of a run. All but the first stays when the
/// run is over.
#[derive(Clone, Debug, PartialEq)]
pub enum Git {
    /// What was done in several worktrees, in one that is new. Nobody is
    /// asked, as it is only for the steps after.
    Integrate { trees: Vec<String>, into: String },
    /// The files of a worktree, as one commit on a new branch.
    Commit {
        tree: String,
        message: Template,
        requires_fresh: Vec<String>,
    },
    /// What the step `commit` committed.
    Push { commit: String, remote: String },
    /// For what the step `push` pushed.
    OpenPr {
        push: String,
        /// `None` for the remote's main branch.
        base: Option<String>,
        title: Template,
        body: Template,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    /// Bound to a profile by the person, never by the file.
    pub role: String,
    pub access: Access,
    pub shell: bool,
    pub tree: Option<String>,
    pub prompt: Template,
    /// The shape of its answer; plain text without one.
    pub schema: Option<Value>,
    pub different_provider_from: Option<String>,
    pub max_turns: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    /// The program and its arguments, given to it as they are.
    pub run: Vec<String>,
    pub tree: Option<String>,
    /// What passing shows, for a gate to require.
    pub verifies: Option<String>,
    /// Check a fresh copy of the proposed files.
    pub clean: bool,
    /// Files it must leave, in its tree.
    pub artifacts: Vec<String>,
}

impl Node {
    pub fn id(&self) -> &str {
        match self {
            Node::Step(s) => &s.id,
            Node::Loop(l) => &l.id,
        }
    }

    pub fn needs(&self) -> &[String] {
        match self {
            Node::Step(s) => &s.needs,
            Node::Loop(l) => &l.needs,
        }
    }

    pub fn steps(&self) -> &[Step] {
        match self {
            Node::Step(s) => std::slice::from_ref(s),
            Node::Loop(l) => &l.steps,
        }
    }
}

impl Step {
    /// The tree it works in and whether it changes it. A command may write
    /// whatever it likes there.
    pub fn tree(&self) -> Option<(&str, bool)> {
        match &self.work {
            Work::Agent(a) => Some((a.tree.as_deref()?, a.access == Access::Write)),
            Work::Shell(s) => Some((s.tree.as_deref()?, true)),
            Work::Git(Git::Commit { tree, .. }) => Some((tree, false)),
            Work::Git(Git::Integrate { into, .. }) => Some((into, true)),
            Work::Human { .. } | Work::Git(_) => None,
        }
    }

    /// Whether it is only done after a person said yes to all of it.
    pub fn asks_first(&self) -> bool {
        match &self.work {
            Work::Git(git) => !matches!(git, Git::Integrate { .. }),
            _ => false,
        }
    }

    /// The checks that have to hold when a person says yes to it.
    pub fn requires_fresh(&self) -> &[String] {
        match &self.work {
            Work::Human { requires_fresh, .. } | Work::Git(Git::Commit { requires_fresh, .. }) => {
                requires_fresh
            }
            _ => &[],
        }
    }
}

/// What a condition or a prompt takes from the run.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Reference {
    Input(String),
    Status(String),
    /// A step's answer, or the part of it along a path of names.
    Output(String, Vec<String>),
}

impl Reference {
    fn parse(text: &str) -> Result<Reference, String> {
        let parts: Vec<&str> = text.split('.').collect();
        let owned = |s: &&str| (*s).to_owned();
        if parts.iter().all(|p| is_name(p)) {
            match parts[..] {
                ["inputs", name] => return Ok(Reference::Input(name.into())),
                ["steps", id, "status"] => return Ok(Reference::Status(id.into())),
                ["steps", id, "output", ..] => {
                    return Ok(Reference::Output(
                        id.into(),
                        parts[3..].iter().map(owned).collect(),
                    ));
                }
                _ => {}
            }
        }
        Err(format!(
            "{text:?} is not inputs.name, steps.id.status or steps.id.output"
        ))
    }

    pub fn step(&self) -> Option<&str> {
        match self {
            Reference::Input(_) => None,
            Reference::Status(id) | Reference::Output(id, _) => Some(id),
        }
    }
}

impl fmt::Display for Reference {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Reference::Input(name) => write!(f, "inputs.{name}"),
            Reference::Status(id) => write!(f, "steps.{id}.status"),
            Reference::Output(id, path) => {
                write!(f, "steps.{id}.output")?;
                path.iter().try_for_each(|part| write!(f, ".{part}"))
            }
        }
    }
}

/// Text with values put into it: `Fix {{steps.review.output}}`. What goes in
/// is not read again, so an answer cannot bring a reference of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Template(pub Vec<Piece>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Value(Reference),
}

impl Template {
    fn parse(text: &str) -> Result<Template, String> {
        let mut pieces = Vec::new();
        let mut rest = text;
        while let Some(start) = rest.find("{{") {
            if start > 0 {
                pieces.push(Piece::Text(rest[..start].into()));
            }
            let after = &rest[start + 2..];
            let end = after.find("}}").ok_or("a {{ is never closed")?;
            pieces.push(Piece::Value(Reference::parse(after[..end].trim())?));
            rest = &after[end + 2..];
        }
        if !rest.is_empty() {
            pieces.push(Piece::Text(rest.into()));
        }
        Ok(Template(pieces))
    }

    /// The text, with each reference as `value` gives it. An error is one
    /// there is no value for: a prompt with a hole in it is not sent.
    pub fn fill(
        &self,
        value: &mut dyn FnMut(&Reference) -> Option<String>,
    ) -> Result<String, Reference> {
        let mut out = String::new();
        for piece in &self.0 {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Value(reference) => {
                    out.push_str(&value(reference).ok_or_else(|| reference.clone())?);
                }
            }
        }
        Ok(out)
    }
}

/// `a == 'x' and b != 3`. All `and` or all `or`: which binds tighter is not
/// something to have to know.
#[derive(Clone, Debug, PartialEq)]
pub struct Condition {
    pub any: bool,
    pub parts: Vec<Comparison>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub left: Reference,
    pub equal: bool,
    /// Text, a whole number, or a boolean.
    pub right: Value,
}

impl Condition {
    fn parse(text: &str) -> Result<Condition, String> {
        let mut words = words(text)?.into_iter().peekable();
        let mut parts = Vec::new();
        let mut any = None;
        loop {
            let left = match words.next() {
                Some(Word::Bare(word)) => Reference::parse(&word)?,
                _ => return Err("expected inputs.name or steps.id.something".into()),
            };
            let equal = match words.next() {
                Some(Word::Bare(w)) if w == "==" => true,
                Some(Word::Bare(w)) if w == "!=" => false,
                _ => return Err("expected == or !=".into()),
            };
            let right = match words.next() {
                Some(Word::Quoted(text)) => Value::String(text),
                Some(Word::Bare(w)) if w == "true" => Value::Bool(true),
                Some(Word::Bare(w)) if w == "false" => Value::Bool(false),
                Some(Word::Bare(w)) if w.parse::<i64>().is_ok() => Value::Number(w),
                _ => return Err("expected 'text', a whole number, true or false".into()),
            };
            parts.push(Comparison { left, equal, right });
            let or = match words.next() {
                None => break,
                Some(Word::Bare(w)) if w == "and" => false,
                Some(Word::Bare(w)) if w == "or" => true,
                _ => return Err("expected and, or, or the end".into()),
            };
            if any.is_some_and(|any| any != or) {
                return Err("and with or is not read; use one of them".into());
            }
            any = Some(or);
        }
        Ok(Condition {
            any: any.unwrap_or(false),
            parts,
        })
    }

    /// Whether it holds, with each reference as `value` gives it. An error
    /// is one there is no value for, which is neither yes nor no.
    pub fn holds(
        &self,
        value: &mut dyn FnMut(&Reference) -> Option<Value>,
    ) -> Result<bool, Reference> {
        let mut held = Vec::new();
        // Every part is looked at, so a hole in one is found whichever way
        // the others go.
        for part in &self.parts {
            let left = value(&part.left).ok_or_else(|| part.left.clone())?;
            held.push(same(&left, &part.right) == part.equal);
        }
        Ok(if self.any {
            held.contains(&true)
        } else {
            !held.contains(&false)
        })
    }
}

/// `3` and `"3"` are not the same.
fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(a), Value::Number(b)) => match (a.parse::<i64>(), b.parse::<i64>()) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        },
        _ => a == b,
    }
}

enum Word {
    Bare(String),
    Quoted(String),
}

fn words(text: &str) -> Result<Vec<Word>, String> {
    let mut out = Vec::new();
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let end;
        if let Some(inner) = rest.strip_prefix('\'') {
            let close = inner.find('\'').ok_or("a ' is never closed")?;
            out.push(Word::Quoted(inner[..close].into()));
            end = close + 2;
        } else {
            end = rest
                .find(|c: char| c.is_whitespace() || c == '\'')
                .unwrap_or(rest.len());
            out.push(Word::Bare(rest[..end].into()));
        }
        rest = rest[end..].trim_start();
    }
    Ok(out)
}

/// Small letters, digits, `-` and `_`, starting with a letter: ids end up in
/// branch names, folders and these expressions.
fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c.is_ascii_lowercase())
        && text.len() <= 40
        && text
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// The shapes a file can ask for by name.
fn shape(name: &str) -> Option<&'static str> {
    Some(match name {
        "plan" => {
            r#"{"type":"object","additionalProperties":false,"required":["summary","steps","risks"],"properties":{"summary":{"type":"string"},"steps":{"type":"array","items":{"type":"string"}},"risks":{"type":"array","items":{"type":"string"}}}}"#
        }
        "findings" => {
            r#"{"type":"object","additionalProperties":false,"required":["summary","findings"],"properties":{"summary":{"type":"string"},"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["severity","file","line","problem"],"properties":{"severity":{"type":"string","enum":["high","medium","low"]},"file":{"type":"string"},"line":{"type":"integer"},"problem":{"type":"string"}}}}}}"#
        }
        "review" => {
            r#"{"type":"object","additionalProperties":false,"required":["verdict","summary","findings"],"properties":{"verdict":{"type":"string","enum":["approve","change"]},"summary":{"type":"string"},"findings":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["severity","file","line","problem"],"properties":{"severity":{"type":"string","enum":["high","medium","low"]},"file":{"type":"string"},"line":{"type":"integer"},"problem":{"type":"string"}}}}}}"#
        }
        _ => return None,
    })
}

/// The flow in `text`, or everything wrong with it, by line.
pub fn parse(text: &str) -> Result<Flow, Vec<Error>> {
    let root = toml::parse(text).map_err(|e| vec![e])?;
    let mut reader = Reader { errors: Vec::new() };
    let flow = reader.flow(&root);
    let mut errors = reader.errors;
    // The graph is only looked at once its parts are sound: a step that
    // could not be read would be missing from it, and be named again.
    if errors.is_empty() {
        errors = check(&flow);
    }
    if errors.is_empty() {
        Ok(flow)
    } else {
        errors.sort_by_key(|e| e.line);
        Err(errors)
    }
}

struct Reader {
    errors: Vec<Error>,
}

/// The line `key` is on, or its table's when it is missing.
fn line(table: &Table, key: &str) -> usize {
    table.entry(key).map_or(table.line.max(1), |e| e.line)
}

impl Reader {
    fn keep<T: Default>(&mut self, read: Result<T, Error>) -> T {
        read.unwrap_or_else(|e| {
            self.errors.push(e);
            T::default()
        })
    }

    fn wrong(&mut self, table: &Table, key: &str, why: impl Into<String>) {
        self.errors.push(Error::new(line(table, key), why));
    }

    fn known(&mut self, table: &Table, keys: &[&str]) {
        self.errors.extend(table.unknown(keys));
    }

    fn text(&mut self, table: &Table, key: &str) -> Option<String> {
        self.keep(table.text(key)).map(str::to_owned)
    }

    fn name(&mut self, table: &Table, key: &str) -> Option<String> {
        let name = self.text(table, key)?;
        if !is_name(&name) {
            self.wrong(
                table,
                key,
                format!("{key} is a small letter, then letters, digits, - or _, 40 at most"),
            );
        }
        Some(name)
    }

    fn needed(&mut self, table: &Table, key: &str) -> String {
        if table.entry(key).is_none() {
            self.wrong(table, key, format!("{key} is missing"));
            return String::new();
        }
        self.name(table, key).unwrap_or_default()
    }

    fn texts(&mut self, table: &Table, key: &str) -> Vec<String> {
        self.keep(table.texts(key))
            .unwrap_or_default()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    fn number(&mut self, table: &Table, key: &str, default: u32, max: i64) -> u32 {
        match self.keep(table.int(key)) {
            None => default,
            Some(n) if (1..=max).contains(&n) => n as u32,
            Some(n) => {
                self.wrong(table, key, format!("{key} is from 1 to {max}, not {n}"));
                default
            }
        }
    }

    fn flag(&mut self, table: &Table, key: &str) -> bool {
        self.keep(table.bool(key)).unwrap_or(false)
    }

    fn condition(&mut self, table: &Table, key: &str) -> Option<Condition> {
        let text = self.text(table, key)?;
        match Condition::parse(&text) {
            Ok(condition) => Some(condition),
            Err(why) => {
                self.wrong(table, key, format!("{key}: {why}"));
                None
            }
        }
    }

    fn template(&mut self, table: &Table, key: &str) -> Template {
        let text = self.text(table, key).unwrap_or_default();
        if text.trim().is_empty() {
            self.wrong(table, key, format!("{key} is missing or empty"));
        }
        match Template::parse(&text) {
            Ok(template) => template,
            Err(why) => {
                self.wrong(table, key, format!("{key}: {why}"));
                Template(Vec::new())
            }
        }
    }

    fn flow(&mut self, root: &Table) -> Flow {
        self.known(
            root,
            &["version", "name", "inputs", "limits", "step", "loop"],
        );
        match self.keep(root.int("version")) {
            Some(VERSION) => {}
            _ => self.wrong(root, "version", "version = 1 is the only one crc reads"),
        }
        let name = self.needed(root, "name");
        let mut inputs = Vec::new();
        if let Some(table) = self.keep(root.table("inputs")) {
            for entry in &table.entries {
                if !is_name(&entry.key) {
                    self.wrong(table, &entry.key, format!("{} is not a name", entry.key));
                }
                let Some(input) = self.keep(table.table(&entry.key)) else {
                    continue;
                };
                self.known(input, &["type", "required", "default"]);
                if self.text(input, "type").is_some_and(|t| t != "text") {
                    self.wrong(input, "type", "type is \"text\"");
                }
                let input = Input {
                    name: entry.key.clone(),
                    required: self.flag(input, "required"),
                    default: self.text(input, "default"),
                };
                if !input.required && input.default.is_none() {
                    self.wrong(
                        table,
                        &entry.key,
                        format!("{} needs required = true or a default", entry.key),
                    );
                }
                inputs.push(input);
            }
        }
        let empty = Table::default();
        let limits = self.keep(root.table("limits")).unwrap_or(&empty);
        self.known(limits, &["parallel", "agent_runs", "wall_minutes"]);
        let limits = Limits {
            parallel: self.number(limits, "parallel", 2, MAX_PARALLEL),
            agent_runs: self.number(limits, "agent_runs", 12, MAX_AGENT_RUNS),
            wall_minutes: self.number(limits, "wall_minutes", 120, MAX_MINUTES),
        };
        let mut nodes = Vec::new();
        for table in self.keep(root.tables("step")) {
            nodes.push(Node::Step(self.step(table)));
        }
        for table in self.keep(root.tables("loop")) {
            nodes.push(Node::Loop(self.a_loop(table)));
        }
        if nodes.is_empty() {
            self.wrong(root, "step", "a flow needs a [[step]]");
        }
        if nodes.iter().map(|n| n.steps().len()).sum::<usize>() > MAX_STEPS {
            self.wrong(root, "step", format!("more than {MAX_STEPS} steps"));
        }
        Flow {
            name,
            inputs,
            limits,
            nodes,
        }
    }

    fn a_loop(&mut self, table: &Table) -> Loop {
        self.known(
            table,
            &[
                "id",
                "needs",
                "when",
                "max",
                "until",
                "on_exhausted",
                "step",
            ],
        );
        if table.entry("max").is_none() {
            self.wrong(
                table,
                "max",
                "a loop needs max, the most passes it may take",
            );
        }
        let until = self.condition(table, "until");
        if table.entry("until").is_none() {
            self.wrong(table, "until", "a loop needs until, what ends it");
        }
        let steps: Vec<Step> = self
            .keep(table.tables("step"))
            .iter()
            .map(|t| self.step(t))
            .collect();
        if steps.is_empty() {
            self.wrong(table, "step", "a loop needs a [[loop.step]]");
        }
        Loop {
            id: self.needed(table, "id"),
            needs: self.texts(table, "needs"),
            when: self.condition(table, "when"),
            max: self.number(table, "max", 1, MAX_PASSES),
            until: until.unwrap_or(Condition {
                any: false,
                parts: Vec::new(),
            }),
            asks: self.choice(table, "on_exhausted", "fail", "ask"),
            steps,
            line: table.line,
        }
    }

    fn step(&mut self, table: &Table) -> Step {
        const ANY: [&str; 8] = [
            "id",
            "kind",
            "needs",
            "when",
            "attempts",
            "timeout_minutes",
            "on_failure",
            "on_interrupt",
        ];
        let kind = self.text(table, "kind").unwrap_or_default();
        let own: &[&str] = match kind.as_str() {
            "agent" => &[
                "role",
                "access",
                "shell",
                "worktree",
                "prompt",
                "output",
                "schema",
                "different_provider_from",
                "max_turns",
            ],
            "shell" => &["run", "worktree", "verifies", "artifacts", "clean"],
            "human" => &["prompt", "requires_fresh"],
            "git" => &[
                "do",
                "from",
                "worktree",
                "message",
                "requires_fresh",
                "commit",
                "remote",
                "push",
                "base",
                "title",
                "body",
            ],
            _ => &[],
        };
        let work = match kind.as_str() {
            "agent" => Work::Agent(self.agent(table)),
            "shell" => Work::Shell(self.shell(table)),
            "human" => Work::Human {
                prompt: self.template(table, "prompt"),
                requires_fresh: self.texts(table, "requires_fresh"),
            },
            "git" => match self.git(table) {
                Some(git) => Work::Git(git),
                None => return self.frame(table, Work::Shell(Shell::none())),
            },
            "mcp" => {
                self.wrong(table, "kind", format!("{kind} steps are not built yet"));
                // The keys of a kind there is no list for are not judged.
                return self.frame(table, Work::Shell(Shell::none()));
            }
            _ => {
                self.wrong(
                    table,
                    "kind",
                    "kind is \"agent\", \"shell\", \"human\" or \"git\"",
                );
                return self.frame(table, Work::Shell(Shell::none()));
            }
        };
        let known: Vec<&str> = ANY.iter().chain(own).copied().collect();
        self.known(table, &known);
        self.frame(table, work)
    }

    /// Whether `key` is `other` and not what is usual.
    fn choice(&mut self, table: &Table, key: &str, usual: &str, other: &str) -> bool {
        match self.text(table, key) {
            None => false,
            Some(word) if word == usual => false,
            Some(word) if word == other => true,
            Some(_) => {
                self.wrong(table, key, format!("{key} is \"{usual}\" or \"{other}\""));
                false
            }
        }
    }

    /// What every kind of step has.
    fn frame(&mut self, table: &Table, work: Work) -> Step {
        let continue_on_failure = self.choice(table, "on_failure", "stop", "continue");
        let retry_interrupted = self.choice(table, "on_interrupt", "ask", "retry");
        if retry_interrupted && !matches!(&work, Work::Agent(a) if a.access == Access::Read) {
            self.wrong(
                table,
                "on_interrupt",
                "only an agent that reads can start again by itself; \
                 what the others had already done is not known",
            );
        }
        if matches!(work, Work::Human { .. } | Work::Git(_)) {
            for key in ["attempts", "timeout_minutes"] {
                if table.entry(key).is_some() {
                    self.wrong(table, key, format!("a step of this kind has no {key}"));
                }
            }
            if continue_on_failure {
                self.wrong(
                    table,
                    "on_failure",
                    "nothing goes on after a person says no, or a git step fails",
                );
            }
        }
        Step {
            id: self.needed(table, "id"),
            needs: self.texts(table, "needs"),
            when: self.condition(table, "when"),
            attempts: self.number(table, "attempts", 1, MAX_ATTEMPTS),
            timeout_minutes: self.number(table, "timeout_minutes", 30, MAX_MINUTES),
            continue_on_failure,
            // Done twice, it is the same.
            retry_interrupted: retry_interrupted
                || matches!(work, Work::Git(Git::Integrate { .. })),
            work,
            line: table.line,
        }
    }

    fn git(&mut self, table: &Table) -> Option<Git> {
        let what = self.text(table, "do").unwrap_or_default();
        let own: &[&str] = match what.as_str() {
            "integrate" => &["from", "worktree"],
            "commit" => &["worktree", "message", "requires_fresh"],
            "push" => &["commit", "remote"],
            "open-pr" => &["push", "base", "title", "body"],
            _ => {
                self.wrong(
                    table,
                    "do",
                    "do is \"integrate\", \"commit\", \"push\" or \"open-pr\"",
                );
                return None;
            }
        };
        for key in [
            "from",
            "worktree",
            "message",
            "requires_fresh",
            "commit",
            "remote",
            "push",
            "base",
            "title",
            "body",
        ] {
            if table.entry(key).is_some() && !own.contains(&key) {
                self.wrong(table, key, format!("{what} takes no {key}"));
            }
        }
        Some(match what.as_str() {
            "integrate" => Git::Integrate {
                trees: self.texts(table, "from"),
                into: self.needed(table, "worktree"),
            },
            "commit" => Git::Commit {
                tree: self.needed(table, "worktree"),
                message: self.template(table, "message"),
                requires_fresh: self.texts(table, "requires_fresh"),
            },
            "push" => Git::Push {
                commit: self.needed(table, "commit"),
                remote: self.name(table, "remote").unwrap_or("origin".into()),
            },
            _ => Git::OpenPr {
                push: self.needed(table, "push"),
                base: self.text(table, "base").filter(|base| {
                    // Given to gh, so nothing it could take for a flag.
                    let plain = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
                    let fine = base.starts_with(|c: char| c.is_ascii_alphanumeric())
                        && base.chars().all(plain);
                    if !fine {
                        self.wrong(table, "base", "base is the name of a branch");
                    }
                    fine
                }),
                title: self.template(table, "title"),
                body: self.template(table, "body"),
            },
        })
    }

    fn agent(&mut self, table: &Table) -> Agent {
        let access = match self.text(table, "access").as_deref() {
            Some("read") => Access::Read,
            Some("write") => Access::Write,
            // Said, so that a step never writes because nobody thought of it.
            _ => {
                self.wrong(table, "access", "access is \"read\" or \"write\"");
                Access::Read
            }
        };
        let tree = self.name(table, "worktree");
        if access == Access::Write && tree.is_none() {
            self.wrong(table, "worktree", "an agent that writes needs a worktree");
        }
        let shell = self.keep(table.bool("shell"));
        if access == Access::Read && shell == Some(true) {
            self.wrong(table, "shell", "an agent that only reads runs no commands");
        }
        let schema = match (self.text(table, "output"), self.text(table, "schema")) {
            (None, None) => None,
            (Some(_), Some(_)) => {
                self.wrong(
                    table,
                    "schema",
                    "output and schema are the same thing twice",
                );
                None
            }
            (Some(name), None) if name == "text" => None,
            (Some(name), None) => {
                let known = shape(&name).and_then(|text| crate::json::parse(text).ok());
                if known.is_none() {
                    self.wrong(
                        table,
                        "output",
                        "output is \"text\", \"plan\", \"findings\" or \"review\"; \
                         for another shape use schema",
                    );
                }
                known
            }
            (None, Some(text)) => {
                let read = crate::json::parse(&text).and_then(|schema| {
                    crate::provider::schema::supported(&schema).map(|()| schema)
                });
                match read {
                    Ok(schema) => Some(schema),
                    Err(why) => {
                        self.wrong(table, "schema", format!("schema: {why}"));
                        None
                    }
                }
            }
        };
        let max_turns = table
            .entry("max_turns")
            .map(|_| self.number(table, "max_turns", 1, 1000));
        Agent {
            role: self.needed(table, "role"),
            access,
            shell: access == Access::Write && shell.unwrap_or(true),
            tree,
            prompt: self.template(table, "prompt"),
            schema,
            different_provider_from: self.text(table, "different_provider_from"),
            max_turns,
        }
    }

    fn shell(&mut self, table: &Table) -> Shell {
        let run = self.texts(table, "run");
        if run.first().is_none_or(|program| program.is_empty()) {
            self.wrong(
                table,
                "run",
                "run is a program and its arguments: [\"make\", \"test\"]",
            );
        }
        // An agent's answer in a command line is a command an agent wrote.
        if run.iter().any(|arg| arg.contains("{{")) {
            self.wrong(
                table,
                "run",
                "run takes no {{ }}; a step reads its inputs from the files in CRC_FLOW_INPUTS",
            );
        }
        let artifacts = self.texts(table, "artifacts");
        for path in &artifacts {
            let inside = std::path::Path::new(path)
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            if path.is_empty() || !inside {
                self.wrong(
                    table,
                    "artifacts",
                    format!("{path:?} is not a path inside the worktree"),
                );
            }
        }
        let tree = self.name(table, "worktree");
        let verifies = self.name(table, "verifies");
        if verifies.is_some() && tree.is_none() {
            self.wrong(
                table,
                "verifies",
                "verifies says something of a worktree, so name one",
            );
        }
        let clean = self.flag(table, "clean");
        if clean && (verifies.is_none() || !artifacts.is_empty()) {
            self.wrong(
                table,
                "clean",
                "a clean check needs verifies and cannot leave artifacts",
            );
        }
        Shell {
            clean,
            run,
            tree,
            verifies,
            artifacts,
        }
    }
}

impl Shell {
    /// Stands for a step that could not be read; its error is already kept.
    fn none() -> Shell {
        Shell {
            run: Vec::new(),
            tree: None,
            verifies: None,
            clean: false,
            artifacts: Vec::new(),
        }
    }
}

/// What can only be seen with all the steps at hand.
fn check(flow: &Flow) -> Vec<Error> {
    let mut errors = Vec::new();
    let mut lines: BTreeMap<&str, usize> = BTreeMap::new();
    for node in &flow.nodes {
        let own = match node {
            Node::Loop(l) => Some((l.id.as_str(), l.line)),
            Node::Step(_) => None,
        };
        let steps = node.steps().iter().map(|s| (s.id.as_str(), s.line));
        for (id, line) in own.into_iter().chain(steps) {
            if lines.insert(id, line).is_some() {
                errors.push(Error::new(line, format!("there are two steps called {id}")));
            }
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    // The nodes first, then each loop's own steps, the same way.
    let outer: Vec<(&str, &[String], usize)> = flow
        .nodes
        .iter()
        .map(|n| match n {
            Node::Step(s) => (s.id.as_str(), s.needs.as_slice(), s.line),
            Node::Loop(l) => (l.id.as_str(), l.needs.as_slice(), l.line),
        })
        .collect();
    let before = order(&outer, &mut errors);
    let mut inner: BTreeMap<&str, BTreeMap<&str, BTreeSet<&str>>> = BTreeMap::new();
    for node in &flow.nodes {
        if let Node::Loop(l) = node {
            let steps: Vec<(&str, &[String], usize)> = l
                .steps
                .iter()
                .map(|s| (s.id.as_str(), s.needs.as_slice(), s.line))
                .collect();
            inner.insert(&l.id, order(&steps, &mut errors));
        }
    }
    if !errors.is_empty() {
        return errors;
    }

    let nothing = BTreeSet::new();
    // Every step that is over, and stays so, when `id` at the top starts.
    let over = |id: &str| -> BTreeSet<&str> {
        let nodes = before.get(id).unwrap_or(&nothing);
        flow.nodes
            .iter()
            .filter(|n| nodes.contains(n.id()))
            .flat_map(|n| n.steps().iter().map(|s| s.id.as_str()))
            .collect()
    };
    let scope = Scope { flow };
    for node in &flow.nodes {
        let done = over(node.id());
        match node {
            Node::Step(step) => scope.step(step, &done, &mut errors),
            Node::Loop(l) => {
                scope.condition(l.when.as_ref(), &done, l.line, "when", &mut errors);
                let own: BTreeSet<&str> = l.steps.iter().map(|s| s.id.as_str()).collect();
                scope.condition(Some(&l.until), &own, l.line, "until", &mut errors);
                for step in &l.steps {
                    if matches!(step.work, Work::Git(_)) {
                        errors.push(Error::new(
                            step.line,
                            "a git step is not for a loop; put it after",
                        ));
                    }
                    let mut done = done.clone();
                    if let Some(earlier) = inner.get(l.id.as_str()).and_then(|o| o.get(&*step.id)) {
                        done.extend(earlier);
                    }
                    scope.step(step, &done, &mut errors);
                }
            }
        }
    }
    trees(flow, &before, &inner, &mut errors);
    errors
}

/// For each id, every id that is over before it starts. A name that is not
/// there, and a circle, are errors.
fn order<'a>(
    steps: &[(&'a str, &'a [String], usize)],
    errors: &mut Vec<Error>,
) -> BTreeMap<&'a str, BTreeSet<&'a str>> {
    let ids: BTreeSet<&str> = steps.iter().map(|s| s.0).collect();
    for (id, needs, line) in steps {
        for (i, need) in needs.iter().enumerate() {
            if need == id {
                errors.push(Error::new(*line, format!("{id} needs itself")));
            } else if !ids.contains(need.as_str()) {
                errors.push(Error::new(
                    *line,
                    format!("{id} needs {need}, which is not a step beside it"),
                ));
            } else if needs[..i].contains(need) {
                errors.push(Error::new(*line, format!("{id} needs {need} twice")));
            }
        }
    }
    let mut before: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    while before.len() < steps.len() {
        let ready: Vec<_> = steps
            .iter()
            .filter(|(id, needs, _)| {
                !before.contains_key(id) && needs.iter().all(|n| before.contains_key(n.as_str()))
            })
            .collect();
        if ready.is_empty() {
            // Only worth saying when the names are right.
            if errors.is_empty() {
                let left: Vec<_> = steps.iter().filter(|s| !before.contains_key(s.0)).collect();
                let names: Vec<&str> = left.iter().map(|s| s.0).collect();
                errors.push(Error::new(
                    left[0].2,
                    format!("these wait on each other: {}", names.join(", ")),
                ));
            }
            return before;
        }
        for (id, needs, _) in ready {
            let mut all = BTreeSet::new();
            for need in *needs {
                all.insert(need.as_str());
                all.extend(before.get(need.as_str()).into_iter().flatten());
            }
            // `need` borrows from the file, as the ids do.
            before.insert(id, all);
        }
    }
    before
}

struct Scope<'a> {
    flow: &'a Flow,
}

impl Scope<'_> {
    fn find(&self, id: &str) -> Option<&Step> {
        self.flow
            .nodes
            .iter()
            .flat_map(|n| n.steps())
            .find(|s| s.id == id)
    }

    fn step(&self, step: &Step, done: &BTreeSet<&str>, errors: &mut Vec<Error>) {
        self.condition(step.when.as_ref(), done, step.line, "when", errors);
        let mut wrong = |why: String| errors.push(Error::new(step.line, why));
        for id in step.requires_fresh() {
            let check = self
                .find(id)
                .filter(|s| matches!(&s.work, Work::Shell(s) if s.verifies.is_some()));
            let Some(check) = check.filter(|_| done.contains(id.as_str())) else {
                wrong(format!(
                    "requires_fresh: {id} is not a step before this one with verifies"
                ));
                continue;
            };
            // A check of other files says nothing of what is committed.
            if let Work::Git(Git::Commit { tree, .. }) = &step.work
                && check.tree().map(|t| t.0) != Some(tree.as_str())
            {
                wrong(format!(
                    "requires_fresh: {id} checks another worktree than {tree}, the one this commits"
                ));
            }
        }
        let mut earlier = |key: &str, id: &str, fits: fn(&Git) -> bool| {
            let found = self
                .find(id)
                .is_some_and(|s| matches!(&s.work, Work::Git(git) if fits(git)));
            if !found || !done.contains(id) {
                wrong(format!("{key}: {id} is not a {key} step before this one"));
            }
        };
        match &step.work {
            Work::Git(Git::Push { commit, .. }) => {
                earlier("commit", commit, |g| matches!(g, Git::Commit { .. }));
            }
            Work::Git(Git::OpenPr { push, .. }) => {
                earlier("push", push, |g| matches!(g, Git::Push { .. }));
            }
            _ => {}
        }
        if let Work::Git(Git::Integrate { trees, into }) = &step.work {
            self.parts(step, trees, into, done, errors);
        }
        let mut wrong = |why: String| errors.push(Error::new(step.line, why));
        let templates: Vec<(&str, &Template)> = match &step.work {
            Work::Agent(agent) => {
                if let Some(other) = &agent.different_provider_from {
                    let agent = self
                        .find(other)
                        .is_some_and(|s| matches!(s.work, Work::Agent(_)));
                    if !agent || *other == step.id {
                        wrong(format!(
                            "different_provider_from: {other} is not another agent's step"
                        ));
                    }
                }
                vec![("prompt", &agent.prompt)]
            }
            Work::Human { prompt, .. } => vec![("prompt", prompt)],
            Work::Git(Git::Commit { message, .. }) => vec![("message", message)],
            Work::Git(Git::OpenPr { title, body, .. }) => vec![("title", title), ("body", body)],
            Work::Git(Git::Push { .. } | Git::Integrate { .. }) | Work::Shell(_) => return,
        };
        for (key, template) in templates {
            for piece in &template.0 {
                if let Piece::Value(reference) = piece
                    && let Err(why) = self.reference(reference, done)
                {
                    errors.push(Error::new(step.line, format!("{key}: {why}")));
                }
            }
        }
    }

    /// What is put together has to be done, and to stay as it was then.
    fn parts(
        &self,
        step: &Step,
        trees: &[String],
        into: &str,
        done: &BTreeSet<&str>,
        errors: &mut Vec<Error>,
    ) {
        let mut wrong = |why: String| errors.push(Error::new(step.line, why));
        if trees.len() < 2 {
            wrong("from names two worktrees or more".into());
        }
        let writers = |tree: &str| -> Vec<&Step> {
            let steps = self.flow.nodes.iter().flat_map(|n| n.steps());
            steps.filter(|s| s.tree() == Some((tree, true))).collect()
        };
        for (i, tree) in trees.iter().enumerate() {
            if trees[..i].contains(tree) {
                wrong(format!("from: {tree} is there twice"));
            }
            let writers = writers(tree);
            if writers.is_empty() {
                wrong(format!("from: nothing works in {tree}"));
            }
            for late in writers.iter().filter(|s| !done.contains(s.id.as_str())) {
                wrong(format!(
                    "from: {} works in {tree} and is not before this step",
                    late.id
                ));
            }
        }
        for early in writers(into)
            .iter()
            .filter(|s| done.contains(s.id.as_str()))
        {
            wrong(format!(
                "worktree: {} worked in {into} already; name a new one",
                early.id
            ));
        }
    }

    fn condition(
        &self,
        condition: Option<&Condition>,
        done: &BTreeSet<&str>,
        line: usize,
        key: &str,
        errors: &mut Vec<Error>,
    ) {
        for part in condition.iter().flat_map(|c| &c.parts) {
            let found = self
                .reference(&part.left, done)
                .and_then(|kind| fits(&part.left, kind, &part.right));
            if let Err(why) = found {
                errors.push(Error::new(line, format!("{key}: {why}")));
            }
        }
    }

    /// Whether there is something at `reference` once `done` are over: the
    /// schema of it, when it is part of an answer with a shape.
    fn reference(
        &self,
        reference: &Reference,
        done: &BTreeSet<&str>,
    ) -> Result<Option<&Value>, String> {
        if let Reference::Input(name) = reference {
            return match self.flow.inputs.iter().any(|i| i.name == *name) {
                true => Ok(None),
                false => Err(format!("there is no input called {name}")),
            };
        }
        let id = reference.step().unwrap_or_default();
        let step = self
            .find(id)
            .ok_or_else(|| format!("there is no step called {id}"))?;
        if !done.contains(id) {
            return Err(format!("{id} may not be over by then; add it to needs"));
        }
        let Reference::Output(_, path) = reference else {
            return Ok(None);
        };
        let Work::Agent(agent) = &step.work else {
            return Err(format!("{id} is not an agent, so it has no output"));
        };
        let mut at = agent.schema.as_ref();
        for part in path {
            at = Some(
                at.and_then(|s| s.get("properties"))
                    .and_then(|p| p.get(part))
                    .ok_or_else(|| format!("{id}'s output has no {part}"))?,
            );
        }
        Ok(at)
    }
}

/// Whether a comparison of `left` with `right` can ever hold: a misspelt
/// verdict would otherwise loop to the end, or never.
fn fits(left: &Reference, schema: Option<&Value>, right: &Value) -> Result<(), String> {
    const STATUSES: [&str; 3] = ["succeeded", "failed", "skipped"];
    let one_of = |allowed: &[&str]| match right {
        Value::String(text) if allowed.contains(&text.as_str()) => Ok(()),
        _ => Err(format!("it can only be one of {}", allowed.join(", "))),
    };
    match (left, schema) {
        (Reference::Status(_), _) => one_of(&STATUSES),
        (Reference::Output(..), Some(schema)) => {
            if let Some(allowed) = schema.get("enum").and_then(Value::as_array) {
                let allowed: Vec<&str> = allowed.iter().filter_map(Value::as_str).collect();
                return one_of(&allowed);
            }
            let kind = schema.get("type").and_then(Value::as_str).unwrap_or("");
            match (kind, right) {
                ("string", Value::String(_))
                | ("integer" | "number", Value::Number(_))
                | ("boolean", Value::Bool(_)) => Ok(()),
                ("object" | "array", _) => Err(format!("{kind} cannot be compared")),
                _ => Err(format!("it is of type {kind}")),
            }
        }
        // Inputs and plain answers are text.
        _ => match right {
            Value::String(_) => Ok(()),
            _ => Err("it is text, so compare it with 'text'".into()),
        },
    }
}

/// Two steps that may run at once must not share a tree one of them writes.
fn trees(
    flow: &Flow,
    before: &BTreeMap<&str, BTreeSet<&str>>,
    inner: &BTreeMap<&str, BTreeMap<&str, BTreeSet<&str>>>,
    errors: &mut Vec<Error>,
) {
    let ordered = |order: Option<&BTreeMap<&str, BTreeSet<&str>>>, a: &str, b: &str| {
        let after = |x: &str, y: &str| {
            order
                .and_then(|o| o.get(x))
                .is_some_and(|before| before.contains(y))
        };
        after(a, b) || after(b, a)
    };
    let all: Vec<(&Node, &Step)> = flow
        .nodes
        .iter()
        .flat_map(|n| n.steps().iter().map(move |s| (n, s)))
        .collect();
    for (i, (node, step)) in all.iter().enumerate() {
        for (other_node, other) in &all[..i] {
            let (Some((tree, writes)), Some((same, also))) = (step.tree(), other.tree()) else {
                continue;
            };
            if tree != same || !(writes || also) {
                continue;
            }
            let apart = if node.id() == other_node.id() {
                ordered(inner.get(node.id()), &step.id, &other.id)
            } else {
                ordered(Some(before), node.id(), other_node.id())
            };
            if !apart {
                errors.push(Error::new(
                    step.line,
                    format!(
                        "{} and {} could be in the worktree {tree} at once; \
                         have one need the other, or give each its own",
                        step.id, other.id
                    ),
                ));
            }
        }
    }
}
