//! The way in from outside: an ssh reverse tunnel, kept open by crc.
//!
//! The server listens on 127.0.0.1 only. For the public name to reach it,
//! a port on the loopback of the user's own server is forwarded to a port
//! here, over an ssh connection this computer opens and keeps open. The
//! port here is not `phone_port` but that of a listener for the tunnel
//! alone, which the system picks at each start and where only the public
//! name with the proxy's secret is served; see
//! [`super::Server::listen_for_tunnel`].
//! ssh runs as a child, with one key that is for this and nothing else,
//! and is started again whenever it ends. Off unless a destination is
//! set.
//!
//! The key is the user's to make: crc reads `phone-tunnel-key` in its
//! folder and never writes it. The server is expected to allow that key
//! the forward and nothing more.
//!
//! Threads: one runs ssh and waits on it, and one more reads what each
//! ssh says on its standard error. Nothing here touches the window.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

/// The file in crc's folder that holds the private key the tunnel uses.
pub const KEY_FILE: &str = "phone-tunnel-key";
/// The file in crc's folder that names the ssh running now.
const PID_FILE: &str = "phone-tunnel.pid";

const SIGTERM: i32 = 15;

/// How long before ssh is started again after it ends: this at first,
/// twice as long each time, and never more than [`MOST_WAIT`].
const FIRST_WAIT: Duration = Duration::from_secs(2);
const MOST_WAIT: Duration = Duration::from_secs(60);
/// How long ssh has to stay alive to be taken for connected. With `-N` it
/// says nothing when the connection is made, so there is no moment to
/// wait for. One that cannot connect, is refused or cannot make the
/// forward ends, and nearly always sooner than this.
const UP_AFTER: Duration = Duration::from_secs(3);
/// How often the running ssh is looked at.
const TICK: Duration = Duration::from_millis(20);
/// How long ssh has to end once asked to, before it is killed.
const GRACE: Duration = Duration::from_millis(800);
/// How long an ssh left by an earlier crc has to end before a new one is
/// started all the same.
const STRAY_GRACE: Duration = Duration::from_secs(1);
/// How long the last words of an ssh that ended are waited for.
const LAST_WORDS: Duration = Duration::from_millis(250);
/// The most that is kept of a line ssh says, in bytes, and of the reason
/// shown, in characters.
const LINE_MOST: usize = 1024;
const REASON_MOST: usize = 200;

/// The private key in `dir`, when it is one to hand to ssh: a regular
/// file, not a link to one, owned by this user and closed to everyone
/// else. Otherwise what is wrong with it, in words for the status line.
pub fn key(dir: &Path) -> std::io::Result<PathBuf> {
    let path = dir.join(KEY_FILE);
    let wrong = |what: String| Err(std::io::Error::other(what));
    let Ok(meta) = std::fs::symlink_metadata(&path) else {
        return wrong(format!("no tunnel key at {}", path.display()));
    };
    if !meta.is_file() {
        return wrong(format!(
            "the tunnel key at {} is not a regular file",
            path.display()
        ));
    }
    if !super::ours(&meta) {
        return wrong(format!(
            "the tunnel key at {} must be this user's alone",
            path.display()
        ));
    }
    Ok(path)
}

/// What ssh is forwarded: the port `remote_port` on the server's own
/// loopback, to `local_port` on this computer's.
fn forward(remote_port: u16, local_port: u16) -> String {
    format!("127.0.0.1:{remote_port}:127.0.0.1:{local_port}")
}

