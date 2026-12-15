//! The held sessions, reached from a browser on another device.
//!
//! A small server on 127.0.0.1: one page over plain HTTP, and a WebSocket
//! that lists the sessions, shows the screen of one and types into it. It
//! is off unless asked for, and it never listens on another address: what
//! reaches it from outside does so through a tunnel that ends on this
//! machine.
//!
//! Who may use it. The page holds no secret and is served to anyone who
//! can reach the port and asks for it by a name this server answers to
//! (so a page elsewhere cannot aim a browser here by another name). Under
//! its own two names, 127.0.0.1 and localhost on its port, nothing more
//! is asked. Under a public name, one of [`Config::hosts`], every request
//! must also carry [`Config::proxy_secret`] in the header
//! `X-Crc-Proxy-Secret`, for the page as for the WebSocket: the proxy
//! that serves the public name adds it once it knows who is asking, so
//! whatever else reaches the port and only says that name is refused.
//! That secret is between the proxy and this server. It is never sent to
//! the page, and the page never sends it.
//!
//! What comes through the tunnel crc keeps has a listener of its own,
//! also on 127.0.0.1; see [`Server::listen_for_tunnel`]. A request can
//! say any name, so a local one says nothing of where it was made: on the
//! far side of the tunnel, every process that reaches the forwarded port
//! can say 127.0.0.1. There the local names are refused, and only a
//! public one with the proxy's secret is served.
//!
//! The WebSocket is refused as well unless it comes from a page of the
//! very host the request names, so a page under one name cannot open a
//! socket presented as another. Then the first message must be the
//! token, within a few seconds; until it is, nothing is said and nothing
//! is done. The token travels in that message and never in an address.
//!
//! What it can do is what [`crate::term::hold::watch`] allows: see the
//! output and type. It cannot resize a session or end one. Only sessions
//! running an agent, and those a client started itself, are offered unless
//! [`Config::shells`] says otherwise; see [`offered`].
//!
//! One thing more: it can ask for a new session, an agent or a plain
//! terminal, in a workspace the person already has, named by its id and by
//! nothing else. The folder and the command are the window's own, never
//! the client's, and the starts are counted; see [`Request`].
//!
//! Threads: one accepts on each listener, one reads each connection, and
//! a session being looked at has two more, in [`look`]. Nothing here touches the window:
//! what only the window can do is left for it as a [`Request`].

mod chat;
mod flows;
mod look;
pub mod tunnel;

use crate::ide::ws;
use crate::json::{self, Value};
use crate::term::hold;
use std::io::{BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

/// The page, whole: its script and its styles are inside it.
const PAGE: &str = include_str!("page.html");

/// Connections served at once, the ones still asking included.
const MAX_CLIENTS: usize = 8;
/// Largest message taken from a client: a pasted prompt fits, a flood does
/// not.
const MAX_MESSAGE: usize = 64 * 1024;
/// How long a connection has to ask, and then to give the token.
const PATIENCE: Duration = Duration::from_secs(10);
/// How long a client may say nothing before it is taken for gone. The page
/// says something more often than this.
const QUIET: Duration = Duration::from_secs(90);
/// How long a client may take to accept what it is sent.
const WRITE_PATIENCE: Duration = Duration::from_secs(5);
/// Sessions started for clients within [`START_WINDOW`], all of them
/// together: more than a person asks for, fewer than a flood.
const MAX_STARTS: usize = 3;
/// The time [`MAX_STARTS`] is counted over.
const START_WINDOW: Duration = Duration::from_secs(60);
/// Sessions offered to clients at once, past which no client starts
/// another: each one is a program that runs on, and an agent spends.
const MAX_SESSIONS: usize = 20;
/// How long the window has to answer a [`Request`].
const ANSWER_PATIENCE: Duration = Duration::from_secs(5);

/// What a client asked for that only the window can do. The connection's
/// thread leaves it with the server and wakes the window, which takes it
/// with [`Server::take_requests`] and answers on `reply`.
pub enum Request {
    /// A new session of this kind in the workspace with this id, which the
    /// workspaces file had a moment ago. The answer is the id the session
    /// is held under, or why there is none, in words for the client.
    New {
        workspace: String,
        kind: Kind,
        reply: mpsc::Sender<Result<String, String>>,
    },
}

/// What a session a client asks for runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Claude Code, as New Claude Session starts it.
    Agent,
    /// The login shell, as a new terminal has it.
    Shell,
}

impl Kind {
    /// The kind a client names with `"kind"`; none at all is an agent,
    /// which is all a page from before there were two could ask for.
    fn named(name: Option<&Value>) -> Option<Kind> {
        match name {
            None => Some(Kind::Agent),
            Some(name) => match name.as_str()? {
                "agent" => Some(Kind::Agent),
                "shell" => Some(Kind::Shell),
                _ => None,
            },
        }
    }
}

