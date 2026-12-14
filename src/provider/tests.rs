//! The adapters on output recorded from the real programs, and the whole
//! way through on a stand-in for them (`scripts/fake-agent.py`). No test
//! calls a provider.

use super::*;
use crate::platform::process_alive;
use crate::process::{Leftovers, SIGINT, SIGTERM};
use std::time::Duration;

const BOTH: [Kind; 2] = Kind::ALL;

/// Never passed, by either adapter, for any request.
const NEVER: [&str; 12] = [
    "--dangerously-skip-permissions",
    "--allow-dangerously-skip-permissions",
    "bypassPermissions",
    "--dangerously-bypass-approvals-and-sandbox",
    "--dangerously-bypass-hook-trust",
    "danger-full-access",
    "--approve-for-me",
    "--trust",
    "--bare",
    // Drops Codex's permission profile.
    "--sandbox",
    "sandbox_mode",
    "--last",
];

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Scratch {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "crc-provider-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(crate::platform::canonical(&dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn profile(provider: Kind) -> Profile {
    Profile {
        id: "sample".into(),
        provider,
        executable: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-agent.py")),
        config_dir: None,
        wider_sandbox: true,
        model: None,
        args: Vec::new(),
        env: Vec::new(),
        folders: Vec::new(),
        mcp: Vec::new(),
    }
}

fn request(prompt: &str, scratch: &Scratch) -> Request {
    Request {
        prompt: prompt.into(),
        dir: scratch.0.clone(),
        access: Access::Write,
        shell: true,
        schema: None,
        session: Session::New,
        max_turns: None,
        scratch: scratch.0.clone(),
        temp: Some("/private/tmp/own".into()),
        hidden: vec!["/private/keys \"a\"".into()],
        read_only: vec!["/repo/.git".into()],
        reads: Vec::new(),
    }
}

fn word() -> Value {
    crate::json::parse(
        r#"{"type":"object","additionalProperties":false,"required":["word"],
            "properties":{"word":{"type":"string"}}}"#,
    )
    .unwrap()
}

