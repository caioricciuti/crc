use super::deed::Deed;
use super::def::{self, Flow, Node, Work};
use super::state::{Event, Files, Key, RULES, Run, RunStatus, Status};
use crate::json;
use std::collections::BTreeMap;

const FEATURE: &str = r#"
version = 1
name = "implement-feature"

[inputs.task]
type = "text"
required = true

[limits]
parallel = 2
agent_runs = 9

[[step]]
id = "plan"
kind = "agent"
role = "architect"
access = "read"
output = "plan"
prompt = "Plan this.\n{{inputs.task}}"

[[step]]
id = "build"
kind = "agent"
role = "implementer"
needs = ["plan"]
access = "write"
worktree = "build"
prompt = "Implement the plan.\n{{ steps.plan.output }}"

[[loop]]
id = "review-fix"
needs = ["build"]
max = 2
until = "steps.review.output.verdict == 'approve'"

[[loop.step]]
id = "review"
kind = "agent"
role = "reviewer"
different_provider_from = "build"
access = "read"
worktree = "build"
output = "review"
prompt = "Review it."

[[loop.step]]
id = "fix"
kind = "agent"
role = "implementer"
needs = ["review"]
when = "steps.review.output.verdict != 'approve'"
access = "write"
worktree = "build"
prompt = "Fix these.\n{{steps.review.output.summary}}"

[[step]]
id = "test"
kind = "shell"
needs = ["review-fix"]
worktree = "build"
run = ["make", "test"]
verifies = "tests"

[[step]]
id = "approve"
kind = "human"
needs = ["test"]
requires_fresh = ["test"]
prompt = "Keep it?"
"#;

fn flow(text: &str) -> Flow {
    def::parse(text).unwrap_or_else(|e| panic!("{e:?}"))
}

/// The messages for `text`, each with its line.
fn wrong(text: &str) -> Vec<String> {
    match def::parse(text) {
        Ok(_) => Vec::new(),
        Err(errors) => errors.iter().map(|e| e.to_string()).collect(),
    }
}

fn start(text: &str) -> Run {
    let flow = flow(text);
    let given = flow
        .inputs
        .iter()
        .map(|i| (i.name.clone(), "dark mode".to_owned()))
        .collect();
    Run::new(flow, &given, RULES).unwrap()
}

/// Records what follows by itself.
fn settle(run: &mut Run) {
    while let Some(event) = run.automatic() {
        run.apply(&event).unwrap();
    }
}

fn ready(run: &mut Run) -> Vec<String> {
    settle(run);
    run.ready().iter().map(Key::to_string).collect()
}

fn key(text: &str) -> Key {
    text.parse().unwrap()
}

fn begin(run: &mut Run, step: &str) {
    settle(run);
    run.apply(&Event::Started(key(step))).unwrap();
}

/// What a step leaves: an agent that writes, files of its own, and anyone
/// else what was there.
fn left(run: &Run, key: &Key) -> Option<Files> {
    let step = run.step(key)?;
    let (name, writes) = step.tree()?;
    let id = match &step.work {
        Work::Agent(_) if writes => key.to_string(),
        _ => run.tree(name).files.map_or("base".into(), |f| f.tree),
    };
    Some(Files {
        commit: id.clone(),
        changed: id == key.to_string(),
        tree: id,
    })
}

fn pass(run: &mut Run, step: &str, output: Option<&str>) {
    begin(run, step);
    let output = output.map(|o| json::parse(o).unwrap());
    let files = left(run, &key(step));
    run.apply(&Event::Succeeded(key(step), output, files))
        .unwrap();
    settle(run);
}

fn fail(run: &mut Run, step: &str) {
    begin(run, step);
    let event = Event::Failed {
        key: key(step),
        why: "exit 1".into(),
        again: true,
        spoiled: false,
    };
    run.apply(&event).unwrap();
    settle(run);
}

fn status<'a>(run: &'a Run, step: &str) -> &'a Status {
    &run.places()[&key(step)].status
}

/// Steps called by letters: `a` first, then each with what it needs.
fn shells(steps: &[(&str, &str, &str)]) -> String {
    let mut text = String::from("version = 1\nname = \"x\"\n");
    for (id, needs, more) in steps {
        let needs: Vec<String> = needs.split_whitespace().map(|n| format!("{n:?}")).collect();
        text += &format!(
            "[[step]]\nid = \"{id}\"\nkind = \"shell\"\nrun = [\"true\"]\nneeds = [{}]\n{more}\n",
            needs.join(", ")
        );
    }
    text
}

const PLAN: &str = r#"{"summary":"s","steps":[],"risks":[]}"#;
const CHANGE: &str = r#"{"verdict":"change","summary":"leaks","findings":[]}"#;
const APPROVE: &str = r#"{"verdict":"approve","summary":"fine","findings":[]}"#;

#[test]
fn the_feature_flow_reads() {
    let flow = flow(FEATURE);
    assert_eq!(flow.nodes.len(), 5);
    assert_eq!(flow.limits.wall_minutes, 120);
    let Node::Step(build) = &flow.nodes[1] else {
        panic!()
    };
    let Work::Agent(agent) = &build.work else {
        panic!()
    };
    assert!(agent.shell);
    assert_eq!(agent.tree.as_deref(), Some("build"));
}