/// How the server says a [`Request`] waits: called on a connection's
/// thread, it has the window look on its own.
pub type Wake = Box<dyn Fn() + Send + Sync>;

/// What the server is started with.
#[derive(Clone, Debug)]
pub struct Config {
    /// The port on 127.0.0.1; 0 for one the system picks.
    pub port: u16,
    /// What a client must present before anything else.
    pub token: String,
    /// Names this server answers to besides 127.0.0.1 and localhost on its
    /// own port: the host a tunnel serves it under, as a browser writes it
    /// (`phone.example.org`, or with `:port` when it is not the usual one).
    pub hosts: Vec<String>,
    /// What a request under one of `hosts` must carry in the header
    /// `X-Crc-Proxy-Secret`: the proxy that serves the public name adds
    /// it, and nothing else knows it. `None` only when `hosts` is empty.
    pub proxy_secret: Option<String>,
    /// Where the session helpers keep their files.
    pub held: PathBuf,
    /// Offer plain terminals too, not only sessions an agent runs in.
    pub shells: bool,
    /// Read-only run previews, only when explicitly enabled.
    pub flows: Option<PathBuf>,
    /// Where the agent keeps its own files (`~/.claude`): which session
    /// each of its processes is in, and the transcripts. Without it a
    /// session is shown as its screen only.
    pub agent_home: Option<PathBuf>,
    /// The file the workspaces are kept in, one to a line: its name, its
    /// folder and its id, with tabs between. A session says which
    /// workspace it is in by id; this is where the name comes from.
    pub workspaces: Option<PathBuf>,
}

/// The file in crc's folder that keeps the pairing token.
const TOKEN_FILE: &str = "phone-token";
/// The file in crc's folder that keeps the secret a proxy presents.
const PROXY_SECRET_FILE: &str = "phone-proxy-secret";
/// The header a proxy presents it in, as [`ws::read_request`] names it.
const PROXY_SECRET_HEADER: &str = "x-crc-proxy-secret";

unsafe extern "C" {
    fn getuid() -> u32;
}

/// The pairing token kept in `dir`, made the first time it is asked for.
/// The file is this user's alone; one that is not, or that holds anything
/// but a token, is replaced and never used.
pub fn token(dir: &Path) -> std::io::Result<String> {
    kept_or_made(dir, TOKEN_FILE)
}

/// The secret kept in `dir` that a proxy serving a public name presents
/// with every request, made the first time it is asked for. Kept as the
/// token is, in a file of its own.
pub fn proxy_secret(dir: &Path) -> std::io::Result<String> {
    kept_or_made(dir, PROXY_SECRET_FILE)
}

/// The token in the file `name` in `dir`, or a new one written there when
/// the file is missing or is not one to trust.
fn kept_or_made(dir: &Path, name: &str) -> std::io::Result<String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = dir.join(name);
    if let Some(kept) = kept_token(&path) {
        return Ok(kept);
    }
    let made = ws::new_token()?;
    std::fs::create_dir_all(dir)?;
    // Written whole under another name first, so a half-written file is
    // never read. A name left behind by a run that died is in the way.
    let writing = dir.join(format!("{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&writing);
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&writing)
        .and_then(|mut file| {
            file.write_all(made.as_bytes())?;
            file.write_all(b"\n")?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&writing, &path));
    if let Err(e) = written {
        let _ = std::fs::remove_file(&writing);
        return Err(e);
    }
    Ok(made)
}

/// Whether `meta` is of a file this user alone can use: a regular file,
/// owned by this user, closed to everyone else.
fn ours(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.is_file() && meta.uid() == unsafe { getuid() } && meta.mode() & 0o077 == 0
}

/// The token in the file at `path`, when the file is one to trust: a
/// regular file, not a link to one, owned by this user, closed to everyone
/// else, holding 32 lowercase hex digits.
fn kept_token(path: &Path) -> Option<String> {
    if !std::fs::symlink_metadata(path).ok()?.is_file() {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    // Asked of the open file, so it is the one read below.
    let meta = file.metadata().ok()?;
    if !ours(&meta) {
        return None;
    }
    let mut text = String::new();
    // A token and a newline; anything longer is not one.
    file.take(64).read_to_string(&mut text).ok()?;
    let kept = text.trim();
    let hex = kept.len() == 32
        && kept
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    hex.then(|| kept.to_owned())
}

/// The address that pairs a browser: the page, with the token after the
/// `#`, which a browser keeps to itself and never sends. With `host`, the
/// public name a proxy serves the page under, it is that name over HTTPS,
/// for a browser anywhere. Without one it is this computer's own address
/// and `port`, for a browser on this computer's side of a tunnel.
pub fn link(host: Option<&str>, port: u16, token: &str) -> String {
    match host {
        Some(host) => format!("https://{host}/#{token}"),
        None => format!("http://127.0.0.1:{port}/#{token}"),
    }
}

/// Which listener a connection came to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Door {
    /// The one on [`Config::port`], for this computer and for whatever
    /// the person has forward to it.
    Main,
    /// The one the tunnel crc keeps forwards to.
    Tunnel,
}

