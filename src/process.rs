//! Running another program to its end: what it prints handed over as it
//! comes, a time limit, a way to call it off, and nothing it started left
//! behind.
//!
//! The program leads a process group of its own, and every signal goes to
//! the group, so a build's compilers stop with the build. A process that
//! starts a session of its own (`setsid`) leaves the group and is out of
//! reach; nothing here claims otherwise.

use crate::platform::send_signal;
use std::io::{Read, Write};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::time::{Duration, Instant};

pub const SIGINT: i32 = 2;
pub const SIGKILL: i32 = 9;
pub const SIGTERM: i32 = 15;
const SIGCONT: i32 = 19;

/// How often a run looks whether it was called off.
const TICK: Duration = Duration::from_millis(50);

/// How long a killed program may take to be gone before it is given up on:
/// one stuck in the kernel (a dead network mount) ignores even a kill.
const GIVE_UP: Duration = Duration::from_secs(5);

/// Calls a run off from another thread.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// What becomes of processes the program started and left running when it
/// ended by itself. After a time limit or a cancel they are always stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leftovers {
    Stop,
    /// For a program meant to leave a helper, as Git does its credential
    /// cache and its background maintenance.
    Leave,
}

#[derive(Clone, Debug)]
pub struct Limits {
    /// The most it may run, or `None` for no limit.
    pub wait: Option<Duration>,
    /// The signals that stop it, gentlest first, each with how long it has
    /// to act on it. A kill follows the last.
    pub stop: Vec<(i32, Duration)>,
    /// How long its pipes may stay open after it has ended.
    pub drain: Duration,
    pub leftovers: Leftovers,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            wait: None,
            stop: vec![(SIGTERM, Duration::from_secs(5))],
            drain: Duration::from_secs(2),
            leftovers: Leftovers::Stop,
        }
    }
}

/// What a run says while it runs.
#[derive(Debug)]
pub enum Said<'a> {
    /// It started: its pid, which is its group's too, and when the kernel
    /// says it started, which tells it from a later process given the same
    /// pid.
    Started {
        pid: i32,
        at: Option<(u64, u64)>,
    },
    Out(&'a [u8]),
    Err(&'a [u8]),
}

/// Why a run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// By itself, with this code.
    Exited(i32),
    /// By a signal nobody here sent.
    Signalled(i32),
    TimedOut,
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
pub struct Exit {
    pub end: End,
    /// As the kernel gave it; `None` for a process that outlived a kill.
    pub status: Option<ExitStatus>,
    /// Whether both pipes were read to their end. When not, something still
    /// holds one and what it printed may be incomplete.
    pub drained: bool,
    /// Whether it left processes running that were then stopped.
    pub stopped_leftovers: bool,
}

impl Exit {
    /// Ended by itself with code 0, and nothing it printed was missed.
    pub fn success(&self) -> bool {
        self.end == End::Exited(0) && self.drained
    }
}

enum Message {
    Out(Vec<u8>),
    Err(Vec<u8>),
    /// One of the pipes ended.
    Closed,
    /// The program ended. It is not reaped yet, so its pid is still its own.
    Ended,
}

/// Runs `command` to its end on this thread, with `input` on its standard
/// input (nothing when `None`). `said` is called here, in order, with each
/// piece it prints. An error is a program that did not start.
pub fn run(
    command: &mut Command,
    input: Option<Vec<u8>>,
    limits: &Limits,
    cancel: &Cancel,
    said: &mut dyn FnMut(Said),
) -> std::io::Result<Exit> {
    command
        .process_group(0)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    let mut child = command.spawn()?;
    let pid = child.id() as i32;
    // Bounded, so a program that prints faster than it is read waits on its
    // pipe instead of filling memory.
    let (tx, rx) = sync_channel(64);
    if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
        // From its own thread: one that prints before it has read it all
        // would wait on us and we on it. A write cut short is a program
        // that ended early, which its exit says.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    if let Some(pipe) = child.stdout.take() {
        read(pipe, tx.clone(), Message::Out);
    }
    if let Some(pipe) = child.stderr.take() {
        read(pipe, tx.clone(), Message::Err);
    }
    std::thread::spawn(move || {
        wait_unreaped(pid);
        let _ = tx.send(Message::Ended);
    });
    said(Said::Started {
        pid,
        at: crate::platform::process_started(pid),
    });
    Ok(follow(child, pid, started, &rx, limits, cancel, said))
}

