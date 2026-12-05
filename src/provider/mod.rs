//! The agents a flow can run, behind one interface.
//!
//! An adapter says how to start its program for a [`Request`] and reads what
//! it prints. It never owns the process; [`run`] does, through
//! [`crate::process`]. So an adapter is tested on recorded output, and time
//! limits, cancelling and cleaning up are the same for every provider.
//!
//! A run is a success only when everything agrees that it is: the process
//! ended by itself with code 0, all it printed was read, the program
//! reported a finished turn without an error, and the answer has the shape
//! that was asked for. None of those is enough alone: Claude Code ends an
//! interrupted turn with code 0, and reports a missing login with the
//! subtype `success`.
//!
//! The programs are the ones installed, with the login they already have.
//! crc never reads, keeps or passes on a credential.

pub mod claude;
pub mod codex;
pub mod probe;
pub mod profile;
pub mod schema;

use crate::json::Value;
use crate::process::{self, Cancel, End, Exit, Limits, Said};
use profile::{Kind, Profile};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Looks at the files and changes none.
    Read,
    /// Edits files in its folder.
    Write,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Session {
    New,
    /// Goes on with the session of this id, under the same profile.
    Resume(String),
}

/// One turn asked of an agent.
#[derive(Clone, Debug)]
pub struct Request {
    pub prompt: String,
    /// Where it works: a worktree made for it, usually.
    pub dir: PathBuf,
    pub access: Access,
    /// Whether one that writes may run commands too.
    pub shell: bool,
    /// The shape of its answer, or `None` for plain text.
    pub schema: Option<Value>,
    pub session: Session,
    pub max_turns: Option<u32>,
    /// A folder of this run's own, private to the user, for the files an
    /// adapter passes to its program.
    pub scratch: PathBuf,
    /// Where its commands may write what they need for a moment, also when
    /// it only reads: tests do. For a program that confines itself; around
    /// another, crc's sandbox has its own.
    pub temp: Option<PathBuf>,
    /// What it must not read: other accounts' folders, keys.
    pub hidden: Vec<PathBuf>,
    /// What it may read and not change, though it is or may be inside what
    /// it can write: the repository's `.git`.
    pub read_only: Vec<PathBuf>,
    /// Other folders it may read and not change, outside the one it works
    /// in: the other repositories of a project.
    pub reads: Vec<PathBuf>,
}

/// A program ready to start.
#[derive(Clone, Debug)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// Added to a clean environment.
    pub env: Vec<(String, String)>,
    pub dir: PathBuf,
    pub input: Vec<u8>,
    /// Whether the program holds its commands to the request's `hidden` and
    /// `read_only` by itself. When not, crc has to, around all of it: macOS
    /// does not let one sandbox start inside another.
    pub confines_itself: bool,
}

