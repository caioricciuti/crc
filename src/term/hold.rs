//! Sessions that outlive the window: a helper process holds the terminal.
//!
//! `crc --hold <dir> <id>` reads `<id>.spec` in `dir`, starts the program it
//! names on a terminal of its own (through [`super::pty`]) and listens on
//! a socket named after the id (under `/tmp`, where the path is short
//! enough for one; `<id>.pid` in `dir` says which process). The window
//! connects, and from then on the program's output
//! goes to the window and the window's keys to the program, as framed
//! messages over that socket. The helper keeps the last [`KEEP`] bytes of
//! output; a window that connects later gets them first, so its screen is
//! what the program drew. When the window goes away, by quitting or by a
//! crash, the helper keeps the program running. It ends when the program
//! does, or when a window says so (closing the tab), and takes its files
//! with it.
//!
//! The helper is started in a session of its own, so the window's end is
//! not its end. The protocol is private to this binary: a tag byte, a
//! four-byte little-endian length, the payload.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How much output a helper keeps for the next window: enough for the
/// screen a full-screen program last drew and some history, bounded so an
/// agent that prints for hours stays cheap.
pub const KEEP: usize = 2 << 20;

/// How long the window waits for a helper it just started to listen.
const START_TIMEOUT: Duration = Duration::from_secs(5);

const SIGHUP: i32 = 1;
const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
const SIGCONT: i32 = 19;

/// How long a program has to end after each signal of a Kill.
const KILL_GRACE: Duration = Duration::from_secs(1);

/// How long the helper gives its reader, once the program has exited, to
/// pass on the last of the output before telling the window of the end.
/// A background job the program left holding the terminal keeps the reader
/// from ever seeing the end, so the wait is bounded.
const DRAIN_GRACE: Duration = Duration::from_secs(1);

/// How long one looking on may take to accept what it is sent before it is
/// let go.
const WATCHER_PATIENCE: Duration = Duration::from_secs(1);

/// Polls `flag` until it is set or `timeout` is up; whether it was set.
fn wait_until(flag: &AtomicBool, timeout: Duration) -> bool {
    let until = Instant::now() + timeout;
    while Instant::now() < until {
        if flag.load(Ordering::Acquire) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    flag.load(Ordering::Acquire)
}

/// Where the helpers' files live: `CRC_HELD_DIR`, or `held` under
/// Application Support.
pub fn dir() -> Option<PathBuf> {
    match std::env::var_os("CRC_HELD_DIR") {
        Some(dir) => Some(PathBuf::from(dir)),
        None => Some(crate::platform::app_support()?.join("held")),
    }
}

/// What a helper runs, and what the window needs to show it again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub unset: Vec<String>,
    pub cols: usize,
    pub rows: usize,
    /// The tab's title.
    pub title: String,
    /// Runs Claude Code.
    pub claude: bool,
    /// Its agent review session's folder.
    pub review: PathBuf,
    /// The project the window had open when it started. Informational:
    /// every session comes back, whatever project the next window opens.
    pub project: PathBuf,
    /// The workspace it was started in (Agents mode), or empty.
    pub workspace: String,
    /// Started from the phone page: offered to it whatever runs there.
    pub phone: bool,
}

/// What the window wrote about the tab when it let go: read back when it
/// takes it again.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Left {
    /// How far into the review session's events it had read.
    pub events_read: u64,
    /// It was the tab with the keyboard.
    pub active: bool,
    /// An agent (Claude Code) was running in it: brought back after a
    /// reboot, the conversation is continued.
    pub agent: bool,
    /// The workspace it was in when the window let go, which a rename or
    /// an adoption may have changed since it started; empty for none.
    pub workspace: String,
    /// Its place among the tabs, which a drag along the strip may have
    /// changed since it started. None in a record written before tabs
    /// could be moved: those come back in the order they were started.
    pub order: Option<usize>,
}

fn escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('\n', "\\n")
}

fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some(other) => out.push(other),
            None => {}
        }
    }
    out
}

fn lines(text: &str) -> impl Iterator<Item = (&str, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key, unescape(value)))
}

impl Spec {
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let mut put = |key: &str, value: &str| {
            out.push_str(key);
            out.push('=');
            out.push_str(&escape(value));
            out.push('\n');
        };
        put("program", &self.program.to_string_lossy());
        for arg in &self.args {
            put("arg", arg);
        }
        put("cwd", &self.cwd.to_string_lossy());
        for (name, value) in &self.env {
            put("env", &format!("{name}={value}"));
        }
        for name in &self.unset {
            put("unset", name);
        }
        put("cols", &self.cols.to_string());
        put("rows", &self.rows.to_string());
        put("title", &self.title);
        put("claude", if self.claude { "1" } else { "0" });
        put("review", &self.review.to_string_lossy());
        put("project", &self.project.to_string_lossy());
        put("workspace", &self.workspace);
        // Left out when it is not so, as a record from before it is.
        if self.phone {
            put("phone", "1");
        }
        out
    }

    pub fn parse(text: &str) -> Spec {
        let mut spec = Spec::default();
        for (key, value) in lines(text) {
            match key {
                "program" => spec.program = value.into(),
                "arg" => spec.args.push(value),
                "cwd" => spec.cwd = value.into(),
                "env" => {
                    if let Some((name, value)) = value.split_once('=') {
                        spec.env.push((name.to_owned(), value.to_owned()));
                    }
                }
                "unset" => spec.unset.push(value),
                "cols" => spec.cols = value.parse().unwrap_or(80),
                "rows" => spec.rows = value.parse().unwrap_or(24),
                "title" => spec.title = value,
                "claude" => spec.claude = value == "1",
                "review" => spec.review = value.into(),
                "project" => spec.project = value.into(),
                "workspace" => spec.workspace = value,
                "phone" => spec.phone = value == "1",
                _ => {}
            }
        }
        spec
    }
}