struct Shared {
    config: Config,
    port: u16,
    /// The port of [`Door::Tunnel`], once it is open.
    tunnel_port: OnceLock<u16>,
    clients: AtomicUsize,
    stop: AtomicBool,
    /// What clients asked of the window, until it takes them.
    requests: Mutex<Vec<Request>>,
    /// The window's wake, once there is a window to hear it.
    wake: Mutex<Option<Wake>>,
    /// When each session of the last [`START_WINDOW`] was asked for.
    starts: Mutex<Vec<Instant>>,
}

pub struct Server {
    shared: Arc<Shared>,
}

impl Server {
    /// Starts listening on 127.0.0.1.
    pub fn start(config: Config) -> std::io::Result<Server> {
        if config.token.len() < 32 {
            return Err(std::io::Error::other("the token is too short"));
        }
        // A public name is never served without the secret its proxy adds.
        let secret = config.proxy_secret.as_deref().map_or(0, str::len);
        if !config.hosts.is_empty() && secret < 32 {
            return Err(std::io::Error::other(
                "a public host needs a proxy secret of 32 characters or more",
            ));
        }
        let listener = TcpListener::bind(("127.0.0.1", config.port))?;
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            config,
            port,
            tunnel_port: OnceLock::new(),
            clients: AtomicUsize::new(0),
            stop: AtomicBool::new(false),
            requests: Mutex::new(Vec::new()),
            wake: Mutex::new(None),
            starts: Mutex::new(Vec::new()),
        });
        accept(listener, Door::Main, shared.clone());
        Ok(Server { shared })
    }

    pub fn port(&self) -> u16 {
        self.shared.port
    }

    /// Opens the listener the tunnel forwards to, on a port of 127.0.0.1
    /// the system picks, and says which. It answers to [`Config::hosts`]
    /// alone and always asks for the proxy's secret. Clients, the token
    /// and requests are counted and kept with those of the main one.
    /// Opened once: asked again, it is the same port.
    pub fn listen_for_tunnel(&self) -> std::io::Result<u16> {
        if let Some(port) = self.shared.tunnel_port.get() {
            return Ok(*port);
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        if self.shared.tunnel_port.set(port).is_ok() {
            accept(listener, Door::Tunnel, self.shared.clone());
        }
        Ok(*self.shared.tunnel_port.get().unwrap_or(&port))
    }

    /// The [`link`] to this server, with the token it was started with:
    /// under its public name when it has one, the first of
    /// [`Config::hosts`].
    pub fn link(&self) -> String {
        let config = &self.shared.config;
        let host = config.hosts.first().map(String::as_str);
        link(host, self.shared.port, &config.token)
    }

    /// Has `wake` called, on a connection's thread, each time a
    /// [`Request`] waits. Until one is given every request is refused.
    pub fn on_request(&self, wake: Wake) {
        *self.shared.wake.lock().unwrap_or_else(|e| e.into_inner()) = Some(wake);
    }

    /// The requests that wait, oldest first, which are the caller's to
    /// answer from here on.
    pub fn take_requests(&self) -> Vec<Request> {
        std::mem::take(
            &mut *self
                .shared
                .requests
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
        )
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        // A connection of our own wakes each accept loop to see the flag.
        // Clients already connected see it at their next message.
        self.shared.stop.store(true, Ordering::Relaxed);
        let ports = [Some(&self.shared.port), self.shared.tunnel_port.get()];
        for port in ports.into_iter().flatten() {
            let _ = TcpStream::connect(("127.0.0.1", *port));
        }
    }
}

/// Serves what comes to `listener`, which is `door`, on a thread of its
/// own until the server is dropped.
fn accept(listener: TcpListener, door: Door, accepting: Arc<Shared>) {
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            if accepting.stop.load(Ordering::Relaxed) {
                break;
            }
            let Ok(stream) = stream else {
                continue;
            };
            if accepting.clients.fetch_add(1, Ordering::Relaxed) >= MAX_CLIENTS {
                accepting.clients.fetch_sub(1, Ordering::Relaxed);
                let _ = stream.shutdown(Shutdown::Both);
                continue;
            }
            let shared = accepting.clone();
            std::thread::spawn(move || {
                serve(stream, door, &shared);
                shared.clients.fetch_sub(1, Ordering::Relaxed);
            });
        }
    });
}

