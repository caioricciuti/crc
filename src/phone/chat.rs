//! A Claude Code session as a conversation, read from its transcript.
//!
//! Claude Code keeps one file per session: a JSON object on each line,
//! appended to as the session goes. Most lines are its own bookkeeping.
//! The ones of type `user` and `assistant` are the conversation, and from
//! those come the [`Item`]s a client is shown: what was said, by whom, and
//! which tools were used. What a tool answered and what the agent thought
//! are left out.
//!
//! The file can be hundreds of megabytes and a line can be megabytes, so
//! a [`Reader`] starts near the end and never takes more than a bounded
//! piece at a time. A line still being written is left until it is whole.

use super::{Out, say};
use crate::json::{self, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// How far from the end of the transcript the history starts.
pub(crate) const TAIL: u64 = 4 * 1024 * 1024;
/// The most items of history a client is given when it starts looking.
pub(crate) const RECENT: usize = 200;
/// The most of the file one [`Reader::more`] takes. A line longer than
/// this is never read whole: it is skipped.
const CAP: u64 = 8 * 1024 * 1024;
/// The longest summary of what a tool was used for, in characters.
const SUMMARY: usize = 200;

/// What a user record starts with when Claude Code wrote it and the person
/// did not: reminders, the echo of a slash command and its output, the
/// word of a finished task, what a hook added.
const INJECTED: [&str; 7] = [
    "<system-reminder>",
    "<command-name>",
    "<command-message>",
    "<local-command-stdout>",
    "<local-command-stderr>",
    "<task-notification>",
    "<user-prompt-submit-hook>",
];

/// How often a conversation being followed is looked at again.
const LOOK_AGAIN: Duration = Duration::from_millis(500);
/// The most of one thing said that a client is sent, in bytes. An answer
/// is rarely near it; a pasted file may be.
const SAID_MOST: usize = 32 * 1024;

/// The session the agent's process `pid` is in, from the note the agent
/// keeps about each of its processes under `home`. `None` when it keeps
/// none for this one, or the note is about another process.
pub(crate) fn session_of(home: &Path, pid: i32) -> Option<String> {
    noted(home, pid, "sessionId")
}

/// What the agent calls the conversation its process `pid` is in, from
/// the same note. `None` when it has given it no name yet.
pub(crate) fn name_of(home: &Path, pid: i32) -> Option<String> {
    noted(home, pid, "name").filter(|name| !name.trim().is_empty())
}

/// The member `key` of the note the agent keeps about its process `pid`.
fn noted(home: &Path, pid: i32, key: &str) -> Option<String> {
    let note = std::fs::read_to_string(home.join("sessions").join(format!("{pid}.json"))).ok()?;
    let note = json::parse(&note).ok()?;
    if note.get("pid").and_then(Value::as_i64) != Some(i64::from(pid)) {
        return None;
    }
    note.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The transcript an agent working in `cwd` most likely writes, for one
/// that keeps no note about its process: the one written to last in the
/// folder the agent keeps for `cwd`, leaving out those in `claimed`, which
/// other processes are known to be in. A guess: two agents in one folder
/// cannot be told apart this way.
pub(crate) fn guess(root: &Path, cwd: &Path, claimed: &[String]) -> Option<PathBuf> {
    // The agent names the folder after the path, every character that is
    // not a letter or a digit made a dash.
    let folder: String = cwd
        .to_str()?
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    std::fs::read_dir(root.join(folder))
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let session = path
                .file_name()?
                .to_str()?
                .strip_suffix(".jsonl")?
                .to_owned();
            let meta = std::fs::symlink_metadata(&path).ok()?;
            (meta.is_file() && !claimed.contains(&session))
                .then(|| Some((meta.modified().ok()?, path)))?
        })
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, path)| path)
}

/// The sessions the agent's processes are known to be in, from every note
/// it keeps under `home`.
pub(crate) fn noted_sessions(home: &Path) -> Vec<String> {
    std::fs::read_dir(home.join("sessions"))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "json"))
        .filter_map(|entry| {
            let note = json::parse(&std::fs::read_to_string(entry.path()).ok()?).ok()?;
            note.get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect()
}

/// One conversation followed for one client: what was said so far, then
/// what is said as it goes, until dropped.
pub(crate) struct Follow {
    over: Arc<AtomicBool>,
}

impl Follow {
    /// Starts following the conversation of the session `id`, saying it
    /// to `out`. `find` gives its transcript now, and whether that is
    /// known or a guess (see [`guess`]), which the client is told. It is
    /// asked again each time: the agent may not have started, and may
    /// begin another conversation in the same terminal.
    pub(crate) fn start(
        id: &str,
        out: Out,
        find: impl Fn() -> Option<(PathBuf, bool)> + Send + 'static,
    ) -> Follow {
        let over = Arc::new(AtomicBool::new(false));
        let (id, ended) = (id.to_owned(), over.clone());
        std::thread::spawn(move || {
            let mut reading: Option<(PathBuf, Reader)> = None;
            while !ended.load(Ordering::Acquire) {
                let found = find();
                let sure = found.as_ref().is_none_or(|(_, sure)| *sure);
                let (items, anew) = match (&mut reading, found) {
                    (Some((path, reader)), Some((found, _))) if *path == found => {
                        (reader.more(), false)
                    }
                    (_, Some((found, _))) => {
                        let (reader, items) = Reader::open(found.clone());
                        reading = Some((found, reader));
                        (items, true)
                    }
                    // No agent just now: what was read stays on the page.
                    (_, None) => (Vec::new(), false),
                };
                if anew || !items.is_empty() {
                    let items = items.iter().map(Item::to_json).collect();
                    let chat = json::object([
                        ("id", json::string(&id)),
                        ("anew", Value::Bool(anew)),
                        ("sure", Value::Bool(sure)),
                        ("items", Value::Array(items)),
                    ]);
                    if !say(&out, &json::object([("chat", chat)])) {
                        return;
                    }
                }
                std::thread::sleep(LOOK_AGAIN);
            }
        });
        Follow { over }
    }
}

impl Drop for Follow {
    fn drop(&mut self) {
        self.over.store(true, Ordering::Release);
    }
}

/// `text`, or its start when it is longer than a client is sent.
fn within(text: &str) -> std::borrow::Cow<'_, str> {
    if text.len() <= SAID_MOST {
        return text.into();
    }
    let mut end = SAID_MOST;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}\n…", &text[..end]).into()
}

