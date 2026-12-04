//! Flows run by the real binary, with a stand-in for the agents: what
//! happens to a run when its runner is killed, and when a person decides.

use crc::flow::state::{Event, Key, Run, RunStatus, Status};
use crc::flow::{runner, store::Store};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

const FLOW: &str = r#"
version = 1
name = "everything"

[inputs.task]
required = true

[[step]]
id = "plan"
kind = "agent"
role = "maker"
access = "read"
on_interrupt = "retry"
output = "plan"
prompt = """
FAKE json
{"summary": "{{inputs.task}}", "steps": [], "risks": []}"""

[[step]]
id = "quick"
kind = "shell"
needs = ["plan"]
worktree = "quick"
run = ["/bin/sh", "-c", "echo ran >> log"]

[[step]]
id = "slow"
kind = "shell"
needs = ["plan"]
worktree = "slow"
run = ["/bin/sh", "-c", "echo ran >> log; sleep 0.3; echo ended >> log"]

[[loop]]
id = "rounds"
needs = ["quick", "slow"]
max = 4
until = "steps.review.output.verdict == 'approve'"

[[loop.step]]
id = "review"
kind = "agent"
role = "checker"
different_provider_from = "plan"
access = "read"
worktree = "build"
output = "review"
prompt = "FAKE review 2"

[[loop.step]]
id = "fix"
kind = "agent"
role = "maker"
needs = ["review"]
when = "steps.review.output.verdict == 'change'"
access = "write"
worktree = "build"
prompt = "FAKE ok\n{{steps.review.output}}"

[[step]]
id = "approve"
kind = "human"
needs = ["rounds"]
prompt = "Keep {{steps.plan.output.summary}}?"

[[step]]
id = "keep"
kind = "shell"
needs = ["approve"]
worktree = "keep"
run = ["/bin/sh", "-c", "cat \"$CRC_FLOW_INPUTS/inputs/task\" > kept; echo ran >> log"]
artifacts = ["kept"]
"#;

struct Place {
    dir: PathBuf,
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Place {
    fn new(flow: &str) -> Place {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crc-flow-{}-{n}", std::process::id()));
        for part in ["repo", "config/crc"] {
            std::fs::create_dir_all(dir.join(part)).unwrap();
        }
        let dir = std::fs::canonicalize(dir).unwrap();
        let fake = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-agent.py");
        let profile = |id: &str, provider: &str| {
            format!(
                "[[profile]]\nid = \"{id}\"\nprovider = \"{provider}\"\nexecutable = {:?}\n\
                 config_dir = {:?}\nfolders = [{:?}]\n",
                fake,
                dir.join(id),
                dir.join("repo")
            )
        };
        let profiles = profile("one", "claude") + &profile("two", "codex");
        std::fs::write(dir.join("config/crc/profiles.toml"), profiles).unwrap();
        std::fs::write(dir.join("flow.toml"), flow).unwrap();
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
            place.git(args);
        }
        place
    }