impl Left {
    pub fn to_text(&self) -> String {
        let mut out = format!(
            "events_read={}\nactive={}\nagent={}\nworkspace={}\n",
            self.events_read,
            if self.active { "1" } else { "0" },
            if self.agent { "1" } else { "0" },
            escape(&self.workspace)
        );
        if let Some(order) = self.order {
            out.push_str(&format!("order={order}\n"));
        }
        out
    }

    pub fn parse(text: &str) -> Left {
        let mut left = Left::default();
        for (key, value) in lines(text) {
            match key {
                "events_read" => left.events_read = value.parse().unwrap_or(0),
                "active" => left.active = value == "1",
                "agent" => left.agent = value == "1",
                "workspace" => left.workspace = value,
                "order" => left.order = value.parse().ok(),
                _ => {}
            }
        }
        left
    }
}

/// Sessions found on disk, oldest first, into the order their tabs were
/// left in: by the place each was written with, and those written without
/// one (by a crc from before tabs could be moved, or never let go of)
/// after them, still oldest first.
pub fn in_tab_order(found: &mut [Found]) {
    found.sort_by_key(|(_, _, left)| left.order.unwrap_or(usize::MAX));
}

/// A message either way over the socket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Helper to window: the terminal's size, first thing on connecting.
    Size(usize, usize),
    /// Helper to window: what the program printed.
    Output(Vec<u8>),
    /// Helper to window: the program ended, with this code (-1: a signal).
    Exited(i32),
    /// Window to helper: what was typed.
    Input(Vec<u8>),
    /// Window to helper: the window's grid changed.
    Resize(usize, usize),
    /// Window to helper: end the program.
    Kill,
}

const SIZE: u8 = 1;
const OUTPUT: u8 = 2;
const EXITED: u8 = 3;
const INPUT: u8 = 4;
const RESIZE: u8 = 5;
const KILL: u8 = 6;

fn size_bytes(cols: usize, rows: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(4);
    out.extend_from_slice(&(cols.min(u16::MAX as usize) as u16).to_le_bytes());
    out.extend_from_slice(&(rows.min(u16::MAX as usize) as u16).to_le_bytes());
    out
}

fn size_of(bytes: &[u8]) -> Option<(usize, usize)> {
    if bytes.len() != 4 {
        return None;
    }
    let cols = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
    let rows = u16::from_le_bytes([bytes[2], bytes[3]]) as usize;
    Some((cols, rows))
}

pub fn send(to: &mut impl Write, frame: &Frame) -> std::io::Result<()> {
    let (tag, payload): (u8, std::borrow::Cow<[u8]>) = match frame {
        Frame::Size(cols, rows) => (SIZE, size_bytes(*cols, *rows).into()),
        Frame::Output(bytes) => (OUTPUT, bytes.as_slice().into()),
        Frame::Exited(code) => (EXITED, code.to_le_bytes().to_vec().into()),
        Frame::Input(bytes) => (INPUT, bytes.as_slice().into()),
        Frame::Resize(cols, rows) => (RESIZE, size_bytes(*cols, *rows).into()),
        Frame::Kill => (KILL, Vec::new().into()),
    };
    let mut head = [0u8; 5];
    head[0] = tag;
    head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    to.write_all(&head)?;
    to.write_all(&payload)?;
    to.flush()
}

/// The next frame, or the error that ended the connection (EOF included).
pub fn receive(from: &mut impl Read) -> std::io::Result<Frame> {
    let mut head = [0u8; 5];
    from.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
    let mut payload = vec![0u8; len];
    from.read_exact(&mut payload)?;
    let bad = || std::io::Error::other("malformed frame from the session helper");
    Ok(match head[0] {
        SIZE => size_of(&payload)
            .map(|(c, r)| Frame::Size(c, r))
            .ok_or_else(bad)?,
        OUTPUT => Frame::Output(payload),
        EXITED => {
            let bytes: [u8; 4] = payload.as_slice().try_into().map_err(|_| bad())?;
            Frame::Exited(i32::from_le_bytes(bytes))
        }
        INPUT => Frame::Input(payload),
        RESIZE => size_of(&payload)
            .map(|(c, r)| Frame::Resize(c, r))
            .ok_or_else(bad)?,
        KILL => Frame::Kill,
        _ => return Err(bad()),
    })
}

fn spec_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.spec"))
}