#[test]
fn every_mistake_is_named_with_its_line() {
    // Each takes one line of the flow that reads, and breaks it.
    for (from, to, said) in [
        ("version = 1", "version = 2", "version = 1"),
        ("parallel = 2", "paralel = 2", "paralel"),
        ("parallel = 2", "parallel = 99", "from 1 to 8"),
        ("id = \"plan\"", "id = \"Plan A\"", "small letter"),
        ("id = \"build\"", "id = \"plan\"", "two steps called plan"),
        ("needs = [\"plan\"]", "needs = [\"plam\"]", "plam"),
        ("needs = [\"plan\"]", "needs = [\"build\"]", "needs itself"),
        (
            "needs = [\"plan\"]",
            "needs = [\"approve\"]",
            "wait on each other",
        ),
        ("needs = [\"plan\"]", "", "may not be over"),
        ("max = 2", "", "needs max"),
        ("max = 2", "max = 0", "from 1 to 10"),
        (
            "max = 2",
            "max = 2\non_exhausted = \"go on\"",
            "\"fail\" or \"ask\"",
        ),
        ("== 'approve'", "== 'aprove'", "approve, change"),
        ("== 'approve'", "== 1", "approve, change"),
        ("== 'approve'", "= 'approve'", "== or !="),
        ("output.verdict ==", "output.verdit ==", "no verdit"),
        ("{{inputs.task}}", "{{inputs.tusk}}", "no input called tusk"),
        ("{{inputs.task}}", "{{inputs.task", "never closed"),
        ("{{inputs.task}}", "{{env.HOME}}", "env.HOME"),
        (
            "\"make\", \"test\"",
            "\"make\", \"{{inputs.task}}\"",
            "no {{ }}",
        ),
        ("\"make\", \"test\"", "", "a program and its arguments"),
        ("verifies = \"tests\"", "", "requires_fresh"),
        ("access = \"write\"", "", "access is"),
        (
            "access = \"read\"",
            "access = \"read\"\nshell = true",
            "runs no commands",
        ),
        (
            "different_provider_from = \"build\"",
            "different_provider_from = \"test\"",
            "another agent",
        ),
        ("output = \"plan\"", "output = \"poem\"", "output is"),
        (
            "kind = \"human\"",
            "kind = \"human\"\non_failure = \"continue\"",
            "a person",
        ),
        (
            "kind = \"shell\"",
            "kind = \"shell\"\non_interrupt = \"retry\"",
            "only an agent that reads",
        ),
        ("kind = \"shell\"", "kind = \"mcp\"", "not built yet"),
        (
            "kind = \"shell\"",
            "kind = \"shell\"\nscript = \"x\"",
            "script",
        ),
    ] {
        assert!(FEATURE.contains(from), "{from}");
        let text = FEATURE.replacen(from, to, 1);
        let said_it = wrong(&text);
        assert!(
            said_it.iter().any(|e| e.contains(said)),
            "{from:?} as {to:?} gave {said_it:?}"
        );
        assert!(
            said_it.iter().all(|e| !e.starts_with("line 0")),
            "{said_it:?}"
        );
    }
}

#[test]
fn two_steps_at_once_never_share_a_tree_one_writes() {
    let tree = "worktree = \"w\"";
    let apart = shells(&[("a", "", tree), ("b", "", tree)]);
    assert!(wrong(&apart)[0].contains("at once"));
    assert!(wrong(&shells(&[("a", "", tree), ("b", "a", tree)])).is_empty());
    let through = shells(&[("a", "", tree), ("m", "a", ""), ("b", "m", tree)]);
    assert!(wrong(&through).is_empty());
}

#[test]
fn and_is_not_mixed_with_or() {
    let with = |c: &str| {
        shells(&[
            ("a", "", "on_failure = \"continue\""),
            ("b", "a", &format!("when = \"{c}\"")),
        ])
    };
    let a = "steps.a.status == 'failed'";
    assert!(wrong(&with(&format!("{a} and {a}"))).is_empty());
    assert!(wrong(&with(&format!("{a} or {a} and {a}")))[0].contains("use one"));
    assert!(wrong(&with("steps.a.status == 'lost'"))[0].contains("succeeded, failed"));
}

#[test]
fn inputs_are_asked_for_and_no_others_taken() {
    let given = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    };
    let new = |pairs: &[(&str, &str)]| Run::new(flow(FEATURE), &given(pairs), RULES);
    assert!(new(&[]).is_err());
    assert!(new(&[("task", " ")]).is_err());
    assert!(new(&[("task", "x"), ("other", "y")]).is_err());
    assert!(new(&[("task", "x")]).is_ok());
}

#[test]
fn a_run_goes_round_its_loop_and_waits_for_a_person() {
    let mut run = start(FEATURE);
    assert_eq!(ready(&mut run), ["plan"]);
    assert!(run.prompt(&key("plan")).unwrap().ends_with("dark mode"));
    pass(&mut run, "plan", Some(PLAN));
    assert!(run.prompt(&key("build")).unwrap().contains("\"risks\""));
    pass(&mut run, "build", None);
    assert_eq!(ready(&mut run), ["review#1"]);
    pass(&mut run, "review#1", Some(CHANGE));
    assert!(run.prompt(&key("fix#1")).unwrap().ends_with("leaks"));
    pass(&mut run, "fix#1", None);
    assert_eq!(ready(&mut run), ["review#2"]);
    pass(&mut run, "review#2", Some(APPROVE));
    assert_eq!(*status(&run, "fix#2"), Status::Skipped);
    pass(&mut run, "test", None);
    assert_eq!(run.status(), RunStatus::Waiting);
    assert!(run.ready().is_empty());
    run.apply(&Event::Approved(key("approve"))).unwrap();
    assert_eq!(run.status(), RunStatus::Succeeded);
    assert!(run.apply(&Event::CancelAsked).is_err());
}

#[test]
fn a_loop_that_never_reaches_its_end_is_a_failure() {
    let mut run = start(FEATURE);
    pass(&mut run, "plan", Some(PLAN));
    pass(&mut run, "build", None);
    pass(&mut run, "review#1", Some(CHANGE));
    pass(&mut run, "fix#1", None);
    pass(&mut run, "review#2", Some(CHANGE));
    // Nobody would look at what it does.
    assert_eq!(*status(&run, "fix#2"), Status::Skipped);
    assert!(matches!(run.status(), RunStatus::Failed(why) if why.contains("exhausted")));
    assert!(ready(&mut run).is_empty());
}

