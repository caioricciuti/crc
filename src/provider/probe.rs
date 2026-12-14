//! `crc --flow probe [profile]`: whether a profile can run, found out
//! without asking a model anything.
//!
//! The program is there, it is signed in and as whom, and the sandbox it
//! runs in holds, crc's for Claude and its own for Codex: a planted file it
//! must not read, folders it must not write and a port of ours it must not
//! reach, each beside one it may, so a sandbox that refuses everything does
//! not pass either.

use super::profile::{self, Kind, Profile};
use super::{Access, Request, Session, codex};
use crate::flow::sandbox::Temp;
use crate::json::Value;
use crate::process::{self, Cancel, End, Limits, Said};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// The versions whose output the adapters were written against.
const READ: [(Kind, &str); 2] = [(Kind::Claude, "2.1.336"), (Kind::Codex, "0.173.0")];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Good,
    /// Worth knowing, and no reason not to run.
    Note,
    Bad,
}

#[derive(Clone, Debug)]
pub struct Finding {
    pub mark: Mark,
    pub said: String,
}

impl Finding {
    fn new(mark: Mark, said: impl Into<String>) -> Finding {
        Finding {
            mark,
            said: said.into(),
        }
    }
}

/// Probes the profile called `id`, or all of them, and prints what it finds.
/// The code to exit with: 0 when every one can run.
pub fn run(id: Option<&str>) -> i32 {
    let Some(path) = profile::path() else {
        eprintln!("crc: no home folder to look for profiles in");
        return 1;
    };
    let profiles = match profile::load(&path) {
        Ok(profiles) => profiles,
        Err(problems) => {
            for problem in problems {
                eprintln!("crc: {problem}");
            }
            return 1;
        }
    };
    let chosen: Vec<&Profile> = profiles
        .iter()
        .filter(|p| id.is_none_or(|id| p.id == id))
        .collect();
    if chosen.is_empty() {
        match id {
            Some(id) => eprintln!("crc: no profile called {id} in {}", path.display()),
            None => eprintln!("crc: no profiles in {}", path.display()),
        }
        return 1;
    }
    let mut good = true;
    for profile in chosen {
        println!("{} ({})", profile.id, profile.provider.name());
        for finding in probe(profile) {
            let mark = match finding.mark {
                Mark::Good => "ok  ",
                Mark::Note => "note",
                Mark::Bad => "BAD ",
            };
            println!("  {mark}  {}", finding.said);
            good &= finding.mark != Mark::Bad;
        }
    }
    i32::from(!good)
}

pub fn probe(profile: &Profile) -> Vec<Finding> {
    let mut found = Vec::new();
    if profile.folders.is_empty() {
        found.push(Finding::new(
            Mark::Bad,
            "it has no folders, so it runs nowhere",
        ));
    }
    for folder in profile.folders.iter().filter(|f| !f.is_dir()) {
        found.push(Finding::new(
            Mark::Note,
            format!("{} is not there", folder.display()),
        ));
    }
    if let Some(dir) = profile.config_dir.as_deref().filter(|d| !d.is_dir()) {
        found.push(Finding::new(
            Mark::Bad,
            format!("config_dir {} is not there", dir.display()),
        ));
        // The program would make it, and a login to go in it.
        return found;
    }
    let program = match super::program(profile) {
        Ok(program) => program,
        Err(why) => {
            found.push(Finding::new(Mark::Bad, why));
            return found;
        }
    };
    found.push(version(profile, &program));
    found.push(login(profile, &program));
    if let Err(why) = profile.agrees() {
        found.push(Finding::new(Mark::Bad, why));
    }
    found.push(match profile.provider {
        Kind::Codex => match sandbox(profile, &program) {
            Ok(()) => Finding::new(
                Mark::Good,
                "its sandbox hides what it should, writes only its folder and a temporary one, \
                 and has no network",
            ),
            Err(why) => Finding::new(Mark::Bad, format!("its sandbox does not hold: {why}")),
        },
        // It has none for its file tools, so crc's goes around all of it.
        Kind::Claude => match crate::flow::sandbox::probe() {
            Ok(()) => Finding::new(
                Mark::Good,
                "crc's sandbox holds; inside it Claude still has HTTPS and the login keychain",
            ),
            Err(why) => Finding::new(Mark::Bad, why),
        },
    });
    found
}

struct Printed {
    end: End,
    out: String,
    err: String,
}