/// Which of this server's names a host is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Name {
    /// 127.0.0.1 or localhost, on its own port.
    Local,
    /// One of [`Config::hosts`].
    Public,
}

/// What `host`, as a `Host` header or the host of an `Origin`, is at
/// `door`; `None` when it is not a name the server answers to there. The
/// local names are names of the main one alone.
fn name_of(shared: &Shared, door: Door, host: &str) -> Option<Name> {
    let port = shared.port;
    let local = host == format!("127.0.0.1:{port}") || host == format!("localhost:{port}");
    if door == Door::Main && local {
        return Some(Name::Local);
    }
    shared
        .config
        .hosts
        .iter()
        .any(|own| own.eq_ignore_ascii_case(host))
        .then_some(Name::Public)
}

/// Whether `request` carries the secret a proxy adds: the header once or
/// more, and every one of them the secret.
fn from_the_proxy(shared: &Shared, request: &ws::Request) -> bool {
    let Some(secret) = shared.config.proxy_secret.as_deref() else {
        return false;
    };
    let mut presented = request
        .headers
        .iter()
        .filter(|(name, _)| name == PROXY_SECRET_HEADER)
        .map(|(_, value)| ws::same(value.as_bytes(), secret.as_bytes()))
        .peekable();
    presented.peek().is_some() && presented.all(|same| same)
}

/// The host of an `Origin`: what follows the scheme.
fn origin_host(origin: &str) -> Option<&str> {
    origin
        .strip_prefix("https://")
        .or_else(|| origin.strip_prefix("http://"))
}

fn refuse(stream: &mut TcpStream, status: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    let _ = stream.shutdown(Shutdown::Both);
}

/// One connection, which came to `door`: the page, or a WebSocket read
/// until it closes.
fn serve(stream: TcpStream, door: Door, shared: &Arc<Shared>) {
    let _ = stream.set_read_timeout(Some(PATIENCE));
    let _ = stream.set_write_timeout(Some(WRITE_PATIENCE));
    let Ok(mut out) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let Ok(request) = ws::read_request(&mut reader) else {
        return;
    };
    let host = request.header("host").unwrap_or("");
    // Under a public name the proxy's secret is asked for, whatever is
    // asked. Under a local one the header is not looked at.
    let allowed = match name_of(shared, door, host) {
        Some(Name::Local) => true,
        Some(Name::Public) => from_the_proxy(shared, &request),
        None => false,
    };
    if !allowed {
        return refuse(&mut out, "403 Forbidden");
    }
    if request.method != "GET" {
        return refuse(&mut out, "405 Method Not Allowed");
    }
    let path = request.target.split('?').next().unwrap_or("");
    match path {
        "/" => {
            // Nothing of another origin may be loaded or reached from the
            // page, and nothing may frame it.
            let _ = write!(
                out,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
            let _ = out.shutdown(Shutdown::Both);
        }
        "/ws" => {
            // A page of this server, and of the very name the request
            // was made under: not one name's page presented as another.
            let own_page = request
                .header("origin")
                .and_then(origin_host)
                .is_some_and(|from| {
                    name_of(shared, door, from).is_some() && from.eq_ignore_ascii_case(host)
                });
            if !own_page {
                return refuse(&mut out, "403 Forbidden");
            }
            let reply = match ws::upgrade_reply(&request) {
                Ok(reply) => reply,
                Err(status) => return refuse(&mut out, status),
            };
            if out.write_all(reply.as_bytes()).is_err() {
                return;
            }
            converse(&mut reader, out, shared);
        }
        _ => refuse(&mut out, "404 Not Found"),
    }
}

/// Where what is said to a client goes: one frame at a time, whole.
pub(crate) type Out = Arc<Mutex<TcpStream>>;

/// Says `value` to the client. `false` once it cannot be reached.
pub(crate) fn say(out: &Out, value: &Value) -> bool {
    let mut stream = out.lock().unwrap_or_else(|e| e.into_inner());
    let sent = ws::write_frame(&mut *stream, ws::OP_TEXT, json::compact(value).as_bytes());
    if sent.is_err() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    sent.is_ok()
}

/// The next whole text message, or `None` when the connection is over: a
/// close, an error, a message too large, or anything that is not text.
fn next_message(reader: &mut BufReader<TcpStream>, out: &Out) -> Option<String> {
    let mut message: Vec<u8> = Vec::new();
    let mut in_text = false;
    loop {
        let frame = ws::read_frame_within(reader, MAX_MESSAGE).ok()?;
        match frame.opcode {
            ws::OP_TEXT | ws::OP_CONTINUATION => {
                if (frame.opcode == ws::OP_TEXT) == in_text {
                    return None;
                }
                in_text = true;
                if message.len() + frame.payload.len() > MAX_MESSAGE {
                    return None;
                }
                message.extend_from_slice(&frame.payload);
                if frame.fin {
                    return String::from_utf8(message).ok();
                }
            }
            ws::OP_PING => {
                let mut stream = out.lock().unwrap_or_else(|e| e.into_inner());
                ws::write_frame(&mut *stream, ws::OP_PONG, &frame.payload).ok()?;
            }
            ws::OP_PONG => {}
            _ => return None,
        }
    }
}

/// How far below a session's program an agent is looked for: the shell,
/// what it started, and a wrapper or two.
const AGENT_DEPTH: usize = 4;

/// Whether `args`, a process's command line, is an agent's: the program is
/// named `claude`, or it is what an interpreter was given to run.
fn is_agent(args: &[String]) -> bool {
    args.iter().take(2).any(|arg| {
        std::path::Path::new(arg)
            .file_name()
            .is_some_and(|name| name == "claude")
    })
}

/// An agent may have been started as the session's program, or typed
/// into a terminal since, which is the usual way. What the helper holds
/// and everything under it is asked of the system, so this is true only
/// while the agent runs.
///
/// The agent's process in the session `id`, while one runs there.
fn agent_pid(held: &std::path::Path, id: &str) -> Option<i32> {
    let mut level = vec![hold::program_pid(held, id)?];
    for _ in 0..AGENT_DEPTH {
        let agent = level
            .iter()
            .find(|pid| crate::platform::process_args(**pid).is_some_and(|args| is_agent(&args)));
        if let Some(pid) = agent {
            return Some(*pid);
        }
        level = level
            .iter()
            .flat_map(|pid| crate::platform::child_pids(*pid))
            .collect();
        if level.is_empty() {
            break;
        }
    }
    None
}

/// A workspace as the workspaces file keeps it; its folder is not read.
struct Kept {
    name: String,
    /// What sessions and clients name it by.
    key: String,
    /// On another machine, reached over ssh.
    remote: bool,
}

/// The workspaces in the file [`Config::workspaces`] names, as it is now:
/// one to a line, the name, the folder, the key and for one on a host the
/// host, with tabs between. A line written before keys existed is keyed
/// `folder:` and its name.
fn kept_workspaces(config: &Config) -> Vec<Kept> {
    let kept = config
        .workspaces
        .as_ref()
        .and_then(|file| std::fs::read_to_string(file).ok())
        .unwrap_or_default();
    kept.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\t');
            let (name, _folder) = (parts.next()?, parts.next()?);
            let key = parts
                .next()
                .filter(|key| !key.is_empty())
                .map_or_else(|| format!("folder:{name}"), str::to_owned);
            let remote = parts.next().is_some_and(|host| !host.is_empty());
            (!name.is_empty()).then(|| Kept {
                name: name.to_owned(),
                key,
                remote,
            })
        })
        .collect()
}