    /// Runs Git in the person's own checkout.
    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("/usr/bin/git")
            .args(args)
            .current_dir(self.dir.join("repo"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {said}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// The folder the worktree `name` of a run is now.
    fn tree(&self, id: &str, name: &str) -> PathBuf {
        let generation = self.run(id).tree(name).generation;
        let notes = self.store().run_dir(id).join("trees");
        let note = std::fs::read_to_string(notes.join(format!("{name}-{generation}")));
        note.map(PathBuf::from).unwrap_or_default()
    }

    /// Runs `crc --flow args`, its runner to be killed at point `die`.
    fn crc(&self, args: &[&str], die: Option<u32>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_crc"));
        command
            .arg("--flow")
            .args(args)
            .current_dir(self.dir.join("repo"))
            .env("CRC_FLOWS_DIR", self.dir.join("flows"))
            .env("CRC_WORKTREES", self.dir.join("worktrees"))
            .env("XDG_CONFIG_HOME", self.dir.join("config"))
            .env_remove("CRC_FLOW_DIE_AT");
        if let Some(die) = die {
            command.env("CRC_FLOW_DIE_AT", die.to_string());
        }
        command.output().unwrap()
    }

    fn done(&self, args: &[&str]) {
        let output = self.crc(args, None);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {said}");
    }

    fn begin(&self, more: &[&str], die: Option<u32>) -> String {
        let args = [&["run", "../flow.toml"], more].concat();
        let output = self.crc(&args, die);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn everything(&self, die: Option<u32>) -> String {
        self.begin(
            &["task=dark mode", "--as", "maker=one", "--as", "checker=two"],
            die,
        )
    }

    fn store(&self) -> Store {
        Store::open(&self.dir.join("flows")).unwrap()
    }

    fn run(&self, id: &str) -> Run {
        self.store().load(id).unwrap().0
    }

    /// Waits until no runner works on the run and gives how it stands.
    fn rest(&self, id: &str) -> RunStatus {
        let store = self.store();
        let until = Instant::now() + Duration::from_secs(60);
        // A runner needs a moment to be there.
        let mut idle = 0;
        while idle < 10 {
            assert!(Instant::now() < until, "{:?}", self.run(id).places());
            std::thread::sleep(Duration::from_millis(50));
            let over = self.run(id).status() != RunStatus::Running;
            idle = match runner::is_active(&store, id) {
                true => 0,
                false if over => 10,
                false => idle + 1,
            };
        }
        self.run(id).status()
    }

    fn until(&self, id: &str, what: impl Fn(&Run) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        while !what(&self.run(id)) {
            assert!(Instant::now() < until, "{:?}", self.run(id).places());
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn log(&self, id: &str, tree: &str) -> String {
        std::fs::read_to_string(self.tree(id, tree).join("log")).unwrap_or_default()
    }

    /// Sees the run through as a person would, and checks that nothing in it
    /// ran that the events do not account for.
    fn see_through(&self, id: &str) {
        let mut turns = 0;
        loop {
            turns += 1;
            assert!(turns < 20, "{:?}", self.run(id).places());
            match self.rest(id) {
                RunStatus::Running | RunStatus::Paused => self.done(&["resume", id]),
                RunStatus::Waiting => self.done(&["approve", id, "approve"]),
                RunStatus::Succeeded => break,
                other => panic!("{other:?}"),
            }
        }
        let events: Vec<Event> = (self.store().events(id).unwrap())
            .into_iter()
            .map(|(_, event)| event)
            .collect();
        let mut starts: BTreeMap<Key, (u32, u32)> = BTreeMap::new();
        for event in &events {
            match event {
                Event::Started(key) => starts.entry(key.clone()).or_default().0 += 1,
                Event::Interrupted(key) => starts.entry(key.clone()).or_default().1 += 1,
                _ => {}
            }
        }
        for (key, (started, cut)) in &starts {
            assert_eq!(*started, cut + 1, "{key}: {events:?}");
        }
        let approvals = events.iter().filter(|e| matches!(e, Event::Approved(_)));
        assert_eq!(approvals.count(), 1);
        for tree in ["quick", "slow", "keep"] {
            // However often it was started: what was cut off is not built on.
            assert_eq!(self.log(id, tree).matches("ran").count(), 1, "{tree}");
        }
        let kept = self.tree(id, "keep").join("kept");
        assert_eq!(std::fs::read_to_string(kept).unwrap(), "dark mode");
        assert_eq!(self.git(&["status", "--porcelain"]), "");
        assert_eq!(
            self.git(&["branch", "--format=%(refname)"]),
            "refs/heads/main\n"
        );
    }
}

#[test]
fn a_flow_runs_to_its_gate_and_on() {
    let place = Place::new(FLOW);
    let id = place.everything(None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    let shown = String::from_utf8(place.crc(&["show", &id], None).stdout).unwrap();
    assert!(shown.contains("Keep dark mode?"), "{shown}");
    assert!(shown.contains("review#2: succeeded"), "{shown}");
    assert!(place.log(&id, "keep").is_empty());
    place.see_through(&id);
    assert!(
        !place
            .crc(&["approve", &id, "approve"], None)
            .status
            .success()
    );
}

/// Before and after each event it writes, up to the gate.
#[test]
fn a_run_survives_its_runner_killed_at_any_point() {
    let at = AtomicU32::new(0);
    let survived = AtomicU32::new(0);
    std::thread::scope(|scope| {
        for _ in 0..6 {
            scope.spawn(|| {
                loop {
                    let die = at.fetch_add(1, Ordering::Relaxed);
                    let place = Place::new(FLOW);
                    let id = place.everything(Some(die));
                    let cut = place.rest(&id) == RunStatus::Running;
                    place.see_through(&id);
                    if !cut {
                        // It got to the gate before its time came. Whoever
                        // comes after has nothing new to try.
                        return;
                    }
                    survived.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    assert!(survived.into_inner() >= 30);
}

#[test]
fn an_approval_survives_its_runner_killed_at_any_point() {
    for die in 0..6 {
        let place = Place::new(FLOW);
        let id = place.everything(None);
        assert_eq!(place.rest(&id), RunStatus::Waiting);
        // Whether the command saw its answer depends on when it died.
        place.crc(&["approve", &id, "approve"], Some(die));
        if place.rest(&id) == RunStatus::Waiting {
            // It was asked for, and the next runner sees to it.
            place.done(&["resume", &id]);
        }
        place.see_through(&id);
    }
}

const LONG: &str = r#"
version = 1
name = "long"

[[step]]
id = "wait"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "sleep 60 & echo $! > child; wait"]

[[step]]
id = "then"
kind = "shell"
needs = ["wait"]
worktree = "w"
run = ["/usr/bin/true"]
"#;

fn alive(pid: i32) -> bool {
    crc::platform::process_started(pid).is_some()
}

/// Waits for the step's child and gives its pid.
fn child(place: &Place, id: &str) -> i32 {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        let path = place.tree(id, "w").join("child");
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        if let Ok(pid) = text.trim().parse() {
            return pid;
        }
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn cancelling_stops_what_runs_and_starts_nothing() {
    let place = Place::new(LONG);
    let id = place.begin(&[], None);
    let pid = child(&place, &id);
    assert!(alive(pid));
    place.done(&["cancel", &id]);
    assert_eq!(place.rest(&id), RunStatus::Cancelled);
    assert!(!alive(pid));
    assert_eq!(
        place.run(&id).places()[&Key::new("then", 0)].status,
        Status::Pending
    );
    assert!(!place.crc(&["resume", &id, "wait"], None).status.success());
}

/// The step's own processes outlive a killed runner. The next one stops
/// them before anything is tried again.
#[test]
fn what_a_killed_runner_left_is_stopped() {
    let place = Place::new(LONG);
    let id = place.begin(&[], None);
    let pid = child(&place, &id);
    let store = place.store();
    let key = Key::new("wait", 0);
    let until = Instant::now() + Duration::from_secs(20);
    while store.process(&id, &key).unwrap().is_none() {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
    let step = store.process(&id, &key).unwrap().unwrap().0;
    // The step's parent is the runner, and no one else's process.
    let parent = Command::new("/bin/ps")
        .args(["-o", "ppid=", "-p", &step.to_string()])
        .output()
        .unwrap();
    let runner: i32 = String::from_utf8(parent.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(runner > 1);
    assert!(crc::platform::send_signal(runner, crc::process::SIGKILL));
    assert_eq!(place.rest(&id), RunStatus::Running);
    assert!(alive(pid), "nobody has stopped it yet");
    let shown = String::from_utf8(place.crc(&["show", &id], None).stdout).unwrap();
    assert!(shown.contains("cut off"), "{shown}");
    place.done(&["cancel", &id]);
    assert_eq!(place.rest(&id), RunStatus::Cancelled);
    place.until(&id, |_| !alive(pid));
}

#[test]
fn roles_are_bound_by_the_person_and_only_as_the_flow_allows() {
    let place = Place::new(FLOW);
    let refused = |more: &[&str]| {
        let args = [&["run", "../flow.toml", "task=x"], more].concat();
        let output = place.crc(&args, None);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    assert!(refused(&[]).contains("who is the maker"));
    assert!(refused(&["--as", "maker=one"]).contains("who is the checker"));
    let same = refused(&["--as", "maker=one", "--as", "checker=one"]);
    assert!(same.contains("different providers"), "{same}");
    let both = ["--as", "maker=one", "--as", "checker=two"];
    assert!(refused(&[&both[..], &["--as", "boss=one"]].concat()).contains("no role called boss"));
    assert!(refused(&[&both[..], &["--repo", "/"]].concat()).contains("may not work on"));
    assert!(place.store().list().unwrap().is_empty());
}

const CHECKED: &str = r#"
version = 1
name = "checked"

[[step]]
id = "make"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "echo two >> file; echo new > added"]

[[step]]
id = "check"
kind = "shell"
needs = ["make"]
worktree = "w"
run = ["/bin/sh", "-c", "grep -q two file && test -f added"]
verifies = "tests"

[[step]]
id = "keep"
kind = "human"
needs = ["check"]
requires_fresh = ["check"]
prompt = "Keep it?"
"#;

#[test]
fn what_is_approved_is_what_was_checked() {
    let place = Place::new(CHECKED);
    // Neither of these is part of the run.
    std::fs::write(place.dir.join("repo/mine"), "not committed").unwrap();
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    let tree = place.tree(&id, "w");
    assert!(!tree.join("mine").exists());
    assert_eq!(place.git(&["show", "HEAD:file"]), "one\n");
    let mine = std::fs::read_to_string(place.dir.join("repo/file")).unwrap();
    assert_eq!(mine, "one\n");

    std::fs::write(tree.join("added"), "edited since\n").unwrap();
    let refused = place.crc(&["approve", &id, "keep"], None);
    let said = String::from_utf8(refused.stderr).unwrap();
    assert!(
        !refused.status.success() && said.contains("changed since check ran"),
        "{said}"
    );
    assert_eq!(place.rest(&id), RunStatus::Waiting);

    std::fs::write(tree.join("added"), "new\n").unwrap();
    place.done(&["approve", &id, "keep"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    // The snapshot has them, under no branch.
    let commit = place.run(&id).tree("w").files.unwrap().commit;
    assert_eq!(place.git(&["show", &format!("{commit}:added")]), "new\n");
    assert_eq!(
        place.git(&["branch", "--format=%(refname)"]),
        "refs/heads/main\n"
    );
}

const SAYS: &str = r#"
version = 1
name = "says"

[inputs.a]
required = true

[inputs.b]
required = true

[[step]]
id = "print"
kind = "shell"
run = ["/bin/sh", "-c", "cd $CRC_FLOW_INPUTS/inputs; echo out $(cat a)$(cat b); echo err >&2"]

[[step]]
id = "say"
kind = "agent"
role = "maker"
access = "read"
output = "plan"
prompt = """
FAKE json
{"summary": "it is {{inputs.a}}{{inputs.b}}", "steps": [], "risks": []}"""
"#;

/// Nothing a command printed or an agent said is on disk as it was, if it
/// looks like a credential.
#[test]
fn credentials_are_not_kept() {
    let token = "ghp_".to_owned() + &"a1B2".repeat(9);
    let place = Place::new(SAYS);
    let who = ["--as", "maker=two"];
    let whole = format!("a={token}");
    let refused = place.crc(
        &[&["run", "../flow.toml", &whole, "b=x"], &who[..]].concat(),
        None,
    );
    let said = String::from_utf8(refused.stderr).unwrap();
    assert!(
        !refused.status.success() && said.contains("a credential"),
        "{said}"
    );

    // In halves, which nobody can know.
    let (a, b) = (format!("a={}", &token[..9]), format!("b={}", &token[9..]));
    let id = place.begin(&[&[a.as_str(), b.as_str()], &who[..]].concat(), None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let log = place.crc(&["log", &id, "print"], None);
    assert_eq!(
        String::from_utf8(log.stdout).unwrap(),
        "out [removed]\nerr\n"
    );
    let output = place.run(&id).places()[&Key::new("say", 0)].output.clone();
    let summary = output.unwrap().get("summary").unwrap().as_text().unwrap();
    assert_eq!(summary, "it is [removed]");

    let mut left = vec![place.dir.join("flows")];
    while let Some(path) = left.pop() {
        if path.is_dir() {
            left.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
        } else {
            let bytes = std::fs::read(&path).unwrap();
            let found = bytes.windows(token.len()).any(|w| w == token.as_bytes());
            assert!(!found, "{}", path.display());
        }
    }
}

/// A step that could write there, or have crc do it, could approve itself.
#[test]
fn a_command_cannot_reach_the_runs() {
    let place = Place::new("");
    let flows = place.dir.join("flows");
    let script = format!(
        "db='{flows}/flows.db'; echo began > log; \
         cat \"$db\" > /dev/null && echo read >> log; \
         echo x >> \"$db\" && echo wrote >> log; \
         CRC_FLOWS_DIR='{flows}' '{crc}' --flow list && echo listed >> log; \
         echo ended >> log",
        flows = flows.display(),
        crc = env!("CARGO_BIN_EXE_crc"),
    );
    let flow = format!(
        "version = 1\nname = \"out\"\n[[step]]\nid = \"try\"\nkind = \"shell\"\n\
         worktree = \"w\"\nrun = [\"/bin/sh\", \"-c\", {script:?}]\n"
    );
    std::fs::write(place.dir.join("flow.toml"), flow).unwrap();
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    assert_eq!(place.log(&id, "w"), "began\nended\n");
    // The same, with nothing around it.
    assert!(flows.join("flows.db").is_file());
    assert!(place.crc(&["list"], None).status.success());
}

/// A run goes on as the account it began with, or not at all.
#[test]
fn a_profile_that_changed_is_not_used() {
    let place = Place::new(FLOW);
    let id = place.everything(Some(0));
    assert_eq!(place.rest(&id), RunStatus::Running);
    let path = place.dir.join("config/crc/profiles.toml");
    let text = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, text.replacen("/one\"", "/other\"", 1)).unwrap();
    place.done(&["resume", &id]);
    let status = place.rest(&id);
    assert!(
        matches!(&status, RunStatus::Failed(why) if why.contains("not what it was")),
        "{status:?}"
    );
}
