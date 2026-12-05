//! Claude Code, run once with `claude -p` and its JSON event stream.

use super::{Access, Decoder, Event, Failure, Launch, Report, Request, Session, Usage, Why};
use super::{event, text_of};
use crate::json::Value;
use crate::provider::profile::Profile;
use std::ffi::OsString;
use std::path::Path;

/// Passed every time, whatever the request. With `-p` Claude asks nobody
/// whether a folder is trusted, and without these it runs the hooks and
/// starts the MCP servers a cloned repository brings. The person's own
/// settings stay, and with them their own hooks.
const ISOLATED: [&str; 5] = [
    "--setting-sources",
    "user",
    "--strict-mcp-config",
    // What would ask is refused instead: there is nobody to answer.
    "--permission-prompts",
    "none",
];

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
    let mut args: Vec<OsString> = ["-p", "--output-format", "stream-json", "--verbose"]
        .iter()
        .chain(&ISOLATED)
        .map(OsString::from)
        .collect();
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    let session = match &request.session {
        Session::New => {
            let id = super::uuid().map_err(|e| format!("no id for a session: {e}"))?;
            add(&["--session-id", &id]);
            id
        }
        Session::Resume(id) => {
            add(&["--resume", id]);
            id.clone()
        }
    };
    match request.access {
        // Restricted keeps its file tools inside the folder as well.
        Access::Read => add(&["--restricted", "--tools", "Read,Grep,Glob"]),
        Access::Write if request.shell => add(&[
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Read,Grep,Glob,Edit,Write,Bash",
            "--allowedTools",
            "Bash",
        ]),
        Access::Write => add(&[
            "--permission-mode",
            "acceptEdits",
            "--tools",
            "Read,Grep,Glob,Edit,Write",
        ]),
    }
    // Its file tools stay in its folder without; crc's sandbox keeps it
    // from changing them.
    for folder in &request.reads {
        args.push("--add-dir".into());
        args.push(folder.into());
    }
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    if let Some(turns) = request.max_turns {
        add(&["--max-turns", &turns.to_string()]);
    }
    if let Some(schema) = &request.schema {
        add(&["--json-schema", &crate::json::compact(schema)]);
    }
    if let Some(model) = &profile.model {
        add(&["--model", model]);
    }
    args.extend(profile.args.iter().map(OsString::from));
    let launch = Launch {
        program: program.to_path_buf(),
        args,
        env: super::account(profile),
        dir: request.dir.clone(),
        input: request.prompt.clone().into_bytes(),
        // Its sandbox covers the commands it runs and not its file tools.
        confines_itself: false,
    };
    let decoder = Claude {
        asked: session,
        structured: request.schema.is_some(),
        session: None,
        result: None,
        unread: 0,
    };
    Ok((launch, Box::new(decoder)))
}

struct Claude {
    /// The session the request is for.
    asked: String,
    structured: bool,
    session: Option<String>,
    /// The last result event, until something comes after it: a command in
    /// the background that ends starts another turn, with its own result.
    result: Option<Value>,
    unread: usize,
}

impl Decoder for Claude {
    fn line(&mut self, line: &[u8]) -> Vec<Event> {
        let Some(said) = event(line) else {
            self.unread += usize::from(!line.trim_ascii().is_empty());
            return Vec::new();
        };
        if let Some(id) = text_of(&said, "session_id") {
            self.session = Some(id);
        }
        // A subagent's, which the one that started it answers for.
        let nested = said
            .get("parent_tool_use_id")
            .is_some_and(|id| !id.is_null());
        match (
            said.get("type").and_then(Value::as_str),
            said.get("subtype").and_then(Value::as_str),
        ) {
            (Some("system"), Some("init")) => vec![Event::Started {
                session: text_of(&said, "session_id").unwrap_or_default(),
                model: text_of(&said, "model"),
                version: text_of(&said, "claude_code_version"),
            }],
            (Some("system"), Some("api_retry")) => {
                vec![Event::Trouble(
                    text_of(&said, "error").unwrap_or_else(|| "trying again".into()),
                )]
            }
            (Some("assistant"), _) if !nested => {
                self.result = None;
                blocks(&said).iter().filter_map(asked_for).collect()
            }
            (Some("user"), _) if !nested => blocks(&said).iter().filter_map(came_back).collect(),
            (Some("result"), _) => {
                self.result = Some(said);
                Vec::new()
            }
            (Some(_), _) => Vec::new(),
            (None, _) => {
                self.unread += 1;
                Vec::new()
            }
        }
    }