/// Where the sockets live: a folder of this user's own under `/tmp`, since
/// a socket path must fit in about a hundred bytes and Application Support
/// under a long home does not. Refused unless it is ours alone.
fn socket_dir() -> std::io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let uid = unsafe { getuid() };
    let dir = PathBuf::from(format!("/tmp/crc-held-{uid}"));
    let made = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    if let Err(e) = made
        && e.kind() != std::io::ErrorKind::AlreadyExists
    {
        return Err(e);
    }
    let meta = std::fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o077 != 0 {
        return Err(std::io::Error::other(format!(
            "{} is not a private folder of this user",
            dir.display()
        )));
    }
    Ok(dir)
}

fn socket_path(id: &str) -> std::io::Result<PathBuf> {
    Ok(socket_dir()?.join(format!("{id}.sock")))
}

fn watch_socket_path(id: &str) -> std::io::Result<PathBuf> {
    Ok(socket_dir()?.join(format!("{id}.watch")))
}

/// The program a helper holds: the helper's own child, found by the pid
/// the helper wrote down.
pub fn program_pid(dir: &Path, id: &str) -> Option<i32> {
    let helper: i32 = std::fs::read_to_string(pid_path(dir, id))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    crate::platform::child_pids(helper).first().copied()
}

fn pid_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.pid"))
}

fn left_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.left"))
}

/// Ends the program as closing its tab asks: a hangup, as a terminal
/// closing sends, then, for a program that ignores it or had not set up
/// yet, a terminate and at last a kill. Whatever happens, the helper and
/// its files go: a Kill never leaves a session behind.
fn end(pid: i32, ended: &Arc<AtomicBool>, dir: &Path, id: &str) {
    crate::platform::send_signal(-pid, SIGHUP);
    let (ended, dir, id) = (ended.clone(), dir.to_path_buf(), id.to_owned());
    std::thread::spawn(move || {
        let gone = || wait_until(&ended, KILL_GRACE);
        if gone() {
            return;
        }
        crate::platform::send_signal(-pid, SIGCONT);
        crate::platform::send_signal(-pid, SIGTERM);
        if gone() {
            return;
        }
        crate::platform::send_signal(-pid, SIGKILL);
        if gone() || gone() {
            return;
        }
        // The reaper never woke: leave anyway, with nothing kept.
        remove_all(&dir, &id);
        std::process::exit(0);
    });
}

fn remove_all(dir: &Path, id: &str) {
    for path in [spec_path(dir, id), pid_path(dir, id), left_path(dir, id)] {
        let _ = std::fs::remove_file(path);
    }
    for socket in [socket_path(id), watch_socket_path(id)]
        .into_iter()
        .flatten()
    {
        let _ = std::fs::remove_file(socket);
    }
}

/// Writes what the window knew about a held tab, for the next window.
pub fn leave(dir: &Path, id: &str, left: &Left) {
    let _ = std::fs::write(left_path(dir, id), left.to_text());
}

/// A helper just started: what [`wait_for`] needs to connect to it.
#[derive(Clone, Debug)]
pub struct Launched {
    /// The id the window keeps.
    pub id: String,
    socket: PathBuf,
    program: PathBuf,
}

/// Starts a helper for `spec` with `helper` (this binary, normally),
/// without waiting for it: the helper is listening a few milliseconds
/// later, and [`wait_for`] connects then, off the main thread.
pub fn launch(dir: &Path, spec: &Spec, helper: &Path) -> std::io::Result<Launched> {
    std::fs::create_dir_all(dir)?;
    let id = crate::project::review::new_id();
    let socket = socket_path(&id)?;
    std::fs::write(spec_path(dir, &id), spec.to_text())?;
    let mut command = std::process::Command::new(helper);
    command.arg("--hold").arg(dir).arg(&id);
    if let Err(e) = crate::platform::spawn_detached(&mut command) {
        remove_all(dir, &id);
        return Err(e);
    }
    Ok(Launched {
        id,
        socket,
        program: spec.program.clone(),
    })
}

/// Starts a helper for `spec` with `helper` and waits to connect to it:
/// the id the window keeps, and the socket for
/// [`super::pty::Session::attach`].
pub fn start(dir: &Path, spec: &Spec, helper: &Path) -> std::io::Result<(String, UnixStream)> {
    let launched = launch(dir, spec, helper)?;
    let socket = wait_for(dir, &launched)?;
    Ok((launched.id, socket))
}

/// Connects to a helper [`launch`] started, once it listens: the socket
/// for [`super::pty::Session::attach_deferred`]. Waits up to five seconds.
pub fn wait_for(dir: &Path, launched: &Launched) -> std::io::Result<UnixStream> {
    wait_within(dir, launched, START_TIMEOUT)
}

fn wait_within(dir: &Path, launched: &Launched, timeout: Duration) -> std::io::Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    let id = &launched.id;
    // The helper is listening a few milliseconds after it starts: look
    // again soon at first, then less often.
    let mut pause = Duration::from_millis(1);
    loop {
        match UnixStream::connect(&launched.socket) {
            Ok(socket) => return Ok(socket),
            Err(e) => {
                // The spec gone means the helper ran and could not start
                // the program; it took its files with it.
                if !spec_path(dir, id).exists() {
                    return Err(std::io::Error::other(format!(
                        "the session helper could not start {}",
                        launched.program.display()
                    )));
                }
                if Instant::now() >= deadline {
                    remove_all(dir, id);
                    return Err(std::io::Error::new(
                        e.kind(),
                        format!("the session helper did not answer: {e}"),
                    ));
                }
                std::thread::sleep(pause);
                pause = (pause * 2).min(Duration::from_millis(16));
            }
        }
    }
}