/// Out of passes after the second review, with what was asked of it left.
fn exhausted(agent_runs: u32) -> Run {
    let text = FEATURE
        .replace("max = 2", "max = 2\non_exhausted = \"ask\"")
        .replace("agent_runs = 9", &format!("agent_runs = {agent_runs}"));
    let mut run = start(&text);
    pass(&mut run, "plan", Some(PLAN));
    pass(&mut run, "build", None);
    pass(&mut run, "review#1", Some(CHANGE));
    pass(&mut run, "fix#1", None);
    pass(&mut run, "review#2", Some(CHANGE));
    assert_eq!(run.status(), RunStatus::Waiting);
    assert_eq!(*status(&run, "fix#2"), Status::Pending);
    assert!(ready(&mut run).is_empty());
    let asking = run.asking().into_iter().map(|(l, n)| (l.id.as_str(), n));
    assert_eq!(asking.collect::<Vec<_>>(), [("review-fix", 2)]);
    run
}

#[test]
fn one_more_pass_begins_with_what_was_held_back() {
    // All five are used, and the yes is to what it takes as well.
    let mut run = exhausted(5);
    let more = Event::LoopMore("review-fix".into());
    run.apply(&more).unwrap();
    assert!(run.apply(&more).is_err(), "a yes is for one pass");
    assert_eq!(ready(&mut run), ["fix#2"]);
    pass(&mut run, "fix#2", None);
    pass(&mut run, "review#3", Some(CHANGE));
    assert_eq!(run.status(), RunStatus::Waiting);
    run.apply(&more).unwrap();
    pass(&mut run, "fix#3", None);
    pass(&mut run, "review#4", Some(APPROVE));
    pass(&mut run, "test", None);
    run.apply(&Event::Approved(key("approve"))).unwrap();
    assert_eq!(run.status(), RunStatus::Succeeded);
}

#[test]
fn what_is_taken_as_it_is_still_has_to_pass() {
    let mut run = exhausted(5);
    assert!(run.apply(&Event::LoopDone("review-fix".into())).is_err());
    run.apply(&Event::LoopTaken("review-fix".into())).unwrap();
    assert_eq!(*status(&run, "fix#2"), Status::Skipped);
    assert_eq!(ready(&mut run), ["test"]);
    fail(&mut run, "test");
    assert!(matches!(run.status(), RunStatus::Failed(_)));

    let mut run = exhausted(5);
    let no = Event::LoopRefused("review-fix".into(), "not worth it".into());
    run.apply(&no).unwrap();
    assert!(matches!(run.status(), RunStatus::Failed(why) if why.contains("not worth it")));
    for late in [
        Event::LoopMore("review-fix".into()),
        Event::LoopTaken("review-fix".into()),
    ] {
        assert!(run.apply(&late).is_err());
    }

    // Nobody is asked before it is out of passes.
    let mut run = start(&FEATURE.replace("max = 2", "max = 2\non_exhausted = \"ask\""));
    pass(&mut run, "plan", Some(PLAN));
    pass(&mut run, "build", None);
    pass(&mut run, "review#1", Some(CHANGE));
    for early in [
        Event::LoopAsked("review-fix".into()),
        Event::LoopMore("review-fix".into()),
        Event::LoopTaken("review-fix".into()),
    ] {
        assert!(run.apply(&early).is_err());
    }
}

/// What does not wait for the answer goes on in a last pass, and only what
/// does is left out.
#[test]
fn only_what_comes_after_the_end_is_held_back() {
    let text = "version = 1\nname = \"x\"\n[[loop]]\nid = \"l\"\nmax = 1\n\
                until = \"steps.a.status == 'succeeded'\"\n"
        .to_owned()
        + &shells(&[
            ("a", "", "on_failure = \"continue\""),
            ("b", "", ""),
            ("c", "b", ""),
            ("d", "a c", ""),
            ("e", "a", ""),
        ])
        .replace("version = 1\nname = \"x\"\n", "")
        .replace("[[step]]", "[[loop.step]]");
    let mut run = start(&text);
    fail(&mut run, "a#1");
    assert_eq!(ready(&mut run), ["b#1"]);
    pass(&mut run, "b#1", None);
    assert_eq!(*status(&run, "d#1"), Status::Pending);
    pass(&mut run, "c#1", None);
    for held in ["d#1", "e#1"] {
        assert_eq!(*status(&run, held), Status::Skipped);
    }
    assert!(matches!(run.status(), RunStatus::Failed(_)));

    let mut run = start(&text);
    pass(&mut run, "a#1", None);
    pass(&mut run, "b#1", None);
    pass(&mut run, "c#1", None);
    assert_eq!(ready(&mut run), ["d#1", "e#1"]);
}

#[test]
fn an_answer_without_the_field_is_not_an_answer() {
    let mut run = start(FEATURE);
    pass(&mut run, "plan", Some(PLAN));
    pass(&mut run, "build", None);
    pass(&mut run, "review#1", None);
    assert!(matches!(status(&run, "fix#1"), Status::Failed(_)));
    assert!(matches!(run.status(), RunStatus::Failed(_)));
}

#[test]
fn a_failure_stops_what_is_new_and_not_what_runs() {
    let mut run = start(&shells(&[("a", "", ""), ("b", "", ""), ("c", "b", "")]));
    assert_eq!(ready(&mut run), ["a", "b"]);
    begin(&mut run, "a");
    fail(&mut run, "b");
    assert_eq!(run.status(), RunStatus::Running);
    run.apply(&Event::Succeeded(key("a"), None, None)).unwrap();
    assert!(matches!(run.status(), RunStatus::Failed(_)));
    assert_eq!(*status(&run, "c"), Status::Pending);
    // A person has it tried again, and the rest follows.
    run.apply(&Event::Retried(key("b"))).unwrap();
    pass(&mut run, "b", None);
    pass(&mut run, "c", None);
    assert_eq!(run.status(), RunStatus::Succeeded);
}