/// The workspaces a client may start a session in: the ones on this
/// machine.
fn local_workspaces(config: &Config) -> Vec<Kept> {
    let mut kept = kept_workspaces(config);
    kept.retain(|workspace| !workspace.remote);
    kept
}

/// The name of the workspace a session says it is in. A session names it
/// by id, which says nothing to a person; an id no workspace has any more
/// gives no name.
fn workspace_name(config: &Config, id: &str) -> String {
    let named = kept_workspaces(config)
        .into_iter()
        .find(|workspace| workspace.key == id)
        .map(|workspace| workspace.name);
    match named {
        Some(name) => name,
        // One made before workspaces had ids is known by its name.
        None => id.strip_prefix("folder:").unwrap_or_default().to_owned(),
    }
}

/// The last part of `path`, as a person names a folder.
fn folder_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Whether a client may see the session `spec` describes, and so open it
/// and type into it: one an agent was started in, one an agent runs in
/// now, one a client started itself whatever it runs, and with
/// [`Config::shells`] every one.
fn offered(config: &Config, spec: &hold::Spec, agent: bool) -> bool {
    spec.claude || agent || spec.phone || config.shells
}

/// The sessions a client may see, as the list it is sent and as the ids
/// it may ask for.
fn sessions(config: &Config) -> Vec<(String, Value)> {
    hold::running(&config.held)
        .into_iter()
        // One a window of this process has open, whatever its helper's
        // age, or one whose helper can be looked on directly.
        .filter(|(id, _, _)| crate::term::tap::of(id).is_some() || hold::can_watch(id))
        .map(|(id, spec, left)| {
            let agent = agent_pid(&config.held, &id);
            (id, spec, left, agent)
        })
        .filter(|(_, spec, _, agent)| offered(config, spec, agent.is_some()))
        .map(|(id, spec, left, agent)| {
            let workspace = if left.workspace.is_empty() {
                &spec.workspace
            } else {
                &left.workspace
            };
            // Where the agent works now, which may not be where the
            // terminal started; and what the agent calls the conversation,
            // which tells two in one workspace apart.
            let folder = agent
                .and_then(crate::platform::process_cwd)
                .map_or_else(|| folder_name(&spec.cwd), |cwd| folder_name(&cwd));
            let title = match (agent, &config.agent_home) {
                (Some(pid), Some(home)) => chat::name_of(home, pid).unwrap_or_default(),
                (Some(_), None) => String::new(),
                (None, _) => spec.title.clone(),
            };
            let permission = crate::term::tap::of(&id).is_some_and(|tap| {
                use crate::term::status::{Kind, State};
                let term = tap.term.lock().unwrap_or_else(|e| e.into_inner());
                term.status.root().is_some_and(|status| {
                    status.state == State::Blocked && status.kind == Some(Kind::Permission)
                })
            });
            let entry = json::object([
                ("permission", Value::Bool(permission)),
                ("id", json::string(&id)),
                ("title", json::string(&title)),
                (
                    "workspace",
                    json::string(&workspace_name(config, workspace)),
                ),
                ("folder", json::string(&folder)),
                ("agent", Value::Bool(spec.claude || agent.is_some())),
            ]);
            (id, entry)
        })
        .collect()
}