fn args(launch: &Launch) -> Vec<String> {
    launch
        .args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Runs the stand-in as `profile`, and answers with the events too.
fn ran(profile: &Profile, request: &Request, limits: &Limits) -> (Outcome, Vec<Event>) {
    let cancel = Cancel::default();
    ran_until(profile, request, limits, &cancel, &mut |_| {})
}

fn ran_until(
    profile: &Profile,
    request: &Request,
    limits: &Limits,
    cancel: &Cancel,
    saw: &mut dyn FnMut(&Event),
) -> (Outcome, Vec<Event>) {
    let program = program(profile).unwrap();
    let (launch, decoder) = launch(profile, &program, request).unwrap();
    let mut events = Vec::new();
    let outcome = run(
        &launch,
        decoder,
        request.schema.as_ref(),
        limits,
        cancel,
        &mut |happened| {
            if let Happened::Event(event) = happened {
                saw(&event);
                events.push(event);
            }
        },
    );
    (outcome, events)
}

fn limits() -> Limits {
    Limits {
        wait: Some(Duration::from_secs(60)),
        stop: vec![
            (SIGINT, Duration::from_millis(300)),
            (SIGTERM, Duration::from_millis(300)),
        ],
        ..Limits::default()
    }
}

fn why(outcome: &Outcome) -> Why {
    outcome.result.as_ref().unwrap_err().why
}

fn text(outcome: &Outcome) -> &str {
    &outcome.result.as_ref().unwrap().text
}

fn gone(pid: &str) -> bool {
    let pid: u64 = pid.trim().parse().unwrap();
    (0..100).any(|_| {
        std::thread::sleep(Duration::from_millis(20));
        !process_alive(pid)
    })
}

#[test]
fn a_finished_turn_is_a_success_for_both() {
    for kind in BOTH {
        let scratch = Scratch::new();
        let (outcome, events) = ran(&profile(kind), &request("FAKE ok", &scratch), &limits());
        assert_eq!(text(&outcome), "done", "{kind:?}");
        assert!(matches!(&events[0], Event::Started { session, .. }
            if Some(session) == outcome.session.as_ref()));
        assert_eq!((outcome.usage.input, outcome.usage.cached), (10, 4));
        assert_eq!(outcome.usage.output, 2);

        let mut shaped = request("FAKE ok", &scratch);
        shaped.schema = Some(word());
        let (outcome, _) = ran(&profile(kind), &shaped, &limits());
        let value = outcome.result.unwrap().value.unwrap();
        assert_eq!(value.get("word").and_then(Value::as_str), Some("done"));
    }
}

/// Each of these ends with code 0 but `late`, and none is a success.
#[test]
fn nothing_short_of_a_finished_turn_is_a_success() {
    for kind in BOTH {
        for (mode, expected) in [
            ("silent", Why::NoResult),
            ("half", Why::NoResult),
            ("again", Why::NoResult),
            ("late", Why::Exit(3)),
        ] {
            let scratch = Scratch::new();
            let (outcome, _) = ran(
                &profile(kind),
                &request(&format!("FAKE {mode}"), &scratch),
                &limits(),
            );
            assert_eq!(why(&outcome), expected, "{kind:?} {mode}");
            assert!(outcome.session.is_some(), "{kind:?} {mode}");
        }
        let scratch = Scratch::new();
        let mut shaped = request("FAKE noshape", &scratch);
        shaped.schema = Some(word());
        let (outcome, _) = ran(&profile(kind), &shaped, &limits());
        assert_eq!(why(&outcome), Why::BadOutput, "{kind:?}");
    }
}

#[test]
fn a_session_is_gone_on_with_and_another_is_not_taken_for_it() {
    let id = "12345678-0000-4000-8000-000000000000";
    for kind in BOTH {
        let scratch = Scratch::new();
        let mut request = request("FAKE ok", &scratch);
        request.session = Session::Resume(id.into());
        let (outcome, _) = ran(&profile(kind), &request, &limits());
        assert!(outcome.result.is_ok(), "{kind:?}");
        assert_eq!(outcome.session.as_deref(), Some(id));

        request.prompt = "FAKE elsewhere".into();
        let (outcome, _) = ran(&profile(kind), &request, &limits());
        assert_eq!(why(&outcome), Why::NoResult, "{kind:?}");

        for odd in ["", "--last", "/tmp/x.jsonl", "a b"] {
            request.session = Session::Resume(odd.into());
            assert!(launch(&profile(kind), Path::new("/x"), &request).is_err());
        }
    }
}

#[test]
fn lines_that_are_not_understood_are_counted_and_passed_over() {
    for kind in BOTH {
        let scratch = Scratch::new();
        let (outcome, _) = ran(
            &profile(kind),
            &request("FAKE garbage", &scratch),
            &limits(),
        );
        assert_eq!(text(&outcome), "done", "{kind:?}");
        assert_eq!(outcome.unread, 3, "{kind:?}");
        let (outcome, _) = ran(&profile(kind), &request("FAKE flood", &scratch), &limits());
        assert_eq!(text(&outcome), "done", "{kind:?}");
        assert_eq!(outcome.unread, 1, "{kind:?}");
    }
}

#[test]
fn a_time_limit_and_a_cancel_stop_everything_it_started() {
    for kind in BOTH {
        for mode in ["hang", "stubborn"] {
            let scratch = Scratch::new();
            let request = request(&format!("FAKE {mode}"), &scratch);
            let cancel = Cancel::default();
            let mut child = String::new();
            let (outcome, _) =
                ran_until(&profile(kind), &request, &limits(), &cancel, &mut |event| {
                    if let Event::Text(pid) = event {
                        child = pid.clone();
                        cancel.cancel();
                    }
                });
            assert_eq!(why(&outcome), Why::Cancelled, "{kind:?} {mode}");
            assert!(gone(&child), "{kind:?} {mode}");
        }
        let scratch = Scratch::new();
        let short = Limits {
            wait: Some(Duration::from_secs(1)),
            ..limits()
        };
        let (outcome, _) = ran(&profile(kind), &request("FAKE hang", &scratch), &short);
        assert_eq!(why(&outcome), Why::TimedOut, "{kind:?}");
        let (outcome, _) = ran(&profile(kind), &request("FAKE orphan", &scratch), &limits());
        assert!(gone(text(&outcome)), "{kind:?}");
    }
    assert_eq!(limits().leftovers, Leftovers::Stop);
}

/// One account's variables never reach another's run, nor do crc's own.
#[test]
fn a_run_has_its_profiles_environment_and_no_more() {
    for kind in BOTH {
        let scratch = Scratch::new();
        let mut profile = profile(kind);
        profile.config_dir = Some("/accounts/work".into());
        profile.env = vec![("SAMPLE".into(), "1".into())];
        let (outcome, _) = ran(&profile, &request("FAKE env", &scratch), &limits());
        let names: Vec<&str> = text(&outcome).lines().collect();
        assert!(names.contains(&"SAMPLE") && names.contains(&kind.config_variable()));
        // cargo sets it for this test.
        assert!(!names.contains(&"CARGO_MANIFEST_DIR"));
        for name in names {
            assert!(
                !name.contains("KEY") && !name.contains("TOKEN") && !name.contains("SOCK"),
                "{name}"
            );
        }
        profile.config_dir = None;
        profile.env.clear();
        let (outcome, _) = ran(&profile, &request("FAKE env", &scratch), &limits());
        assert!(!text(&outcome).contains(kind.config_variable()));
    }
}

#[test]
fn a_program_that_is_not_there_is_said_and_no_other_is_tried() {
    for kind in BOTH {
        let mut profile = profile(kind);
        profile.executable = Some("/no/such/agent".into());
        assert!(program(&profile).unwrap_err().contains("/no/such/agent"));
        let scratch = Scratch::new();
        let (launch, decoder) = launch(
            &profile,
            Path::new("/no/such/agent"),
            &request("x", &scratch),
        )
        .unwrap();
        let outcome = run(
            &launch,
            decoder,
            None,
            &limits(),
            &Cancel::default(),
            &mut |_| {},
        );
        assert_eq!(why(&outcome), Why::Start);
    }
}

#[test]
fn no_request_widens_what_an_agent_may_do() {
    for kind in BOTH {
        for access in [Access::Read, Access::Write] {
            for session in [Session::New, Session::Resume("abc".into())] {
                let scratch = Scratch::new();
                // A prompt is data: what it says never becomes an argument.
                let mut request = request("--dangerously-skip-permissions", &scratch);
                request.access = access;
                request.session = session;
                request.schema = Some(word());
                let mut profile = profile(kind);
                profile.model = Some("sample-model".into());
                let (launch, _) = launch(&profile, Path::new("/x"), &request).unwrap();
                let args = args(&launch);
                for arg in &args {
                    for never in NEVER {
                        assert!(!arg.contains(never), "{kind:?} {access:?}: {arg}");
                    }
                }
                assert_eq!(launch.input, request.prompt.as_bytes());
                assert!(args.contains(&"sample-model".to_owned()));
            }
        }
    }
}

#[test]
fn claude_is_always_kept_from_the_repositorys_hooks_and_servers() {
    let scratch = Scratch::new();
    for (access, shell) in [
        (Access::Read, false),
        (Access::Read, true),
        (Access::Write, false),
        (Access::Write, true),
    ] {
        let mut request = request("x", &scratch);
        (request.access, request.shell) = (access, shell);
        let (launch, _) = launch(&profile(Kind::Claude), Path::new("/x"), &request).unwrap();
        let args = args(&launch).join(" ");
        for part in [
            "--setting-sources user",
            "--strict-mcp-config",
            "--permission-prompts none",
        ] {
            assert!(args.contains(part), "{args}");
        }
        assert_eq!(args.contains("Bash"), access == Access::Write && shell);
        assert_eq!(args.contains("Edit"), access == Access::Write);
        assert_eq!(args.contains("--restricted"), access == Access::Read);
        assert!(!launch.confines_itself);
        assert!(!args.contains("--add-dir"), "{args}");
    }
}

/// The other repositories of a project are opened to its file tools, one by
/// one; crc's sandbox keeps them from being changed.
#[test]
fn claude_and_codex_are_given_the_folders_they_read() {
    let scratch = Scratch::new();
    let mut request = request("x", &scratch);
    request.reads = vec!["/projects/api".into(), "/projects/in fra".into()];
    for access in [Access::Read, Access::Write] {
        request.access = access;
        let (launch, _) = launch(&profile(Kind::Claude), Path::new("/x"), &request).unwrap();
        let args = args(&launch);
        for folder in &request.reads {
            let at = args.iter().position(|a| a == folder.to_str().unwrap());
            let at = at.expect("the folder is given");
            assert_eq!(args[at - 1], "--add-dir");
        }
    }
    let rules = codex::permissions(&request).unwrap().join("\n");
    assert!(rules.contains("\"/projects/api\"=\"read\""), "{rules}");
    assert!(rules.contains("\"/projects/in fra\"=\"read\""), "{rules}");
    // What is hidden in one stays hidden.
    request.hidden.push("/projects/api/.env".into());
    let rules = codex::permissions(&request).unwrap().join("\n");
    assert!(rules.contains("\"/projects/api/.env\"=\"deny\""), "{rules}");
}

#[test]
fn codex_is_given_its_permissions_in_full() {
    let scratch = Scratch::new();
    let mut asked = request("x", &scratch);
    let (launched, _) = launch(&profile(Kind::Codex), Path::new("/x"), &asked).unwrap();
    assert!(launched.confines_itself);
    let all = args(&launched).join("\n");
    for part in [
        "--ignore-user-config",
        "--ignore-rules",
        "project_doc_max_bytes=0",
        "--strict-config",
        "default_permissions=\"crc\"",
        "permissions.crc.network={enabled=false}",
        "\":minimal\"=\"read\"",
        "\"/usr\"=\"read\"",
        "\"/private/tmp\"=\"deny\"",
        "\"/private/var/tmp\"=\"deny\"",
        "\":workspace_roots\"={\".\"=\"write\",\".git\"=\"read\"}",
        "\"/repo/.git\"=\"read\"",
        // A quote in a name does not end the rule.
        "\"/private/keys \\\"a\\\"\"=\"deny\"",
    ] {
        assert!(all.contains(part), "{part}: {all}");
    }
    // Codex refuses rules that name a path twice.
    asked.hidden.extend(asked.hidden.clone());
    asked.hidden.push("/both".into());
    asked.read_only.push("/both".into());
    let rules = codex::permissions(&asked).unwrap().join("\n");
    assert_eq!(rules.matches("/private/keys").count(), 1, "{rules}");
    assert_eq!(rules.matches("\"/both\"").count(), 1, "{rules}");
    assert!(rules.contains("\"/both\"=\"deny\""), "{rules}");
    asked.access = Access::Read;
    let rules = codex::permissions(&asked).unwrap().join("\n");
    // Its own temporary folder, and never the one all programs share.
    assert_eq!(rules.matches("write").count(), 1, "{rules}");
    assert!(rules.contains("\"/private/tmp/own\"=\"write\""), "{rules}");
    assert!(!rules.contains(":tmpdir"), "{rules}");
    let temp = ("TMPDIR".to_owned(), "/private/tmp/own".to_owned());
    assert!(launched.env.contains(&temp));
    let git = ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned());
    assert!(launched.env.contains(&git));
    // A toolchain inside what is hidden is not opened by its longer path.
    asked.hidden.push("/usr".into());
    let rules = codex::permissions(&asked).unwrap().join("\n");
    assert!(!rules.contains("\"/usr/"), "{rules}");
    assert!(rules.contains("\"/usr\"=\"deny\""), "{rules}");
    asked.access = Access::Write;
    asked.shell = false;
    assert!(launch(&profile(Kind::Codex), Path::new("/x"), &asked).is_err());
}