#[test]
fn a_tolerated_failure_is_still_failed() {
    let mut run = start(&shells(&[
        ("a", "", "on_failure = \"continue\""),
        ("b", "a", "when = \"steps.a.status == 'failed'\""),
    ]));
    fail(&mut run, "a");
    assert!(matches!(status(&run, "a"), Status::Failed(_)));
    pass(&mut run, "b", None);
    assert_eq!(run.status(), RunStatus::Succeeded);
}

#[test]
fn attempts_are_counted() {
    let mut run = start(&shells(&[("a", "", "attempts = 2")]));
    fail(&mut run, "a");
    assert_eq!(*status(&run, "a"), Status::Pending);
    fail(&mut run, "a");
    assert!(matches!(status(&run, "a"), Status::Failed(_)));
}

#[test]
fn no_more_run_at_once_than_allowed() {
    let mut run = start(&shells(&[("a", "", ""), ("b", "", ""), ("c", "", "")]));
    begin(&mut run, "a");
    begin(&mut run, "b");
    assert!(run.ready().is_empty());
    assert!(run.apply(&Event::Started(key("c"))).is_err());
    run.apply(&Event::Succeeded(key("a"), None, None)).unwrap();
    assert_eq!(ready(&mut run), ["c"]);
}

#[test]
fn what_was_cut_off_waits_for_a_person() {
    let mut run = start(&shells(&[("a", "", ""), ("b", "a", "")]));
    begin(&mut run, "a");
    run.apply(&Event::Interrupted(key("a"))).unwrap();
    assert_eq!(run.status(), RunStatus::Paused);
    assert!(ready(&mut run).is_empty());
    // It is not a success, and cannot be made one.
    assert!(run.apply(&Event::Succeeded(key("a"), None, None)).is_err());
    run.apply(&Event::Retried(key("a"))).unwrap();
    assert_eq!(ready(&mut run), ["a"]);
}

#[test]
fn a_gate_needs_its_check_to_have_passed() {
    let text = shells(&[(
        "a",
        "",
        "worktree = \"w\"\nverifies = \"tests\"\non_failure = \"continue\"",
    )]) + "[[step]]\nid = \"ok\"\nkind = \"human\"\nneeds = [\"a\"]\nrequires_fresh = [\"a\"]\nprompt = \"?\"\n";
    let mut run = start(&text);
    fail(&mut run, "a");
    assert_eq!(*status(&run, "ok"), Status::Waiting);
    assert!(run.apply(&Event::Approved(key("ok"))).is_err());
    run.apply(&Event::Rejected(key("ok"), "no".into())).unwrap();
    assert!(matches!(run.status(), RunStatus::Failed(_)));
}

/// A check is worth something for the files it ran on, and no others.
#[test]
fn a_gate_wants_its_check_on_the_files_that_are_there() {
    let gate = "[[step]]\nid = \"ok\"\nkind = \"human\"\nneeds = [\"b\"]\n\
                requires_fresh = [\"a\"]\nprompt = \"?\"\n";
    let tree = "worktree = \"w\"";
    let text = shells(&[
        ("a", "", "worktree = \"w\"\nverifies = \"tests\""),
        ("b", "a", tree),
    ]) + gate;
    let files = |tree: &str, changed| {
        Some(Files {
            commit: tree.into(),
            tree: tree.into(),
            changed,
        })
    };
    for (a, b, said) in [
        (files("1", false), files("1", false), ""),
        (files("1", false), files("2", true), "changed since"),
        (files("1", true), files("1", false), "changed files itself"),
        (None, files("1", false), "on which files"),
    ] {
        let mut run = start(&text);
        for (step, files) in [("a", a), ("b", b)] {
            begin(&mut run, step);
            run.apply(&Event::Succeeded(key(step), None, files))
                .unwrap();
        }
        settle(&mut run);
        match run.apply(&Event::Approved(key("ok"))) {
            Ok(()) => assert_eq!(said, ""),
            Err(why) => assert!(!said.is_empty() && why.contains(said), "{why}"),
        }
    }
}

#[test]
fn what_was_left_halfway_is_not_built_on() {
    let tree = "worktree = \"w\"";
    let mut run = start(&shells(&[("a", "", tree), ("b", "a", tree)]));
    pass(&mut run, "a", None);
    let good = run.tree("w");
    assert_eq!(good.generation, 0);
    begin(&mut run, "b");
    run.apply(&Event::Interrupted(key("b"))).unwrap();
    assert_eq!(
        (run.tree("w").generation, run.tree("w").files),
        (1, good.files.clone())
    );
    run.apply(&Event::Retried(key("b"))).unwrap();
    begin(&mut run, "b");
    let event = Event::Failed {
        key: key("b"),
        why: "exit 1".into(),
        again: false,
        spoiled: true,
    };
    run.apply(&event).unwrap();
    assert_eq!(
        (run.tree("w").generation, run.tree("w").files),
        (2, good.files)
    );
}

const SHIP: &str = r#"
version = 1
name = "ship"

[[step]]
id = "build"
kind = "shell"
worktree = "w"
run = ["true"]
verifies = "tests"