/// The members of a tool's input that say what it was used for, the most
/// telling first.
const TELLING: [&str; 8] = [
    "description",
    "command",
    "file_path",
    "path",
    "pattern",
    "query",
    "url",
    "prompt",
];

/// The transcript of `session` under `root`, the folder that holds one
/// folder per project. Only a name of letters, digits and `-` is looked
/// for, since it becomes a file name, and only one folder deep. A link
/// named like a transcript is not followed, and neither is a link to a
/// folder. When several projects have the session, the one written last.
pub(crate) fn transcript(root: &Path, session: &str) -> Option<PathBuf> {
    let named = (1..=64).contains(&session.len())
        && session
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !named {
        return None;
    }
    let name = format!("{session}.jsonl");
    std::fs::read_dir(root)
        .ok()?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| {
            let path = entry.path().join(&name);
            let meta = std::fs::symlink_metadata(&path).ok()?;
            meta.is_file().then(|| (meta.modified().ok(), path))
        })
        .max_by_key(|(modified, _)| *modified)
        .map(|(_, path)| path)
}

/// Who said something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum By {
    Person,
    Agent,
}

/// One thing a client is shown. `uuid` and `timestamp` are the record's,
/// as written, and empty when it has none. Several items can come from
/// one record and then share them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    /// Something said: what the person typed, or the agent's answer.
    Said {
        by: By,
        text: String,
        uuid: String,
        timestamp: String,
    },
    /// A tool the agent used, and in one line what for; `what` is empty
    /// when the tool's input does not say.
    Did {
        tool: String,
        what: String,
        uuid: String,
        timestamp: String,
    },
}

impl Item {
    /// The item as a client is sent it.
    pub(crate) fn to_json(&self) -> Value {
        match self {
            Item::Said {
                by,
                text,
                uuid,
                timestamp,
            } => json::object([
                (
                    "by",
                    json::string(match by {
                        By::Person => "person",
                        By::Agent => "agent",
                    }),
                ),
                ("text", json::string(&within(text))),
                ("id", json::string(uuid)),
                ("at", json::string(timestamp)),
            ]),
            Item::Did {
                tool,
                what,
                uuid,
                timestamp,
            } => json::object([
                ("tool", json::string(tool)),
                ("what", json::string(what)),
                ("id", json::string(uuid)),
                ("at", json::string(timestamp)),
            ]),
        }
    }
}

/// The items of one line of a transcript. A line that is not JSON, or not
/// a `user` or `assistant` record, or that Claude Code injected, or that
/// belongs to a subagent's conversation, has none.
pub(crate) fn items_of(line: &str) -> Vec<Item> {
    let Ok(record) = json::parse(line) else {
        return Vec::new();
    };
    // By the type alone: other records carry a message too.
    let by = match record.get("type").and_then(Value::as_str) {
        Some("user") => By::Person,
        Some("assistant") => By::Agent,
        _ => return Vec::new(),
    };
    let flagged = |key: &str| record.get(key).and_then(Value::as_bool) == Some(true);
    if flagged("isMeta") || flagged("isSidechain") {
        return Vec::new();
    }
    let uuid = text_in(&record, "uuid").to_owned();
    let timestamp = text_in(&record, "timestamp").to_owned();
    let said = |by: By, text: String| Item::Said {
        by,
        text,
        uuid: uuid.clone(),
        timestamp: timestamp.clone(),
    };
    let content = record.path("message.content");
    let blocks = match content {
        Some(Value::String(text)) => {
            let kept = !text.trim().is_empty() && !(by == By::Person && injected(text));
            return kept.then(|| said(by, text.clone())).into_iter().collect();
        }
        Some(Value::Array(blocks)) => blocks,
        _ => return Vec::new(),
    };
    let (kind, text_of) = (
        |block| text_in(block, "type"),
        |block| text_in(block, "text"),
    );
    if by == By::Person {
        // One item for the record: its text blocks, a blank line between.
        let mut parts: Vec<&str> = Vec::new();
        let mut first_text = true;
        for block in blocks {
            match kind(block) {
                "text" => {
                    let text = text_of(block);
                    if std::mem::take(&mut first_text) && injected(text) {
                        return Vec::new();
                    }
                    if !text.trim().is_empty() {
                        parts.push(text);
                    }
                }
                "image" => parts.push("[image]"),
                _ => {}
            }
        }
        if parts.is_empty() {
            return Vec::new();
        }
        return vec![said(By::Person, parts.join("\n\n"))];
    }
    let mut items = Vec::new();
    for block in blocks {
        match kind(block) {
            "text" => {
                let text = text_of(block);
                if !text.trim().is_empty() {
                    items.push(said(By::Agent, text.to_owned()));
                }
            }
            "tool_use" => items.push(Item::Did {
                tool: text_in(block, "name").to_owned(),
                what: block.get("input").map(summary).unwrap_or_default(),
                uuid: uuid.clone(),
                timestamp: timestamp.clone(),
            }),
            _ => {}
        }
    }
    items
}

/// The text of the member `key` of `value`, empty when it has none.
fn text_in<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Whether `text` of a user record was put there by Claude Code: it starts
/// with one of the [`INJECTED`] tags. Anything else is the person's, a
/// `<` in it or not.
fn injected(text: &str) -> bool {
    let text = text.trim_start();
    INJECTED.iter().any(|tag| text.starts_with(tag))
}