    fn finish(self: Box<Self>) -> Report {
        let Some(result) = &self.result else {
            return Report {
                result: Err(Failure::new(
                    Why::NoResult,
                    "Claude ended without reporting a result",
                )),
                session: self.session,
                usage: Usage::default(),
                denied: 0,
                unread: self.unread,
            };
        };
        let count = |path: &str| result.path(path).and_then(Value::as_u64).unwrap_or(0);
        let cached = count("usage.cache_read_input_tokens");
        let usage = Usage {
            input: count("usage.input_tokens")
                + count("usage.cache_creation_input_tokens")
                + cached,
            cached,
            output: count("usage.output_tokens"),
            dollars: match result.get("total_cost_usd") {
                Some(Value::Number(n)) => n.parse().ok(),
                _ => None,
            },
        };
        Report {
            result: self.judged(result),
            usage,
            denied: result
                .get("permission_denials")
                .and_then(Value::as_array)
                .map_or(0, <[Value]>::len),
            session: self.session,
            unread: self.unread,
        }
    }
}

impl Claude {
    fn judged(&self, result: &Value) -> Result<String, Failure> {
        let subtype = result.get("subtype").and_then(Value::as_str).unwrap_or("");
        let text = text_of(result, "result").unwrap_or_default();
        // Both, as a missing login is a `success` that is an error. One
        // that does not say whether it is an error counts as one.
        if subtype != "success" || result.get("is_error").and_then(Value::as_bool) != Some(false) {
            let errors: Vec<&str> = result
                .get("errors")
                .and_then(Value::as_array)
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_str)
                .collect();
            let said = match (text.is_empty(), errors.is_empty()) {
                (false, _) => text,
                (true, false) => errors.join("; "),
                (true, true) => format!("Claude reported {subtype}"),
            };
            let status = result.get("api_error_status").and_then(Value::as_u64);
            let why = match (subtype, status) {
                ("error_max_turns" | "error_max_budget_usd", _) | (_, Some(429)) => Why::Limit,
                ("error_max_structured_output_retries", _) => Why::BadOutput,
                (_, Some(401 | 403)) => Why::Login,
                // The one without a status: nothing was sent.
                _ if said.starts_with("Not logged in") => Why::Login,
                _ => Why::Failed,
            };
            return Err(Failure::new(why, said));
        }
        if self.session.as_deref() != Some(self.asked.as_str()) {
            return Err(Failure::new(
                Why::NoResult,
                "Claude answered in another session than the one asked for",
            ));
        }
        if !self.structured {
            return Ok(text);
        }
        match result.get("structured_output") {
            Some(value) if !value.is_null() => Ok(crate::json::compact(value)),
            _ => Err(Failure::new(
                Why::BadOutput,
                "Claude gave no answer in the shape asked for",
            )),
        }
    }
}

fn blocks(said: &Value) -> &[Value] {
    said.path("message.content")
        .and_then(Value::as_array)
        .unwrap_or_default()
}

fn asked_for(block: &Value) -> Option<Event> {
    match block.get("type")?.as_str()? {
        "text" => Some(Event::Text(text_of(block, "text")?)),
        "tool_use" => {
            let input = block.get("input");
            let about = ["command", "file_path", "pattern"]
                .iter()
                .find_map(|key| text_of(input?, key));
            Some(Event::ToolStarted {
                id: text_of(block, "id")?,
                name: text_of(block, "name")?,
                about,
            })
        }
        _ => None,
    }
}

fn came_back(block: &Value) -> Option<Event> {
    (block.get("type")?.as_str()? == "tool_result").then_some(())?;
    Some(Event::ToolEnded {
        id: text_of(block, "tool_use_id")?,
        failed: block.get("is_error").and_then(Value::as_bool) == Some(true),
        code: None,
    })
}
