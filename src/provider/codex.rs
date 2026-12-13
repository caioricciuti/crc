//! Codex, run once with `codex exec --json`.
//!
//! What it may touch is a permission profile passed with `-c`, and never
//! `--sandbox`: that flag makes Codex use its older settings instead, which
//! cannot hide a folder, and drop the profile without a word. The same
//! settings are tried through `codex sandbox` before a step relies on them.

use super::{Access, Decoder, Event, Failure, Launch, Report, Request, Session, Usage, Why};
use super::{event, text_of};
use crate::json::Value;
use crate::provider::profile::Profile;
use crate::toml::quote;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The permission profile's name.
pub const PERMISSIONS: &str = "crc";

pub fn launch(
    profile: &Profile,
    program: &Path,
    request: &Request,
) -> Result<(Launch, Box<dyn Decoder>), String> {
    if !profile.mcp.is_empty() {
        return Err(format!(
            "{} lists MCP servers, which a flow's agents cannot use yet",
            profile.id
        ));
    }
    if request.access == Access::Write && !request.shell {
        return Err(format!(
            "{} edits through commands; Codex cannot write without them",
            profile.id
        ));
    }
    if request.max_turns.is_some() {
        return Err("Codex has no limit on turns; use a time limit".into());
    }
    let mut args: Vec<OsString> = vec!["exec".into()];
    let session = match &request.session {
        Session::New => None,
        Session::Resume(id) => {
            args.push("resume".into());
            Some(id.clone())
        }
    };
    let last = request.scratch.join("last-message");
    // One left by an earlier run would read as this one's answer.
    match std::fs::remove_file(&last) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!("{}: {e}", last.display()));
        }
        _ => {}
    }
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    add(&[
        "--json",
        // The person's own settings could bring back the older sandbox
        // ones. The login is still used.
        "--ignore-user-config",
        "--ignore-rules",
        // A permission this version does not know is an error, not a
        // permission it does not apply.
        "--strict-config",
        "-c",
        "approval_policy=\"never\"",
        // The repository's own file is not read where an agent could have
        // written it. The person's, beside their login, is.
        "-c",
        "project_doc_max_bytes=0",
    ]);
    for setting in permissions(request)? {
        add(&["-c", &setting]);
    }
    if let Some(schema) = &request.schema {
        let path = request.scratch.join("schema.json");
        crate::platform::write_atomically_with(&path, 0o600, |file| {
            use std::io::Write;
            file.write_all(crate::json::compact(schema).as_bytes())
        })
        .map_err(|e| format!("{}: {e}", path.display()))?;
        add(&["--output-schema", &utf8(&path)?]);
    }
    if let Some(model) = &profile.model {
        add(&["--model", model]);
    }
    add(&["--output-last-message", &utf8(&last)?]);
    args.extend(profile.args.iter().map(OsString::from));
    if let Some(id) = &session {
        args.push(id.into());
    }
    args.push("-".into());
    let launch = Launch {
        // Links followed: to edit a file it runs itself again in its own
        // sandbox, where a link through what is hidden leads nowhere.
        program: crate::platform::canonical(program),
        args,
        env: environment(profile, request)?,
        dir: request.dir.clone(),
        input: request.prompt.clone().into_bytes(),
        confines_itself: true,
    };
    let decoder = Codex {
        asked: session,
        last,
        session: None,
        turn: Turn::None,
        usage: Usage::default(),
        message: None,
        unread: 0,
        begun: BTreeSet::new(),
    };
    Ok((launch, Box::new(decoder)))
}

/// The account, the request's temporary folder in place of the person's, and
/// no settings for Git but the repository's: the person's are closed to its
/// commands, and Git stops at a file of its own it may not read. The search
/// path has no links in it, as its commands may read where one leads and not
/// the link: fnm's are in a folder that is closed.
pub fn environment(profile: &Profile, request: &Request) -> Result<Vec<(String, String)>, String> {
    let mut env = super::account(profile);
    for (name, value) in [
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
    ] {
        env.push((name.to_owned(), value.to_owned()));
    }
    let mut places: Vec<PathBuf> = Vec::new();
    for place in std::env::split_paths(&super::search_path()) {
        let place = crate::platform::canonical(&place);
        if !places.contains(&place) {
            places.push(place);
        }
    }
    let places = std::env::join_paths(places).map_err(|e| e.to_string())?;
    env.push(("PATH".to_owned(), utf8(Path::new(&places))?));
    if let Some(temp) = &request.temp {
        env.push(("TMPDIR".to_owned(), utf8(temp)?));
    }
    Ok(env)
}