/// What an agent reports while it works. Its account of things, which a
/// flow shows and never takes as proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Started {
        session: String,
        model: Option<String>,
        version: Option<String>,
    },
    Text(String),
    ToolStarted {
        id: String,
        name: String,
        /// The command or the file, when it has one.
        about: Option<String>,
    },
    ToolEnded {
        id: String,
        failed: bool,
        /// The exit code, where the provider gives one.
        code: Option<i32>,
    },
    /// Something temporary that the program is getting over by itself.
    Trouble(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Usage {
    pub input: u64,
    /// The part of `input` read from the provider's cache.
    pub cached: u64,
    pub output: u64,
    /// The program's own estimate, where it makes one.
    pub dollars: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// The program could not be started.
    Start,
    TimedOut,
    Cancelled,
    /// It ended with this code, or by this signal.
    Exit(i32),
    Signal(i32),
    /// It is not signed in, or its login is no longer good.
    Login,
    /// A limit: of the plan, or of this run.
    Limit,
    /// It reported that the turn failed.
    Failed,
    /// It ended without reporting a finished turn.
    NoResult,
    /// Its answer is not what was asked for.
    BadOutput,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub why: Why,
    pub said: String,
}

impl Failure {
    pub fn new(why: Why, said: impl Into<String>) -> Failure {
        Failure {
            why,
            said: said.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub text: String,
    /// The answer read as JSON and checked, when a schema was asked for.
    pub value: Option<Value>,
}

/// How a run ended.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub result: Result<Answer, Failure>,
    /// To go on with, also after a failure.
    pub session: Option<String>,
    pub usage: Usage,
    /// Actions it was refused for want of a permission.
    pub denied: usize,
    /// Lines that were not understood. New kinds of event are expected of
    /// programs that change every week, and do not fail a run.
    pub unread: usize,
}

/// What a decoder found by the end, before the process and the answer's
/// shape have had their say.
#[derive(Clone, Debug)]
pub struct Report {
    /// The finished turn's answer, or why there is none.
    pub result: Result<String, Failure>,
    pub session: Option<String>,
    pub usage: Usage,
    pub denied: usize,
    pub unread: usize,
}

/// Reads what a program prints, a line at a time.
pub trait Decoder {
    fn line(&mut self, line: &[u8]) -> Vec<Event>;
    /// Asked once, when the program is gone and everything it printed was
    /// read. With no finished turn reported, the result is a failure.
    fn finish(self: Box<Self>) -> Report;
}

/// How to start `profile`'s program at `program` for `request`, and what
/// reads it. An error is a request it cannot carry out as asked.
pub fn launch(
    profile: &Profile,
    program: &Path,
    request: &Request,
) -> Result<(Launch, Box<dyn Decoder>), String> {
    if let Some(schema) = &request.schema {
        schema::supported(schema)?;
    }
    if let Session::Resume(id) = &request.session {
        let plain = |c: char| c.is_ascii_alphanumeric() || c == '-';
        // Claude takes a path here too, and either would take a flag.
        if id.is_empty() || id.starts_with('-') || !id.chars().all(plain) {
            return Err(format!("{id:?} is not a session's id"));
        }
    }
    match profile.provider {
        Kind::Claude => claude::launch(profile, program, request),
        Kind::Codex => codex::launch(profile, program, request),
    }
}

/// What happens in a run, as it happens.
#[derive(Debug)]
pub enum Happened {
    /// The process started; see [`Said::Started`].
    Process {
        pid: i32,
        at: Option<(u64, u64)>,
    },
    Event(Event),
}

/// Runs `launch` to its end on this thread.
pub fn run(
    launch: &Launch,
    mut decoder: Box<dyn Decoder>,
    schema: Option<&Value>,
    limits: &Limits,
    cancel: &Cancel,
    happened: &mut dyn FnMut(Happened),
) -> Outcome {
    let mut command = Command::new(&launch.program);
    process::clean_environment(&mut command, &search_path());
    command
        .args(&launch.args)
        .envs(launch.env.iter().map(|(k, v)| (k, v)))
        .current_dir(&launch.dir);
    let mut lines = Lines::default();
    let mut errors = process::Tail::new(4 * 1024);
    let ended = process::run(
        &mut command,
        Some(launch.input.clone()),
        limits,
        cancel,
        &mut |said| match said {
            Said::Started { pid, at } => happened(Happened::Process { pid, at }),
            Said::Out(bytes) => lines.push(bytes, &mut |line| {
                for event in decoder.line(line) {
                    happened(Happened::Event(event));
                }
            }),
            Said::Err(bytes) => errors.push(bytes),
        },
    );
    let exit = match ended {
        Ok(exit) => exit,
        Err(e) => {
            return Outcome {
                result: Err(Failure::new(
                    Why::Start,
                    format!("{}: {e}", launch.program.display()),
                )),
                session: None,
                usage: Usage::default(),
                denied: 0,
                unread: 0,
            };
        }
    };
    let lost = lines.lost;
    let half = lines.end(&mut |line| {
        for event in decoder.line(line) {
            happened(Happened::Event(event));
        }
    });
    let mut report = decoder.finish();
    report.unread += lost + usize::from(half);
    let errors = String::from_utf8_lossy(&errors.into_bytes())
        .trim()
        .to_owned();
    settle(report, exit, &errors, schema)
}

/// The outcome, once the process and the shape of the answer have had their
/// say too.
fn settle(report: Report, exit: Exit, errors: &str, schema: Option<&Value>) -> Outcome {
    let last = || errors.lines().last().unwrap_or("").to_owned();
    let result = match (exit.end, report.result) {
        (End::TimedOut, _) => Err(Failure::new(Why::TimedOut, "stopped at its time limit")),
        (End::Cancelled, _) => Err(Failure::new(Why::Cancelled, "cancelled")),
        (End::Signalled(n), _) => Err(Failure::new(Why::Signal(n), format!("ended by signal {n}"))),
        // What the program says went wrong, rather than its code, which is
        // the same for everything.
        (_, Err(failure)) if failure.why != Why::NoResult => Err(failure),
        (End::Exited(code), _) if code != 0 => Err(Failure::new(
            Why::Exit(code),
            match last() {
                said if said.is_empty() => format!("exit code {code}"),
                said => format!("exit code {code}: {said}"),
            },
        )),
        (End::Exited(_), Err(failure)) => Err(failure),
        (End::Exited(_), Ok(_)) if !exit.drained => Err(Failure::new(
            Why::NoResult,
            "something it started kept its output open; the end may be missing",
        )),
        (End::Exited(_), Ok(text)) => answer(text, schema),
    };
    Outcome {
        result,
        session: report.session,
        usage: report.usage,
        denied: report.denied,
        unread: report.unread,
    }
}

fn answer(text: String, schema: Option<&Value>) -> Result<Answer, Failure> {
    let Some(schema) = schema else {
        if text.trim().is_empty() {
            return Err(Failure::new(Why::BadOutput, "the answer is empty"));
        }
        return Ok(Answer { text, value: None });
    };
    let value = crate::json::parse(&text)
        .map_err(|e| Failure::new(Why::BadOutput, format!("the answer is not JSON: {e}")))?;
    schema::check(schema, &value).map_err(|e| Failure::new(Why::BadOutput, e))?;
    Ok(Answer {
        text,
        value: Some(value),
    })
}

/// Where programs are found: an app started from the Dock has no shell's
/// `PATH`.
pub fn search_path() -> OsString {
    let mut dirs = crate::lsp::servers::search_dirs();
    for system in ["/usr/bin", "/bin", "/usr/sbin", "/sbin"] {
        dirs.push(system.into());
    }
    let mut kept: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        // A folder with a colon in it cannot be in a PATH, and a relative
        // one would mean a different place in each repository.
        let fits = dir.is_absolute() && !dir.as_os_str().as_encoded_bytes().contains(&b':');
        if fits && !kept.contains(&dir) {
            kept.push(dir);
        }
    }
    std::env::join_paths(kept).unwrap_or_else(|_| "/usr/bin:/bin".into())
}

/// The program `profile` runs: its own, or the installed one.
pub fn program(profile: &Profile) -> Result<PathBuf, String> {
    let name = profile.provider.name();
    if let Some(path) = &profile.executable {
        return if is_program(path) {
            Ok(path.clone())
        } else {
            Err(format!("{} is not a program", path.display()))
        };
    }
    installed(name)
}

/// The installed program called `name`.
pub fn installed(name: &str) -> Result<PathBuf, String> {
    std::env::split_paths(&search_path())
        .map(|dir| dir.join(name))
        .find(|path| is_program(path))
        .ok_or_else(|| format!("{name} is not installed, or not where crc looks"))
}

pub fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The variables that make a program run as `profile`.
fn account(profile: &Profile) -> Vec<(String, String)> {
    let mut env = profile.env.clone();
    if let Some(dir) = &profile.config_dir {
        env.push((
            profile.provider.config_variable().to_owned(),
            dir.to_string_lossy().into_owned(),
        ));
    }
    env
}

/// A random id in the form of a UUID, version 4.
fn uuid() -> std::io::Result<String> {
    use std::io::Read;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// The most one line may hold. A tool's whole output can be in one.
const LINE: usize = 16 * 1024 * 1024;

/// Pieces of output put together into lines.
#[derive(Default)]
struct Lines {
    half: Vec<u8>,
    /// Inside a line too long to keep.
    skipping: bool,
    /// How many of those there were.
    lost: usize,
}

impl Lines {
    fn push(&mut self, mut bytes: &[u8], line: &mut dyn FnMut(&[u8])) {
        while let Some(end) = bytes.iter().position(|b| *b == b'\n') {
            if !std::mem::take(&mut self.skipping) {
                if self.half.is_empty() {
                    line(&bytes[..end]);
                } else {
                    self.half.extend_from_slice(&bytes[..end]);
                    line(&self.half);
                }
            }
            self.half.clear();
            bytes = &bytes[end + 1..];
        }
        if self.skipping {
            return;
        }
        if self.half.len() + bytes.len() > LINE {
            self.half = Vec::new();
            self.skipping = true;
            self.lost += 1;
        } else {
            self.half.extend_from_slice(bytes);
        }
    }

    /// The last line, when it has no line end. One that is not whole JSON
    /// was cut off; whether it was is answered.
    fn end(self, line: &mut dyn FnMut(&[u8])) -> bool {
        if self.half.is_empty() {
            return false;
        }
        let whole = std::str::from_utf8(&self.half).is_ok_and(|s| crate::json::parse(s).is_ok());
        if whole {
            line(&self.half);
        }
        !whole
    }
}

/// A line as JSON, or `None` for one that is not.
fn event(line: &[u8]) -> Option<Value> {
    crate::json::parse(std::str::from_utf8(line).ok()?).ok()
}

fn text_of(value: &Value, key: &str) -> Option<String> {
    value.get(key)?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests;