[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["build"]
worktree = "w"
requires_fresh = ["build"]
message = "feat: x"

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
title = "x"
body = "y"
"#;

#[test]
fn what_is_wrong_with_a_git_step_is_said() {
    assert_eq!(wrong(SHIP), Vec::<String>::new());
    for (from, to, said) in [
        ("do = \"commit\"", "do = \"merge\"", "do is"),
        (
            "do = \"commit\"",
            "do = \"commit\"\nattempts = 2",
            "no attempts",
        ),
        (
            "do = \"commit\"",
            "do = \"commit\"\nremote = \"a\"",
            "takes no remote",
        ),
        (
            "commit = \"commit\"",
            "commit = \"build\"",
            "not a commit step",
        ),
        (
            "commit = \"commit\"",
            "commit = \"commit\"\nremote = \"--x\"",
            "remote is",
        ),
        ("needs = [\"push\"]", "", "not a push step before"),
        (
            "push = \"push\"",
            "push = \"push\"\nbase = \"-x\"",
            "base is",
        ),
        ("message = \"feat: x\"", "", "message is missing"),
        (
            "requires_fresh = [\"build\"]",
            "requires_fresh = [\"push\"]",
            "requires_fresh",
        ),
        (
            "worktree = \"w\"\nrun",
            "worktree = \"v\"\nrun",
            "requires_fresh: build checks another worktree than w",
        ),
        (
            "title = \"x\"",
            "title = \"{{steps.no.output}}\"",
            "title: there is no step",
        ),
    ] {
        assert!(SHIP.contains(from), "{from}");
        let said_it = wrong(&SHIP.replacen(from, to, 1));
        assert!(
            said_it.iter().any(|e| e.contains(said)),
            "{to:?}: {said_it:?}"
        );
    }
    let looped = SHIP
        .replacen("[[step]]\nid = \"commit\"", "[[loop]]\nid = \"l\"\nneeds = [\"build\"]\nmax = 1\nuntil = \"steps.commit.status == 'succeeded'\"\n[[loop.step]]\nid = \"commit\"", 1)
        .replacen("needs = [\"build\"]\nworktree", "worktree", 1)
        .replacen("needs = [\"commit\"]", "needs = [\"l\"]", 1);
    assert!(
        wrong(&looped)[0].contains("not for a loop"),
        "{:?}",
        wrong(&looped)
    );
}

const PARTS: &str = r#"
version = 1
name = "parts"

[[step]]
id = "a"
kind = "shell"
worktree = "a"
run = ["true"]

[[step]]
id = "b"
kind = "shell"
worktree = "b"
run = ["true"]

[[step]]
id = "both"
kind = "git"
do = "integrate"
needs = ["a", "b"]
from = ["a", "b"]
worktree = "c"

[[step]]
id = "after"
kind = "shell"
needs = ["both"]
worktree = "c"
run = ["true"]
"#;

#[test]
fn only_what_is_done_is_put_together() {
    assert_eq!(wrong(PARTS), Vec::<String>::new());
    for (from, to, said) in [
        (
            "from = [\"a\", \"b\"]",
            "from = [\"a\"]",
            "two worktrees or more",
        ),
        (
            "from = [\"a\", \"b\"]",
            "from = [\"a\", \"a\"]",
            "there twice",
        ),
        (
            "from = [\"a\", \"b\"]",
            "from = [\"a\", \"x\"]",
            "nothing works in x",
        ),
        (
            "needs = [\"a\", \"b\"]",
            "needs = [\"a\"]",
            "b works in b and is not before",
        ),
        (
            "worktree = \"c\"\n\n",
            "worktree = \"a\"\n\n",
            "a worked in a already",
        ),
        ("needs = [\"both\"]", "", "at once"),
        (
            "do = \"integrate\"",
            "do = \"integrate\"\nattempts = 2",
            "no attempts",
        ),
    ] {
        assert!(PARTS.contains(from), "{from}");
        let errors = wrong(&PARTS.replacen(from, to, 1));
        assert!(
            errors.iter().any(|e| e.contains(said)),
            "{to:?}: {errors:?}"
        );
    }
}

/// No flow has a git step that nobody was asked about, each time.
#[test]
fn a_git_step_waits_for_a_yes_to_what_it_does() {
    let mut run = start(SHIP);
    pass(&mut run, "build", None);
    let commit = key("commit");
    let deed = commit_of("base");
    assert!(run.ready().is_empty());
    assert_eq!(run.to_propose(), Some(commit.clone()));
    assert_eq!(run.status(), RunStatus::Running);
    assert!(run.apply(&Event::Started(commit.clone())).is_err());
    assert!(run.apply(&Event::Asked(commit.clone())).is_err());
    assert!(run.apply(&Event::Approved(commit.clone())).is_err());
    run.apply(&Event::Proposed(commit.clone(), deed.clone()))
        .unwrap();
    assert_eq!(run.status(), RunStatus::Waiting);
    assert!(run.ready().is_empty());
    run.apply(&Event::Approved(commit.clone())).unwrap();
    assert_eq!(*status(&run, "commit"), Status::Pending);
    assert_eq!(run.ready(), std::slice::from_ref(&commit));
    run.apply(&Event::Started(commit.clone())).unwrap();

    // A yes is for one try.
    run.apply(&Event::Interrupted(commit.clone())).unwrap();
    assert_eq!(run.status(), RunStatus::Paused);
    run.apply(&Event::Retried(commit.clone())).unwrap();
    assert!(run.ready().is_empty());
    assert_eq!(run.places()[&commit].deed, None);
    run.apply(&Event::Proposed(commit.clone(), deed.clone()))
        .unwrap();
    run.apply(&Event::Approved(commit.clone())).unwrap();
    run.apply(&Event::Started(commit.clone())).unwrap();
    run.apply(&Event::Succeeded(commit, None, None)).unwrap();

    // Nor for what comes after.
    assert!(run.ready().is_empty());
    assert_eq!(run.to_propose(), Some(key("push")));
    run.apply(&Event::Proposed(key("push"), deed)).unwrap();
    run.apply(&Event::Rejected(key("push"), "no".into()))
        .unwrap();
    assert!(matches!(run.status(), RunStatus::Failed(_)));
    assert_eq!(run.to_propose(), None);
}

#[test]
fn a_cancelled_run_starts_nothing_and_stays_cancelled() {
    let mut run = start(&shells(&[("a", "", "attempts = 3"), ("b", "a", "")]));
    begin(&mut run, "a");
    run.apply(&Event::CancelAsked).unwrap();
    assert_eq!(run.status(), RunStatus::Running);
    run.apply(&Event::Cancelled(key("a"))).unwrap();
    assert_eq!(run.status(), RunStatus::Cancelled);
    assert!(ready(&mut run).is_empty());
    assert!(run.apply(&Event::Retried(key("a"))).is_err());
}

#[test]
fn the_limit_of_agent_runs_holds_across_a_loop() {
    let mut run = start(&FEATURE.replace("agent_runs = 9", "agent_runs = 3"));
    pass(&mut run, "plan", Some(PLAN));
    pass(&mut run, "build", None);
    pass(&mut run, "review#1", Some(CHANGE));
    assert!(matches!(run.status(), RunStatus::Failed(why) if why.contains("limit")));
}

#[test]
fn an_event_that_does_not_fit_changes_nothing() {
    let mut run = start(FEATURE);
    for event in [
        Event::Started(key("build")),
        Event::Started(key("nobody")),
        Event::Succeeded(key("plan"), None, None),
        Event::Approved(key("approve")),
        Event::Asked(key("plan")),
        Event::Pass("review-fix".into(), 2),
        Event::LoopDone("review-fix".into()),
        Event::Retried(key("plan")),
        Event::Cancelled(key("plan")),
    ] {
        let before = run.places().clone();
        assert!(run.apply(&event).is_err(), "{event:?}");
        assert_eq!(*run.places(), before, "{event:?}");
    }
    assert_eq!(ready(&mut run), ["plan"]);
}

/// Whatever happens to its steps, a run comes to an end or to a person, and
/// reading its events back gives the same run.
#[test]
fn any_history_ends_and_replays() {
    let mut seed = 7u32;
    let mut dice = |sides: u32| {
        seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        (seed >> 16) % sides
    };
    let mut ends: BTreeMap<&str, u32> = BTreeMap::new();
    let asks = FEATURE.replace("max = 2", "max = 2\non_exhausted = \"ask\"");
    for n in 0..4000 {
        let text = if n % 2 == 0 { FEATURE } else { &asks };
        let mut run = start(text);
        let mut events = Vec::new();
        let mut record = |run: &mut Run, event: Event| {
            run.apply(&event).unwrap_or_else(|why| panic!("{why}"));
            events.push(event);
        };
        for turn in 0.. {
            assert!(turn < 500, "{:?}", run.places());
            while let Some(event) = run.automatic() {
                record(&mut run, event);
            }
            for key in run.ready() {
                record(&mut run, Event::Started(key));
            }
            assert!(run.running().len() <= 2);
            if let Some(key) = run.running().first().cloned() {
                let output = match (key.step.as_str(), dice(2)) {
                    ("plan", _) => Some(PLAN),
                    ("review", 0) => Some(CHANGE),
                    ("review", _) => Some(APPROVE),
                    _ => None,
                };
                let event = match dice(20) {
                    0 => Event::Interrupted(key),
                    1 => Event::Failed {
                        key,
                        why: "exit 1".into(),
                        again: dice(2) == 0,
                        spoiled: dice(2) == 0,
                    },
                    2 => Event::CancelAsked,
                    _ => {
                        let files = left(&run, &key);
                        Event::Succeeded(key, output.map(|o| json::parse(o).unwrap()), files)
                    }
                };
                let cancelled = event == Event::CancelAsked;
                record(&mut run, event);
                if cancelled {
                    for key in run.running() {
                        record(&mut run, Event::Cancelled(key));
                    }
                }
                continue;
            }
            match run.status() {
                RunStatus::Waiting if !run.asking().is_empty() => {
                    let id = "review-fix".to_owned();
                    let event = match dice(3) {
                        0 => Event::LoopMore(id),
                        1 => Event::LoopTaken(id),
                        _ => Event::LoopRefused(id, "no".into()),
                    };
                    record(&mut run, event);
                }
                RunStatus::Waiting => record(&mut run, Event::Approved(key("approve"))),
                RunStatus::Paused => {
                    let cut = |s: &Status| *s == Status::Interrupted;
                    let places = run.places();
                    let found = places.iter().find(|(_, p)| cut(&p.status));
                    let key = found.unwrap().0.clone();
                    record(&mut run, Event::Retried(key));
                }
                RunStatus::Running => panic!("nothing runs, and nothing can: {events:?}"),
                over => {
                    *ends.entry(over.word()).or_default() += 1;
                    break;
                }
            }
        }
        let mut again = start(text);
        for event in &events {
            again.apply(event).unwrap();
        }
        assert_eq!(again.places(), run.places());
        assert_eq!(again.status(), run.status());
    }
    assert_eq!(ends.len(), 3, "{ends:?}");
}

/// The commit a person is asked about, of the files `tree`.
fn commit_of(tree: &str) -> json::Value {
    Deed::Commit {
        tree: tree.into(),
        base: "base".into(),
        branch: "flow/x/w".into(),
        message: "feat: x".into(),
        files: vec!["M a".into()],
        total: 1,
        warnings: Vec::new(),
    }
    .write()
}

/// `step` done, on the files `tree`.
fn ran_on(run: &mut Run, step: &str, tree: &str, changed: bool) {
    begin(run, step);
    let files = Files {
        commit: tree.into(),
        tree: tree.into(),
        changed,
    };
    run.apply(&Event::Succeeded(key(step), None, Some(files)))
        .unwrap();
    settle(run);
}

/// `text` with the steps of `needs` needing those instead. No file lets a
/// step write in a worktree while a commit there waits: only events do.
fn moved_needs(text: &str, needs: &[(&str, &str)]) -> Run {
    let mut flow = flow(text);
    for node in &mut flow.nodes {
        if let Node::Step(step) = node
            && let Some((_, need)) = needs.iter().find(|(id, _)| step.id == *id)
        {
            step.needs = vec![(*need).into()];
        }
    }
    Run::new(flow, &BTreeMap::new(), RULES).unwrap()
}

/// `e` and `b` write in `w`, `a` checks it, and `c` commits it.
fn committing(order: &[(&str, &str)]) -> String {
    let tree = "worktree = \"w\"";
    let check = "worktree = \"w\"\nverifies = \"tests\"";
    let mut steps = Vec::new();
    for (id, needs) in order {
        if *id == "c" {
            continue;
        }
        steps.push((*id, *needs, if *id == "a" { check } else { tree }));
    }
    let needs = order.iter().find(|(id, _)| *id == "c").map_or("", |s| s.1);
    shells(&steps)
        + &format!(
            "[[step]]\nid = \"c\"\nkind = \"git\"\ndo = \"commit\"\nneeds = [\"{needs}\"]\n\
             worktree = \"w\"\nrequires_fresh = [\"a\"]\nmessage = \"feat: x\"\n"
        )
}

/// A yes to a commit is for the files it was proposed with, and a check
/// that passed on others since says nothing of them.
#[test]
fn a_commit_is_approved_only_on_the_files_it_was_proposed_with() {
    // Proposed on 1, then `b` makes it 2 and the check passes there.
    let text = committing(&[("e", ""), ("b", "e"), ("a", "b"), ("c", "a")]);
    let mut run = moved_needs(&text, &[("c", "e")]);
    ran_on(&mut run, "e", "1", true);
    assert_eq!(run.to_propose(), Some(key("c")));
    run.apply(&Event::Proposed(key("c"), commit_of("1")))
        .unwrap();
    ran_on(&mut run, "b", "2", true);
    ran_on(&mut run, "a", "2", false);
    let why = run.apply(&Event::Approved(key("c"))).unwrap_err();
    assert!(why.contains("proposed again"), "{why}");
    assert_eq!(*status(&run, "c"), Status::Waiting);

    // The check and the proposal agree, and the files moved on after both.
    let text = committing(&[("e", ""), ("a", "e"), ("c", "a"), ("b", "c")]);
    let checked = |deed: json::Value| {
        let mut run = moved_needs(&text, &[("b", "a")]);
        ran_on(&mut run, "e", "1", true);
        ran_on(&mut run, "a", "1", false);
        run.apply(&Event::Proposed(key("c"), deed)).unwrap();
        run
    };
    let mut run = checked(commit_of("1"));
    ran_on(&mut run, "b", "2", true);
    assert!(run.apply(&Event::Approved(key("c"))).is_err());

    // Nor is a yes for a commit of files nobody checked, or one that
    // cannot be read.
    for deed in [commit_of("2"), json::string("this")] {
        let mut run = checked(deed);
        assert!(run.apply(&Event::Approved(key("c"))).is_err());
    }

    let mut run = checked(commit_of("1"));
    run.apply(&Event::Approved(key("c"))).unwrap();
    assert!(run.ready().contains(&key("c")));
}

/// The ids of a built-in flow, in the order of its file.
fn ids(flow: &Flow) -> Vec<&str> {
    flow.nodes.iter().map(Node::id).collect()
}

#[test]
fn every_builtin_reads_with_and_without_a_check() {
    use super::builtin::Builtin;
    for builtin in Builtin::ALL {
        assert_eq!(Builtin::named(builtin.name()), Some(builtin));
        assert!(!builtin.title().is_empty());
        for check in [false, true] {
            let text = builtin.text(check);
            let flow = def::parse(&text).unwrap_or_else(|e| panic!("{builtin:?} {check}: {e:?}"));
            assert_eq!(flow.name, builtin.name());
            let definition = builtin.definition(check);
            assert!(definition.is_own());
            assert_eq!(definition.text(), text);
            // One account is enough for any of them.
            for step in flow.nodes.iter().flat_map(Node::steps) {
                if let Work::Agent(agent) = &step.work {
                    assert_eq!(agent.different_provider_from, None, "{}", step.id);
                }
            }
        }
    }
    assert_eq!(Builtin::named("feature"), None);
}

#[test]
fn a_builtins_roles_come_from_its_agents() {
    use super::builtin::Builtin;
    assert_eq!(Builtin::Change.roles(), ["builder", "reviewer"]);
    assert_eq!(Builtin::Fix.roles(), ["builder", "reviewer"]);
    assert_eq!(Builtin::Review.roles(), ["reviewer"]);
}

#[test]
fn a_change_checks_only_when_given_a_command() {
    use super::builtin::Builtin;
    for builtin in [Builtin::Change, Builtin::Fix] {
        let with = builtin.flow(true);
        assert_eq!(ids(&with), ["build", "check", "review", "commit"]);
        let inputs: Vec<&str> = with.inputs.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(inputs, ["task", "check"]);
        let commit = with.nodes[3].steps()[0].clone();
        assert_eq!(commit.requires_fresh(), ["check"]);
        assert!(commit.asks_first());
        let Work::Shell(check) = &with.nodes[1].steps()[0].work else {
            panic!("the check is a command");
        };
        assert_eq!(check.verifies.as_deref(), Some("check"));
        assert!(check.clean);
        assert_eq!(check.tree.as_deref(), Some("work"));

        let without = builtin.flow(false);
        assert_eq!(ids(&without), ["build", "review", "commit"]);
        assert_eq!(without.inputs.len(), 1);
        assert!(without.nodes[2].steps()[0].requires_fresh().is_empty());

        let Work::Agent(build) = &without.nodes[0].steps()[0].work else {
            panic!("the build is an agent");
        };
        assert_eq!(build.access, crate::provider::Access::Write);
        assert_eq!(build.tree.as_deref(), Some("work"));
        let Work::Agent(review) = &without.nodes[1].steps()[0].work else {
            panic!("the review is an agent");
        };
        assert_eq!(review.access, crate::provider::Access::Read);
        assert!(review.schema.is_some());
    }
    let plan = Builtin::Change.plan(true);
    assert!(plan.starts_with("change: "), "{plan}");
    assert!(
        plan.contains("commit, after review: asks you, then commits what is in work"),
        "{plan}"
    );
    assert!(!Builtin::Change.plan(false).contains("check"));
}

#[test]
fn a_fix_is_reproduced_first() {
    use super::builtin::Builtin;
    let mut run = start(&Builtin::Fix.text(false));
    settle(&mut run);
    let asked = run.prompt(&key("build")).unwrap();
    assert!(asked.contains("dark mode"), "{asked}");
    assert!(asked.contains("Reproduce it first"), "{asked}");
    let change = start(&Builtin::Change.text(false));
    assert!(!change.prompt(&key("build")).unwrap().contains("Reproduce"));
}

/// Built, checked and reviewed, a change waits for a yes to its commit,
/// which may have one: the check passed on the files it commits.
#[test]
fn a_change_goes_to_its_commit_and_waits() {
    use super::builtin::Builtin;
    for check in [true, false] {
        let mut run = start(&Builtin::Change.text(check));
        pass(&mut run, "build", None);
        if check {
            assert_eq!(ready(&mut run), ["check"]);
            pass(&mut run, "check", None);
        }
        assert_eq!(ready(&mut run), ["review"]);
        pass(&mut run, "review", Some(APPROVE));
        assert!(run.ready().is_empty());
        assert_eq!(run.to_propose(), Some(key("commit")));
        run.apply(&Event::Proposed(key("commit"), commit_of("build")))
            .unwrap();
        assert_eq!(run.status(), RunStatus::Waiting);
        assert_eq!(run.may_approve(&key("commit")), Ok(()));
    }
}

#[test]
fn retrying_an_interrupted_clean_check_keeps_the_build_and_requires_review() {
    let mut run = start(&super::builtin::Builtin::Change.text(true));
    pass(&mut run, "build", None);
    begin(&mut run, "check");
    run.apply(&Event::Interrupted(key("check"))).unwrap();
    settle(&mut run);
    assert_eq!(status(&run, "check"), &Status::Interrupted);
    assert_eq!(run.to_propose(), None);
    run.apply(&Event::Retried(key("check"))).unwrap();
    assert_eq!(ready(&mut run), ["check"]);
    pass(&mut run, "check", None);
    assert_eq!(run.places()[&key("build")].attempts, 1);
    assert_eq!(run.places()[&key("check")].attempts, 2);
    assert_eq!(ready(&mut run), ["review"]);
    assert_eq!(run.to_propose(), None);
}

#[test]
fn a_change_whose_check_fails_is_not_committed() {
    use super::builtin::Builtin;
    let mut run = start(&Builtin::Change.text(true));
    pass(&mut run, "build", None);
    fail(&mut run, "check");
    assert!(matches!(run.status(), RunStatus::Failed(_)));
    assert_eq!(run.to_propose(), None);
}

#[test]
fn a_review_only_writes_nothing_and_commits_nothing() {
    use super::builtin::Builtin;
    let flow = Builtin::Review.flow(true);
    assert_eq!(flow, Builtin::Review.flow(false));
    assert_eq!(ids(&flow), ["review"]);
    for step in flow.nodes.iter().flat_map(Node::steps) {
        assert!(!matches!(step.work, Work::Git(_) | Work::Shell(_)));
        assert!(step.tree().is_none_or(|(_, writes)| !writes));
    }
    let mut run = start(&Builtin::Review.text(false));
    pass(&mut run, "review", Some(CHANGE));
    assert_eq!(run.status(), RunStatus::Succeeded);
    assert_eq!(run.to_propose(), None);
}

/// What a run committed is pushed once it succeeded, and a pull request is
/// opened once that is pushed. The same told twice changes nothing.
#[test]
fn only_what_a_run_committed_is_pushed_and_only_after() {
    use super::builtin::Builtin;
    use super::state::Pushed;
    let branch = "flow/dark-mode-0a1b2c";
    let pushed = Pushed {
        commit: "c1".into(),
        local_branch: branch.into(),
        remote: "origin".into(),
        remote_branch: branch.into(),
        url: None,
    };
    let url = "https://github.com/sample/garden/pull/1";
    let fits = |run: &Run, event: Event| run.clone().apply(&event).is_ok();

    let mut run = start(&Builtin::Change.text(false));
    pass(&mut run, "build", None);
    pass(&mut run, "review", Some(APPROVE));
    run.apply(&Event::Proposed(key("commit"), commit_of("build")))
        .unwrap();
    assert!(!fits(&run, Event::Pushed(pushed.clone())), "not before");
    run.apply(&Event::Approved(key("commit"))).unwrap();
    begin(&mut run, "commit");
    let output = json::object([
        ("commit", json::string("c1")),
        ("branch", json::string(branch)),
    ]);
    run.apply(&Event::Succeeded(key("commit"), Some(output), None))
        .unwrap();
    assert_eq!(run.status(), RunStatus::Succeeded);
    assert_eq!(run.committed(), Some(("c1".into(), branch.into())));
    assert!(
        !fits(&run, Event::PrOpened(url.into())),
        "not before a push"
    );
    let other = Pushed {
        commit: "c2".into(),
        ..pushed.clone()
    };
    assert!(!fits(&run, Event::Pushed(other)), "not of another commit");

    for _ in 0..2 {
        run.apply(&Event::Pushed(pushed.clone())).unwrap();
    }
    let elsewhere = Pushed {
        remote_branch: format!("{branch}-2"),
        ..pushed.clone()
    };
    assert!(!fits(&run, Event::Pushed(elsewhere)), "not a second push");
    for _ in 0..2 {
        run.apply(&Event::PrOpened(url.into())).unwrap();
    }
    assert!(!fits(&run, Event::PrOpened(format!("{url}0"))));
    assert_eq!(run.pushed(), Some(&pushed));
    assert_eq!(run.pull_request(), Some(url));
    assert_eq!(run.status(), RunStatus::Succeeded);
    assert!(!fits(&run, Event::CancelAsked));

    // Nor of a run that committed nothing.
    let mut run = start(&Builtin::Review.text(false));
    pass(&mut run, "review", Some(CHANGE));
    assert_eq!(run.committed(), None);
    assert!(!fits(&run, Event::Pushed(pushed)));
}