/// Asks the window for a new session of `kind` in the workspace a client
/// names by `key`: the id it is held under, or why there is none, in
/// words for the client. Nothing but the key and the kind is the client's,
/// and the key must be one of [`local_workspaces`] now; where the session
/// starts and the command it runs are the window's to say. Both kinds are
/// counted alike.
fn start_session(shared: &Shared, key: &str, kind: Kind) -> Result<String, String> {
    let known = local_workspaces(&shared.config)
        .iter()
        .any(|workspace| workspace.key == key);
    if !known {
        return Err("no such workspace".to_owned());
    }
    // No window to hear of it: nothing is counted and nothing is left.
    if shared
        .wake
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_none()
    {
        return Err("crc cannot start sessions".to_owned());
    }
    let (reply, answer) = mpsc::channel();
    {
        // Held until this start is counted, so two asking at once are not
        // both the last one allowed.
        let mut starts = shared.starts.lock().unwrap_or_else(|e| e.into_inner());
        starts.retain(|at| at.elapsed() < START_WINDOW);
        if starts.len() >= MAX_STARTS {
            return Err("too many sessions started, try again in a minute".to_owned());
        }
        if sessions(&shared.config).len() >= MAX_SESSIONS {
            return Err("too many sessions are running".to_owned());
        }
        starts.push(Instant::now());
    }
    shared
        .requests
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Request::New {
            workspace: key.to_owned(),
            kind,
            reply,
        });
    // Not held while the answer is waited for: others may ask meanwhile.
    if let Some(wake) = shared
        .wake
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
    {
        wake();
    }
    match answer.recv_timeout(ANSWER_PATIENCE) {
        Ok(answered) => answered,
        Err(_) => Err("crc did not answer".to_owned()),
    }
}