/// The arguments ssh is run with, in this order: what kind of connection
/// it is, the options, the key, the forward, and after `--` the
/// destination, so that whatever it is it is not read as an option.
///
/// - `-N`, `-T`: no shell and no terminal. The connection carries the
///   forward and nothing else.
/// - `BatchMode=yes`: ssh never prompts. Nobody is there to answer.
/// - `IdentitiesOnly=yes`, `IdentityAgent=none`, `-i`: only this key, and
///   no agent. The user's other keys need a touch and must not be asked
///   for.
/// - `ExitOnForwardFailure=yes`: a forward that cannot be made is a
///   failure, instead of a connection that does nothing.
/// - `ServerAliveInterval=30`, `ServerAliveCountMax=3`: a dead connection
///   is noticed in about ninety seconds.
/// - `StrictHostKeyChecking=yes`: a host whose key is not already known
///   is refused, never accepted on its own.
/// - `ConnectTimeout=15`: a server that does not answer is given up on,
///   to be tried again.
/// - `ControlMaster=no`, `ControlPath=none`: a connection of its own,
///   whatever the user's ssh config shares.
/// - `-R 127.0.0.1:<remote_port>:127.0.0.1:<local_port>`: the remote end
///   listens on the server's loopback only, and reaches this computer's.
pub fn args(key: &Path, destination: &str, remote_port: u16, local_port: u16) -> Vec<String> {
    let mut args = vec!["-N".to_owned(), "-T".to_owned()];
    for option in [
        "BatchMode=yes",
        "IdentitiesOnly=yes",
        "IdentityAgent=none",
        "ExitOnForwardFailure=yes",
        "ServerAliveInterval=30",
        "ServerAliveCountMax=3",
        "StrictHostKeyChecking=yes",
        "ConnectTimeout=15",
        "ControlMaster=no",
        "ControlPath=none",
    ] {
        args.extend(["-o".to_owned(), option.to_owned()]);
    }
    args.extend([
        "-i".to_owned(),
        key.to_string_lossy().into_owned(),
        "-R".to_owned(),
        forward(remote_port, local_port),
        "--".to_owned(),
        destination.to_owned(),
    ]);
    args
}

/// How the tunnel is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// ssh was started and has not yet stayed alive long enough to be
    /// taken for connected.
    Starting,
    /// ssh has stayed alive: see [`UP_AFTER`].
    Up,
    /// ssh ended, with the last thing it said, and is started again after
    /// a wait.
    Down(String),
}

struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
}

impl Shared {
    fn set(&self, state: State) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = state;
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Waits `time`, or until the tunnel is dropped.
    fn pause(&self, time: Duration) {
        let until = Instant::now() + time;
        while !self.stopped() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            std::thread::sleep(left.min(TICK));
        }
    }
}

/// The waits and the time to be up, which a test makes short.
#[derive(Clone, Copy)]
struct Pace {
    first_wait: Duration,
    most_wait: Duration,
    up_after: Duration,
}

/// An ssh kept running until this is dropped.
pub struct Tunnel {
    shared: Arc<Shared>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Tunnel {
    /// Runs `ssh` with `args`, those of [`args`], and again whenever it
    /// ends. `dir` is crc's folder, where the running one is noted.
    pub fn start(ssh: PathBuf, args: Vec<String>, dir: &Path) -> Tunnel {
        Tunnel::start_with(ssh, args, dir, FIRST_WAIT, MOST_WAIT, UP_AFTER)
    }

    fn start_with(
        ssh: PathBuf,
        args: Vec<String>,
        dir: &Path,
        first_wait: Duration,
        most_wait: Duration,
        up_after: Duration,
    ) -> Tunnel {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::Starting),
            stop: AtomicBool::new(false),
        });
        let pace = Pace {
            first_wait,
            most_wait,
            up_after,
        };
        let (running, pid_file) = (shared.clone(), dir.join(PID_FILE));
        let thread = std::thread::spawn(move || run(&running, &ssh, &args, &pid_file, pace));
        Tunnel {
            shared,
            thread: Some(thread),
        }
    }

    pub fn state(&self) -> State {
        self.shared
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Tunnel {
    /// Ends ssh and waits for it to be gone, which takes no longer than
    /// [`GRACE`], or [`STRAY_GRACE`] when dropped as soon as started.
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The wait before ssh is started again: the first after a run that
/// reached [`State::Up`] or when there was none before, else twice the
/// one before, up to the most.
fn wait_after(before: Option<Duration>, was_up: bool, pace: Pace) -> Duration {
    match before {
        Some(before) if !was_up => (before * 2).min(pace.most_wait),
        _ => pace.first_wait,
    }
}

/// The thread: ssh, again and again, until the tunnel is dropped.
fn run(shared: &Shared, ssh: &Path, args: &[String], pid_file: &Path, pace: Pace) {
    end_stray(shared, ssh, args, pid_file);
    let mut waited = None;
    while !shared.stopped() {
        shared.set(State::Starting);
        let child = Command::new(ssh)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let (said, was_up) = match child {
            Ok(child) => attend(shared, child, pid_file, pace.up_after),
            Err(e) => (format!("ssh could not be started: {e}"), false),
        };
        if shared.stopped() {
            break;
        }
        shared.set(State::Down(said));
        let wait = wait_after(waited, was_up, pace);
        shared.pause(wait);
        waited = Some(wait);
    }
}

/// One run of ssh, to its end: the last thing it said, and whether it
/// stayed alive long enough to be [`State::Up`].
fn attend(
    shared: &Shared,
    mut child: Child,
    pid_file: &Path,
    up_after: Duration,
) -> (String, bool) {
    let _ = std::fs::write(pid_file, format!("{}\n", child.id()));
    let lines = child.stderr.take().map(lines_of);
    let mut last = None;
    let keep = |last: &mut Option<String>| {
        if let Some(lines) = &lines {
            while let Ok(line) = lines.try_recv() {
                *last = Some(line);
            }
        }
    };
    let started = Instant::now();
    let mut up = false;
    loop {
        keep(&mut last);
        if !matches!(child.try_wait(), Ok(None)) {
            break;
        }
        if shared.stopped() {
            end(&mut child);
            break;
        }
        if !up && started.elapsed() >= up_after {
            up = true;
            shared.set(State::Up);
        }
        std::thread::sleep(TICK);
    }
    // Reaped whichever way the loop was left, so no pid of ours is noted
    // once it could be another process's.
    let _ = child.wait();
    let _ = std::fs::remove_file(pid_file);
    // What it said as it ended may still be on its way. Something it
    // started may hold the pipe open after it, so this is not waited for
    // without end.
    let until = Instant::now() + LAST_WORDS;
    while let Some(lines) = &lines
        && !shared.stopped()
    {
        let left = until.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => last = Some(line),
            Err(_) => break,
        }
    }
    (last.unwrap_or_else(|| "ssh ended".to_owned()), up)
}

/// Asks `child` to end, and kills it when it has not within [`GRACE`].
/// It is still ours to wait on, so the pid is the one that was started.
fn end(child: &mut Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        crate::platform::send_signal(pid, SIGTERM);
    }
    let until = Instant::now() + GRACE;
    while Instant::now() < until {
        if !matches!(child.try_wait(), Ok(None)) {
            return;
        }
        std::thread::sleep(TICK);
    }
    let _ = child.kill();
}