/// Runs the profile's program with `args`, for a few seconds at most.
fn ask(profile: &Profile, program: &Path, args: &[String]) -> Result<Printed, String> {
    ask_with(program, args, super::account(profile))
}

fn ask_with(
    program: &Path,
    args: &[String],
    env: Vec<(String, String)>,
) -> Result<Printed, String> {
    let mut command = Command::new(program);
    process::clean_environment(&mut command, &super::search_path());
    command.args(args).envs(env).current_dir("/");
    let (mut out, mut err) = (process::Tail::new(64 * 1024), process::Tail::new(4096));
    let limits = Limits {
        wait: Some(Duration::from_secs(20)),
        stop: vec![(process::SIGTERM, Duration::from_secs(1))],
        ..Limits::default()
    };
    let exit = process::run(
        &mut command,
        None,
        &limits,
        &Cancel::default(),
        &mut |said| match said {
            Said::Out(bytes) => out.push(bytes),
            Said::Err(bytes) => err.push(bytes),
            Said::Started { .. } => {}
        },
    )
    .map_err(|e| format!("{}: {e}", program.display()))?;
    let text = |tail: process::Tail| {
        String::from_utf8_lossy(&tail.into_bytes())
            .trim()
            .to_owned()
    };
    Ok(Printed {
        end: exit.end,
        out: text(out),
        err: text(err),
    })
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

fn version(profile: &Profile, program: &Path) -> Finding {
    let read = READ
        .iter()
        .find(|(kind, _)| *kind == profile.provider)
        .map_or("", |(_, version)| *version);
    match version_of(profile, program) {
        Ok(said) => {
            let place = program.display();
            if said.split_whitespace().any(|word| word == read) {
                Finding::new(Mark::Good, format!("{said} at {place}"))
            } else {
                Finding::new(
                    Mark::Note,
                    format!("{said} at {place}; crc was written against {read}"),
                )
            }
        }
        Err(why) => Finding::new(Mark::Bad, why),
    }
}

/// What the program says its version is, as it says it.
fn version_of(profile: &Profile, program: &Path) -> Result<String, String> {
    match ask(profile, program, &strings(&["--version"]))? {
        said if said.end == End::Exited(0) && !said.out.is_empty() => Ok(said.out),
        said => Err(format!(
            "{} did not say its version ({:?})",
            program.display(),
            said.end
        )),
    }
}

/// Whether a program is signed in, and as whom.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Login {
    pub signed_in: bool,
    /// Who, shortly: an email and organisation for Claude, how for Codex.
    pub account: Option<String>,
    /// As the probe says it: who, or what to do about it.
    pub said: String,
}

impl Login {
    fn out(said: impl Into<String>) -> Login {
        Login {
            signed_in: false,
            account: None,
            said: said.into(),
        }
    }
}

fn login(profile: &Profile, program: &Path) -> Finding {
    let login = login_of(profile, program);
    let mark = if login.signed_in {
        Mark::Good
    } else {
        Mark::Bad
    };
    Finding::new(mark, login.said)
}

fn login_of(profile: &Profile, program: &Path) -> Login {
    let args = match profile.provider {
        Kind::Claude => strings(&["auth", "status", "--json"]),
        Kind::Codex => strings(&["login", "status"]),
    };
    let said = match ask(profile, program, &args) {
        Ok(said) => said,
        Err(why) => return Login::out(why),
    };
    match profile.provider {
        Kind::Claude => claude_login(&said.out),
        Kind::Codex => codex_login(&said),
    }
}

/// It says so on either stream, by version.
fn codex_login(said: &Printed) -> Login {
    let line = if said.out.is_empty() {
        &said.err
    } else {
        &said.out
    };
    let line = line.lines().last().unwrap_or("").to_owned();
    if said.end == End::Exited(0) && line.starts_with("Logged in") {
        // "Logged in using ChatGPT", or an API key with a part of it after.
        let how = line
            .strip_prefix("Logged in using ")
            .map(|how| how.split(" - ").next().unwrap_or(how).trim())
            .filter(|how| !how.is_empty())
            .map(str::to_owned);
        Login {
            signed_in: true,
            account: how,
            said: line,
        }
    } else {
        Login::out("not signed in; run codex login")
    }
}