/// What a tool was used for, from its `input`: the first of the
/// [`TELLING`] members that holds any text, on one line, cut to
/// [`SUMMARY`] characters.
fn summary(input: &Value) -> String {
    let Some(text) = TELLING
        .iter()
        .filter_map(|key| input.get(key).and_then(Value::as_str))
        .find(|text| !text.trim().is_empty())
    else {
        return String::new();
    };
    let line = text
        .lines()
        .map(str::trim)
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match line.char_indices().nth(SUMMARY) {
        Some((cut, _)) => format!("{}\u{2026}", &line[..cut]),
        None => line,
    }
}

/// A transcript being followed: what was read so far, and how to read on.
pub(crate) struct Reader {
    path: PathBuf,
    /// Where the next read starts: after the last whole line taken.
    offset: u64,
    /// The line at `offset` is one to pass over, up to its newline: the
    /// rest of a line longer than [`CAP`], or the piece of a line the
    /// history started inside.
    skipping: bool,
}

impl Reader {
    /// Starts following the transcript at `path`: the recent history, the
    /// last [`RECENT`] items of its last [`TAIL`] bytes, and a reader
    /// that goes on from there. A longer file is entered in the middle
    /// of a line, and that line is passed over, not read. A file that
    /// cannot be read yet has no history and is read from its start once
    /// it can be.
    pub(crate) fn open(path: PathBuf) -> (Reader, Vec<Item>) {
        let len = std::fs::metadata(&path).map_or(0, |meta| meta.len());
        let start = len.saturating_sub(TAIL);
        let mut reader = Reader {
            path,
            offset: start,
            skipping: start > 0,
        };
        // The tail is shorter than one read takes.
        let mut items = reader.more();
        if items.len() > RECENT {
            items.drain(..items.len() - RECENT);
        }
        (reader, items)
    }