/// Connects to the helper `id` in `dir`.
pub fn connect(_dir: &Path, id: &str) -> std::io::Result<UnixStream> {
    UnixStream::connect(socket_path(id)?)
}

/// Connects to the helper `id` to look on beside its window: the size and
/// the output so far come first, as for a window, then the output as it is
/// printed and a [`Frame::Size`] whenever the window changes the grid.
/// [`Frame::Input`] is typed into the program; a resize or a kill sent this
/// way is ignored. The window keeps its own connection. Fails for a helper
/// started by a version that had no such socket.
pub fn watch(id: &str) -> std::io::Result<UnixStream> {
    UnixStream::connect(watch_socket_path(id)?)
}

/// Writes the workspace a session belongs to now into its record, so a
/// session started again after a crash or a reboot comes back in it.
pub fn set_workspace(dir: &Path, id: &str, workspace: &str) {
    let path = spec_path(dir, id);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut spec = Spec::parse(&text);
    if spec.workspace == workspace {
        return;
    }
    spec.workspace = workspace.to_owned();
    let _ = crate::platform::write_atomically(&path, spec.to_text().as_bytes());
}

/// Writes into a session's record that it was started from the phone
/// page, so the page is offered it by this run and by the next.
pub fn set_phone(dir: &Path, id: &str) {
    let path = spec_path(dir, id);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return;
    };
    let mut spec = Spec::parse(&text);
    if spec.phone {
        return;
    }
    spec.phone = true;
    let _ = crate::platform::write_atomically(&path, spec.to_text().as_bytes());
}

/// A session's files, gone: its helper is not coming back.
pub fn forget(dir: &Path, id: &str) {
    remove_all(dir, id);
}

/// A session found on disk: its id, what it runs, what the window left.
pub type Found = (String, Spec, Left);

/// Every session in `dir`, whatever project it was started in, since the
/// Agents workspaces are the app's and not one folder's: the helpers still
/// running, and the ones whose helper is gone (a reboot, a crash), oldest
/// first, to be started again. A lost session's files go as it is
/// returned, so it is started again once.
pub fn scan(dir: &Path) -> (Vec<Found>, Vec<Found>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return (Vec::new(), Vec::new());
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".spec").map(str::to_owned)
        })
        .collect();
    ids.sort();
    let (mut live, mut lost) = (Vec::new(), Vec::new());
    for id in ids {
        let Ok(text) = std::fs::read_to_string(spec_path(dir, &id)) else {
            continue;
        };
        let spec = Spec::parse(&text);
        let left = std::fs::read_to_string(left_path(dir, &id))
            .map(|text| Left::parse(&text))
            .unwrap_or_default();
        let alive = std::fs::read_to_string(pid_path(dir, &id))
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .is_some_and(|pid| pid > 0 && crate::platform::send_signal(pid, 0))
            && socket_path(&id).is_ok_and(|socket| socket.exists());
        if alive {
            live.push((id, spec, left));
        } else {
            remove_all(dir, &id);
            lost.push((id, spec, left));
        }
    }
    (live, lost)
}

/// The agent review session folders of the helpers in `dir` still
/// running, read only: nothing of a helper that is gone is touched, as
/// [`scan`] touches it, so this may run before the window claims them.
pub fn held_reviews(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".spec").map(str::to_owned)
        })
        .filter(|id| {
            std::fs::read_to_string(pid_path(dir, id))
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .is_some_and(|pid| pid > 0 && crate::platform::send_signal(pid, 0))
                && socket_path(id).is_ok_and(|socket| socket.exists())
        })
        .filter_map(|id| {
            let spec = Spec::parse(&std::fs::read_to_string(spec_path(dir, &id)).ok()?);
            (!spec.review.as_os_str().is_empty()).then_some(spec.review)
        })
        .collect()
}

/// Whether the helper `id` can be looked on with [`watch`]: one started by
/// a version that had no such socket cannot.
pub fn can_watch(id: &str) -> bool {
    watch_socket_path(id).is_ok_and(|socket| socket.exists())
}

/// Every helper in `dir` still running, oldest first. Unlike [`live`] it
/// removes nothing: the files of helpers that are gone are the window's
/// to clear.
pub fn running(dir: &Path) -> Vec<Found> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".spec").map(str::to_owned)
        })
        .collect();
    ids.sort();
    ids.into_iter()
        .filter(|id| {
            std::fs::read_to_string(pid_path(dir, id))
                .ok()
                .and_then(|text| text.trim().parse::<i32>().ok())
                .is_some_and(|pid| pid > 0 && crate::platform::send_signal(pid, 0))
                && socket_path(id).is_ok_and(|socket| socket.exists())
        })
        .filter_map(|id| {
            let spec = Spec::parse(&std::fs::read_to_string(spec_path(dir, &id)).ok()?);
            let left = std::fs::read_to_string(left_path(dir, &id))
                .map(|text| Left::parse(&text))
                .unwrap_or_default();
            Some((id, spec, left))
        })
        .collect()
}

