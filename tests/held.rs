//! The session helper, run as the real binary: a program it holds outlives
//! the window that started it, and the next window gets its output back.

use crc::term::hold::{self, Frame, Spec};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn scratch(name: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("crc-held-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn shell_spec(dir: &Path) -> Spec {
    Spec {
        program: "/bin/sh".into(),
        args: Vec::new(),
        cwd: "/".into(),
        env: vec![("PS1".into(), "$ ".into())],
        unset: Vec::new(),
        cols: 40,
        rows: 6,
        title: "shell".into(),
        claude: false,
        review: dir.join("review"),
        project: dir.to_path_buf(),
        workspace: String::new(),
        phone: false,
    }
}

/// Output frames until `text` has been seen, or the connection ends.
fn read_until(socket: &mut UnixStream, text: &str) -> String {
    let mut seen = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !seen.contains(text) && Instant::now() < deadline {
        match hold::receive(socket) {
            Ok(Frame::Output(bytes)) => seen.push_str(&String::from_utf8_lossy(&bytes)),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    seen
}

/// A read that waits this long fails the test instead of hanging it: a
/// helper that stopped answering on a CI runner once held a release run
/// for two hours.
const READ_LIMIT: Duration = Duration::from_secs(20);

fn limited(socket: UnixStream) -> UnixStream {
    socket
        .set_read_timeout(Some(READ_LIMIT))
        .expect("a read timeout");
    socket
}

fn wait_until(what: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn a_held_program_outlives_its_window() {
    let dir = scratch("socket");
    let spec = shell_spec(&dir);
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut socket = limited(socket);
    assert_eq!(hold::receive(&mut socket).unwrap(), Frame::Size(40, 6));
    // Then what it printed so far: nothing, or already the prompt.
    assert!(matches!(
        hold::receive(&mut socket).unwrap(),
        Frame::Output(_)
    ));
    hold::send(
        &mut socket,
        &Frame::Input(b"echo held-$((40+2))\n".to_vec()),
    )
    .unwrap();
    let seen = read_until(&mut socket, "held-42");
    assert!(seen.contains("held-42"), "{seen}");

    // The window goes: the helper stays, listed with what it runs.
    drop(socket);
    std::thread::sleep(Duration::from_millis(100));
    let live = hold::live(&dir);
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].0, id);
    assert_eq!(live[0].1, spec);
    hold::leave(
        &dir,
        &id,
        &hold::Left {
            events_read: 7,
            active: true,
            agent: false,
            workspace: String::new(),
            order: Some(0),
        },
    );
    assert_eq!(hold::live(&dir)[0].2.events_read, 7);

    // The next window gets the output back, then runs it as before.
    let mut socket = limited(hold::connect(&dir, &id).expect("connects again"));
    assert_eq!(hold::receive(&mut socket).unwrap(), Frame::Size(40, 6));
    let replay = match hold::receive(&mut socket).unwrap() {
        Frame::Output(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        other => panic!("{other:?}"),
    };
    assert!(replay.contains("held-42"), "{replay}");
    hold::send(&mut socket, &Frame::Resize(50, 8)).unwrap();
    hold::send(&mut socket, &Frame::Input(b"stty size\n".to_vec())).unwrap();
    let seen = read_until(&mut socket, "8 50");
    assert!(seen.contains("8 50"), "{seen}");

    // Closing the tab ends it, and its files go with it.
    hold::send(&mut socket, &Frame::Kill).unwrap();
    let ended = loop {
        match hold::receive(&mut socket) {
            Ok(Frame::Exited(code)) => break Some(code),
            Ok(_) => {}
            Err(_) => break None,
        }
    };
    assert_eq!(ended, Some(-1), "a hang-up, not an exit code");
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    assert!(wait_until(|| std::fs::read_dir(&dir)
        .map(|entries| entries.count() == 0)
        .unwrap_or(false)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_session_attaches_to_a_held_program() {
    let dir = scratch("session");
    let spec = shell_spec(&dir);
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut session = crc::term::pty::Session::attach(socket, Box::new(|| {})).expect("attaches");
    session.write(b"echo attached-$((40+2))\n");
    let shown = |session: &crc::term::pty::Session| session.term.lock().unwrap().screen_text();
    assert!(
        wait_until(|| shown(&session).contains("attached-42")),
        "{}",
        shown(&session)
    );
    assert!(session.is_held());
    // Let go: dropping it hangs up on a program run here, not on a held one.
    session.detach();
    drop(session);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(hold::live(&dir).len(), 1);

    let socket = hold::connect(&dir, &id).expect("connects again");
    let session = crc::term::pty::Session::attach(socket, Box::new(|| {})).expect("attaches again");
    assert!(
        wait_until(|| shown(&session).contains("attached-42")),
        "{}",
        shown(&session)
    );
    session.resize(50, 8);
    assert_eq!(session.term.lock().unwrap().cols(), 50);
    // Dropped without detaching, as closing the tab does: the program ends.
    drop(session);
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_helper_of_another_project_is_live_everywhere() {
    let dir = scratch("elsewhere");
    let spec = Spec {
        project: "/elsewhere".into(),
        ..shell_spec(&dir)
    };
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut socket = limited(socket);
    assert_eq!(hold::receive(&mut socket).unwrap(), Frame::Size(40, 6));
    let (live, lost) = hold::scan(&dir);
    assert!(lost.is_empty());
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].0, id);
    assert_eq!(live[0].1.project, Path::new("/elsewhere"));

    hold::send(&mut socket, &Frame::Kill).unwrap();
    while !matches!(hold::receive(&mut socket), Ok(Frame::Exited(_)) | Err(_)) {}
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_program_that_ignores_the_hangup_is_still_ended() {
    let dir = scratch("stubborn");
    let spec = Spec {
        args: vec![
            "-c".into(),
            "trap '' HUP TERM; echo ready; while :; do sleep 1; done".into(),
        ],
        ..shell_spec(&dir)
    };
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (_, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut socket = limited(socket);
    assert_eq!(hold::receive(&mut socket).unwrap(), Frame::Size(40, 6));
    // Once its traps are set, so the hangup and the terminate both miss.
    let mut seen = Vec::new();
    while !String::from_utf8_lossy(&seen).contains("ready") {
        match hold::receive(&mut socket) {
            Ok(Frame::Output(bytes)) => seen.extend(bytes),
            Ok(_) => {}
            Err(e) => panic!("no output before ready: {e}"),
        }
    }
    hold::send(&mut socket, &Frame::Kill).unwrap();
    while !matches!(hold::receive(&mut socket), Ok(Frame::Exited(_)) | Err(_)) {}
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_looking_on_sees_and_types_but_the_window_keeps_the_terminal() {
    let dir = scratch("watch");
    let spec = shell_spec(&dir);
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut window = limited(socket);
    assert_eq!(hold::receive(&mut window).unwrap(), Frame::Size(40, 6));
    hold::send(
        &mut window,
        &Frame::Input(b"echo first-$((1+1))\n".to_vec()),
    )
    .unwrap();
    let seen = read_until(&mut window, "first-2");
    assert!(seen.contains("first-2"), "{seen}");

    // One looking on gets the size and what was printed, as a window does,
    // and the window is still the window.
    let mut watcher = limited(hold::watch(&id).expect("the watch socket"));
    assert_eq!(hold::receive(&mut watcher).unwrap(), Frame::Size(40, 6));
    let replay = match hold::receive(&mut watcher).unwrap() {
        Frame::Output(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        other => panic!("{other:?}"),
    };
    assert!(replay.contains("first-2"), "{replay}");

    // What it types runs, and both see the output.
    hold::send(
        &mut watcher,
        &Frame::Input(b"echo both-$((2+2))\n".to_vec()),
    )
    .unwrap();
    let seen = read_until(&mut watcher, "both-4");
    assert!(seen.contains("both-4"), "the watcher: {seen}");
    let seen = read_until(&mut window, "both-4");
    assert!(seen.contains("both-4"), "the window: {seen}");

    // Its resize and its kill are not obeyed: the grid is the window's.
    hold::send(&mut watcher, &Frame::Resize(20, 3)).unwrap();
    hold::send(&mut watcher, &Frame::Kill).unwrap();
    hold::send(&mut watcher, &Frame::Input(b"stty size\n".to_vec())).unwrap();
    let seen = read_until(&mut watcher, "6 40");
    assert!(seen.contains("6 40"), "{seen}");

    // The window's resize reaches it as a size.
    hold::send(&mut window, &Frame::Resize(50, 8)).unwrap();
    let told = loop {
        match hold::receive(&mut watcher) {
            Ok(Frame::Size(cols, rows)) => break Some((cols, rows)),
            Ok(_) => {}
            Err(_) => break None,
        }
    };
    assert_eq!(told, Some((50, 8)));

    // One that goes leaves the window as it was; a second can come.
    drop(watcher);
    let mut watcher = limited(hold::watch(&id).expect("again"));
    assert_eq!(hold::receive(&mut watcher).unwrap(), Frame::Size(50, 8));
    hold::send(
        &mut window,
        &Frame::Input(b"echo after-$((3+3))\n".to_vec()),
    )
    .unwrap();
    let seen = read_until(&mut window, "after-6");
    assert!(seen.contains("after-6"), "{seen}");

    // The window ends it; the watcher hears, and the watch socket goes.
    hold::send(&mut window, &Frame::Kill).unwrap();
    while !matches!(hold::receive(&mut window), Ok(Frame::Exited(_)) | Err(_)) {}
    while !matches!(hold::receive(&mut watcher), Ok(Frame::Exited(_)) | Err(_)) {}
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    assert!(wait_until(|| hold::watch(&id).is_err()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn one_looking_on_that_stops_reading_does_not_stop_the_window() {
    let dir = scratch("stalled");
    let spec = shell_spec(&dir);
    let helper = Path::new(env!("CARGO_BIN_EXE_crc"));
    let (id, socket) = hold::start(&dir, &spec, helper).expect("the helper starts");
    let mut window = limited(socket);
    assert_eq!(hold::receive(&mut window).unwrap(), Frame::Size(40, 6));
    // Connected, and never read from.
    let stalled = hold::watch(&id).expect("the watch socket");
    // Far more than a socket holds.
    hold::send(
        &mut window,
        &Frame::Input(b"i=0; while [ $i -lt 20000 ]; do echo line-$i-0123456789012345678901234567890123456789; i=$((i+1)); done; echo done-$((5+5))\n".to_vec()),
    )
    .unwrap();
    let started = Instant::now();
    let mut seen = String::new();
    while !seen.contains("done-10") && started.elapsed() < Duration::from_secs(60) {
        match hold::receive(&mut window) {
            Ok(Frame::Output(bytes)) => {
                seen.push_str(&String::from_utf8_lossy(&bytes));
                let keep = seen.len().saturating_sub(64);
                let cut = (keep..=seen.len())
                    .find(|i| seen.is_char_boundary(*i))
                    .unwrap_or(0);
                seen.drain(..cut);
            }
            Ok(_) => {}
            Err(e) => panic!("the window lost its output: {e}"),
        }
    }
    assert!(
        seen.contains("done-10"),
        "the window got to the end: {seen}"
    );
    drop(stalled);
    hold::send(&mut window, &Frame::Kill).unwrap();
    while !matches!(hold::receive(&mut window), Ok(Frame::Exited(_)) | Err(_)) {}
    assert!(wait_until(|| hold::live(&dir).is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}