/// The `-c` settings that say what its commands may touch: to read, the
/// system's programs, the toolchains and what the request names; to write, a
/// temporary folder of its own, and its folder if it may change files; and
/// no network. Codex weighs the rule on the longest path over the others.
pub fn permissions(request: &Request) -> Result<Vec<String>, String> {
    let write = match request.access {
        Access::Read => "read",
        Access::Write => "write",
    };
    let mut rules = vec![
        "\":minimal\"=\"read\"".to_owned(),
        format!("\":workspace_roots\"={{\".\"=\"{write}\",\".git\"=\"read\"}}"),
    ];
    // Each path once, as Codex takes no rules at all with one in them twice.
    // What is hidden comes last, so it stays hidden.
    let mut paths = BTreeMap::new();
    let hidden: Vec<PathBuf> = (request.hidden.iter())
        .map(|path| crate::platform::canonical(path))
        .collect();
    for place in crate::flow::sandbox::codex_reads(&request.dir) {
        // A longer path would open it again in what is hidden.
        if !hidden.iter().any(|h| place.starts_with(h)) {
            paths.insert(utf8(&place)?, "read");
        }
    }
    // `:minimal` has the temporary folders all programs share, to write too.
    for shared in ["/private/tmp", "/private/var/tmp"] {
        paths.insert(shared.to_owned(), "deny");
    }
    // By its path and not as `:tmpdir`, which is what a variable says it is.
    if let Some(temp) = &request.temp {
        paths.insert(utf8(&crate::platform::canonical(temp))?, "write");
    }
    let reads = [
        (&request.read_only, "read"),
        (&request.reads, "read"),
        (&request.hidden, "deny"),
    ];
    for (some, access) in reads {
        for path in some {
            // Links are followed first: the kernel sees the real path.
            paths.insert(utf8(&crate::platform::canonical(path))?, access);
        }
    }
    for (path, access) in paths {
        rules.push(format!("{}=\"{access}\"", quote(&path)));
    }
    Ok(vec![
        format!("default_permissions=\"{PERMISSIONS}\""),
        format!(
            "permissions.{PERMISSIONS}.filesystem={{{}}}",
            rules.join(",")
        ),
        format!("permissions.{PERMISSIONS}.network={{enabled=false}}"),
    ])
}

/// The arguments that run a command, given after them, in the rules Codex
/// gives its own commands for `request`: `codex sandbox`, with the same
/// settings. It neither logs in nor asks the model, so the rules can be tried
/// before they are relied on.
pub fn sandbox_args(request: &Request) -> Result<Vec<OsString>, String> {
    let mut args: Vec<OsString> = vec!["sandbox".into(), "-P".into(), PERMISSIONS.into()];
    args.extend(["-C".into(), utf8(&request.dir)?.into()]);
    for setting in permissions(request)? {
        args.extend(["-c".into(), setting.into()]);
    }
    args.push("--".into());
    Ok(args)
}

/// `path` for a setting, which has to be text. A rule for a path that is
/// not would be for another path.
fn utf8(path: &Path) -> Result<String, String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{} is not a name Codex can be given", path.display()))
}

/// The files an edit is on.
fn changed(item: &Value) -> Option<String> {
    let changes = item.get("changes")?.as_array()?;
    let paths: Vec<String> = changes.iter().filter_map(|c| text_of(c, "path")).collect();
    (!paths.is_empty()).then(|| paths.join(", "))
}

#[derive(Debug, PartialEq, Eq)]
enum Turn {
    None,
    Started,
    Completed,
    Failed(String),
}

struct Codex {
    asked: Option<String>,
    /// Where it writes its last message.
    last: PathBuf,
    session: Option<String>,
    turn: Turn,
    usage: Usage,
    /// The last message in the stream.
    message: Option<String>,
    unread: usize,
    /// The items it said it began.
    begun: BTreeSet<String>,
}