/// An upgraded connection, until it ends.
fn converse(reader: &mut BufReader<TcpStream>, stream: TcpStream, shared: &Arc<Shared>) {
    let out: Out = Arc::new(Mutex::new(stream));
    let end = |out: &Out| {
        let mut stream = out.lock().unwrap_or_else(|e| e.into_inner());
        let _ = ws::write_frame(&mut *stream, ws::OP_CLOSE, &[]);
        let _ = stream.shutdown(Shutdown::Both);
    };
    // The token first, and nothing before it. The time allowed is still
    // the handshake's.
    let presented = next_message(reader, &out)
        .and_then(|text| json::parse(&text).ok())
        .and_then(|value| {
            value
                .get("token")
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
    let known =
        presented.is_some_and(|token| ws::same(token.as_bytes(), shared.config.token.as_bytes()));
    if !known {
        return end(&out);
    }
    let _ = reader.get_ref().set_read_timeout(Some(QUIET));
    if !say(
        &out,
        &json::object([
            ("ready", Value::Bool(true)),
            ("flows", Value::Bool(shared.config.flows.is_some())),
        ]),
    ) {
        return;
    }
    let mut looking: Option<(look::Look, Option<chat::Follow>)> = None;
    while let Some(text) = next_message(reader, &out) {
        if shared.stop.load(Ordering::Relaxed) {
            break;
        }
        let Ok(message) = json::parse(&text) else {
            break;
        };
        let said = match message.get("op").and_then(Value::as_str) {
            Some("list") => {
                let list = sessions(&shared.config)
                    .into_iter()
                    .map(|(_, entry)| entry)
                    .collect();
                say(&out, &json::object([("sessions", Value::Array(list))]))
            }
            Some("open") => {
                // Only an id from the list: it names a socket.
                let asked = message.get("id").and_then(Value::as_str).unwrap_or("");
                let offered = sessions(&shared.config)
                    .into_iter()
                    .any(|(id, _)| id == asked);
                looking = None;
                match offered.then(|| look::Look::start(asked, out.clone())) {
                    Some(Ok(look)) => {
                        // The conversation beside the screen, for as long
                        // as an agent runs there: asked again as it goes,
                        // since one may start, end or begin another.
                        let follow = shared.config.agent_home.clone().map(|home| {
                            let (held, id) = (shared.config.held.clone(), asked.to_owned());
                            chat::Follow::start(asked, out.clone(), move || {
                                let pid = agent_pid(&held, &id)?;
                                let root = home.join("projects");
                                // The agent's own word for it, or, for one
                                // that keeps none, the likeliest.
                                match chat::session_of(&home, pid) {
                                    Some(session) => {
                                        Some((chat::transcript(&root, &session)?, true))
                                    }
                                    None => {
                                        let cwd = crate::platform::process_cwd(pid)?;
                                        let claimed = chat::noted_sessions(&home);
                                        Some((chat::guess(&root, &cwd, &claimed)?, false))
                                    }
                                }
                            })
                        });
                        looking = Some((look, follow));
                        true
                    }
                    _ => say(&out, &json::object([("gone", json::string(asked))])),
                }
            }
            Some("runs") => {
                if let Some(dir) = &shared.config.flows {
                    say(
                        &out,
                        &flows::answer(dir, message.get("id").and_then(Value::as_str)),
                    )
                } else {
                    say(&out, &json::object([("runError", Value::Bool(true))]))
                }
            }
            Some("input") => {
                let field = |key| message.get(key).and_then(Value::as_str).unwrap_or("");
                let (id, ticket, text) = (field("id"), field("ticket"), field("text"));
                let enter = message.get("enter").and_then(Value::as_bool) == Some(true);
                let accepted = !ticket.is_empty()
                    && looking
                        .as_mut()
                        .is_some_and(|(look, _)| look.input(id, text, enter));
                say(
                    &out,
                    &json::object([
                        ("ticket", json::string(ticket)),
                        ("id", json::string(id)),
                        ("accepted", Value::Bool(accepted)),
                    ]),
                )
            }
            Some("close") => {
                looking = None;
                true
            }
            Some("workspaces") => {
                // The key and the name: where its folder is stays here.
                let list = local_workspaces(&shared.config)
                    .iter()
                    .map(|workspace| {
                        json::object([
                            ("key", json::string(&workspace.key)),
                            ("name", json::string(&workspace.name)),
                        ])
                    })
                    .collect();
                say(&out, &json::object([("workspaces", Value::Array(list))]))
            }
            Some("new") => {
                let asked = message
                    .get("workspace")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                // A kind that is not one is refused before anything else:
                // nothing is guessed for it.
                let started = match Kind::named(message.get("kind")) {
                    Some(kind) => start_session(shared, asked, kind),
                    None => Err("no such kind of session".to_owned()),
                };
                let answer = match started {
                    Ok(id) => ("started", json::object([("id", json::string(&id))])),
                    Err(why) => ("refused", json::string(&why)),
                };
                say(&out, &json::object([answer]))
            }
            Some("ping") => say(&out, &json::object([("pong", Value::Bool(true))])),
            _ => false,
        };
        if !said {
            break;
        }
    }
    drop(looking);
    end(&out);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn scratch(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "crc-phone-token-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn is_token(text: &str) -> bool {
        text.len() == 32
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn the_token_is_made_once_and_kept_to_this_user() {
        let dir = scratch("once");
        // The folder is made too: crc's own may not exist on a first run.
        let home = dir.join("crc");
        let first = token(&home).unwrap();
        assert!(is_token(&first), "{first}");
        let file = home.join(TOKEN_FILE);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), first);
        assert_eq!(token(&home).unwrap(), first);
        assert_eq!(token(&home).unwrap(), first);
        // Nothing but the token is left in the folder.
        let names: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [std::ffi::OsString::from(TOKEN_FILE)]);
        // It is long enough for the server to take.
        let server = Server::start(Config {
            port: 0,
            token: first.clone(),
            hosts: Vec::new(),
            proxy_secret: None,
            held: dir.join("held"),
            shells: false,
            flows: None,
            agent_home: None,
            workspaces: None,
        })
        .unwrap();
        assert_eq!(server.link(), link(None, server.port(), &first));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_token_others_can_read_is_replaced() {
        let dir = scratch("open");
        let file = dir.join(TOKEN_FILE);
        let open = "0123456789abcdef0123456789abcdef";
        std::fs::write(&file, open).unwrap();
        for bits in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(bits)).unwrap();
            std::fs::write(&file, open).unwrap();
            let made = token(&dir).unwrap();
            assert_ne!(made, open, "{bits:o}");
            assert!(is_token(&made));
            assert_eq!(mode(&file), 0o600, "{bits:o}");
            assert_eq!(token(&dir).unwrap(), made);
        }
        // The same file closed to others is the one used.
        std::fs::write(&file, format!("{open}\n")).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(token(&dir).unwrap(), open);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_that_holds_no_token_is_replaced() {
        let dir = scratch("garbage");
        let file = dir.join(TOKEN_FILE);
        for garbage in [
            "",
            "hello",
            "0123456789ABCDEF0123456789ABCDEF",
            "0123456789abcdef0123456789abcde",
            "0123456789abcdef0123456789abcdef0",
            "0123456789abcdef 123456789abcdef",
        ] {
            std::fs::write(&file, garbage).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
            let made = token(&dir).unwrap();
            assert!(is_token(&made), "{garbage:?} gave {made:?}");
            assert_ne!(made, garbage);
            assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), made);
            assert_eq!(mode(&file), 0o600);
        }
        // A link is not followed, wherever it leads.
        let elsewhere = dir.join("elsewhere");
        let kept = "0123456789abcdef0123456789abcdef";
        std::fs::write(&elsewhere, kept).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::remove_file(&file).unwrap();
        std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
        let made = token(&dir).unwrap();
        assert_ne!(made, kept);
        assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), kept);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_link_carries_the_token_after_the_hash() {
        assert_eq!(
            link(None, 47800, "0123456789abcdef0123456789abcdef"),
            "http://127.0.0.1:47800/#0123456789abcdef0123456789abcdef"
        );
        // Under a public name: that name over HTTPS, and no port of ours.
        assert_eq!(
            link(
                Some("phone.example.org"),
                47800,
                "0123456789abcdef0123456789abcdef"
            ),
            "https://phone.example.org/#0123456789abcdef0123456789abcdef"
        );
        assert_eq!(
            link(
                Some("phone.example.org:8443"),
                47800,
                "0123456789abcdef0123456789abcdef"
            ),
            "https://phone.example.org:8443/#0123456789abcdef0123456789abcdef"
        );
    }

    #[test]
    fn the_proxy_secret_is_made_once_in_a_file_of_its_own() {
        let dir = scratch("proxy");
        let home = dir.join("crc");
        let first = proxy_secret(&home).unwrap();
        assert!(is_token(&first), "{first}");
        let file = home.join(PROXY_SECRET_FILE);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), first);
        assert_eq!(proxy_secret(&home).unwrap(), first);
        assert_eq!(proxy_secret(&home).unwrap(), first);
        // The token is another, in its own file, and neither replaces the
        // other.
        assert!(!home.join(TOKEN_FILE).exists());
        let paired = token(&home).unwrap();
        assert_ne!(paired, first);
        assert_eq!(mode(&home.join(TOKEN_FILE)), 0o600);
        assert_eq!(proxy_secret(&home).unwrap(), first);
        assert_eq!(token(&home).unwrap(), paired);
        let mut names: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                std::ffi::OsString::from(PROXY_SECRET_FILE),
                std::ffi::OsString::from(TOKEN_FILE)
            ]
        );
        // One others can read is replaced, as the token is.
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        let made = proxy_secret(&home).unwrap();
        assert_ne!(made, first);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(token(&home).unwrap(), paired);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_public_name_is_not_served_without_a_proxy_secret() {
        let dir = scratch("public");
        let token = "0123456789abcdef0123456789abcdef";
        let secret = "fedcba9876543210fedcba9876543210";
        let config = |hosts: &[&str], proxy_secret: Option<&str>| Config {
            port: 0,
            token: token.into(),
            hosts: hosts.iter().map(|host| (*host).to_owned()).collect(),
            proxy_secret: proxy_secret.map(str::to_owned),
            held: dir.join("held"),
            shells: false,
            flows: None,
            agent_home: None,
            workspaces: None,
        };
        let public = ["phone.example.org"];
        for missing in [None, Some(""), Some(&secret[..31])] {
            let refused = Server::start(config(&public, missing)).err();
            let said = refused.map(|e| e.to_string()).unwrap_or_default();
            assert!(said.contains("proxy secret"), "{missing:?}: {said:?}");
        }
        // With one it starts, and its link is under the public name.
        let server = Server::start(config(&public, Some(secret))).unwrap();
        assert_eq!(server.link(), format!("https://phone.example.org/#{token}"));
        assert!(!server.link().contains(secret));
        // Without a public name no secret is needed, and one does no harm.
        assert!(Server::start(config(&[], None)).is_ok());
        let local = Server::start(config(&[], Some(secret))).unwrap();
        assert_eq!(
            local.link(),
            format!("http://127.0.0.1:{}/#{token}", local.port())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