/// A line as it is shown: trimmed and no longer than [`REASON_MOST`];
/// `None` for one with nothing in it.
fn tidy(line: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(line);
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(REASON_MOST).collect())
}

/// Reads `from` on a thread of its own, so an ssh with much to say never
/// waits on being read, and gives each line that is not empty as it is
/// finished. Whoever takes them keeps the last.
fn lines_of(mut from: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = match from.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => read,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            for &byte in &chunk[..read] {
                if byte != b'\n' {
                    // The start of a line too long to show is enough.
                    if line.len() < LINE_MOST {
                        line.push(byte);
                    }
                    continue;
                }
                if let Some(said) = tidy(&line)
                    && sender.send(said).is_err()
                {
                    return;
                }
                line.clear();
            }
        }
        if let Some(said) = tidy(&line) {
            let _ = sender.send(said);
        }
    });
    lines
}

/// The forward among `args`: what follows `-R`.
fn forward_of(args: &[String]) -> Option<&str> {
    args.windows(2)
        .find(|pair| pair[0] == "-R")
        .map(|pair| pair[1].as_str())
}

/// What `forward` holds on the server: all of it but the port here, which
/// is another each time crc starts.
fn far_end(forward: &str) -> &str {
    forward.rsplit_once(':').map_or(forward, |(far, _)| far)
}

/// Whether process `pid` is a tunnel like the one `ssh` and `forward`
/// make: its program, or what an interpreter was given to run, has the
/// name of `ssh`, and its arguments have `-R` with a forward of the same
/// port on the server, to whatever port here.
fn is_this_tunnel(pid: i32, ssh: &Path, forward: &str) -> bool {
    if pid <= 1 || !crate::platform::process_alive(pid as u64) {
        return false;
    }
    let Some(theirs) = crate::platform::process_args(pid) else {
        return false;
    };
    let named = theirs.iter().take(2).any(|arg| {
        let name = Path::new(arg).file_name();
        name.is_some() && name == ssh.file_name()
    });
    named
        && theirs
            .windows(2)
            .any(|pair| pair[0] == "-R" && far_end(&pair[1]) == far_end(forward))
}