/// Takes the sessions in `dir` for this process: `None` while another crc
/// holds them. A helper serves only the window that connected last, so a
/// second crc that took them too would steal the first one's terminals.
/// See [`crate::platform::lock`] for how long it lasts.
pub fn claim(dir: &Path) -> Option<std::fs::File> {
    std::fs::create_dir_all(dir).ok()?;
    crate::platform::lock(&dir.join("instance.lock"))
}

/// Every helper in `dir` still running, oldest first, with what it runs
/// and what the last window left about it. The files of helpers that are
/// gone (a reboot, a kill) are removed on the way.
pub fn live(dir: &Path) -> Vec<(String, Spec, Left)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.strip_suffix(".spec").map(str::to_owned)
        })
        .collect();
    ids.sort();
    let mut found = Vec::new();
    for id in ids {
        let alive = std::fs::read_to_string(pid_path(dir, &id))
            .ok()
            .and_then(|text| text.trim().parse::<i32>().ok())
            .is_some_and(|pid| pid > 0 && crate::platform::send_signal(pid, 0))
            && socket_path(&id).is_ok_and(|socket| socket.exists());
        if !alive {
            remove_all(dir, &id);
            continue;
        }
        let Ok(text) = std::fs::read_to_string(spec_path(dir, &id)) else {
            continue;
        };
        let left = std::fs::read_to_string(left_path(dir, &id))
            .map(|text| Left::parse(&text))
            .unwrap_or_default();
        found.push((id, Spec::parse(&text), left));
    }
    found
}

unsafe extern "C" {
    fn getuid() -> u32;
}

/// What the helper's threads share.
struct Hold {
    /// The window attached now, numbered so a reader thread knows whether
    /// the connection it lost was still the current one.
    client: Option<(u64, UnixStream)>,
    clients: u64,
    /// The last [`KEEP`] bytes the program printed.
    kept: VecDeque<u8>,
    /// Those looking on beside the window, numbered as the window is.
    watchers: Vec<(u64, UnixStream)>,
    cols: usize,
    rows: usize,
}

impl Hold {
    /// Sends `frame` to the attached window, if any, and to those looking
    /// on; a window that cannot take it is gone.
    fn tell(&mut self, frame: &Frame) {
        if let Some((_, client)) = &mut self.client
            && send(client, frame).is_err()
        {
            self.client = None;
        }
        self.tell_watchers(frame);
    }

    /// Sends `frame` to those looking on. One that cannot take it, or does
    /// not within [`WATCHER_PATIENCE`], is let go: what it has may end in
    /// the middle of a frame, so its connection is closed.
    fn tell_watchers(&mut self, frame: &Frame) {
        self.watchers.retain_mut(|(_, watcher)| {
            let took = send(watcher, frame).is_ok();
            if !took {
                let _ = watcher.shutdown(std::net::Shutdown::Both);
            }
            took
        });
    }

    fn keep(&mut self, bytes: &[u8]) {
        if bytes.len() >= KEEP {
            self.kept.clear();
            self.kept.extend(&bytes[bytes.len() - KEEP..]);
            return;
        }
        let over = (self.kept.len() + bytes.len()).saturating_sub(KEEP);
        if over > 0 {
            self.kept.drain(..over);
        }
        self.kept.extend(bytes);
    }
}

/// The helper's reader: the program's output, kept and passed to the
/// window attached, until the program's side of the terminal closes. Then
/// `drained` is set, for the wait thread: the window must not hear of the
/// end before it has the end of the output.
fn relay_output(reader: &mut impl Read, hold: &Mutex<Hold>, drained: &AtomicBool) {
    let mut buffer = vec![0u8; 64 * 1024];
    while let Some(n) = super::pty::read_output(reader, &mut buffer) {
        let mut hold = hold.lock().unwrap_or_else(|e| e.into_inner());
        hold.keep(&buffer[..n]);
        hold.tell(&Frame::Output(buffer[..n].to_vec()));
    }
    drained.store(true, Ordering::Release);
}