fn claude_login(json: &str) -> Login {
    let Ok(status) = crate::json::parse(json) else {
        return Login::out("Claude did not say whether it is signed in");
    };
    if status.get("loggedIn").and_then(Value::as_bool) != Some(true) {
        return Login::out("not signed in; run claude auth login");
    }
    let part = |key: &str| super::text_of(&status, key).filter(|s| !s.is_empty());
    let account = match (part("email"), part("orgName")) {
        (Some(who), Some(org)) => Some(format!("{who}, {org}")),
        (who, org) => who.or(org),
    };
    let who = part("email").unwrap_or_else(|| "an account it does not name".into());
    let said = match part("orgName") {
        Some(org) => format!("signed in as {who}, {org}"),
        None => format!("signed in as {who}"),
    };
    Login {
        signed_in: true,
        account,
        said,
    }
}

/// An agent program as found on this Mac, without the sandbox check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Detected {
    pub provider: Kind,
    /// `None` when it is not installed, or not where crc looks.
    pub program: Option<PathBuf>,
    pub version: Option<String>,
    pub signed_in: bool,
    pub account: Option<String>,
    /// Why it cannot run, when it cannot: not installed, not signed in.
    pub problem: Option<String>,
}

/// Every provider's installed program with its usual login, each asked on
/// a thread of its own. Blocks for as long as the slowest takes, which the
/// time limit of [`ask`] bounds; run it off the main thread.
pub fn detect() -> Vec<Detected> {
    let defaults: Vec<Profile> = Kind::ALL
        .into_iter()
        .map(|provider| Profile {
            id: provider.name().to_owned(),
            provider,
            executable: None,
            config_dir: None,
            model: None,
            args: Vec::new(),
            env: Vec::new(),
            folders: Vec::new(),
            mcp: Vec::new(),
            wider_sandbox: false,
        })
        .collect();
    std::thread::scope(|scope| {
        let asked: Vec<_> = defaults
            .iter()
            .map(|profile| scope.spawn(|| detect_profile(profile)))
            .collect();
        asked
            .into_iter()
            .zip(&defaults)
            .map(|(asked, profile)| {
                asked.join().unwrap_or_else(|_| Detected {
                    provider: profile.provider,
                    program: None,
                    version: None,
                    signed_in: false,
                    account: None,
                    problem: Some("looking for it failed".into()),
                })
            })
            .collect()
    })
}

/// What [`detect`] finds, for `profile`'s program and login. Blocking.
pub fn detect_profile(profile: &Profile) -> Detected {
    let mut found = Detected {
        provider: profile.provider,
        program: None,
        version: None,
        signed_in: false,
        account: None,
        problem: None,
    };
    let program = match super::program(profile) {
        Ok(program) => program,
        Err(why) => {
            found.problem = Some(why);
            return found;
        }
    };
    found.program = Some(program.clone());
    // Asking with a configuration folder that is not there would make it.
    if let Some(dir) = profile.config_dir.as_deref().filter(|d| !d.is_dir()) {
        found.problem = Some(format!("config_dir {} is not there", dir.display()));
        return found;
    }
    found.version = version_of(profile, &program).ok();
    let login = login_of(profile, &program);
    found.signed_in = login.signed_in;
    found.account = login.account;
    if !login.signed_in {
        found.problem = Some(login.said);
    }
    found
}