/// What a decoder makes of a recorded run that was asked to be `session`.
fn recorded(kind: Kind, stream: &str, shaped: bool) -> (Report, Vec<Event>) {
    let scratch = Scratch::new();
    let mut request = request("x", &scratch);
    request.schema = shaped.then(word);
    let first = crate::json::parse(stream.lines().next().unwrap()).unwrap();
    let id = text_of(&first, "session_id").or_else(|| text_of(&first, "thread_id"));
    request.session = Session::Resume(id.unwrap());
    let (_, mut decoder) = launch(&profile(kind), Path::new("/x"), &request).unwrap();
    let mut events = Vec::new();
    let mut last = None;
    for line in stream.lines() {
        for event in decoder.line(line.as_bytes()) {
            if let Event::Text(text) = &event {
                last = Some(text.clone());
            }
            events.push(event);
        }
    }
    if let (Kind::Codex, Some(last)) = (kind, last) {
        std::fs::write(scratch.0.join("last-message"), last).unwrap();
    }
    (decoder.finish(), events)
}

#[test]
fn recorded_claude_runs_are_read_for_what_they_were() {
    let (report, events) = recorded(
        Kind::Claude,
        include_str!("fixtures/claude-read.jsonl"),
        true,
    );
    assert_eq!(
        report.result.as_deref(),
        Ok(r#"{"word":"NONE","file":"alpha"}"#)
    );
    assert_eq!(report.unread, 0);
    assert_eq!(report.usage.input, 4 + 6143 + 5990);
    assert!(report.usage.dollars.unwrap() > 0.0);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, Event::ToolStarted { name, about, .. }
        if name == "Read" && about.as_deref() == Some("/work/repo/a.txt")))
    );

    for (stream, why) in [
        // Ended with code 0.
        (include_str!("fixtures/claude-int.jsonl"), Why::Failed),
        // Its subtype is success.
        (include_str!("fixtures/claude-nologin.jsonl"), Why::Login),
        (include_str!("fixtures/claude-badmodel.jsonl"), Why::Failed),
        (include_str!("fixtures/claude-maxturns.jsonl"), Why::Limit),
    ] {
        let (report, _) = recorded(Kind::Claude, stream, false);
        let failure = report.result.unwrap_err();
        assert_eq!(failure.why, why, "{failure:?}");
        assert!(!failure.said.is_empty());
    }
}