/// The helper: runs the spec's program in `dir` as `id` until it ends or a
/// window ends it. Never returns.
pub fn run(dir: &Path, id: &str) -> ! {
    let Ok(text) = std::fs::read_to_string(spec_path(dir, id)) else {
        remove_all(dir, id);
        std::process::exit(2);
    };
    let spec = Spec::parse(&text);
    let (master, slave) = match super::pty::open_pair(spec.cols, spec.rows) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("crc --hold: {e}");
            remove_all(dir, id);
            std::process::exit(2);
        }
    };
    let args: Vec<&str> = spec.args.iter().map(String::as_str).collect();
    let env: Vec<(&str, &str)> = spec
        .env
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let unset: Vec<&str> = spec.unset.iter().map(String::as_str).collect();
    let child = match super::pty::start_on(slave, &spec.program, &args, &spec.cwd, &env, &unset) {
        Ok(child) => child,
        Err(e) => {
            eprintln!("crc --hold: {}: {e}", spec.program.display());
            remove_all(dir, id);
            std::process::exit(2);
        }
    };
    let pid = child.id() as i32;
    let socket = match socket_path(id) {
        Ok(socket) => socket,
        Err(e) => {
            eprintln!("crc --hold: {e}");
            crate::platform::send_signal(-pid, SIGHUP);
            remove_all(dir, id);
            std::process::exit(2);
        }
    };
    let _ = std::fs::remove_file(&socket);
    let listener = match UnixListener::bind(&socket) {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("crc --hold: {}: {e}", socket.display());
            crate::platform::send_signal(-pid, SIGHUP);
            remove_all(dir, id);
            std::process::exit(2);
        }
    };
    let _ = std::fs::write(pid_path(dir, id), std::process::id().to_string());

    let master = std::fs::File::from(master);
    let hold = Arc::new(Mutex::new(Hold {
        client: None,
        clients: 0,
        watchers: Vec::new(),
        kept: VecDeque::new(),
        cols: spec.cols,
        rows: spec.rows,
    }));
    let ended = Arc::new(AtomicBool::new(false));
    let drained = Arc::new(AtomicBool::new(false));
    let (dir, id) = (dir.to_path_buf(), id.to_owned());

    // Reaped on a thread of its own; the program's end is the helper's,
    // once the reader has passed on the last of what it printed.
    {
        let (hold, dir, id, ended) = (hold.clone(), dir.clone(), id.clone(), ended.clone());
        let drained = drained.clone();
        std::thread::spawn(move || {
            let mut child = child;
            let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
            ended.store(true, Ordering::Release);
            wait_until(&drained, DRAIN_GRACE);
            hold.lock()
                .unwrap_or_else(|e| e.into_inner())
                .tell(&Frame::Exited(code));
            remove_all(&dir, &id);
            std::process::exit(0);
        });
    }
    // The program's output: kept, and passed to the window attached.
    {
        let (hold, dir, id, ended) = (hold.clone(), dir.clone(), id.clone(), ended.clone());
        let drained = drained.clone();
        let mut reader = master.try_clone().unwrap_or_else(|_| std::process::exit(2));
        std::thread::spawn(move || {
            relay_output(&mut reader, &hold, &drained);
            // The terminal closed: the program is ending, or ended and left
            // nothing holding it. A moment for the wait thread to say so
            // with the real code; then this is the end either way.
            let deadline = Instant::now() + Duration::from_secs(2);
            while !ended.load(Ordering::Acquire) && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if !ended.load(Ordering::Acquire) {
                crate::platform::send_signal(-pid, SIGHUP);
                hold.lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .tell(&Frame::Exited(-1));
                remove_all(&dir, &id);
                std::process::exit(0);
            }
            // The wait thread is exiting the process.
            std::thread::sleep(Duration::from_secs(5));
            std::process::exit(0);
        });
    }
    // Input goes to the program from a thread of its own, so a program
    // that stops reading blocks that thread, never the socket.
    let (input, typed) = std::sync::mpsc::channel::<Vec<u8>>();
    {
        let mut writer = master.try_clone().unwrap_or_else(|_| std::process::exit(2));
        std::thread::spawn(move || {
            for bytes in typed {
                if writer.write_all(&bytes).is_err() {
                    return;
                }
            }
        });
    }

    let served = Served {
        hold,
        input,
        ended,
        dir,
        id,
        pid,
        master,
    };
    // Those looking on come by a socket of their own. A helper without one
    // is an older one, which would take a second connection for its window.
    if let Ok(path) = watch_socket_path(&served.id) {
        let _ = std::fs::remove_file(&path);
        if let (Ok(listener), Some(served)) = (UnixListener::bind(&path), served.again()) {
            std::thread::spawn(move || serve(&listener, true, &served));
        }
    }
    serve(&listener, false, &served);
    std::process::exit(0);
}

/// What a connection to the helper is served with.
struct Served {
    hold: Arc<Mutex<Hold>>,
    input: std::sync::mpsc::Sender<Vec<u8>>,
    ended: Arc<AtomicBool>,
    dir: PathBuf,
    id: String,
    pid: i32,
    master: std::fs::File,
}

impl Served {
    /// The same again, for another thread.
    fn again(&self) -> Option<Served> {
        Some(Served {
            hold: self.hold.clone(),
            input: self.input.clone(),
            ended: self.ended.clone(),
            dir: self.dir.clone(),
            id: self.id.clone(),
            pid: self.pid,
            master: self.master.try_clone().ok()?,
        })
    }
}