    /// The items of the whole lines appended since the last read. A line
    /// still being written waits for the next read. At most [`CAP`] bytes
    /// are taken at once, and what is beyond waits too. A single line
    /// longer than that is not read: it is passed over, piece by piece,
    /// until its newline is seen, and its items are lost. A file shorter
    /// than what was read was replaced, and is read from its start. One
    /// that cannot be opened gives nothing and is tried again next time.
    pub(crate) fn more(&mut self) -> Vec<Item> {
        use std::io::{Read, Seek, SeekFrom};
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return Vec::new();
        };
        let Ok(len) = file.metadata().map(|meta| meta.len()) else {
            return Vec::new();
        };
        if len < self.offset {
            self.offset = 0;
            self.skipping = false;
        }
        if len == self.offset || file.seek(SeekFrom::Start(self.offset)).is_err() {
            return Vec::new();
        }
        let mut bytes = Vec::new();
        if file
            .take((len - self.offset).min(CAP))
            .read_to_end(&mut bytes)
            .is_err()
        {
            return Vec::new();
        }
        let mut begin = 0;
        if self.skipping {
            let Some(end) = bytes.iter().position(|&b| b == b'\n') else {
                self.offset += bytes.len() as u64;
                return Vec::new();
            };
            begin = end + 1;
            self.skipping = false;
        }
        let rest = &bytes[begin..];
        let Some(end) = rest.iter().rposition(|&b| b == b'\n') else {
            if rest.len() as u64 >= CAP {
                // All of a read and no end of line: too long to take.
                self.skipping = true;
                self.offset += bytes.len() as u64;
            } else {
                self.offset += begin as u64;
            }
            return Vec::new();
        };
        self.offset += (begin + end + 1) as u64;
        rest[..end]
            .split(|&b| b == b'\n')
            .flat_map(|line| items_of(&String::from_utf8_lossy(line)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    const ID: &str = "39acd0c4-ba24-42a6-acb5-fa2ac53a99ce";

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "crc-phone-chat-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `text` as a JSON string literal.
    fn quoted(text: &str) -> String {
        json::compact(&json::string(text))
    }

    /// A user record whose content is the string `text`.
    fn person(text: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"u-1","timestamp":"2026-05-01T08:00:00.000Z","message":{{"role":"user","content":{}}}}}"#,
            quoted(text)
        )
    }

    /// A user record whose content is `blocks`, a JSON array.
    fn person_blocks(blocks: &str) -> String {
        format!(
            r#"{{"type":"user","uuid":"u-2","timestamp":"2026-05-01T08:01:00.000Z","message":{{"role":"user","content":{blocks}}}}}"#
        )
    }

    /// An assistant record whose content is `blocks`, a JSON array.
    fn agent_blocks(blocks: &str) -> String {
        format!(
            r#"{{"type":"assistant","uuid":"a-1","timestamp":"2026-05-01T08:02:00.000Z","message":{{"role":"assistant","content":{blocks}}}}}"#
        )
    }

    fn agent(text: &str) -> String {
        agent_blocks(&format!(r#"[{{"type":"text","text":{}}}]"#, quoted(text)))
    }

    fn tool(name: &str, input: &str) -> String {
        agent_blocks(&format!(
            r#"[{{"type":"tool_use","id":"t-1","name":"{name}","input":{input}}}]"#
        ))
    }

    /// The texts said in `items`, in order; a tool as `tool:what`.
    fn texts(items: &[Item]) -> Vec<String> {
        items
            .iter()
            .map(|item| match item {
                Item::Said { text, .. } => text.clone(),
                Item::Did { tool, what, .. } => format!("{tool}:{what}"),
            })
            .collect()
    }

    fn what(line: &str) -> String {
        match items_of(line).as_slice() {
            [Item::Did { what, .. }] => what.clone(),
            other => panic!("expected one tool, got {other:?}"),
        }
    }

    fn append(path: &Path, text: &str) {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    fn written(path: &Path, seconds: u64) {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(at)
            .unwrap();
    }

    #[test]
    fn the_transcript_is_found_in_whichever_project_has_it() {
        let root = scratch("found");
        let (herbs, soups) = (root.join("-garden-herbs"), root.join("-kitchen-soups"));
        std::fs::create_dir_all(&herbs).unwrap();
        std::fs::create_dir_all(&soups).unwrap();
        assert_eq!(transcript(&root, ID), None);
        // Another session's file is not it.
        std::fs::write(herbs.join("other-session.jsonl"), "").unwrap();
        assert_eq!(transcript(&root, ID), None);
        let in_soups = soups.join(format!("{ID}.jsonl"));
        std::fs::write(&in_soups, "").unwrap();
        assert_eq!(transcript(&root, ID), Some(in_soups));
        assert_eq!(
            transcript(&root, "other-session"),
            Some(herbs.join("other-session.jsonl"))
        );
        // One folder deep and no deeper, and not in the root itself.
        let deep = herbs.join("beds");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join("deep-one.jsonl"), "").unwrap();
        std::fs::write(root.join("top-one.jsonl"), "").unwrap();
        assert_eq!(transcript(&root, "deep-one"), None);
        assert_eq!(transcript(&root, "top-one"), None);
        // A root that is not there has nothing.
        assert_eq!(transcript(&root.join("missing"), ID), None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_transcript_written_last_wins() {
        let root = scratch("newest");
        let (herbs, soups) = (root.join("-garden-herbs"), root.join("-kitchen-soups"));
        std::fs::create_dir_all(&herbs).unwrap();
        std::fs::create_dir_all(&soups).unwrap();
        let (in_herbs, in_soups) = (
            herbs.join(format!("{ID}.jsonl")),
            soups.join(format!("{ID}.jsonl")),
        );
        std::fs::write(&in_herbs, "").unwrap();
        std::fs::write(&in_soups, "").unwrap();
        written(&in_herbs, 1_700_000_000);
        written(&in_soups, 1_700_000_500);
        assert_eq!(transcript(&root, ID), Some(in_soups.clone()));
        written(&in_herbs, 1_700_001_000);
        assert_eq!(transcript(&root, ID), Some(in_herbs));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_that_is_not_a_plain_name_is_refused() {
        let root = scratch("refused");
        let herbs = root.join("-garden-herbs");
        std::fs::create_dir_all(&herbs).unwrap();
        std::fs::write(root.join("x.jsonl"), "").unwrap();
        std::fs::write(herbs.join("x.jsonl"), "").unwrap();
        std::fs::write(herbs.join(".jsonl"), "").unwrap();
        std::fs::write(herbs.join("a.b.jsonl"), "").unwrap();
        let long = "a".repeat(65);
        std::fs::write(herbs.join(format!("{long}.jsonl")), "").unwrap();
        for bad in [
            "",
            "../x",
            "..",
            ".",
            "a.b",
            "a/b",
            "-garden-herbs/x",
            "x\0",
            "x y",
            "caf\u{e9}",
            long.as_str(),
        ] {
            assert_eq!(transcript(&root, bad), None, "{bad:?}");
        }
        // The longest name allowed is taken.
        std::fs::write(herbs.join(format!("{}.jsonl", &long[..64])), "").unwrap();
        assert!(transcript(&root, &long[..64]).is_some());
        assert_eq!(transcript(&root, "x"), Some(herbs.join("x.jsonl")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_link_or_a_folder_named_like_the_transcript_is_not_it() {
        let root = scratch("links");
        let (herbs, soups) = (root.join("-garden-herbs"), root.join("-kitchen-soups"));
        std::fs::create_dir_all(&herbs).unwrap();
        std::fs::create_dir_all(&soups).unwrap();
        let elsewhere = root.join("elsewhere");
        std::fs::write(&elsewhere, person("not for showing")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, herbs.join(format!("{ID}.jsonl"))).unwrap();
        assert_eq!(transcript(&root, ID), None);
        std::fs::create_dir_all(soups.join(format!("{ID}.jsonl"))).unwrap();
        assert_eq!(transcript(&root, ID), None);
        // Nor is a link to a folder that has one looked into.
        let outside = scratch("links-outside");
        std::fs::write(outside.join("linked.jsonl"), "").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("-linked-project")).unwrap();
        assert_eq!(transcript(&root, "linked"), None);
        std::fs::remove_dir_all(root).unwrap();
        std::fs::remove_dir_all(outside).unwrap();
    }

    #[test]
    fn what_the_person_typed_is_said_by_the_person() {
        let items = items_of(&person("When should I prune the rosemary?"));
        assert_eq!(
            items,
            [Item::Said {
                by: By::Person,
                text: "When should I prune the rosemary?".into(),
                uuid: "u-1".into(),
                timestamp: "2026-05-01T08:00:00.000Z".into(),
            }]
        );
        // Kept as typed, lines and edges included.
        assert_eq!(
            texts(&items_of(&person("  two\nlines \"quoted\"\n"))),
            ["  two\nlines \"quoted\"\n"]
        );
        // Nothing typed is nothing said.
        assert!(items_of(&person("")).is_empty());
        assert!(items_of(&person(" \n\t")).is_empty());
        // A record without an id or a time still shows.
        assert_eq!(
            items_of(r#"{"type":"user","message":{"content":"Basil next"}}"#),
            [Item::Said {
                by: By::Person,
                text: "Basil next".into(),
                uuid: String::new(),
                timestamp: String::new(),
            }]
        );
    }

    #[test]
    fn the_text_blocks_of_the_person_are_joined_and_an_image_is_marked() {
        let line = person_blocks(
            r#"[{"type":"text","text":"Here is the bed."},{"type":"image","source":{"type":"base64","data":"AAAA"}},{"type":"text","text":"What fits beside the thyme?"}]"#,
        );
        let items = items_of(&line);
        assert_eq!(
            texts(&items),
            ["Here is the bed.\n\n[image]\n\nWhat fits beside the thyme?"]
        );
        assert!(matches!(
            &items[0],
            Item::Said { by: By::Person, uuid, .. } if uuid == "u-2"
        ));
        assert_eq!(
            texts(&items_of(&person_blocks(r#"[{"type":"image"}]"#))),
            ["[image]"]
        );
        // An empty block adds no blank lines.
        assert_eq!(
            texts(&items_of(&person_blocks(
                r#"[{"type":"text","text":""},{"type":"text","text":"Sage"}]"#
            ))),
            ["Sage"]
        );
        assert!(items_of(&person_blocks("[]")).is_empty());
    }

    #[test]
    fn what_was_injected_is_skipped_and_a_typed_angle_is_kept() {
        for tag in INJECTED {
            let text = format!("{tag}water the seedlings{}", tag.replacen('<', "</", 1));
            assert!(items_of(&person(&text)).is_empty(), "{tag}");
            assert!(
                items_of(&person(&format!("\n  {text}"))).is_empty(),
                "{tag}"
            );
            let blocks = format!(r#"[{{"type":"text","text":{}}}]"#, quoted(&text));
            assert!(items_of(&person_blocks(&blocks)).is_empty(), "{tag}");
        }
        // The first text block decides for the record.
        assert!(
            items_of(&person_blocks(
                r#"[{"type":"text","text":"<system-reminder>mulch</system-reminder>"},{"type":"text","text":"and compost"}]"#
            ))
            .is_empty()
        );
        for typed in [
            "a < b",
            "<b>bold</b> basil",
            "<",
            "Is 3 < 4 cups?",
            "The note said <system-reminder> once",
            "<system-reminder",
            "<recipe>stock</recipe>",
        ] {
            assert_eq!(texts(&items_of(&person(typed))), [typed]);
        }
        // Only the person's records are judged this way.
        assert_eq!(
            texts(&items_of(&agent("<command-name> is how it is written"))),
            ["<command-name> is how it is written"]
        );
    }

    #[test]
    fn meta_and_sidechain_records_are_skipped() {
        let said =
            r#""uuid":"u-9","message":{"role":"user","content":"Soak the beans overnight"}}"#;
        assert_eq!(items_of(&format!(r#"{{"type":"user",{said}"#)).len(), 1);
        assert!(items_of(&format!(r#"{{"type":"user","isMeta":true,{said}"#)).is_empty());
        assert!(items_of(&format!(r#"{{"type":"user","isSidechain":true,{said}"#)).is_empty());
        assert_eq!(
            items_of(&format!(
                r#"{{"type":"user","isMeta":false,"isSidechain":false,{said}"#
            ))
            .len(),
            1
        );
        let answered = r#""message":{"content":[{"type":"text","text":"Simmer for an hour"}]}}"#;
        assert_eq!(
            items_of(&format!(r#"{{"type":"assistant",{answered}"#)).len(),
            1
        );
        assert!(
            items_of(&format!(
                r#"{{"type":"assistant","isSidechain":true,{answered}"#
            ))
            .is_empty()
        );
    }

    #[test]
    fn what_the_agent_answered_is_said_by_the_agent() {
        assert_eq!(
            items_of(&agent("Prune it after it flowers.")),
            [Item::Said {
                by: By::Agent,
                text: "Prune it after it flowers.".into(),
                uuid: "a-1".into(),
                timestamp: "2026-05-01T08:02:00.000Z".into(),
            }]
        );
        assert!(items_of(&agent("  \n")).is_empty());
        // Several blocks in one record come in order.
        let line = agent_blocks(
            r#"[{"type":"thinking","thinking":"which herb"},{"type":"text","text":"Checking the notes."},{"type":"tool_use","name":"Read","input":{"file_path":"notes/herbs.md"}},{"type":"text","text":"Found it."}]"#,
        );
        assert_eq!(
            texts(&items_of(&line)),
            ["Checking the notes.", "Read:notes/herbs.md", "Found it."]
        );
    }

    #[test]
    fn a_tool_is_summed_up_from_its_input() {
        assert_eq!(
            items_of(&tool(
                "Bash",
                r#"{"command":"ls beds","description":"List the beds"}"#
            )),
            [Item::Did {
                tool: "Bash".into(),
                what: "List the beds".into(),
                uuid: "a-1".into(),
                timestamp: "2026-05-01T08:02:00.000Z".into(),
            }]
        );
        for (input, expected) in [
            (r#"{"description":"Count the jars"}"#, "Count the jars"),
            (r#"{"command":"wc -l pantry.txt"}"#, "wc -l pantry.txt"),
            (r#"{"file_path":"recipes/stock.md"}"#, "recipes/stock.md"),
            (r#"{"path":"recipes"}"#, "recipes"),
            (r#"{"pattern":"tomato"}"#, "tomato"),
            (r#"{"query":"frost dates"}"#, "frost dates"),
            (
                r#"{"url":"https://example.org/seeds"}"#,
                "https://example.org/seeds",
            ),
            (
                r#"{"prompt":"Sort the seed packets"}"#,
                "Sort the seed packets",
            ),
            // The order of TELLING decides, not the order written.
            (r#"{"command":"ls","description":"List"}"#, "List"),
            (r#"{"prompt":"long","description":"Short"}"#, "Short"),
            (r#"{"file_path":"a.md","command":"cat a.md"}"#, "cat a.md"),
            (r#"{"pattern":"leek","path":"soups"}"#, "soups"),
            (r#"{"url":"https://example.org","query":"kale"}"#, "kale"),
            (
                r#"{"prompt":"go","url":"https://example.org"}"#,
                "https://example.org",
            ),
            // A member that says nothing gives way to the next.
            (r#"{"description":"","command":"ls"}"#, "ls"),
            (r#"{"description":7,"command":"ls"}"#, "ls"),
            // On one line.
            (
                r#"{"command":"cd beds\n  ls\r\n\nwc -l"}"#,
                "cd beds ls wc -l",
            ),
            // Nothing telling.
            (r#"{"old_string":"a","new_string":"b"}"#, ""),
            (r#"{}"#, ""),
            (r#"null"#, ""),
            (r#"["command","ls"]"#, ""),
        ] {
            assert_eq!(what(&tool("Tool", input)), expected, "{input}");
        }
        // No input, no name: still a tool that was used.
        assert_eq!(
            texts(&items_of(&agent_blocks(r#"[{"type":"tool_use"}]"#))),
            [":"]
        );
    }

    #[test]
    fn a_long_summary_is_cut_between_characters() {
        let exact = "é".repeat(SUMMARY);
        let input = |text: &str| format!(r#"{{"command":{}}}"#, quoted(text));
        assert_eq!(what(&tool("Bash", &input(&exact))), exact);
        let over = format!("{exact}ö and more");
        let cut = what(&tool("Bash", &input(&over)));
        assert_eq!(cut, format!("{exact}\u{2026}"));
        assert_eq!(cut.chars().count(), SUMMARY + 1);
        // Wider characters, and a cut that falls inside one in bytes.
        let wide = "🌱根".repeat(150);
        let cut = what(&tool("Bash", &input(&wide)));
        assert_eq!(cut.chars().count(), SUMMARY + 1);
        assert_eq!(cut, format!("{}\u{2026}", "🌱根".repeat(100)));
        // Lines are joined before the cut is measured.
        let lines = "ab\n".repeat(100);
        let cut = what(&tool("Bash", &input(&lines)));
        assert_eq!(cut, format!("{}ab\u{2026}", "ab ".repeat(66)));
    }

    #[test]
    fn thinking_and_tool_results_give_nothing() {
        assert!(
            items_of(&agent_blocks(
                r#"[{"type":"thinking","thinking":"is it too late for garlic","signature":"x"}]"#
            ))
            .is_empty()
        );
        assert!(
            items_of(&person_blocks(
                r#"[{"type":"tool_result","tool_use_id":"t-1","content":"three beds"}]"#
            ))
            .is_empty()
        );
        assert!(
            items_of(&person_blocks(
                r#"[{"type":"tool_result","tool_use_id":"t-1","content":[{"type":"text","text":"three beds"}]}]"#
            ))
            .is_empty()
        );
        // A block of a kind not known yet is passed over.
        assert!(
            items_of(&agent_blocks(
                r#"[{"type":"redacted_thinking","data":"x"}]"#
            ))
            .is_empty()
        );
    }

    #[test]
    fn other_records_that_carry_a_message_give_nothing() {
        for kind in [
            "api-request",
            "api-request-blob",
            "mode",
            "permission-mode",
            "attachment",
            "system",
            "file-history-snapshot",
            "queue-operation",
            "ai-title",
            "summary",
            "User",
            "",
        ] {
            let text = format!(
                r#"{{"type":"{kind}","uuid":"x","message":{{"role":"user","content":"Stir the risotto"}}}}"#
            );
            assert!(items_of(&text).is_empty(), "{kind}");
            let blocks = format!(
                r#"{{"type":"{kind}","message":{{"role":"assistant","content":[{{"type":"text","text":"Stir the risotto"}}]}}}}"#
            );
            assert!(items_of(&blocks).is_empty(), "{kind}");
        }
        // No type at all, however much it looks like a record.
        assert!(items_of(r#"{"message":{"role":"user","content":"Stir"}}"#).is_empty());
        assert!(items_of(r#"{"type":7,"message":{"content":"Stir"}}"#).is_empty());
    }

    #[test]
    fn broken_lines_and_odd_shapes_give_nothing() {
        for line in [
            "",
            " ",
            "\r",
            "not json",
            "{",
            r#"{"type":"user","message":{"content":"cut off"#,
            "null",
            "7",
            "[]",
            r#""user""#,
            r#"[{"type":"user","message":{"content":"in an array"}}]"#,
            r#"{"type":"user"}"#,
            r#"{"type":"user","message":null}"#,
            r#"{"type":"user","message":"Knead the dough"}"#,
            r#"{"type":"user","message":[]}"#,
            r#"{"type":"user","message":{}}"#,
            r#"{"type":"user","message":{"content":null}}"#,
            r#"{"type":"user","message":{"content":7}}"#,
            r#"{"type":"user","message":{"content":{"type":"text","text":"Knead"}}}"#,
            r#"{"type":"user","message":{"content":[null,7,"Knead",[],{}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text"}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":null}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"text","text":["Knead"]}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":7,"text":"Knead"}]}}"#,
            r#"{"type":"user","message":{"content":[{"text":"Knead"}]}}"#,
            r#"{"type":"assistant"}"#,
            r#"{"type":"assistant","message":{"content":null}}"#,
            r#"{"type":"assistant","message":{"content":[null,7,"Knead",[],{}]}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":7}]}}"#,
        ] {
            assert!(items_of(line).is_empty(), "{line}");
        }
        // Members of the wrong kind are taken as missing, not as a reason
        // to drop what was said.
        assert_eq!(
            items_of(
                r#"{"type":"assistant","uuid":7,"timestamp":null,"isMeta":"yes","isSidechain":0,"message":{"content":[{"type":"tool_use","name":7,"input":"ls"},{"type":"text","text":"Rest the dough"}]}}"#
            ),
            [
                Item::Did {
                    tool: String::new(),
                    what: String::new(),
                    uuid: String::new(),
                    timestamp: String::new(),
                },
                Item::Said {
                    by: By::Agent,
                    text: "Rest the dough".into(),
                    uuid: String::new(),
                    timestamp: String::new(),
                },
            ]
        );
        // A line ending as files from elsewhere do is still a record.
        assert_eq!(
            texts(&items_of(&format!("{}\r", person("Proof it twice")))),
            ["Proof it twice"]
        );
    }

    #[test]
    fn an_item_is_sent_as_what_the_page_reads() {
        let said = &items_of(&person("How much \"salt\"?\nA pinch"))[0];
        assert_eq!(
            json::compact(&said.to_json()),
            r#"{"by":"person","text":"How much \"salt\"?\nA pinch","id":"u-1","at":"2026-05-01T08:00:00.000Z"}"#
        );
        let answered = &items_of(&agent("A pinch."))[0];
        assert_eq!(
            json::compact(&answered.to_json()),
            r#"{"by":"agent","text":"A pinch.","id":"a-1","at":"2026-05-01T08:02:00.000Z"}"#
        );
        let did = &items_of(&tool("Grep", r#"{"pattern":"salt"}"#))[0];
        assert_eq!(
            json::compact(&did.to_json()),
            r#"{"tool":"Grep","what":"salt","id":"a-1","at":"2026-05-01T08:02:00.000Z"}"#
        );
    }

    #[test]
    fn a_small_transcript_is_read_whole_and_in_order() {
        let dir = scratch("small");
        let path = dir.join("t.jsonl");
        let lines = [
            r#"{"type":"mode","mode":"default"}"#.to_owned(),
            person("Plan the spring beds"),
            r#"{"type":"system","message":{"content":"Not for showing"}}"#.to_owned(),
            agent("Peas first, then carrots."),
            tool("Write", r#"{"file_path":"beds.md"}"#),
            String::new(),
            "not json".to_owned(),
            person("And the herbs?"),
        ];
        std::fs::write(&path, lines.join("\n") + "\n").unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(
            texts(&items),
            [
                "Plan the spring beds",
                "Peas first, then carrots.",
                "Write:beds.md",
                "And the herbs?"
            ]
        );
        assert_eq!(reader.offset, std::fs::metadata(&path).unwrap().len());
        // Nothing appended, nothing more, however often it is asked.
        assert!(reader.more().is_empty());
        assert!(reader.more().is_empty());
        append(&path, &format!("{}\n", agent("By the south wall.")));
        assert_eq!(texts(&reader.more()), ["By the south wall."]);
        assert!(reader.more().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_line_still_being_written_waits_and_then_comes_once() {
        let dir = scratch("partial");
        let path = dir.join("t.jsonl");
        let (first, second) = (person("Start the stock"), agent("Roast the bones first."));
        let (head, rest) = second.split_at(second.len() / 2);
        std::fs::write(&path, format!("{first}\n{head}")).unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(texts(&items), ["Start the stock"]);
        assert_eq!(reader.offset, first.len() as u64 + 1);
        assert!(reader.more().is_empty());
        assert_eq!(reader.offset, first.len() as u64 + 1);
        // More of it, and still no end.
        let (middle, tail) = rest.split_at(rest.len() / 2);
        append(&path, middle);
        assert!(reader.more().is_empty());
        append(&path, tail);
        assert!(reader.more().is_empty());
        append(&path, "\n");
        assert_eq!(texts(&reader.more()), ["Roast the bones first."]);
        assert!(reader.more().is_empty());
        // A whole line and the start of the next, in one append.
        let third = person("How long?");
        append(&path, &format!("{third}\n{}", &first[..10]));
        assert_eq!(texts(&reader.more()), ["How long?"]);
        assert!(reader.more().is_empty());
        // A file with only a piece of a line has nothing yet.
        let alone = dir.join("alone.jsonl");
        std::fs::write(&alone, &first[..20]).unwrap();
        let (mut reader, items) = Reader::open(alone.clone());
        assert!(items.is_empty());
        assert_eq!(reader.offset, 0);
        append(&alone, &format!("{}\n", &first[20..]));
        assert_eq!(texts(&reader.more()), ["Start the stock"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_transcript_replaced_by_a_shorter_one_is_read_again_from_its_start() {
        let dir = scratch("replaced");
        let path = dir.join("t.jsonl");
        let old = [
            person("Thin the radishes"),
            agent("Leave a thumb between them."),
            person("And the beets?"),
        ];
        std::fs::write(&path, old.join("\n") + "\n").unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(items.len(), 3);
        std::fs::write(&path, format!("{}\n", person("Fresh start"))).unwrap();
        assert_eq!(texts(&reader.more()), ["Fresh start"]);
        assert!(reader.more().is_empty());
        append(&path, &format!("{}\n", agent("Ready.")));
        assert_eq!(texts(&reader.more()), ["Ready."]);
        // Emptied, then written again.
        std::fs::write(&path, "").unwrap();
        assert!(reader.more().is_empty());
        append(&path, &format!("{}\n", person("Again")));
        assert_eq!(texts(&reader.more()), ["Again"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_transcript_that_is_not_there_gives_nothing_until_it_is() {
        let dir = scratch("missing");
        let path = dir.join("t.jsonl");
        let (mut reader, items) = Reader::open(path.clone());
        assert!(items.is_empty());
        assert!(reader.more().is_empty());
        std::fs::write(&path, format!("{}\n", person("Sow the chard"))).unwrap();
        assert_eq!(texts(&reader.more()), ["Sow the chard"]);
        // Gone for a moment: where it was read up to is kept.
        let aside = dir.join("aside.jsonl");
        std::fs::rename(&path, &aside).unwrap();
        let before = reader.offset;
        assert!(reader.more().is_empty());
        assert_eq!(reader.offset, before);
        std::fs::rename(&aside, &path).unwrap();
        append(&path, &format!("{}\n", agent("In rows.")));
        assert_eq!(texts(&reader.more()), ["In rows."]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Lines of a type that is skipped, `bytes` of them or a little more.
    fn filler(bytes: usize) -> String {
        let line = format!(
            r#"{{"type":"api-request","message":{{"role":"user","content":"{}"}}}}"#,
            "compost ".repeat(120)
        );
        let mut text = String::with_capacity(bytes + line.len() + 1);
        while text.len() < bytes {
            text.push_str(&line);
            text.push('\n');
        }
        text
    }

    #[test]
    fn a_long_transcript_is_entered_near_its_end_between_lines() {
        let dir = scratch("tail");
        let path = dir.join("t.jsonl");
        // A record the start of the tail falls inside: if any of it were
        // read, it would show.
        let straddled = person(&"Blanch the almonds. ".repeat(10_000));
        let early = person("Said long ago");
        let between = filler(TAIL as usize - straddled.len() / 2);
        let recent = [
            person("Is the dough ready?"),
            agent("Give it ten more minutes."),
            tool("Bash", r#"{"command":"date"}"#),
        ];
        let text = format!("{early}\n{straddled}\n{between}{}\n", recent.join("\n"));
        let start = text.len() - TAIL as usize;
        let line_start = early.len() + 1;
        assert!(start > line_start && start < line_start + straddled.len());
        std::fs::write(&path, &text).unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(
            texts(&items),
            [
                "Is the dough ready?",
                "Give it ten more minutes.",
                "Bash:date"
            ]
        );
        assert_eq!(reader.offset, text.len() as u64);
        assert!(reader.more().is_empty());
        append(&path, &format!("{}\n", person("Now?")));
        assert_eq!(texts(&reader.more()), ["Now?"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_tail_that_is_all_one_unfinished_line_is_passed_over() {
        let dir = scratch("tail-line");
        let path = dir.join("t.jsonl");
        let huge = person(&"Whisk. ".repeat(TAIL as usize / 7 + 1000));
        assert!(huge.len() as u64 > TAIL);
        // No newline yet: the history starts inside the line.
        std::fs::write(&path, format!("{}\n{huge}", person("Before"))).unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert!(items.is_empty());
        assert!(reader.more().is_empty());
        append(&path, &format!("\n{}\n", agent("After the long one.")));
        assert_eq!(texts(&reader.more()), ["After the long one."]);
        assert!(reader.more().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_newest_of_a_long_history_is_given() {
        let dir = scratch("recent");
        let path = dir.join("t.jsonl");
        let mut text = String::new();
        for n in 0..RECENT + 50 {
            text.push_str(&person(&format!("Jar {n}")));
            text.push('\n');
        }
        std::fs::write(&path, &text).unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(items.len(), RECENT);
        let said = texts(&items);
        assert_eq!(said[0], "Jar 50");
        assert_eq!(said[RECENT - 1], format!("Jar {}", RECENT + 49));
        // The reader is past all of it, the ones not given included.
        assert_eq!(reader.offset, text.len() as u64);
        assert!(reader.more().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_line_longer_than_one_read_is_skipped_and_what_follows_arrives() {
        let dir = scratch("long-line");
        let path = dir.join("t.jsonl");
        std::fs::write(&path, format!("{}\n", person("Before the long one"))).unwrap();
        let (mut reader, items) = Reader::open(path.clone());
        assert_eq!(texts(&items), ["Before the long one"]);
        // A record that would show if it were read, longer than a read.
        let huge = person(&"Fold. ".repeat(CAP as usize / 6 + 100_000));
        assert!(huge.len() as u64 > CAP + 500_000);
        let after = [person("After the long one"), agent("Still here.")];
        append(&path, &format!("{huge}\n{}\n", after.join("\n")));
        let mut seen = Vec::new();
        let mut reads = 0;
        while seen.len() < 2 && reads < 8 {
            seen.extend(reader.more());
            reads += 1;
        }
        assert_eq!(texts(&seen), ["After the long one", "Still here."]);
        assert!(reads <= 2, "{reads} reads");
        assert!(reader.more().is_empty());
        assert_eq!(reader.offset, std::fs::metadata(&path).unwrap().len());
        // The same when it is written in pieces, its end arriving late.
        let (head, rest) = huge.split_at(CAP as usize + 10);
        append(&path, head);
        assert!(reader.more().is_empty());
        assert!(reader.skipping);
        assert!(reader.more().is_empty());
        append(&path, &rest[..rest.len() / 2]);
        assert!(reader.more().is_empty());
        append(&path, &rest[rest.len() / 2..]);
        assert!(reader.more().is_empty());
        append(&path, &format!("\n{}\n", person("And after that one")));
        assert_eq!(texts(&reader.more()), ["And after that one"]);
        assert!(!reader.skipping);
        assert!(reader.more().is_empty());
        // A long line that is not the first of a read: what is before it
        // comes, then it is skipped.
        append(
            &path,
            &format!("{}\n{huge}\n{}\n", agent("One"), agent("Two")),
        );
        let mut seen = Vec::new();
        for _ in 0..4 {
            seen.extend(reader.more());
        }
        assert_eq!(texts(&seen), ["One", "Two"]);
        std::fs::remove_dir_all(dir).unwrap();
    }
}

#[cfg(test)]
mod guess_tests {
    use super::*;

    #[test]
    fn an_agent_without_a_note_is_given_the_latest_transcript_of_its_folder() {
        let home = std::env::temp_dir().join(format!("crc-chat-guess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let root = home.join("projects");
        // The folder is named after the path, as the agent names it.
        let folder = root.join("-plots-north-bed-2");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(home.join("sessions")).unwrap();
        let cwd = Path::new("/plots/north.bed 2");
        assert_eq!(guess(&root, cwd, &[]), None, "nothing written there yet");

        let write = |name: &str, age: u64| {
            let path = folder.join(name);
            std::fs::write(&path, "{}\n").unwrap();
            let when = std::time::SystemTime::now() - Duration::from_secs(age);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
            path
        };
        let older = write("aaaa.jsonl", 600);
        let newer = write("bbbb.jsonl", 60);
        write("notes.txt", 1);
        std::fs::create_dir_all(folder.join("cccc.jsonl")).unwrap();
        assert_eq!(guess(&root, cwd, &[]), Some(newer.clone()));

        // One another process is known to be in is not this one's.
        std::fs::write(
            home.join("sessions/41.json"),
            r#"{"pid":41,"sessionId":"bbbb","name":"Sowing plan"}"#,
        )
        .unwrap();
        std::fs::write(home.join("sessions/41.key"), "x").unwrap();
        let claimed = noted_sessions(&home);
        assert_eq!(claimed, ["bbbb"]);
        assert_eq!(guess(&root, cwd, &claimed), Some(older));
        // And that process is told by its note: the session, and its name.
        assert_eq!(session_of(&home, 41).as_deref(), Some("bbbb"));
        assert_eq!(name_of(&home, 41).as_deref(), Some("Sowing plan"));
        assert_eq!(session_of(&home, 42), None);
        // Another folder's transcripts are not looked at.
        assert_eq!(guess(&root, Path::new("/plots/south"), &[]), None);
        std::fs::remove_dir_all(&home).unwrap();
    }
}