/// Ends the ssh an earlier crc left running. One that crashed could not
/// end its own, which then goes on holding the port on the server, and a
/// new one could not make its forward.
///
/// Only the one process `pid_file` names is ever signalled, and only when
/// the system says it is an ssh with the same [`far_end`]: a pid is given to
/// another process once its own is gone, and the file may be old. Nothing
/// is ended by a name or a pattern, which would reach the user's other
/// ssh connections, and no process group is signalled.
fn end_stray(shared: &Shared, ssh: &Path, args: &[String], pid_file: &Path) {
    let noted = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    let (Some(pid), Some(forward)) = (noted, forward_of(args)) else {
        return;
    };
    if !is_this_tunnel(pid, ssh, forward) {
        return;
    }
    crate::platform::send_signal(pid, SIGTERM);
    let until = Instant::now() + STRAY_GRACE;
    while Instant::now() < until && !shared.stopped() && crate::platform::process_alive(pid as u64)
    {
        std::thread::sleep(TICK);
    }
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
            "crc-phone-tunnel-{name}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A stand-in for ssh in `dir`: a shell script with `body`.
    fn stand_in(dir: &Path, body: &str) -> PathBuf {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let path = bin.join("ssh");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// One that stays, as itself, so its arguments can be asked for, and
    /// ends with what it started when it is told to.
    const STAYS: &str =
        "trap 'kill $nap 2>/dev/null; exit 0' TERM\nsleep 30 >/dev/null 2>&1 &\nnap=$!\nwait";

    fn mode(path: &Path, bits: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
    }

    /// Waits until `met`, for no longer than a test should take.
    fn until(what: &str, mut met: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !met() {
            assert!(Instant::now() < end, "never: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn noted_pid(dir: &Path) -> Option<i32> {
        std::fs::read_to_string(dir.join(PID_FILE))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    fn alive(pid: i32) -> bool {
        crate::platform::process_alive(pid as u64)
    }

    const MS: fn(u64) -> Duration = Duration::from_millis;

    #[test]
    fn the_arguments_are_these_and_in_this_order() {
        let made = args(
            Path::new("/support/phone-tunnel-key"),
            "tunnel@example.org",
            47800,
            47801,
        );
        assert_eq!(
            made,
            [
                "-N",
                "-T",
                "-o",
                "BatchMode=yes",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "IdentityAgent=none",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "ServerAliveInterval=30",
                "-o",
                "ServerAliveCountMax=3",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=15",
                "-o",
                "ControlMaster=no",
                "-o",
                "ControlPath=none",
                "-i",
                "/support/phone-tunnel-key",
                "-R",
                "127.0.0.1:47800:127.0.0.1:47801",
                "--",
                "tunnel@example.org",
            ]
        );
        assert_eq!(forward_of(&made), Some("127.0.0.1:47800:127.0.0.1:47801"));
        assert_eq!(forward_of(&made[..24]), None);
    }

    #[test]
    fn the_key_must_be_a_file_of_this_user_alone() {
        let dir = scratch("key");
        let path = dir.join(KEY_FILE);
        let said = |dir: &Path| key(dir).map_err(|e| e.to_string());
        assert_eq!(
            said(&dir),
            Err(format!("no tunnel key at {}", path.display()))
        );
        // Nothing is made in its place.
        assert!(!path.exists());

        // A link is not followed, however good what it leads to.
        let elsewhere = dir.join("elsewhere");
        std::fs::write(&elsewhere, "a key").unwrap();
        mode(&elsewhere, 0o600);
        std::os::unix::fs::symlink(&elsewhere, &path).unwrap();
        assert_eq!(
            said(&dir),
            Err(format!(
                "the tunnel key at {} is not a regular file",
                path.display()
            ))
        );
        std::fs::remove_file(&path).unwrap();

        std::fs::write(&path, "a key").unwrap();
        for bits in [0o644, 0o640, 0o604, 0o660] {
            mode(&path, bits);
            assert_eq!(
                said(&dir),
                Err(format!(
                    "the tunnel key at {} must be this user's alone",
                    path.display()
                )),
                "{bits:o}"
            );
        }
        for bits in [0o600, 0o400] {
            mode(&path, bits);
            assert_eq!(said(&dir), Ok(path.clone()), "{bits:o}");
        }
        // It is read and never written.
        mode(&path, 0o600);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "a key");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_wait_doubles_to_the_most_and_starts_over_after_a_run_that_was_up() {
        let pace = Pace {
            first_wait: FIRST_WAIT,
            most_wait: MOST_WAIT,
            up_after: UP_AFTER,
        };
        let mut waits = Vec::new();
        let mut before = None;
        for _ in 0..8 {
            let wait = wait_after(before, false, pace);
            waits.push(wait.as_secs());
            before = Some(wait);
        }
        assert_eq!(waits, [2, 4, 8, 16, 32, 60, 60, 60]);
        assert_eq!(wait_after(before, true, pace), FIRST_WAIT);
    }

    #[test]
    fn a_line_is_trimmed_and_cut_and_an_empty_one_is_none() {
        assert_eq!(tidy(b"  refused \r"), Some("refused".to_owned()));
        assert_eq!(tidy(b" \t\r"), None);
        assert_eq!(tidy(b""), None);
        let long = "é".repeat(300);
        let cut = tidy(long.as_bytes()).unwrap();
        assert_eq!(cut.chars().count(), 200);
        // The last of many is the one kept, however much was said.
        let mut said = "noise\n".repeat(20_000);
        said.push_str("\n  the last word  \n\n");
        let lines = lines_of(std::io::Cursor::new(said.into_bytes()));
        assert_eq!(lines.iter().last(), Some("the last word".to_owned()));
    }

    #[test]
    fn an_ssh_that_fails_is_down_with_what_it_said_and_is_run_again() {
        let dir = scratch("fails");
        let runs = dir.join("runs");
        let ssh = stand_in(
            &dir,
            &format!(
                "echo run >> '{}'\necho 'debug: trying' >&2\necho '  ssh: connect to host example.org port 22: Connection refused  ' >&2\necho >&2\nexit 1",
                runs.display()
            ),
        );
        let count = || std::fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
        let began = Instant::now();
        let tunnel = Tunnel::start_with(
            ssh,
            args(&dir.join(KEY_FILE), "tunnel@example.org", 47800, 47801),
            &dir,
            MS(50),
            MS(200),
            MS(60_000),
        );
        let down =
            State::Down("ssh: connect to host example.org port 22: Connection refused".to_owned());
        until("down", || tunnel.state() == down);
        // Run again, and after waits that grow: 50, 100 and 200 ms come
        // before the fourth run, where waits that stayed at the first
        // would be half that.
        until("a fourth run", || count() >= 4);
        assert!(began.elapsed() >= MS(350), "{:?}", began.elapsed());
        // It never counts as up, and between runs it is down.
        until("down again", || tunnel.state() == down);
        drop(tunnel);
        assert_eq!(noted_pid(&dir), None);
        // Nothing runs once it is dropped.
        let ran = count();
        std::thread::sleep(MS(450));
        assert_eq!(count(), ran);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_ssh_that_cannot_be_started_is_down_and_says_so() {
        let dir = scratch("missing");
        let tunnel = Tunnel::start_with(
            dir.join("bin/ssh"),
            Vec::new(),
            &dir,
            MS(20),
            MS(40),
            MS(60_000),
        );
        until(
            "down",
            || matches!(tunnel.state(), State::Down(said) if said.starts_with("ssh could not be started: ")),
        );
        drop(tunnel);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_ssh_that_stays_is_starting_and_then_up_and_ends_with_the_tunnel() {
        let dir = scratch("stays");
        let ssh = stand_in(&dir, "exec sleep 30");
        let tunnel = Tunnel::start_with(ssh, Vec::new(), &dir, MS(50), MS(200), MS(400));
        assert_eq!(tunnel.state(), State::Starting);
        until("noted", || noted_pid(&dir).is_some());
        let pid = noted_pid(&dir).unwrap();
        assert!(alive(pid));
        assert_eq!(tunnel.state(), State::Starting);
        until("up", || tunnel.state() == State::Up);
        // The same one all along.
        assert_eq!(noted_pid(&dir), Some(pid));
        let began = Instant::now();
        drop(tunnel);
        assert!(began.elapsed() < Duration::from_secs(1));
        assert!(!alive(pid));
        assert!(!dir.join(PID_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_run_that_was_up_is_followed_by_the_first_wait_again() {
        let dir = scratch("drops");
        let runs = dir.join("runs");
        let ssh = stand_in(
            &dir,
            &format!(
                "echo run >> '{}'\nsleep 0.15\necho 'Connection closed' >&2\nexit 255",
                runs.display()
            ),
        );
        let count = || std::fs::read_to_string(&runs).map_or(0, |text| text.lines().count());
        // Waits that grew would be 20 ms and then two of ten seconds.
        let tunnel = Tunnel::start_with(ssh, Vec::new(), &dir, MS(20), MS(10_000), MS(40));
        until("up", || tunnel.state() == State::Up);
        until("down", || {
            tunnel.state() == State::Down("Connection closed".to_owned())
        });
        let began = Instant::now();
        until("a fourth run", || count() >= 4);
        assert!(began.elapsed() < Duration::from_secs(8));
        drop(tunnel);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_pid_of_another_process_is_left_alone() {
        let dir = scratch("unrelated");
        let ssh = stand_in(&dir, "exec sleep 30");
        let args = args(&dir.join(KEY_FILE), "tunnel@example.org", 47800, 47801);
        let forward = forward_of(&args).unwrap().to_owned();

        // This very process: were it signalled, the tests would end here.
        let own = std::process::id() as i32;
        assert!(!is_this_tunnel(own, &ssh, &forward));
        std::fs::write(dir.join(PID_FILE), format!("{own}\n")).unwrap();
        let tunnel = Tunnel::start_with(ssh.clone(), args.clone(), &dir, MS(50), MS(200), MS(100));
        until("up", || tunnel.state() == State::Up);
        assert_ne!(noted_pid(&dir), Some(own));
        drop(tunnel);

        // A stand-in with the same name and another forward, and one
        // with the forward and another name: neither is this tunnel.
        let other = super::args(&dir.join(KEY_FILE), "tunnel@example.org", 47802, 47801);
        let mut other_forward = Command::new(stand_in(&dir, STAYS))
            .args(&other)
            .spawn()
            .unwrap();
        let elsewhere = dir.join("bin/not-ssh");
        std::fs::copy(dir.join("bin/ssh"), &elsewhere).unwrap();
        let mut other_name = Command::new(&elsewhere).args(&args).spawn().unwrap();
        let ssh = dir.join("bin/ssh");
        for child in [&mut other_forward, &mut other_name] {
            let pid = child.id() as i32;
            assert!(!is_this_tunnel(pid, &ssh, &forward));
            std::fs::write(dir.join(PID_FILE), format!("{pid}\n")).unwrap();
            let tunnel =
                Tunnel::start_with(ssh.clone(), args.clone(), &dir, MS(50), MS(200), MS(100));
            until("up", || tunnel.state() == State::Up);
            assert!(child.try_wait().unwrap().is_none(), "it was ended");
            drop(tunnel);
            assert!(child.try_wait().unwrap().is_none(), "it was ended");
        }
        // A file that names nothing, or nothing alive, starts all the same.
        for noted in ["", "soon\n", "-1\n", "0\n", "1\n", "99999999\n"] {
            std::fs::write(dir.join(PID_FILE), noted).unwrap();
            let tunnel =
                Tunnel::start_with(ssh.clone(), args.clone(), &dir, MS(50), MS(200), MS(100));
            until("up", || tunnel.state() == State::Up);
            drop(tunnel);
        }
        for mut child in [other_forward, other_name] {
            crate::platform::send_signal(child.id() as i32, SIGTERM);
            child.wait().unwrap();
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_stale_pid_of_the_same_tunnel_is_ended_before_a_new_one_starts() {
        let dir = scratch("stray");
        let ssh = stand_in(&dir, STAYS);
        let args = args(&dir.join(KEY_FILE), "tunnel@example.org", 47800, 47801);
        // What a crc that crashed leaves: its ssh, and the note of it.
        let mut stray = Command::new(&ssh)
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let pid = stray.id() as i32;
        until("the stand-in is itself", || {
            is_this_tunnel(pid, &ssh, forward_of(&args).unwrap())
        });
        std::fs::write(dir.join(PID_FILE), format!("{pid}\n")).unwrap();

        // The port here is another than the crashed one had.
        let args = super::args(&dir.join(KEY_FILE), "tunnel@example.org", 47800, 47999);
        let began = Instant::now();
        let tunnel = Tunnel::start_with(ssh, args, &dir, MS(50), MS(200), MS(100));
        until("the stray one ended", || {
            stray.try_wait().unwrap().is_some()
        });
        assert!(began.elapsed() < Duration::from_secs(2));
        // And a new one runs in its place.
        until("up", || tunnel.state() == State::Up);
        let new = noted_pid(&dir).unwrap();
        assert_ne!(new, pid);
        assert!(alive(new));
        drop(tunnel);
        assert!(!alive(new));
        assert!(!dir.join(PID_FILE).exists());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