/// Takes connections for as long as the helper runs. Windows come and go,
/// and the newest is the one that counts. With `watcher`, each connection
/// looks on beside the window instead: it gets the same output and may
/// type, but the terminal's size and the program's end are the window's.
fn serve(listener: &UnixListener, watcher: bool, served: &Served) {
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            continue;
        };
        let Some(served) = served.again() else {
            continue;
        };
        let number = {
            let mut hold = served.hold.lock().unwrap_or_else(|e| e.into_inner());
            let Ok(mut sender) = stream.try_clone() else {
                continue;
            };
            if watcher {
                // Output is sent with the helper's state locked: one that
                // stopped reading must not stop the window's.
                let _ = sender.set_write_timeout(Some(WATCHER_PATIENCE));
            }
            let replay: Vec<u8> = hold.kept.iter().copied().collect();
            let hello = send(&mut sender, &Frame::Size(hold.cols, hold.rows))
                .and_then(|()| send(&mut sender, &Frame::Output(replay)));
            if hello.is_err() {
                continue;
            }
            hold.clients += 1;
            let number = hold.clients;
            if watcher {
                hold.watchers.push((number, sender));
            } else {
                hold.client = Some((number, sender));
            }
            number
        };
        std::thread::spawn(move || {
            loop {
                match receive(&mut stream) {
                    Ok(Frame::Input(bytes)) => {
                        let _ = served.input.send(bytes);
                    }
                    Ok(Frame::Resize(cols, rows)) if !watcher => {
                        super::pty::resize_master(&served.master, cols, rows);
                        let mut hold = served.hold.lock().unwrap_or_else(|e| e.into_inner());
                        hold.cols = cols;
                        hold.rows = rows;
                        hold.tell_watchers(&Frame::Size(cols, rows));
                    }
                    Ok(Frame::Kill) if !watcher => {
                        end(served.pid, &served.ended, &served.dir, &served.id);
                    }
                    // Nothing else is for the helper; a window gone, by
                    // quitting or by a crash, leaves the program running.
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let mut hold = served.hold.lock().unwrap_or_else(|e| e.into_inner());
            if watcher {
                hold.watchers.retain(|(n, _)| *n != number);
            } else if hold.client.as_ref().is_some_and(|(n, _)| *n == number) {
                hold.client = None;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_survives_its_file() {
        let spec = Spec {
            program: "/bin/sh".into(),
            args: vec!["-l".into(), "-c".into(), "echo 'a=b'\nexit".into()],
            cwd: "/tmp/with space".into(),
            env: vec![
                ("PS1".into(), "$ ".into()),
                ("NOTE".into(), "x=y\\z".into()),
            ],
            unset: vec!["CLAUDECODE".into()],
            cols: 120,
            rows: 40,
            title: "✻ Claude".into(),
            claude: true,
            review: "/tmp/sessions/abc".into(),
            project: "/tmp/proj".into(),
            workspace: "folder:notes".into(),
            phone: true,
        };
        assert_eq!(Spec::parse(&spec.to_text()), spec);
        // One not started from the phone says nothing of it, as a record
        // written before the page could start one.
        let plain = Spec {
            phone: false,
            ..spec.clone()
        };
        assert!(!plain.to_text().contains("phone"));
        assert_eq!(Spec::parse(&plain.to_text()), plain);
        let left = Left {
            events_read: 1234,
            active: true,
            agent: true,
            workspace: "folder:notes".into(),
            order: Some(3),
        };
        assert_eq!(Left::parse(&left.to_text()), left);
    }

    #[test]
    fn tabs_come_back_in_the_order_they_were_left_in() {
        let found = |id: &str, order: Option<usize>| -> Found {
            let left = Left {
                order,
                ..Left::default()
            };
            // Through its file, as the next window reads it.
            (id.to_owned(), Spec::default(), Left::parse(&left.to_text()))
        };
        let ids =
            |found: &[Found]| -> Vec<String> { found.iter().map(|(id, ..)| id.clone()).collect() };
        // Started a, b, c, d; the third dragged before the first.
        let mut moved = [
            found("a", Some(1)),
            found("b", Some(2)),
            found("c", Some(0)),
            found("d", Some(3)),
        ];
        in_tab_order(&mut moved);
        assert_eq!(ids(&moved), ["c", "a", "b", "d"]);
        // A record from before the order was written has none, and says
        // so by leaving the line out: the order they were started in.
        let old = "events_read=7\nactive=1\nagent=0\nworkspace=folder:notes\n";
        let left = Left::parse(old);
        assert_eq!(left.order, None);
        assert_eq!((left.events_read, left.active), (7, true));
        assert_eq!(left.to_text(), old, "and is written back as it was");
        let mut old = [found("a", None), found("b", None), found("c", None)];
        in_tab_order(&mut old);
        assert_eq!(ids(&old), ["a", "b", "c"]);
        // One never let go of (a crash) comes after those that were.
        let mut mixed = [
            found("a", None),
            found("b", Some(1)),
            found("c", Some(0)),
            found("d", None),
        ];
        in_tab_order(&mut mixed);
        assert_eq!(ids(&mixed), ["c", "b", "a", "d"]);
        // A place that is not a number is no place.
        assert_eq!(Left::parse("order=first\n").order, None);
    }

    #[test]
    fn frames_come_back_as_sent() {
        let frames = [
            Frame::Size(80, 24),
            Frame::Output(b"hello\x1b[31m".to_vec()),
            Frame::Exited(-1),
            Frame::Input(Vec::new()),
            Frame::Resize(200, 50),
            Frame::Kill,
        ];
        let mut bytes = Vec::new();
        for frame in &frames {
            send(&mut bytes, frame).unwrap();
        }
        let mut from = bytes.as_slice();
        for frame in &frames {
            assert_eq!(&receive(&mut from).unwrap(), frame);
        }
        assert!(receive(&mut from).is_err(), "EOF is an error");
    }

    #[test]
    fn lost_sessions_of_every_project_come_back_once() {
        let dir = std::env::temp_dir().join(format!("crc-hold-lost-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (id, project, workspace) in [("2", "/b", "ws:2"), ("1", "/a", "ws:1")] {
            let spec = Spec {
                program: "/bin/sh".into(),
                project: project.into(),
                workspace: workspace.into(),
                ..Spec::default()
            };
            std::fs::write(spec_path(&dir, id), spec.to_text()).unwrap();
            std::fs::write(pid_path(&dir, id), "0").unwrap();
        }
        let (live, lost) = scan(&dir);
        assert!(live.is_empty());
        let got: Vec<(&str, &str, &str)> = lost
            .iter()
            .map(|(id, spec, _)| {
                (
                    id.as_str(),
                    spec.project.to_str().unwrap(),
                    spec.workspace.as_str(),
                )
            })
            .collect();
        assert_eq!(got, [("1", "/a", "ws:1"), ("2", "/b", "ws:2")]);
        for id in ["1", "2"] {
            assert!(!spec_path(&dir, id).exists());
            assert!(!pid_path(&dir, id).exists());
        }
        let (live, lost) = scan(&dir);
        assert!(live.is_empty() && lost.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_process_claims_the_sessions_at_a_time() {
        let dir = std::env::temp_dir().join(format!("crc-hold-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let first = claim(&dir).expect("a free folder is claimed");
        assert!(claim(&dir).is_none(), "held by the first");
        drop(first);
        // A child that another test forked holds a copy of the lock until
        // it execs, so the folder can stay claimed for a moment longer.
        let mut free = false;
        for _ in 0..200 {
            if claim(&dir).is_some() {
                free = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(free, "free again once the first lets go");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_launch_does_not_wait_for_the_helper_to_listen() {
        let dir = std::env::temp_dir().join(format!("crc-hold-launch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let spec = Spec {
            program: "/bin/sh".into(),
            ..Spec::default()
        };
        // A helper that never listens: `true` takes the arguments and ends.
        let started = Instant::now();
        let launched = launch(&dir, &spec, Path::new("/usr/bin/true")).unwrap();
        let took = started.elapsed();
        assert!(took < Duration::from_millis(500), "launch took {took:?}");
        assert!(spec_path(&dir, &launched.id).exists());
        // Waited for, it never answers: an error in bounded time, and its
        // files go.
        let started = Instant::now();
        let waited = wait_within(&dir, &launched, Duration::from_millis(150));
        let error = waited.expect_err("nothing listens");
        assert!(error.to_string().contains("did not answer"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(!spec_path(&dir, &launched.id).exists());
        // A helper that could not start the program takes its spec with
        // it: said at once, not after the timeout.
        let launched = launch(&dir, &spec, Path::new("/usr/bin/true")).unwrap();
        std::fs::remove_file(spec_path(&dir, &launched.id)).unwrap();
        let error = wait_for(&dir, &launched).expect_err("no helper");
        assert!(
            error.to_string().contains("could not start /bin/sh"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn kept_output_is_the_tail() {
        let mut hold = Hold {
            client: None,
            clients: 0,
            watchers: Vec::new(),
            kept: VecDeque::new(),
            cols: 1,
            rows: 1,
        };
        hold.keep(&vec![1u8; KEEP - 10]);
        hold.keep(&[2u8; 20]);
        assert_eq!(hold.kept.len(), KEEP);
        assert_eq!(hold.kept.front(), Some(&1));
        assert_eq!(hold.kept.back(), Some(&2));
        hold.keep(&vec![3u8; KEEP + 5]);
        assert_eq!(hold.kept.len(), KEEP);
        assert!(hold.kept.iter().all(|b| *b == 3));
    }

    /// A terminal whose read is interrupted once before `data` and the end.
    struct Interrupted<'a> {
        data: &'a [u8],
        interrupted: bool,
    }

    impl Read for Interrupted<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(std::io::ErrorKind::Interrupted.into());
            }
            let n = self.data.len().min(buffer.len());
            buffer[..n].copy_from_slice(&self.data[..n]);
            self.data = &self.data[n..];
            Ok(n)
        }
    }

    #[test]
    fn the_reader_keeps_everything_to_the_end_and_says_when_it_has() {
        let hold = Mutex::new(Hold {
            client: None,
            clients: 0,
            watchers: Vec::new(),
            kept: VecDeque::new(),
            cols: 80,
            rows: 24,
        });
        let drained = AtomicBool::new(false);
        let mut reader = Interrupted {
            data: b"last words",
            interrupted: false,
        };
        relay_output(&mut reader, &hold, &drained);
        let kept: Vec<u8> = hold.lock().unwrap().kept.iter().copied().collect();
        assert_eq!(kept, b"last words", "an interrupted read is not the end");
        assert!(drained.load(Ordering::Acquire));
    }

    #[test]
    fn the_wait_thread_gives_the_reader_a_moment_and_no_more() {
        let drained = Arc::new(AtomicBool::new(false));
        let setter = drained.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            setter.store(true, Ordering::Release);
        });
        let started = Instant::now();
        assert!(wait_until(&drained, DRAIN_GRACE), "set within the grace");
        assert!(
            started.elapsed() < DRAIN_GRACE,
            "returns as soon as it is set"
        );
        // Never set, as when a background job holds the terminal: bounded.
        let never = AtomicBool::new(false);
        let started = Instant::now();
        assert!(!wait_until(&never, Duration::from_millis(60)));
        assert!(started.elapsed() >= Duration::from_millis(60));
    }
}