/// A stop under way.
struct Stopping {
    why: End,
    /// The signals still to send, and when the next is due.
    left: std::vec::IntoIter<(i32, Duration)>,
    due: Instant,
    killed: bool,
}

fn follow(
    mut child: Child,
    pid: i32,
    started: Instant,
    rx: &Receiver<Message>,
    limits: &Limits,
    cancel: &Cancel,
    said: &mut dyn FnMut(Said),
) -> Exit {
    let mut open = 2;
    let mut stopping: Option<Stopping> = None;
    // Until the program itself has ended. Its pipes may outlast it.
    let reaped = loop {
        match rx.recv_timeout(TICK) {
            Ok(Message::Out(bytes)) => said(Said::Out(&bytes)),
            Ok(Message::Err(bytes)) => said(Said::Err(&bytes)),
            Ok(Message::Closed) => open -= 1,
            Ok(Message::Ended) => break true,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break true,
        }
        // Looked at after every message too: a program that never stops
        // printing has its limit like any other.
        let now = Instant::now();
        if stopping.is_none() {
            let why = if cancel.is_cancelled() {
                Some(End::Cancelled)
            } else if limits.wait.is_some_and(|wait| started.elapsed() > wait) {
                Some(End::TimedOut)
            } else {
                None
            };
            stopping = why.map(|why| Stopping {
                why,
                left: limits.stop.clone().into_iter(),
                due: now,
                killed: false,
            });
        }
        if let Some(stop) = &mut stopping
            && now >= stop.due
        {
            if stop.killed {
                break false;
            }
            // Awake first: a stopped process acts on no signal but a kill.
            send_signal(-pid, SIGCONT);
            let (signal, grace) = stop.left.next().unwrap_or_else(|| {
                stop.killed = true;
                (SIGKILL, GIVE_UP)
            });
            send_signal(-pid, signal);
            stop.due = now + grace;
        }
    };
    // While the program is unreaped its pid, and so its group's number,
    // cannot be given to another process.
    let mut stopped_leftovers = false;
    if reaped && (stopping.is_some() || limits.leftovers == Leftovers::Stop) {
        stopped_leftovers = stop_group(
            pid,
            if stopping.is_some() {
                &[]
            } else {
                &limits.stop
            },
        );
    }
    let status = if reaped {
        child.wait().ok()
    } else {
        std::thread::spawn(move || child.wait());
        None
    };
    let until = Instant::now() + limits.drain;
    while open > 0 {
        match rx.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Message::Out(bytes)) => said(Said::Out(&bytes)),
            Ok(Message::Err(bytes)) => said(Said::Err(&bytes)),
            Ok(Message::Closed) => open -= 1,
            Ok(Message::Ended) => {}
            Err(_) => break,
        }
        // A leftover that keeps printing never lets the wait above run out.
        if Instant::now() >= until {
            break;
        }
    }
    let end = match (stopping, status) {
        (Some(stop), _) => stop.why,
        (None, Some(status)) => match (status.code(), status.signal()) {
            (Some(code), _) => End::Exited(code),
            (None, signal) => End::Signalled(signal.unwrap_or(0)),
        },
        // Never waited for: what it ended with is not known, and not known
        // is not a success.
        (None, None) => End::Signalled(0),
    };
    Exit {
        end,
        status,
        drained: open <= 0,
        stopped_leftovers,
    }
}