impl Decoder for Codex {
    fn line(&mut self, line: &[u8]) -> Vec<Event> {
        let Some(said) = event(line) else {
            self.unread += usize::from(!line.trim_ascii().is_empty());
            return Vec::new();
        };
        let Some(kind) = said.get("type").and_then(Value::as_str) else {
            self.unread += 1;
            return Vec::new();
        };
        match kind {
            "thread.started" => {
                let session = text_of(&said, "thread_id").unwrap_or_default();
                self.session = Some(session.clone());
                return vec![Event::Started {
                    session,
                    model: None,
                    version: None,
                }];
            }
            "turn.started" => self.turn = Turn::Started,
            "turn.completed" => {
                let count = |key: &str| {
                    said.get("usage")
                        .and_then(|u| u.get(key))
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                };
                self.usage.input += count("input_tokens");
                self.usage.cached += count("cached_input_tokens");
                self.usage.output += count("output_tokens");
                // A turn that failed stays failed, whatever follows.
                if !matches!(self.turn, Turn::Failed(_)) {
                    self.turn = Turn::Completed;
                }
            }
            "turn.failed" => {
                let said = said
                    .path("error.message")
                    .and_then(Value::as_str)
                    .unwrap_or("Codex reported a failed turn");
                self.turn = Turn::Failed(said.to_owned());
            }
            // Sent for each try at a lost connection as well, so not the
            // end of anything.
            "error" => {
                return vec![Event::Trouble(
                    text_of(&said, "message").unwrap_or_else(|| "an error".into()),
                )];
            }
            "item.started" | "item.completed" => {
                let done = kind == "item.completed";
                return said
                    .get("item")
                    .and_then(|item| self.item(item, done))
                    .unwrap_or_default();
            }
            _ => {}
        }
        Vec::new()
    }

    fn finish(self: Box<Self>) -> Report {
        Report {
            result: self.judged(),
            session: self.session,
            usage: self.usage,
            // A command it was refused is not in the stream at all.
            denied: 0,
            unread: self.unread,
        }
    }
}

impl Codex {
    fn item(&mut self, item: &Value, done: bool) -> Option<Vec<Event>> {
        let kind = item.get("type")?.as_str()?;
        if kind == "agent_message" {
            let text = text_of(item, "text")?;
            self.message = Some(text.clone());
            return done.then(|| vec![Event::Text(text)]);
        }
        if !matches!(kind, "command_execution" | "file_change" | "mcp_tool_call") {
            return None;
        }
        let id = text_of(item, "id")?;
        let mut events = Vec::new();
        // An edit may only be told of once it is done.
        if self.begun.insert(id.clone()) {
            events.push(Event::ToolStarted {
                id: id.clone(),
                name: kind.to_owned(),
                about: text_of(item, "command")
                    .or_else(|| text_of(item, "tool"))
                    .or_else(|| changed(item)),
            });
        }
        if !done {
            return Some(events);
        }
        let code = item
            .get("exit_code")
            .and_then(Value::as_i64)
            .and_then(|n| i32::try_from(n).ok());
        events.push(Event::ToolEnded {
            id,
            failed: item.get("status").and_then(Value::as_str) != Some("completed"),
            code,
        });
        Some(events)
    }

    fn judged(&self) -> Result<String, Failure> {
        match &self.turn {
            Turn::Completed => {}
            Turn::Failed(said) => {
                let low = said.to_ascii_lowercase();
                let why = if low.contains("401 unauthorized") || low.contains("not logged in") {
                    Why::Login
                } else if low.contains("usage limit") || low.contains("429") {
                    Why::Limit
                } else {
                    Why::Failed
                };
                return Err(Failure::new(why, said.clone()));
            }
            Turn::None | Turn::Started => {
                return Err(Failure::new(
                    Why::NoResult,
                    "Codex ended without finishing its turn",
                ));
            }
        }
        if self.asked.is_some() && self.session != self.asked {
            return Err(Failure::new(
                Why::NoResult,
                "Codex answered in another session than the one asked for",
            ));
        }
        // Written once the turn is over, so it being there says so again.
        let text = std::fs::read_to_string(&self.last).map_err(|e| {
            Failure::new(
                Why::NoResult,
                format!("Codex did not write its last message: {e}"),
            )
        })?;
        if self.message.as_deref().map(str::trim) != Some(text.trim()) {
            return Err(Failure::new(
                Why::NoResult,
                "Codex's last message is not the one it reported",
            ));
        }
        Ok(text)
    }
}
