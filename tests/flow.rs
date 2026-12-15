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

/// The flow of a test, from the repository: one the person wrote.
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
    fn new(flow: &str) -> Place {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let n = MADE.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("crc-flow-{}-{n}", std::process::id()));
        for part in ["repo", "config/crc/flows"] {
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
        let profiles =
            profile("one", "claude") + "wider_sandbox = true\n" + &profile("two", "codex");
        std::fs::write(dir.join("config/crc/profiles.toml"), profiles).unwrap();
        std::fs::write(dir.join("repo").join(OWN), flow).unwrap();
        std::fs::write(dir.join("repo/file"), "one\n").unwrap();
        let place = Place { dir };
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.name", "Sample"],
            &["config", "user.email", "sample@example.com"],
            // A key to touch would hold the test up.
            &["config", "commit.gpgsign", "false"],
            // What the person ignores everywhere would not be new here.
            &["config", "core.excludesFile", "/dev/null"],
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
            // Not the person's own settings, which a machine without them
            // would not have: what this sees is what CI sees.
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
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
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env_remove("CRC_FLOW_DIE_AT");
        let path = std::env::var("PATH").unwrap_or_default();
        // For a stand-in of gh, where a test has one.
        command.env("PATH", format!("{}:{path}", self.dir.join("bin").display()));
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
        let args = [&["run", OWN], more].concat();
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
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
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
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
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

/// A person allows one more pass, beyond the passes and the agent runs the
/// flow has, whenever the runner that does it is killed.
#[test]
fn a_loop_out_of_passes_asks_and_goes_on() {
    let flow = FLOW
        .replace("max = 4", "max = 1\non_exhausted = \"ask\"")
        .replace(
            "name = \"everything\"",
            "name = \"everything\"\n[limits]\nagent_runs = 2",
        );
    for die in [None, Some(0), Some(1), Some(2), Some(5)] {
        let place = Place::new(&flow);
        let id = place.everything(None);
        assert_eq!(place.rest(&id), RunStatus::Waiting);
        let fix = Key::new("fix", 1);
        assert_eq!(place.run(&id).places()[&fix].status, Status::Pending);
        let shown = String::from_utf8(place.crc(&["show", &id], None).stdout).unwrap();
        for command in ["more", "take", "reject"] {
            let line = format!("crc --flow {command} {id} rounds");
            assert!(shown.contains(&line), "{shown}");
        }
        let more = place.crc(&["more", &id, "rounds"], die);
        assert!(die.is_some() || more.status.success());
        if !place.run(&id).asking().is_empty() {
            // It was asked for, and the next runner sees to it.
            place.rest(&id);
            place.done(&["resume", &id]);
        }
        place.see_through(&id);
        let run = place.run(&id);
        assert_eq!(run.places()[&fix].status, Status::Succeeded);
        let last = Key::new("review", 2);
        assert_eq!(run.places()[&last].status, Status::Succeeded);
        assert!(!run.places().contains_key(&Key::new("review", 3)));
    }

    let place = Place::new(&flow);
    let id = place.everything(None);
    place.rest(&id);
    place.done(&["reject", &id, "rounds", "enough"]);
    let ended = place.rest(&id);
    assert!(
        matches!(&ended, RunStatus::Failed(why) if why.contains("enough")),
        "{ended:?}"
    );

    let place = Place::new(&flow);
    let id = place.everything(None);
    place.rest(&id);
    place.done(&["take", &id, "rounds"]);
    place.see_through(&id);
    let run = place.run(&id);
    assert_eq!(run.places()[&Key::new("fix", 1)].status, Status::Skipped);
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
        let args = [&["run", OWN, "task=x"], more].concat();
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
fn a_clean_check_sees_the_proposal_without_the_builders_ignored_files() {
    let flow = CHECKED
        .replace(
            "echo new > added",
            "echo new > added; echo cache > .gitignore; echo stale > cache",
        )
        .replace("test -f added", "test -f added && test ! -e cache")
        .replace("verifies =", "clean = true\nverifies =");
    let place = Place::new(&flow);
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    assert!(place.tree(&id, "w").join("cache").is_file());
}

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

/// A flow that came with a repository is shown before it runs, and again
/// when it is another.
#[test]
fn a_flow_from_elsewhere_runs_once_agreed_to() {
    let flow = "version = 1\nname = \"theirs\"\n[[step]]\nid = \"a\"\nkind = \"shell\"\n\
                run = [\"/bin/echo\", \"one\\u202Etwo\"]\n";
    let place = Place::new(flow);
    let file = place.dir.join("repo/theirs.toml");
    // A link from where one's own are does not make it one's own.
    let link = place.dir.join("repo").join(OWN);
    std::fs::remove_file(&link).unwrap();
    std::os::unix::fs::symlink(&file, &link).unwrap();
    std::fs::write(&file, flow).unwrap();
    let refused = |args: &[&str]| {
        let output = place.crc(args, None);
        assert!(!output.status.success(), "{args:?}");
        assert!(place.store().list().unwrap().is_empty());
        String::from_utf8(output.stderr).unwrap()
    };
    // Nobody agrees to what they were not shown.
    let said = refused(&["trust", "theirs.toml"]);
    assert!(
        said.contains("\"/bin/echo\", \"one\\u{202e}two\""),
        "{said}"
    );
    refused(&["run", "theirs.toml"]);
    refused(&["run", OWN]);

    // Another by the time they agree.
    std::fs::write(&file, flow.replace("one", "three")).unwrap();
    assert!(refused(&["trust", "theirs.toml"]).contains("three"));
    place.done(&["trust", "theirs.toml"]);
    std::fs::write(&file, flow.replace("one", "four")).unwrap();
    assert!(refused(&["run", "theirs.toml"]).contains("four"));

    std::fs::write(&file, flow.replace("one", "three")).unwrap();
    let output = place.crc(&["run", "theirs.toml"], None);
    let id = String::from_utf8(output.stdout).unwrap();
    assert_eq!(place.rest(id.trim()), RunStatus::Succeeded);
}

const TOLD: &str = r#"
version = 1
name = "told"

[[step]]
id = "change"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "for f in AGENTS.md CLAUDE.md docs/style.md; do echo planted > $f; done"]

[[step]]
id = "one"
kind = "agent"
role = "one"
needs = ["change"]
access = "read"
worktree = "w"
prompt = "FAKE told"

[[step]]
id = "two"
kind = "agent"
role = "two"
needs = ["change"]
access = "read"
worktree = "w"
prompt = "FAKE told"
"#;

/// An agent is told what the repository said when the run began, whatever
/// was written there since, and both providers are told the same.
#[test]
fn agents_are_told_what_the_first_commit_says() {
    let place = Place::new(TOLD);
    let repo = place.dir.join("repo");
    std::fs::create_dir(repo.join("docs")).unwrap();
    std::fs::write(place.dir.join("outside.md"), "from outside\n").unwrap();
    std::fs::write(
        repo.join("AGENTS.md"),
        "Use tabs.\n@docs/style.md\n@../outside.md\n@missing.md\n",
    )
    .unwrap();
    std::fs::write(repo.join("docs/style.md"), "Short names.\n@../AGENTS.md\n").unwrap();
    std::os::unix::fs::symlink("AGENTS.md", repo.join("CLAUDE.md")).unwrap();
    place.git(&["add", "."]);
    place.git(&["commit", "-qm", "rules"]);
    // Not committed, so not said.
    std::fs::write(repo.join("docs/style.md"), "Not yet.\n").unwrap();

    let id = place.begin(&["--as", "one=one", "--as", "two=two"], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let run = place.run(&id);
    let told = |step: &str| {
        let output = run.places()[&Key::new(step, 0)].output.clone().unwrap();
        output.as_str().unwrap().to_owned()
    };
    let one = told("one");
    assert_eq!(one, told("two"));
    for said in ["Use tabs.", "Short names."] {
        assert_eq!(one.matches(said).count(), 1, "{one}");
    }
    for not in ["planted", "from outside", "Not yet"] {
        assert!(!one.contains(not), "{not}: {one}");
    }
    assert!(one.ends_with("--- Your task ---\nFAKE told"), "{one}");
}

/// What an agent did is listed, and neither what its commands printed nor a
/// credential in one.
#[test]
fn what_agents_do_is_kept_without_what_they_saw() {
    let token = "ghp_".to_owned() + &"a1B2".repeat(9);
    let step = |id: &str| {
        format!(
            "[[step]]\nid = \"{id}\"\nkind = \"agent\"\nrole = \"{id}\"\naccess = \"write\"\n\
             worktree = \"{id}\"\nprompt = \"FAKE acts\\ncurl {token}\"\n"
        )
    };
    let flow = format!(
        "version = 1\nname = \"acts\"\n{}{}",
        step("one"),
        step("two")
    );
    let place = Place::new(&flow);
    let id = place.begin(&["--as", "one=one", "--as", "two=two"], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    for (step, said) in [
        ("one", "Edit file\nBash curl [removed] (failed)\n"),
        (
            "two",
            "file_change file\ncommand_execution curl [removed] (exit code 3)\n",
        ),
    ] {
        let log = place.crc(&["log", &id, step], None);
        assert_eq!(String::from_utf8(log.stdout).unwrap(), said);
    }
    let logs = place.store().run_dir(&id).join("logs");
    for log in std::fs::read_dir(logs).unwrap() {
        let text = std::fs::read_to_string(log.unwrap().path()).unwrap();
        assert!(!text.contains("secret output") && !text.contains("ghp_"));
    }
}

#[test]
fn what_a_reviewer_found_is_shown() {
    let flow = r#"
version = 1
name = "found"
[[step]]
id = "look"
kind = "agent"
role = "checker"
access = "read"
output = "review"
prompt = '''
FAKE json
{"verdict": "change", "summary": "Close, but\nnot yet.", "findings": [{"severity": "high", "file": "notes.py", "line": 27, "problem": "It matches too much."}]}'''
"#;
    let place = Place::new(flow);
    let id = place.begin(&["--as", "checker=two"], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let shown = place.shown(&id);
    let said = "  look: succeeded\n    change: Close, but not yet.\n\
                \x20   - high, notes.py:27: It matches too much.\n";
    assert!(shown.contains(said), "{shown}");
}

/// Also one that only reads has somewhere for what its tests write, which
/// nobody else has, and which goes with it.
#[test]
fn each_agent_has_a_temporary_folder_of_its_own() {
    let step = |id: &str| {
        format!(
            "[[step]]\nid = \"{id}\"\nkind = \"agent\"\nrole = \"{id}\"\naccess = \"read\"\n\
             prompt = \"FAKE temp\"\n"
        )
    };
    let flow = format!(
        "version = 1\nname = \"temp\"\n{}{}",
        step("one"),
        step("two")
    );
    let place = Place::new(&flow);
    let id = place.begin(&["--as", "one=one", "--as", "two=two"], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let run = place.run(&id);
    let left = ["one", "two"].map(|step| {
        let output = run.places()[&Key::new(step, 0)].output.clone().unwrap();
        PathBuf::from(output.as_str().unwrap())
    });
    assert_ne!(left[0], left[1]);
    for path in left {
        assert!(path.starts_with("/private/tmp"), "{}", path.display());
        assert!(!path.parent().unwrap().exists(), "{}", path.display());
    }
}

const PARTS: &str = r#"
version = 1
name = "parts"

[[step]]
id = "one"
kind = "shell"
worktree = "one"
run = ["/bin/sh", "-c", "echo one > one; sed -i '' 's/^a$/A/' shared"]

[[step]]
id = "two"
kind = "shell"
worktree = "two"
run = ["/bin/sh", "-c", "echo two > two; sed -i '' 's/^e$/E/' shared; rm file"]

[[step]]
id = "both"
kind = "git"
do = "integrate"
needs = ["one", "two"]
from = ["one", "two"]
worktree = "both"

[[step]]
id = "test"
kind = "shell"
needs = ["both"]
worktree = "both"
run = ["/bin/sh", "-c", "cat one two shared | tr '\\n' ' ' > seen; test ! -e file"]
verifies = "tests"
"#;

fn in_parts(flow: &str) -> Place {
    let place = Place::new(flow);
    std::fs::write(place.dir.join("repo/shared"), "a\nb\nc\nd\ne\n").unwrap();
    place.git(&["add", "."]);
    place.git(&["commit", "-qm", "shared"]);
    place
}

#[test]
fn what_was_done_apart_is_put_together() {
    let place = in_parts(PARTS);
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let seen = std::fs::read_to_string(place.tree(&id, "both").join("seen")).unwrap();
    assert_eq!(seen, "one two A b c d E ");
    let output = place.run(&id).places()[&Key::new("both", 0)].output.clone();
    let said = crc::json::compact(&output.unwrap());
    assert_eq!(said, r#"{"changed_by_several":["shared"]}"#);
    // Where each was is as it was left.
    assert!(!place.tree(&id, "one").join("two").exists());

    // Nobody chooses between two that disagree.
    let place = in_parts(&PARTS.replace("s/^e$/E/", "s/^a$/Z/"));
    let id = place.begin(&[], None);
    let failed = place.rest(&id);
    assert!(
        matches!(&failed, RunStatus::Failed(why) if why.contains("shared (one and two)")),
        "{failed:?}"
    );
    assert_eq!(place.git(&["status", "--porcelain"]), "");
    for (tree, has) in [("one", "A\n"), ("two", "Z\n")] {
        let shared = std::fs::read_to_string(place.tree(&id, tree).join("shared")).unwrap();
        assert!(shared.starts_with(has), "{tree}: {shared}");
    }
}

/// Killed at any point, it goes on by itself where it was cut off in putting
/// them together.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
fn putting_together_survives_its_runner() {
    for die in 0..14 {
        let place = in_parts(PARTS);
        let id = place.begin(&[], Some(die));
        for _ in 0..10 {
            match place.rest(&id) {
                RunStatus::Succeeded => break,
                RunStatus::Running | RunStatus::Paused => place.done(&["resume", &id]),
                other => panic!("{die}: {other:?}"),
            }
        }
        assert_eq!(place.run(&id).status(), RunStatus::Succeeded, "{die}");
        let seen = std::fs::read_to_string(place.tree(&id, "both").join("seen")).unwrap();
        assert_eq!(seen, "one two A b c d E ", "{die}");
    }
}

/// The folders made for runs, and the snapshots kept for them.
fn kept(place: &Place) -> (usize, String) {
    let homes = std::fs::read_dir(place.dir.join("worktrees")).unwrap();
    let folders = homes.flat_map(|home| std::fs::read_dir(home.unwrap().path()).unwrap());
    let refs = place.git(&["for-each-ref", "refs/crc"]);
    (folders.count(), refs)
}

#[test]
fn a_run_is_removed_and_its_work_only_when_said() {
    let place = shipping();
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    let refused = |args: &[&str], said: &str| {
        let output = place.crc(args, None);
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!output.status.success() && error.contains(said), "{error}");
        assert!(kept(&place).0 > 0 && !kept(&place).1.is_empty());
        assert_eq!(place.store().list().unwrap().len(), 1);
    };
    refused(&["remove", &id], "not over");
    refused(&["remove", &id, "--discard"], "not over");
    place.done(&["approve", &id, "commit"]);
    place.rest(&id);
    place.done(&["reject", &id, "push"]);
    place.rest(&id);

    // All of it is on the branch, until someone goes on in the folder.
    let added = place.tree(&id, "w").join("added");
    std::fs::write(&added, "more\n").unwrap();
    refused(&["remove", &id], "in no commit");
    // The page's button does the same, and never throws the work away.
    use crc::flow::api::{self, RunAct};
    let page = api::page(&place.dir.join("flows"), &id, None).unwrap();
    let remove = page.next.iter().find(|n| n.act == RunAct::Remove);
    let remove = remove.expect("an ended run can be removed from its page");
    assert_eq!(remove.command, format!("crc --flow remove {id}"));
    let refused = api::act(&place.store(), &id, &remove.act).unwrap_err();
    assert!(refused.why.contains("in no commit"), "{refused:?}");
    // Throwing it away is a press of its own, offered then.
    let instead = refused.instead.expect("a way to throw the work away");
    assert_eq!(instead.act, RunAct::Discard);
    assert_eq!(instead.command, format!("crc --flow remove {id} --discard"));
    assert!(!page.next.iter().any(|n| n.act == RunAct::Discard));
    assert!(added.exists());
    assert_eq!(place.store().list().unwrap().len(), 1);
    std::fs::write(&added, "new\n").unwrap();
    // Where its worktrees are is the command's, not this test's.
    place.done(&["remove", &id]);
    assert_eq!(kept(&place), (0, String::new()));
    assert!(place.store().list().unwrap().is_empty());
    assert!(!place.dir.join("flows/runs").join(&id).exists());
    assert_eq!(place.branches("repo"), [shipped(&id)]);
    assert_eq!(place.git(&["worktree", "list"]).lines().count(), 1);

    // Work that was never committed, beside another run's.
    let place = in_parts(PARTS);
    let other = place.begin(&[], None);
    assert_eq!(place.rest(&other), RunStatus::Succeeded);
    let one = kept(&place);
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let output = place.crc(&["remove", &id], None);
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains("--discard")
    );
    place.done(&["remove", &id, "--discard"]);
    assert_eq!(kept(&place), one);
    assert!(place.tree(&other, "both").join("seen").exists());
}

/// Nothing a command printed or an agent said is on disk as it was, if it
/// looks like a credential.
#[test]
fn credentials_are_not_kept() {
    let token = "ghp_".to_owned() + &"a1B2".repeat(9);
    let place = Place::new(SAYS);
    let who = ["--as", "maker=two"];
    let whole = format!("a={token}");
    let refused = place.crc(&[&["run", OWN, &whole, "b=x"], &who[..]].concat(), None);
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
    // Two pipes, so in either order.
    let log = String::from_utf8(log.stdout).unwrap();
    let mut lines: Vec<&str> = log.lines().collect();
    lines.sort();
    assert_eq!(lines, ["err", "out [removed]"]);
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

const SHIP: &str = r#"
version = 1
name = "ship"

[[step]]
id = "make"
kind = "shell"
worktree = "w"
run = ["/bin/sh", "-c", "echo two >> file; echo new > added; echo x > .env"]

[[step]]
id = "check"
kind = "shell"
needs = ["make"]
worktree = "w"
run = ["/usr/bin/grep", "-q", "two", "file"]
verifies = "tests"

[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["check"]
worktree = "w"
requires_fresh = ["check"]
message = "feat: add two\n\nWith a body."

[[step]]
id = "push"
kind = "git"
do = "push"
needs = ["commit"]
commit = "commit"

[[step]]
id = "pr"
kind = "git"
do = "open-pr"
needs = ["push"]
push = "push"
title = "Add two"
body = "It is added."
"#;

/// A stand-in for gh: who is signed in is in `who`, and what it opened in
/// `opened`, both beside it.
const GH: &str = r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
case "$1 $2" in
"api user") cat who ;;
"pr list")
  head=; state=open; prev=
  for a in "$@"; do
    case "$prev" in --head) head=$a ;; --state) state=$a ;; esac
    prev=$a
  done
  out=
  [ -f fork ] && out='{"url":"https://github.com/stranger/thing/pull/9","headRefName":"'$head'","isCrossRepository":true}'
  if [ -f opened ] && { [ "$state" = all ] || [ ! -f closed ]; }; then
    ours='{"url":"https://github.com/sample/thing/pull/1","headRefName":"'$head'","isCrossRepository":false}'
    out=${out:+$out,}$ours
  fi
  echo "[$out]" ;;
"pr create") printf '%s\n' "$@" >> opened; echo https://github.com/sample/thing/pull/1 ;;
*) echo "not expected: $*" >&2; exit 1 ;;
esac
"#;