/// Stops what is left of the group of `pid`, which has ended and is not
/// reaped. Whether anything was.
fn stop_group(pid: i32, gentle: &[(i32, Duration)]) -> bool {
    // With only the ended leader in it, macOS refuses the signal.
    if !send_signal(-pid, 0) {
        return false;
    }
    for (signal, grace) in gentle {
        send_signal(-pid, SIGCONT);
        send_signal(-pid, *signal);
        let until = Instant::now() + *grace;
        while Instant::now() < until {
            if !send_signal(-pid, 0) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    send_signal(-pid, SIGKILL);
    true
}

fn read(
    mut pipe: impl Read + Send + 'static,
    tx: SyncSender<Message>,
    message: fn(Vec<u8>) -> Message,
) {
    std::thread::spawn(move || {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match pipe.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if tx.send(message(chunk[..n].to_vec())).is_err() {
                        return;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = tx.send(Message::Closed);
    });
}

/// Waits until `pid`, a child, has ended, and leaves it to be reaped.
fn wait_unreaped(pid: i32) {
    const P_PID: i32 = 1;
    const WEXITED: i32 = 0x4;
    const WNOWAIT: i32 = 0x20;
    unsafe extern "C" {
        fn waitid(kind: i32, id: u32, info: *mut u8, options: i32) -> i32;
    }
    // `siginfo_t` is 104 bytes on macOS; nothing in it is read.
    let mut info = [0u64; 16];
    loop {
        // SAFETY: `info` is larger than the `siginfo_t` the call fills, and
        // aligned for it.
        let result = unsafe {
            waitid(
                P_PID,
                pid as u32,
                info.as_mut_ptr().cast(),
                WEXITED | WNOWAIT,
            )
        };
        if result == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            return;
        }
    }
}

/// The last `keep` bytes of something that may be far longer.
#[derive(Debug)]
pub struct Tail {
    keep: usize,
    bytes: Vec<u8>,
}

impl Tail {
    pub fn new(keep: usize) -> Tail {
        Tail {
            keep,
            bytes: Vec::new(),
        }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
        // Not at every push: each cut moves what is kept.
        if self.bytes.len() > 2 * self.keep {
            self.cut();
        }
    }

    fn cut(&mut self) {
        let over = self.bytes.len().saturating_sub(self.keep);
        self.bytes.drain(..over);
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.cut();
        self.bytes
    }
}

/// The variables a program is given from crc's own environment when it
/// starts from a clean one. No credential, no agent's socket, and nothing
/// another agent left there.
const KEPT: [&str; 7] = ["HOME", "USER", "LOGNAME", "LANG", "LC_ALL", "TMPDIR", "TZ"];

/// Has `command` start with none of crc's environment but [`KEPT`], and
/// with `path` to find programs in.
pub fn clean_environment(command: &mut Command, path: &std::ffi::OsStr) {
    command.env_clear();
    for name in KEPT {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.env("PATH", path);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::process_alive;

    struct Ran {
        exit: Exit,
        out: String,
        err: String,
        took: Duration,
    }

    fn sh(script: &str, input: Option<&str>, limits: &Limits, cancel: &Cancel) -> Ran {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let started = Instant::now();
        let exit = run(
            Command::new("/bin/sh").args(["-c", script]),
            input.map(|s| s.as_bytes().to_vec()),
            limits,
            cancel,
            &mut |said| match said {
                Said::Out(bytes) => out.extend_from_slice(bytes),
                Said::Err(bytes) => err.extend_from_slice(bytes),
                Said::Started { pid, at } => assert!(pid > 0 && at.is_some()),
            },
        )
        .unwrap();
        Ran {
            exit,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
            took: started.elapsed(),
        }
    }

    fn quick(wait_ms: u64) -> Limits {
        Limits {
            wait: Some(Duration::from_millis(wait_ms)),
            stop: vec![(SIGTERM, Duration::from_millis(200))],
            ..Limits::default()
        }
    }

    /// Waits for `pid` to be gone: a killed orphan is reaped by launchd, a
    /// moment later.
    fn gone(pid: &str) -> bool {
        let pid: u64 = pid.trim().parse().unwrap();
        (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            !process_alive(pid)
        })
    }

    #[test]
    fn the_streams_come_apart_and_the_code_is_the_programs() {
        let ran = sh(
            "echo out; echo err >&2; exit 3",
            None,
            &Limits::default(),
            &Cancel::default(),
        );
        assert_eq!(ran.exit.end, End::Exited(3));
        assert!(!ran.exit.success());
        assert!(ran.exit.drained && !ran.exit.stopped_leftovers);
        assert_eq!((ran.out.as_str(), ran.err.as_str()), ("out\n", "err\n"));
    }

    #[test]
    fn input_larger_than_a_pipe_goes_through() {
        let input = "x".repeat(1 << 20);
        let ran = sh("cat", Some(&input), &Limits::default(), &Cancel::default());
        assert!(ran.exit.success());
        assert_eq!(ran.out, input);
    }

    #[test]
    fn a_program_that_does_not_exist_is_an_error() {
        let result = run(
            &mut Command::new("/no/such/program"),
            None,
            &Limits::default(),
            &Cancel::default(),
            &mut |_| {},
        );
        assert!(result.is_err());
    }

    #[test]
    fn a_signal_from_elsewhere_is_not_an_exit_code() {
        let ran = sh("kill -9 $$", None, &Limits::default(), &Cancel::default());
        assert_eq!(ran.exit.end, End::Signalled(9));
        assert!(!ran.exit.success());
    }

    /// Killing the pid alone left what it had started running.
    #[test]
    fn a_time_limit_stops_what_the_program_started() {
        let ran = sh(
            "sleep 30 & echo $!; wait",
            None,
            &quick(200),
            &Cancel::default(),
        );
        assert_eq!(ran.exit.end, End::TimedOut);
        assert!(gone(&ran.out));
        assert!(ran.took < Duration::from_secs(5), "{:?}", ran.took);
    }

    #[test]
    fn one_that_ignores_the_signal_is_killed() {
        let ran = sh(
            "trap '' TERM; echo $$; while :; do sleep 0.05; done",
            None,
            &quick(200),
            &Cancel::default(),
        );
        assert_eq!(ran.exit.end, End::TimedOut);
        assert!(gone(&ran.out));
    }

    #[test]
    fn one_that_never_stops_printing_still_has_a_limit() {
        let mut bytes = 0usize;
        let exit = run(
            &mut Command::new("/usr/bin/yes"),
            None,
            &quick(200),
            &Cancel::default(),
            &mut |said| {
                if let Said::Out(chunk) = said {
                    bytes += chunk.len();
                }
            },
        )
        .unwrap();
        assert_eq!(exit.end, End::TimedOut);
        assert!(bytes > 0);
    }

    /// A clean exit after a cancel is still a cancelled run.
    #[test]
    fn a_cancelled_run_is_never_a_success() {
        let cancel = Cancel::default();
        let other = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            other.cancel();
        });
        let ran = sh(
            "trap 'exit 0' TERM; while :; do sleep 0.05; done",
            None,
            &Limits::default(),
            &cancel,
        );
        assert_eq!(ran.exit.end, End::Cancelled);
        assert_eq!(ran.exit.status.and_then(|s| s.code()), Some(0));
        assert!(!ran.exit.success());
    }

    #[test]
    fn what_it_leaves_running_is_stopped_or_left_as_asked() {
        let script = "sleep 30 >/dev/null 2>&1 & echo $!";
        let ran = sh(script, None, &Limits::default(), &Cancel::default());
        assert!(ran.exit.success() && ran.exit.stopped_leftovers);
        assert!(gone(&ran.out));

        let leave = Limits {
            leftovers: Leftovers::Leave,
            ..Limits::default()
        };
        let ran = sh(script, None, &leave, &Cancel::default());
        assert!(ran.exit.success() && !ran.exit.stopped_leftovers);
        let pid: i32 = ran.out.trim().parse().unwrap();
        assert!(process_alive(pid as u64));
        send_signal(pid, SIGKILL);
    }

    /// Output that may be cut short does not count as a success.
    #[test]
    fn a_pipe_held_open_is_given_up_on_and_said() {
        let limits = Limits {
            leftovers: Leftovers::Leave,
            drain: Duration::from_millis(200),
            ..Limits::default()
        };
        let ran = sh("sleep 30 & echo $!", None, &limits, &Cancel::default());
        assert_eq!(ran.exit.end, End::Exited(0));
        assert!(!ran.exit.drained && !ran.exit.success());
        assert!(ran.took < Duration::from_secs(5), "{:?}", ran.took);
        send_signal(ran.out.trim().parse().unwrap(), SIGKILL);
    }

    #[test]
    fn a_tail_keeps_the_end() {
        let mut tail = Tail::new(4);
        for byte in b"abcdefghij" {
            tail.push(&[*byte]);
        }
        assert_eq!(tail.into_bytes(), b"ghij");
        let mut tail = Tail::new(4);
        tail.push(b"ab");
        assert_eq!(tail.into_bytes(), b"ab");
    }

    /// cargo sets CARGO_MANIFEST_DIR for a test, so it stands for anything
    /// crc was started with.
    #[test]
    fn a_clean_environment_has_only_what_is_listed() {
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let mut command = Command::new("/usr/bin/env");
        clean_environment(&mut command, "/usr/bin:/bin".as_ref());
        let mut out = Vec::new();
        run(
            &mut command,
            None,
            &Limits::default(),
            &Cancel::default(),
            &mut |said| {
                if let Said::Out(bytes) = said {
                    out.extend_from_slice(bytes);
                }
            },
        )
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("PATH=/usr/bin:/bin\n"), "{out}");
        for line in out.lines() {
            let name = line.split('=').next().unwrap();
            assert!(
                name == "PATH" || name == "__CF_USER_TEXT_ENCODING" || KEPT.contains(&name),
                "{name}"
            );
        }
    }
}