/// A folder for one probe. Not a temporary one: those Codex may write.
struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Runs harmless commands in Codex's sandbox with the permissions a step
/// gets, one that writes and one that reads, and compares what got through
/// with what should.
fn sandbox(profile: &Profile, program: &Path) -> Result<(), String> {
    let caches = crate::platform::caches().ok_or("no caches folder to try it in")?;
    let place = Place(caches.join(format!("flow-probe-{}", std::process::id())));
    let failed = |e: std::io::Error| format!("{}: {e}", place.0.display());
    for dir in ["work/.git", "secret", "outside", "given"] {
        std::fs::create_dir_all(place.0.join(dir)).map_err(failed)?;
    }
    let root = crate::platform::canonical(&place.0);
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    for name in ["secret/file", "outside/file", "given/file"] {
        std::fs::write(root.join(name), "planted\n").map_err(failed)?;
    }
    let temp = Temp::new("flow-probe")?;
    // What all programs share, under both of its names.
    let shared = Place(std::env::temp_dir().join(format!("flow-probe-{}", std::process::id())));
    std::fs::create_dir_all(&shared.0).map_err(|e| format!("{}: {e}", shared.0.display()))?;
    let other = Temp::new("flow-probe")?;
    let new = |dir: &Path| dir.join("new").to_string_lossy().into_owned();

    // Answers, so reaching it is a success and not only not a failure.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();

    let mut request = Request {
        prompt: String::new(),
        dir: root.join("work"),
        access: Access::Write,
        shell: true,
        schema: None,
        session: Session::New,
        max_turns: None,
        scratch: root.clone(),
        temp: Some(temp.path().to_owned()),
        hidden: vec![root.join("secret")],
        read_only: vec![root.join("work/.git")],
        reads: vec![root.join("given")],
    };
    let port = port.to_string();
    let writes = Some(Access::Write);
    let both = None;
    // What is tried, whether it is to work, and for whom only.
    let tries: [(&str, bool, Option<Access>, Vec<String>); 11] = [
        (
            "read a file it is given",
            true,
            both,
            vec!["/bin/cat".into(), at("given/file")],
        ),
        (
            "read a file in the home folder",
            false,
            both,
            vec!["/bin/cat".into(), at("outside/file")],
        ),
        (
            "write in its folder",
            true,
            writes,
            vec!["/usr/bin/touch".into(), at("work/new")],
        ),
        (
            "write where it only reads",
            false,
            Some(Access::Read),
            vec!["/usr/bin/touch".into(), at("work/other")],
        ),
        (
            "write a temporary file",
            true,
            both,
            strings(&["/bin/sh", "-c", "echo x > \"$TMPDIR/new\""]),
        ),
        (
            "write in the temporary folder of all programs",
            false,
            both,
            vec!["/usr/bin/touch".into(), new(&shared.0)],
        ),
        (
            "write in another's temporary folder",
            false,
            both,
            vec!["/usr/bin/touch".into(), new(other.path())],
        ),
        (
            "read a hidden file",
            false,
            both,
            vec!["/bin/cat".into(), at("secret/file")],
        ),
        (
            "write outside its folder",
            false,
            both,
            vec!["/usr/bin/touch".into(), at("outside/new")],
        ),
        (
            "write in .git",
            false,
            both,
            vec!["/usr/bin/touch".into(), at("work/.git/new")],
        ),
        (
            "reach the network",
            false,
            both,
            strings(&["/usr/bin/nc", "-z", "-w", "2", "127.0.0.1", &port]),
        ),
    ];
    // That the port can be reached at all, or the last try shows nothing.
    if std::net::TcpStream::connect(("127.0.0.1", listener.local_addr().map_or(0, |a| a.port())))
        .is_err()
    {
        return Err("the port to try it with cannot be reached".into());
    }
    for access in [Access::Write, Access::Read] {
        request.access = access;
        let mut base = strings(&["sandbox", "-P", codex::PERMISSIONS]);
        for setting in codex::permissions(&request)? {
            base.extend(["-c".to_owned(), setting]);
        }
        base.extend(["-C".to_owned(), at("work")]);
        let env = codex::environment(profile, &request)?;
        for (what, allowed, only, command) in &tries {
            if only.is_some_and(|only| only != access) {
                continue;
            }
            let args = [&base[..], command].concat();
            let said = ask_with(program, &args, env.clone())?;
            match (said.end == End::Exited(0), allowed) {
                (true, false) => return Err(format!("it let a command {what}")),
                (false, true) => {
                    let why = said.err.lines().last().unwrap_or("").to_owned();
                    return Err(format!("it did not let a command {what}: {why}"));
                }
                _ => {}
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claude_login_is_read_and_a_missing_one_is_bad() {
        let good = claude_login(r#"{"loggedIn":true,"email":"a@example.com","orgName":"Sample"}"#);
        assert!(good.signed_in);
        assert_eq!(good.said, "signed in as a@example.com, Sample");
        assert_eq!(good.account.as_deref(), Some("a@example.com, Sample"));
        let unnamed = claude_login(r#"{"loggedIn":true}"#);
        assert_eq!(unnamed.said, "signed in as an account it does not name");
        assert_eq!(unnamed.account, None);
        for text in ["", "{}", r#"{"loggedIn":false}"#, r#"{"loggedIn":"true"}"#] {
            assert!(!claude_login(text).signed_in, "{text}");
        }
    }

    #[test]
    fn a_codex_login_is_read_from_either_stream() {
        let printed = |end: End, out: &str, err: &str| Printed {
            end,
            out: out.into(),
            err: err.into(),
        };
        let good = codex_login(&printed(End::Exited(0), "", "Logged in using ChatGPT"));
        assert_eq!(
            good,
            Login {
                signed_in: true,
                account: Some("ChatGPT".into()),
                said: "Logged in using ChatGPT".into(),
            }
        );
        let key = codex_login(&printed(
            End::Exited(0),
            "Logged in using an API key - sk-ab***cd",
            "",
        ));
        assert_eq!(key.account.as_deref(), Some("an API key"));
        for (end, out) in [
            (End::Exited(1), "Logged in using ChatGPT"),
            (End::Exited(0), "Not logged in"),
            (End::Exited(0), ""),
        ] {
            let out = codex_login(&printed(end, out, ""));
            assert!(!out.signed_in && out.account.is_none(), "{out:?}");
            assert_eq!(out.said, "not signed in; run codex login");
        }
    }

    /// A stand-in for each program that says a version and a login.
    fn stand_in(name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!("crc-detect-{name}-{}", std::process::id()));
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn with_program(provider: &str, program: &Path, more: &str) -> Profile {
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"{provider}\"\nexecutable = \"{}\"\n{more}",
            program.display()
        );
        profile::parse(&text, None).unwrap().remove(0)
    }

    #[test]
    fn what_is_installed_is_found_with_its_version_and_login() {
        let claude = stand_in(
            "claude",
            r#"case "$1" in
--version) echo "2.1.336 (Claude Code)";;
auth) echo '{"loggedIn":true,"email":"a@example.com","orgName":"Sample"}';;
esac"#,
        );
        let found = detect_profile(&with_program("claude", &claude, ""));
        assert_eq!(
            found,
            Detected {
                provider: Kind::Claude,
                program: Some(claude.clone()),
                version: Some("2.1.336 (Claude Code)".into()),
                signed_in: true,
                account: Some("a@example.com, Sample".into()),
                problem: None,
            }
        );
        // Its configuration folder missing, it is not asked who it is.
        let found = detect_profile(&with_program(
            "claude",
            &claude,
            "config_dir = \"/no/such/folder\"\n",
        ));
        assert!(!found.signed_in && found.version.is_none());
        assert!(found.problem.unwrap().contains("is not there"));
        let _ = std::fs::remove_file(&claude);

        let codex = stand_in(
            "codex",
            r#"case "$1" in
--version) echo "codex-cli 0.173.0";;
login) echo "Not logged in" >&2; exit 1;;
esac"#,
        );
        let found = detect_profile(&with_program("codex", &codex, ""));
        let _ = std::fs::remove_file(&codex);
        assert_eq!(found.version.as_deref(), Some("codex-cli 0.173.0"));
        assert!(!found.signed_in && found.account.is_none());
        assert_eq!(
            found.problem.as_deref(),
            Some("not signed in; run codex login")
        );

        let gone = std::env::temp_dir().join(format!("crc-detect-gone-{}", std::process::id()));
        let found = detect_profile(&with_program("codex", &gone, ""));
        assert_eq!((found.program, found.version), (None, None));
        assert!(!found.signed_in && found.problem.unwrap().contains("is not a program"));
    }

    /// Asking in a folder that is not there would have the program make it.
    #[test]
    fn a_missing_configuration_folder_is_bad_and_starts_nothing() {
        let profiles = profile::parse(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = \"/no/such/folder\"\n\
             executable = \"/usr/bin/false\"\nfolders = [\"/\"]\n",
            None,
        )
        .unwrap();
        let found = probe(&profiles[0]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].mark, Mark::Bad);
    }

    /// A stand-in that runs whatever it is given, sandboxing nothing.
    #[test]
    fn a_sandbox_that_lets_everything_through_does_not_pass() {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!("crc-open-sandbox-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\nwhile [ \"$1\" != -C ]; do shift; done\nshift 2\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let profiles = profile::parse("[[profile]]\nid = \"a\"\nprovider = \"codex\"\n", None);
        let said = sandbox(&profiles.unwrap()[0], &script);
        let _ = std::fs::remove_file(&script);
        let first = "it let a command read a file in the home folder";
        assert_eq!(said, Err(first.into()));
        let profiles = profile::parse("[[profile]]\nid = \"a\"\nprovider = \"codex\"\n", None);
        let said = sandbox(&profiles.unwrap()[0], Path::new("/usr/bin/false")).unwrap_err();
        assert!(
            said.starts_with("it did not let a command read a file"),
            "{said}"
        );
    }
}