/// A place with a remote that says it is on GitHub and is a folder here.
fn shipping() -> Place {
    shipping_by(SHIP)
}

fn shipping_by(flow: &str) -> Place {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new(flow);
    let remote = place.dir.join("remote.git");
    let remote = remote.to_str().unwrap();
    let github = "https://github.com/sample/thing.git";
    place.git(&["init", "-q", "--bare", "-b", "main", remote]);
    place.git(&["remote", "add", "origin", github]);
    place.git(&["config", &format!("url.{remote}.insteadOf"), github]);
    place.git(&["push", "-q", "origin", "main"]);
    place.git(&["remote", "set-head", "origin", "main"]);
    // Hooks that would show.
    for hook in [
        "pre-commit",
        "commit-msg",
        "pre-push",
        "reference-transaction",
    ] {
        let path = place.dir.join("repo/.git/hooks").join(hook);
        std::fs::write(
            &path,
            format!("#!/bin/sh\ntouch '{}/hooked'\n", place.dir.display()),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let bin = place.dir.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("gh"), GH).unwrap();
    std::fs::set_permissions(bin.join("gh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(bin.join("who"), "someone\n").unwrap();
    place
}

/// The branch run `id` of [`SHIP`] commits on.
fn shipped(id: &str) -> String {
    let branch = crc::flow::deed::branch_name("feat: add two", id);
    assert!(branch.starts_with("flow/feat-add-two-"), "{branch}");
    branch
}

impl Place {
    fn shown(&self, id: &str) -> String {
        String::from_utf8(self.crc(&["show", id], None).stdout).unwrap()
    }

    /// The branches of the repository `dir`, but main.
    fn branches(&self, dir: &str) -> Vec<String> {
        let dir = self.dir.join(dir);
        let said = self.git(&[
            "-C",
            dir.to_str().unwrap(),
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads",
        ]);
        let names = said.lines().filter(|b| *b != "main");
        names.map(str::to_owned).collect()
    }
}

#[test]
fn it_commits_pushes_and_opens_what_was_approved_and_no_more() {
    let place = shipping();
    let id = place.begin(&[], None);
    let branch = shipped(&id);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    assert!(place.branches("repo").is_empty());
    let shown = place.shown(&id);
    for said in [
        "2 file(s)",
        "A added",
        "M file",
        "feat: add two",
        ".env is not in it",
        &branch,
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }

    // Not for files that nobody checked.
    let tree = place.tree(&id, "w");
    std::fs::write(tree.join("added"), "other").unwrap();
    assert!(
        !place
            .crc(&["approve", &id, "commit"], None)
            .status
            .success()
    );
    std::fs::write(tree.join("added"), "new\n").unwrap();
    place.done(&["approve", &id, "commit"]);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    assert_eq!(place.branches("repo"), std::slice::from_ref(&branch));
    assert_eq!(place.git(&["show", &format!("{branch}:added")]), "new\n");
    assert_eq!(
        place
            .git(&["log", "--format=%an|%B", "main..", &branch, "-1"])
            .trim(),
        "Sample|feat: add two\n\nWith a body."
    );
    assert_eq!(
        place.git(&["rev-parse", &format!("{branch}^")]),
        place.git(&["rev-parse", "main"])
    );
    assert!(
        !place
            .git(&["ls-tree", "--name-only", &branch])
            .contains(".env")
    );
    assert_eq!(place.git(&["status", "--porcelain"]), "");
    assert!(place.branches("remote.git").is_empty(), "pushed by itself");

    // Not to somewhere else than was said.
    assert!(place.shown(&id).contains("remote.git"));
    let other = place.dir.join("other.git");
    place.git(&["init", "-q", "--bare", other.to_str().unwrap()]);
    place.git(&["config", "remote.origin.pushurl", other.to_str().unwrap()]);
    place.done(&["approve", &id, "push"]);
    let failed = place.rest(&id);
    assert!(
        matches!(&failed, RunStatus::Failed(why) if why.contains("any more")),
        "{failed:?}"
    );
    assert!(place.branches("other.git").is_empty());
    place.git(&["config", "--unset", "remote.origin.pushurl"]);
    place.done(&["resume", &id, "push"]);
    assert_eq!(place.rest(&id), RunStatus::Waiting, "a yes is for one try");
    place.done(&["approve", &id, "push"]);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    assert_eq!(place.branches("remote.git"), std::slice::from_ref(&branch));

    // Nor as someone else.
    let opened = place.dir.join("bin/opened");
    let shown = place.shown(&id);
    assert!(
        shown.contains("github.com/sample/thing as someone") && shown.contains("into main"),
        "{shown}"
    );
    std::fs::write(place.dir.join("bin/who"), "another\n").unwrap();
    place.done(&["approve", &id, "pr"]);
    let failed = place.rest(&id);
    assert!(
        matches!(&failed, RunStatus::Failed(why) if why.contains("as another now")),
        "{failed:?}"
    );
    assert!(!opened.exists());
    std::fs::write(place.dir.join("bin/who"), "someone\n").unwrap();
    place.done(&["resume", &id, "pr"]);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    place.done(&["approve", &id, "pr"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    assert!(
        place
            .shown(&id)
            .contains("https://github.com/sample/thing/pull/1")
    );
    let asked = std::fs::read_to_string(&opened).unwrap();
    assert!(
        asked.contains(&branch) && asked.contains("It is added."),
        "{asked}"
    );
    assert!(!place.dir.join("hooked").exists(), "a hook ran");
}

/// What a run committed is pushed once it is over, only when asked and as
/// it was shown, and once. A remote that is not on GitHub has no pull
/// request.
#[test]
fn what_a_run_committed_is_pushed_when_asked_and_once() {
    use crc::flow::api::{self, Done, Plan, What};
    let flow = &SHIP[..SHIP.find("[[step]]\nid = \"push\"").unwrap()];
    let place = Place::new(flow);
    let origin = place.dir.join("origin.git");
    let origin = origin.to_str().unwrap();
    place.git(&["init", "-q", "--bare", "-b", "main", origin]);
    place.git(&["remote", "add", "origin", origin]);
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    place.done(&["approve", &id, "commit"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let branch = shipped(&id);
    assert_eq!(place.branches("repo"), std::slice::from_ref(&branch));
    let commit = place.git(&["rev-parse", &branch]).trim().to_owned();
    assert!(place.branches("origin.git").is_empty(), "pushed by itself");

    let store = place.store();
    let refused = api::publishing(&store, &id, What::OpenPr).unwrap_err();
    assert!(refused.contains("not pushed"), "{refused}");
    let plan = api::publishing(&store, &id, What::Push).unwrap();
    let Plan::Deed(deed) = &plan else {
        panic!("{plan:?}");
    };
    let says = deed.says();
    assert!(says.contains(&branch) && says.contains(origin), "{says}");

    // Not to somewhere else than was shown.
    let other = place.dir.join("other.git");
    place.git(&["init", "-q", "--bare", other.to_str().unwrap()]);
    place.git(&["remote", "set-url", "origin", other.to_str().unwrap()]);
    let refused = api::publish(&store, &id, What::Push, &plan, None).unwrap_err();
    assert!(refused.contains("look at it again"), "{refused}");
    assert!(place.branches("other.git").is_empty());
    place.git(&["remote", "set-url", "origin", origin]);

    let done = api::publish(&store, &id, What::Push, &plan, None).unwrap();
    let Done::Pushed(pushed) = &done else {
        panic!("{done:?}");
    };
    assert_eq!(
        (
            pushed.remote.as_str(),
            &pushed.local_branch,
            &pushed.remote_branch
        ),
        ("origin", &branch, &branch)
    );
    assert_eq!(pushed.url, None);
    let there = place.git(&["ls-remote", origin, &format!("refs/heads/{branch}")]);
    assert_eq!(there.split_whitespace().next(), Some(commit.as_str()));
    assert_eq!(place.run(&id).pushed(), Some(pushed));

    // Again: nothing more is done, or written down.
    let events = store.events(&id).unwrap().len();
    assert_eq!(
        api::publish(&store, &id, What::Push, &plan, None).unwrap(),
        done
    );
    assert_eq!(store.events(&id).unwrap().len(), events);
    assert_eq!(place.run(&id).status(), RunStatus::Succeeded);

    let refused = api::publishing(&store, &id, What::OpenPr).unwrap_err();
    assert!(
        refused.contains("origin is not a repository on github.com"),
        "{refused}"
    );
    let page = api::page(&place.dir.join("flows"), &id, None).unwrap();
    let published = page.published.unwrap();
    assert_eq!(published.pushed.as_ref(), Some(pushed));
    assert_eq!(published.pull_request, None);
    assert!(published.remote && !published.github);
    assert!(!place.dir.join("hooked").exists(), "a hook ran");
}

/// A pull request opened before a crash, and closed since, is the one asked
/// for: no other is opened. Nor is a fork's of the same branch taken for it.
#[test]
fn a_pull_request_is_opened_once_whatever_became_of_it() {
    for earlier in [false, true] {
        let place = shipping();
        let id = place.begin(&[], None);
        for step in ["commit", "push"] {
            assert_eq!(place.rest(&id), RunStatus::Waiting, "{step}");
            place.done(&["approve", &id, step]);
        }
        assert_eq!(place.rest(&id), RunStatus::Waiting);
        let bin = place.dir.join("bin");
        std::fs::write(bin.join("fork"), "").unwrap();
        if earlier {
            // Opened by a try that died before it was written down, and
            // closed since.
            std::fs::write(bin.join("opened"), "pr\ncreate\n--title\n").unwrap();
            std::fs::write(bin.join("closed"), "").unwrap();
        }
        place.done(&["approve", &id, "pr"]);
        assert_eq!(place.rest(&id), RunStatus::Succeeded, "{earlier}");
        let shown = place.shown(&id);
        assert!(
            shown.contains("https://github.com/sample/thing/pull/1"),
            "{shown}"
        );
        assert!(!shown.contains("pull/9"), "{shown}");
        let opened = std::fs::read_to_string(bin.join("opened")).unwrap();
        assert_eq!(opened.matches("--title").count(), 1, "{earlier}: {opened}");
    }
}

/// A push done before a crash, and not written down, is found where it was
/// pushed and written down, and not done again; one that is not there as
/// it was is not taken for it. A yes is for the settings Git pushes by, as
/// they were shown.
#[test]
fn a_push_left_unwritten_is_found_and_settings_bind_it() {
    use crc::flow::api::{self, Done, Plan, What};
    let flow = &SHIP[..SHIP.find("[[step]]\nid = \"push\"").unwrap()];
    let place = Place::new(flow);
    let origin = place.dir.join("origin.git");
    let origin = origin.to_str().unwrap();
    place.git(&["init", "-q", "--bare", "-b", "main", origin]);
    place.git(&["remote", "add", "origin", origin]);
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    place.done(&["approve", &id, "commit"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let branch = shipped(&id);
    let commit = place.git(&["rev-parse", &branch]).trim().to_owned();
    let main = place.git(&["rev-parse", "main"]).trim().to_owned();
    let store = place.store();
    let there = || {
        let said = place.git(&["ls-remote", origin, &format!("refs/heads/{branch}")]);
        said.split_whitespace().next().map(str::to_owned)
    };

    // Settings that change how, or as whom, it is pushed.
    let plan = api::publishing(&store, &id, What::Push).unwrap();
    let Plan::Deed(deed) = &plan else {
        panic!("{plan:?}");
    };
    for (name, value) in [
        ("core.sshCommand", "ssh -i elsewhere"),
        ("credential.helper", "store"),
        ("remote.origin.receivepack", "elsewhere"),
    ] {
        place.git(&["config", name, value]);
        let refused = api::publish(&store, &id, What::Push, &plan, None).unwrap_err();
        assert!(refused.contains("look at it again"), "{name}: {refused}");
        let refused = deed.carry_out(&place.dir.join("repo"), None).unwrap_err();
        assert!(
            refused.contains("settings for pushing"),
            "{name}: {refused}"
        );
        place.git(&["config", "--unset", name]);
        assert_eq!(there(), None, "{name}");
    }

    // Pushed, and the runner gone before it was written down.
    deed.carry_out(&place.dir.join("repo"), None).unwrap();
    assert_eq!(there().as_deref(), Some(commit.as_str()));
    assert_eq!(place.run(&id).pushed(), None);

    // Moved there since: not taken for it, nor replaced.
    place.git(&[
        "push",
        "-q",
        "-f",
        origin,
        &format!("main:refs/heads/{branch}"),
    ]);
    let refused = api::publish(&store, &id, What::Push, &plan, None).unwrap_err();
    assert!(refused.contains("with something else"), "{refused}");
    assert_eq!(there().as_deref(), Some(main.as_str()));
    assert_eq!(place.run(&id).pushed(), None);

    // As it was pushed: written down, once.
    place.git(&[
        "push",
        "-q",
        "-f",
        origin,
        &format!("{commit}:refs/heads/{branch}"),
    ]);
    let events = store.events(&id).unwrap().len();
    let done = api::publish(&store, &id, What::Push, &plan, None).unwrap();
    let Done::Pushed(pushed) = &done else {
        panic!("{done:?}");
    };
    assert_eq!(pushed.commit, commit);
    assert_eq!(place.run(&id).pushed(), Some(pushed));
    assert_eq!(store.events(&id).unwrap().len(), events + 1);
    assert_eq!(
        api::publish(&store, &id, What::Push, &plan, None).unwrap(),
        done
    );
    assert_eq!(store.events(&id).unwrap().len(), events + 1);
}

/// A name that is to stay here is in no file, no message and no pull request.
#[test]
fn what_is_private_is_not_proposed() {
    for (from, to) in [
        ("echo new > added", "echo secret-client > added"),
        ("With a body.", "For secret-client."),
        ("Add two", "Add two for secret-client"),
        ("It is added.", "secret-client wanted it."),
    ] {
        assert!(SHIP.contains(from));
        let place = shipping_by(&SHIP.replace(from, to));
        let settings = place.dir.join(".crc");
        std::fs::create_dir(&settings).unwrap();
        std::fs::write(
            settings.join("workspace.toml"),
            "private_markers = \"secret-client\"\n",
        )
        .unwrap();
        let id = place.begin(&[], None);
        let mut ended = place.rest(&id);
        for step in ["commit", "push"] {
            if ended == RunStatus::Waiting {
                place.done(&["approve", &id, step]);
                ended = place.rest(&id);
            }
        }
        assert!(
            matches!(&ended, RunStatus::Failed(why) if why.contains("secret-client")),
            "{to}: {ended:?}"
        );
        assert!(!place.dir.join("bin/opened").exists());
    }
}

#[test]
fn a_no_leaves_nothing() {
    let place = shipping();
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Waiting);
    place.done(&["reject", &id, "commit", "not now"]);
    assert!(matches!(place.rest(&id), RunStatus::Failed(_)));
    assert!(place.branches("repo").is_empty());
}

/// Killed at any point, it asks again, and what was done is not done twice.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
fn what_stays_is_done_once_whenever_its_runner_is_killed() {
    std::thread::scope(|scope| {
        for step in ["commit", "push", "pr"] {
            scope.spawn(move || {
                for die in 0..8 {
                    let place = shipping();
                    let id = place.begin(&[], None);
                    let mut asked = Vec::new();
                    for _ in 0..20 {
                        match place.rest(&id) {
                            RunStatus::Running | RunStatus::Paused => place.done(&["resume", &id]),
                            RunStatus::Waiting => {
                                let run = place.run(&id);
                                let waits = run
                                    .places()
                                    .iter()
                                    .find(|(_, p)| p.status == Status::Waiting);
                                let key = waits.unwrap().0.step.clone();
                                let first = key == step && !asked.contains(&key);
                                asked.push(key.clone());
                                place.crc(&["approve", &id, &key], first.then_some(die));
                            }
                            RunStatus::Succeeded => break,
                            other => panic!("{step} {die}: {other:?}"),
                        }
                    }
                    assert_eq!(
                        place.run(&id).status(),
                        RunStatus::Succeeded,
                        "{step} {die}"
                    );
                    let branch = shipped(&id);
                    for repo in ["repo", "remote.git"] {
                        assert_eq!(
                            place.branches(repo),
                            std::slice::from_ref(&branch),
                            "{step} {die}"
                        );
                    }
                    let count = place.git(&["rev-list", "--count", &format!("main..{branch}")]);
                    assert_eq!(count.trim(), "1", "{step} {die}");
                    let opened = std::fs::read_to_string(place.dir.join("bin/opened")).unwrap();
                    assert_eq!(opened.matches("--title").count(), 1, "{step} {die}");
                }
            });
        }
    });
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
    std::fs::write(place.dir.join("repo").join(OWN), flow).unwrap();
    let id = place.begin(&[], None);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    assert_eq!(place.log(&id, "w"), "began\nended\n");
    // The same, with nothing around it.
    assert!(flows.join("flows.db").is_file());
    assert!(place.crc(&["list"], None).status.success());
}

/// A run goes on as the account it began with, or not at all.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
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

impl Place {
    /// Begins the flow crc comes with called `name`, both roles on one
    /// account. Its id.
    fn builtin(&self, name: &str, more: &[&str]) -> String {
        let args = [&["run", name, "task=FAKE change"], more].concat();
        let output = self.crc(&args, None);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
}

/// A change crc comes with is built, checked when there is a command for
/// it, reviewed, and waits for a yes to its commit.
#[test]
fn a_builtin_change_waits_at_its_commit() {
    use crc::flow::api::{self, Stands};
    let roles = ["--as", "builder=one", "--as", "reviewer=one"];
    for check in [Some("grep -q changed file"), None] {
        let place = Place::new(FLOW);
        let given = check.map(|c| format!("check={c}"));
        let more = [
            &roles[..],
            given
                .as_slice()
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .as_slice(),
        ]
        .concat();
        let id = place.builtin("change", &more);
        assert_eq!(place.rest(&id), RunStatus::Waiting);
        let run = place.run(&id);
        let status = |step: &str| {
            run.places()
                .get(&step.parse::<Key>().unwrap())
                .map(|p| p.status.clone())
        };
        assert_eq!(status("build"), Some(Status::Succeeded));
        assert_eq!(status("review"), Some(Status::Succeeded));
        assert_eq!(status("commit"), Some(Status::Waiting));
        let gate = api::page(&place.dir.join("flows"), &id, None)
            .unwrap()
            .gate
            .expect("a gate");
        assert!(gate.commits);
        assert_eq!(gate.refused, None);
        match check {
            Some(_) => {
                assert_eq!(status("check"), Some(Status::Succeeded));
                assert_eq!(gate.checks.len(), 1);
                assert!(gate.checks[0].required);
                assert_eq!(gate.checks[0].stands, Stands::Here);
            }
            // Nothing checks the files, so nothing says they hold.
            None => {
                assert_eq!(status("check"), None);
                assert!(gate.checks.is_empty());
            }
        }
        let tree = place.tree(&id, "work");
        assert_eq!(
            std::fs::read_to_string(tree.join("file")).unwrap(),
            "one\nchanged\n"
        );
        assert!(place.branches("repo").is_empty());
    }

    let place = Place::new(FLOW);
    let id = place.builtin(
        "change",
        &[&roles[..], &["check=grep -q nothing file"]].concat(),
    );
    assert!(matches!(place.rest(&id), RunStatus::Failed(_)));
    assert!(place.branches("repo").is_empty());
}

#[test]
fn a_builtin_review_writes_and_commits_nothing() {
    let place = Place::new(FLOW);
    let id = place.builtin("review", &["--as", "reviewer=two"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let run = place.run(&id);
    let review = &run.places()[&"review".parse::<Key>().unwrap()];
    let verdict = review
        .output
        .as_ref()
        .and_then(|o| o.get("verdict")?.as_str().map(str::to_owned));
    assert_eq!(verdict.as_deref(), Some("approve"));
    assert_eq!(run.places().len(), 1);
    assert!(place.branches("repo").is_empty());
    assert_eq!(place.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_builtin_is_begun_only_with_all_it_needs() {
    let place = Place::new(FLOW);
    let refused = |args: &[&str]| {
        let output = place.crc(&[&["run"], args].concat(), None);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let said = refused(&["change", "task=x", "--as", "builder=one"]);
    assert!(said.contains("who is the reviewer"), "{said}");
    let said = refused(&["fix", "--as", "builder=one", "--as", "reviewer=one"]);
    assert!(said.contains("needs task="), "{said}");
    let said = refused(&["change", "task=x", "plan=y", "--as", "builder=one"]);
    assert!(said.contains("no input called plan"), "{said}");
    let said = refused(&["review", "task=x", "check=true", "--as", "reviewer=one"]);
    assert!(said.contains("runs no check"), "{said}");
    let said = refused(&[
        "change",
        "task=  ",
        "--as",
        "builder=one",
        "--as",
        "reviewer=one",
    ]);
    assert!(said.contains("say what it is to do"), "{said}");
    // A file of that name is not taken for it, nor it for the file.
    std::fs::write(place.dir.join("repo/change"), "").unwrap();
    let said = refused(&[
        "change",
        "task=x",
        "--as",
        "builder=one",
        "--as",
        "reviewer=one",
    ]);
    assert!(said.contains("say ./change"), "{said}");
    assert!(place.store().list().unwrap().is_empty());
}

impl Place {
    /// A folder that is no repository, with two projects, a secret and an
    /// example of it, which both profiles may work on.
    fn plain(&self) -> PathBuf {
        let plain = self.dir.join("plain");
        for dir in ["one", "two/src"] {
            std::fs::create_dir_all(plain.join(dir)).unwrap();
        }
        for (file, text) in [
            ("one/notes", "one\n"),
            ("two/src/main.rs", "fn main() {}\n"),
            (".env", "TOKEN=planted\n"),
            (".env.example", "TOKEN=\n"),
        ] {
            std::fs::write(plain.join(file), text).unwrap();
        }
        let path = self.dir.join("config/crc/profiles.toml");
        let repo = format!("{:?}]", self.dir.join("repo"));
        let both = format!("{:?}, {:?}]", self.dir.join("repo"), plain);
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace(&repo, &both);
        std::fs::write(&path, text).unwrap();
        plain
    }
}

/// Every path in `dir` and what is in each file, links not followed.
fn contents(dir: &std::path::Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    let mut left = vec![dir.to_owned()];
    while let Some(at) = left.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            let meta = path.symlink_metadata().unwrap();
            if meta.is_dir() {
                left.push(path.clone());
                all.insert(path, Vec::new());
            } else {
                all.insert(path.clone(), std::fs::read(&path).unwrap());
            }
        }
    }
    all
}

/// A review only reads, so it is begun on a folder that is no repository,
/// and reads it where it is: neither what it writes nor its secret.
#[test]
fn a_builtin_review_reads_a_folder_that_is_no_repository() {
    let place = Place::new(FLOW);
    let plain = place.plain();
    let at = plain.to_str().unwrap();
    let before = contents(&plain);
    for reviewer in ["reviewer=one", "reviewer=two"] {
        let args = [
            "run",
            "review",
            "task=FAKE probe",
            "--repo",
            at,
            "--as",
            reviewer,
        ];
        let output = place.crc(&args, None);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
        assert_eq!(place.rest(&id), RunStatus::Succeeded, "{reviewer}");
        let (run, beginning, _) = place.store().load(&id).unwrap();
        let review = &run.places()[&"review".parse::<Key>().unwrap()];
        let output = review.output.as_ref().unwrap();
        let verdict = output.get("verdict").and_then(|v| v.as_str());
        let summary = output.get("summary").and_then(|v| v.as_str());
        assert_eq!(verdict, Some("approve"), "{reviewer}: {summary:?}");
        assert_eq!(review.files, None);
        assert_eq!((beginning.base.as_str(), &beginning.repo), ("", &plain));
        assert!(beginning.is_folder());
        let worktrees = std::fs::read_dir(place.dir.join("worktrees"));
        assert_eq!(worktrees.map_or(0, |d| d.count()), 0);
        assert_eq!(contents(&plain), before);
        // Nothing of it is anywhere else, so it goes without a word.
        place.done(&["remove", &id]);
        assert!(place.store().list().unwrap().is_empty());
        assert_eq!(contents(&plain), before);
    }
    // What changes files needs a repository to change them in.
    for kind in ["change", "fix"] {
        let args = [
            "run",
            kind,
            "task=FAKE change",
            "--repo",
            at,
            "--as",
            "builder=one",
            "--as",
            "reviewer=one",
        ];
        let output = place.crc(&args, None);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{kind}");
        assert!(said.contains("needs a Git repository"), "{said}");
    }
    assert!(place.store().list().unwrap().is_empty());
    assert_eq!(contents(&plain), before);
}

impl Place {
    /// Another repository beside the one a run changes, with notes, a
    /// secret it ignores and an example of it, which both profiles may work
    /// on.
    fn api(&self) -> PathBuf {
        let api = self.dir.join("api");
        std::fs::create_dir_all(&api).unwrap();
        for (file, text) in [
            ("notes", "the api says hello\n"),
            (".env", "TOKEN=planted\n"),
            (".env.example", "TOKEN=\n"),
            (".gitignore", ".env\n"),
        ] {
            std::fs::write(api.join(file), text).unwrap();
        }
        let at = api.to_str().unwrap();
        for args in [
            &["init", "-q", "-b", "main", at][..],
            &["-C", at, "config", "user.name", "Sample"],
            &["-C", at, "config", "user.email", "sample@example.com"],
            &["-C", at, "config", "commit.gpgsign", "false"],
            &["-C", at, "add", "notes", ".env.example", ".gitignore"],
            &["-C", at, "commit", "-qm", "api"],
        ] {
            self.git(args);
        }
        let path = self.dir.join("config/crc/profiles.toml");
        let repo = format!("{:?}]", self.dir.join("repo"));
        let both = format!("{:?}, {:?}]", self.dir.join("repo"), api);
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace(&repo, &both);
        std::fs::write(&path, text).unwrap();
        api
    }
}

/// A change in one repository of a project that reads another: its agents
/// are told where that one is, read it, and neither change it nor read its
/// secret; what is committed is the one repository's alone.
#[test]
fn a_builtin_change_reads_another_repository_and_changes_only_its_own() {
    let place = Place::new(FLOW);
    let api = place.api();
    let at = api.to_str().unwrap();
    let before = contents(&api);
    // Claude builds, in crc's sandbox; Codex reviews, in its own rules.
    let roles = ["--as", "builder=one", "--as", "reviewer=two"];
    let args = [
        &["run", "change", "task=FAKE context", "--read", at][..],
        &roles,
    ]
    .concat();
    let output = place.crc(&args, None);
    let said = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{said}");
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let (_, beginning, _) = place.store().load(&id).unwrap();
    assert_eq!(beginning.context, std::slice::from_ref(&api));
    assert_eq!(place.rest(&id), RunStatus::Waiting, "{}", place.shown(&id));
    let run = place.run(&id);
    let review = &run.places()[&"review".parse::<Key>().unwrap()];
    let verdict = review
        .output
        .as_ref()
        .and_then(|o| o.get("summary")?.as_str());
    assert_eq!(verdict, Some("it only reads the others"));
    assert!(place.shown(&id).contains(&format!("reads {at}")));
    let page = crc::flow::api::page(&place.dir.join("flows"), &id, None).unwrap();
    assert_eq!(page.reads, std::slice::from_ref(&api));
    place.done(&["approve", &id, "commit"]);
    assert_eq!(place.rest(&id), RunStatus::Succeeded);
    let branches = place.branches("repo");
    assert_eq!(branches.len(), 1, "{branches:?}");
    let changed = place.git(&["diff", "--name-only", "main", &branches[0]]);
    assert_eq!(changed, "file\n");
    assert_eq!(
        place.git(&["show", &format!("{}:file", branches[0])]),
        "one\nthe api says hello\n"
    );
    assert_eq!(contents(&api), before);
    assert!(place.branches("api").is_empty());
    assert_eq!(place.git(&["-C", at, "status", "--porcelain"]), "");

    // Only what it may read, and none of what it changes.
    let refused = |more: &[&str]| {
        let args = [&["run", "change", "task=FAKE context"][..], more].concat();
        let output = place.crc(&args, None);
        assert!(!output.status.success());
        String::from_utf8(output.stderr).unwrap()
    };
    let repo = place.dir.join("repo");
    let said = refused(&[&["--read", repo.to_str().unwrap()], &roles[..]].concat());
    assert!(said.contains("which the run changes"), "{said}");
    let elsewhere = place.dir.join("elsewhere");
    std::fs::create_dir_all(elsewhere.join(".git")).unwrap();
    let said = refused(&[&["--read", elsewhere.to_str().unwrap()], &roles[..]].concat());
    assert!(said.contains("may not read"), "{said}");
    let said = refused(&[&["--read", "/no/such/folder"], &roles[..]].concat());
    assert!(said.contains("/no/such/folder"), "{said}");
    // A folder the account may read, but no repository: private papers in a
    // folder of repositories are not read by naming them.
    let papers = place.dir.join("papers");
    std::fs::create_dir_all(&papers).unwrap();
    let said = refused(&[&["--read", papers.to_str().unwrap()], &roles[..]].concat());
    assert!(
        said.contains("not the top folder of a Git repository"),
        "{said}"
    );
    let inside = api.join("sub");
    std::fs::create_dir_all(&inside).unwrap();
    let said = refused(&[&["--read", inside.to_str().unwrap()], &roles[..]].concat());
    assert!(
        said.contains("not the top folder of a Git repository"),
        "{said}"
    );
    // One whose settings hold a token, which an agent reading it reads.
    let token = "https://me:planted-token-1234@example.com/api.git";
    place.git(&["-C", at, "remote", "add", "origin", token]);
    let said = refused(&[&["--read", at], &roles[..]].concat());
    assert!(said.contains("holds a credential"), "{said}");
    place.git(&["-C", at, "remote", "remove", "origin"]);
    // And the repository it changes, whose settings its worktree reads.
    place.git(&["remote", "add", "planted", token]);
    let said = refused(&roles);
    assert!(said.contains("holds a credential"), "{said}");
    place.git(&["remote", "remove", "planted"]);
    assert_eq!(place.store().list().unwrap().len(), 1);
}

/// What a run read is told as it was when the run began, and the page and
/// `show` say when it is not that any more: changed, then committed.
#[test]
fn a_repository_read_and_changed_since_is_told() {
    let place = Place::new(FLOW);
    let api = place.api();
    let at = api.to_str().unwrap();
    let roles = ["--as", "builder=one", "--as", "reviewer=two"];
    let args = [
        &["run", "change", "task=FAKE context", "--read", at][..],
        &roles,
    ]
    .concat();
    let output = place.crc(&args, None);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    let head = place.git(&["-C", at, "rev-parse", "HEAD"]);
    let (_, beginning, _) = place.store().load(&id).unwrap();
    assert_eq!(beginning.seen.len(), 1);
    assert_eq!(beginning.seen[0].head, head.trim());
    let page = || crc::flow::api::page(&place.dir.join("flows"), &id, None).unwrap();
    assert!(page().reads_changed.is_empty());
    assert!(!place.shown(&id).contains("changed since"));
    std::fs::write(api.join("notes"), "the api says goodbye\n").unwrap();
    assert_eq!(page().reads_changed, std::slice::from_ref(&api));
    assert!(
        place
            .shown(&id)
            .contains(&format!("reads {at} at {}", &head[..12]))
    );
    assert!(place.shown(&id).contains(", changed since"));
    place.git(&["-C", at, "commit", "-qam", "goodbye"]);
    assert_eq!(page().reads_changed, std::slice::from_ref(&api));
}

/// A run that reads another repository and waits, its runner gone, reads
/// it again only if it is still there as it was: swapped for a link to
/// another folder the account may read, it is not read in its place.
#[test]
#[cfg_attr(
    not(debug_assertions),
    ignore = "a release build has no CRC_FLOW_DIE_AT"
)]
fn a_repository_read_and_swapped_while_a_run_waits_is_not_read() {
    let place = Place::new(FLOW);
    let api = place.api();
    let roles = ["--as", "builder=one", "--as", "reviewer=two"];
    let args = [
        &[
            "run",
            "change",
            "task=FAKE context",
            "--read",
            api.to_str().unwrap(),
        ][..],
        &roles,
    ]
    .concat();
    let output = place.crc(&args, Some(0));
    let id = String::from_utf8(output.stdout).unwrap().trim().to_owned();
    assert_eq!(place.rest(&id), RunStatus::Running, "{}", place.shown(&id));
    let other = place.dir.join("other");
    std::fs::create_dir_all(other.join(".git")).unwrap();
    std::fs::write(other.join("secret"), "not for this run").unwrap();
    std::fs::rename(&api, place.dir.join("api-was")).unwrap();
    std::os::unix::fs::symlink(&other, &api).unwrap();
    place.done(&["resume", &id]);
    let status = place.rest(&id);
    assert!(
        matches!(&status, RunStatus::Failed(why) if why.contains("which the run reads, is now")),
        "{status:?}"
    );
}
