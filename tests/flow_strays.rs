//! What a killed runner left running is stopped at a launch, by the real
//! binary, and what a runner that is there works on is not.

use crc::flow::state::{Key, RunStatus};
use crc::flow::{api, runner, store::Store};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

const LONG: &str = r#"
version = 1
name = "long"

[[step]]
id = "wait"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "sleep 60 & echo $! > child; wait"]
"#;

/// The flow of the test, from the repository: one the person wrote.
const OWN: &str = "../config/crc/flows/flow.toml";

struct Place {
    dir: PathBuf,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Place {
    fn new() -> Place {
        let dir = std::env::temp_dir().join(format!("crc-flow-strays-{}", std::process::id()));
        for part in ["repo", "config/crc/flows"] {
            std::fs::create_dir_all(dir.join(part)).unwrap();
        }
        let dir = std::fs::canonicalize(dir).unwrap();
        std::fs::write(dir.join("repo").join(OWN), LONG).unwrap();
        std::fs::write(dir.join("repo/file"), "one\n").unwrap();
        let place = Place { dir };
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Sample"],
            &["config", "user.email", "sample@example.com"],
            // A key to touch would hold the test up.
            &["config", "commit.gpgsign", "false"],
            &["add", "."],
            &["commit", "-qm", "one"],
        ] {
            let output = Command::new("/usr/bin/git")
                .args(args)
                .current_dir(place.dir.join("repo"))
                .output()
                .unwrap();
            assert!(output.status.success(), "{args:?}");
        }
        place
    }

    fn flows(&self) -> PathBuf {
        self.dir.join("flows")
    }

    fn begin(&self) -> String {
        let output = Command::new(env!("CARGO_BIN_EXE_crc"))
            .args(["--flow", "run", OWN])
            .current_dir(self.dir.join("repo"))
            .env("CRC_FLOWS_DIR", self.flows())
            .env("CRC_WORKTREES", self.dir.join("worktrees"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env_remove("CRC_FLOW_DIE_AT")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

fn alive(pid: i32) -> bool {
    crc::platform::process_started(pid).is_some()
}

fn until(what: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(20);
    while !what() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The process whose child `pid` is.
fn parent(pid: i32) -> i32 {
    let output = Command::new("/bin/ps")
        .args(["-o", "ppid=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8(output.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

/// The pid the step's child wrote down, once it did.
fn child(store: &Store, id: &str) -> i32 {
    let written = || {
        let generation = store.load(id).ok()?.0.tree("w").generation;
        let note = store.run_dir(id).join(format!("trees/w-{generation}"));
        let tree = PathBuf::from(std::fs::read_to_string(note).ok()?);
        let text = std::fs::read_to_string(tree.join("child")).ok()?;
        text.trim().parse().ok()
    };
    until(|| written().is_some());
    written().unwrap()
}

#[test]
fn what_a_killed_runner_left_is_stopped_at_a_launch() {
    let place = Place::new();
    let id = place.begin();
    let store = Store::open(&place.flows()).unwrap();
    let key = Key::new("wait", 0);
    let pid = child(&store, &id);
    until(|| store.process(&id, &key).unwrap().is_some());
    let (step, _) = store.process(&id, &key).unwrap().unwrap();

    // Its runner is there.
    api::stop_strays(&place.flows()).unwrap();
    assert!(alive(pid) && alive(step));
    assert!(runner::is_active(&store, &id));

    let runner = parent(step);
    assert!(runner > 1);
    assert!(crc::platform::send_signal(runner, crc::process::SIGKILL));
    until(|| !runner::is_active(&store, &id));
    assert!(alive(pid), "nobody has stopped it yet");
    let events = store.events(&id).unwrap().len();

    api::stop_strays(&place.flows()).unwrap();
    until(|| !alive(pid) && !alive(step));
    // Nothing was written: it is still cut off for a person to see.
    assert_eq!(store.events(&id).unwrap().len(), events);
    assert_eq!(store.load(&id).unwrap().0.status(), RunStatus::Running);
}