#[test]
fn recorded_codex_runs_are_read_for_what_they_were() {
    let (report, _) = recorded(Kind::Codex, include_str!("fixtures/codex-read.jsonl"), true);
    assert_eq!(
        report.result.as_deref(),
        Ok(r#"{"word":"PELICAN","file":"alpha"}"#)
    );
    assert_eq!(report.usage.input, 41234);
    assert_eq!(report.usage.dollars, None);

    let (report, events) = recorded(
        Kind::Codex,
        include_str!("fixtures/codex-write.jsonl"),
        false,
    );
    assert_eq!(report.result.as_deref(), Ok("done"));
    assert!(events.iter().any(|e| matches!(
        e,
        Event::ToolEnded {
            failed: true,
            code: Some(6),
            ..
        }
    )));

    for (stream, why) in [
        (include_str!("fixtures/codex-int.jsonl"), Why::NoResult),
        (include_str!("fixtures/codex-nologin.jsonl"), Why::Login),
        (include_str!("fixtures/codex-badmodel.jsonl"), Why::Failed),
    ] {
        let (report, _) = recorded(Kind::Codex, stream, false);
        assert_eq!(report.result.unwrap_err().why, why);
    }
}

/// Written after Codex's description of its events; no recording has an edit.
#[test]
fn an_edit_codex_only_tells_of_afterwards_has_a_beginning() {
    let edit = r#"{"type":"item.completed","item":{"id":"item_1","type":"file_change","changes":[{"path":"a.txt","kind":"update"},{"path":"b.txt","kind":"add"}],"status":"completed"}}"#;
    let scratch = Scratch::new();
    let request = request("x", &scratch);
    let (_, mut decoder) = launch(&profile(Kind::Codex), Path::new("/x"), &request).unwrap();
    assert_eq!(
        decoder.line(edit.as_bytes()),
        [
            Event::ToolStarted {
                id: "item_1".into(),
                name: "file_change".into(),
                about: Some("a.txt, b.txt".into()),
            },
            Event::ToolEnded {
                id: "item_1".into(),
                failed: false,
                code: None,
            },
        ]
    );
}

/// Cut at any line, a run that was a success is not one.
#[test]
fn a_stream_that_stops_early_is_never_a_success() {
    for (kind, stream) in [
        (Kind::Claude, include_str!("fixtures/claude-read.jsonl")),
        (Kind::Codex, include_str!("fixtures/codex-read.jsonl")),
    ] {
        let lines: Vec<&str> = stream.lines().collect();
        for end in 1..lines.len() {
            let (report, _) = recorded(kind, &lines[..end].join("\n"), false);
            assert_eq!(
                report.result.unwrap_err().why,
                Why::NoResult,
                "{kind:?} cut after {end}"
            );
        }
    }
}

#[test]
fn output_is_put_back_into_lines_wherever_it_was_cut() {
    let whole = b"{\"a\":1}\n\n{\"b\":2}\n{\"c\":3}";
    for size in 1..whole.len() {
        let mut got = Vec::new();
        let mut lines = Lines::default();
        for piece in whole.chunks(size) {
            lines.push(piece, &mut |l| got.push(l.to_vec()));
        }
        assert!(!lines.end(&mut |l| got.push(l.to_vec())));
        assert_eq!(
            got,
            [&b"{\"a\":1}"[..], b"", b"{\"b\":2}", b"{\"c\":3}"],
            "{size}"
        );
    }
}

#[test]
fn ids_are_random_uuids() {
    let (a, b) = (uuid().unwrap(), uuid().unwrap());
    assert_ne!(a, b);
    assert_eq!(a.len(), 36);
    assert_eq!(&a[14..15], "4");
    assert!("89ab".contains(&a[19..20]));
}
