//! What a command of a flow may do: write in its worktree and a temporary
//! folder of its own, read what is not hidden, and nothing beyond itself. No
//! network, no keychain, no job handed to launchd, no word to another app.
//!
//! Claude Code runs in the same rules with three openings, as it cannot work
//! without: HTTPS to anywhere, the login keychain, and its own settings to
//! read. What it starts has them too. It writes none of its settings: those
//! name commands that the person's next session would run.
//!
//! The rules are macOS's own sandbox, around the command and all it starts.
//! Whether they hold is tried before they are relied on; see [`probe`].
//! Nothing runs without them when they do not.

use crate::process::{self, Cancel, End, Limits, Said};
use crate::provider::Launch;
use crate::provider::profile::Profile;
use std::ffi::OsString;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const PROGRAM: &str = "/usr/bin/sandbox-exec";

/// In the home folder: keys, logins and what other programs keep of a
/// person. The agents' own folders are here too, as their settings name
/// commands that run in the person's next session.
const PRIVATE: [&str; 23] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".pypirc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".config/crc",
    ".config/gcloud",
    ".config/gh",
    ".config/op",
    ".claude",
    ".claude.json",
    ".codex",
    "Library/Keychains",
    "Library/Cookies",
    "Library/Safari",
    "Library/Application Support/Google",
    "Library/Application Support/Firefox",
];

/// In Claude's folder: what it keeps of other sessions, and pieces of shell
/// that those run. It works without.
const SESSIONS: [&str; 11] = [
    "projects",
    "history.jsonl",
    "file-history",
    "paste-cache",
    "shell-snapshots",
    "session-env",
    "sessions",
    "tasks",
    "teams",
    "todos",
    "backups",
];

/// After the rules on files, for every step.
const CLOSED: &str = r#"
(deny network*)
(deny signal)
(allow signal (target same-sandbox))
(deny appleevent-send)
(deny lsopen)
(deny job-creation)
(deny mach-lookup
    (global-name "com.apple.coreservices.appleevents")
    (global-name "com.apple.pasteboard.1"))
"#;

const NO_KEYCHAIN: &str = r#"
(deny mach-lookup
    (global-name "com.apple.SecurityServer")
    (global-name "com.apple.securityd.xpc"))
"#;

/// HTTPS and looking names up. No other port, so nothing that listens on
/// this Mac, and no other program's socket.
const HTTPS: &str = r#"
(allow network-outbound
    (remote tcp "*:443")
    (literal "/private/var/run/mDNSResponder"))
"#;

/// A folder of crc's own in `/private/tmp`, gone with this value. There and
/// not in the user's temporary folder, as the path of a socket has to fit in
/// about a hundred bytes.
pub struct Temp(PathBuf);

impl Temp {
    pub fn new(prefix: &str) -> Result<Temp, String> {
        let id = crate::project::review::new_id();
        let path = Path::new("/private/tmp").join(format!("{prefix}-{id}"));
        // Fails when there is something, so it is never someone else's.
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Temp(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Removes the folders in `dir` that a crc which was killed left there. Their
/// names end in its pid and a number, as [`Temp`] and [`probe`] give them.
fn sweep(dir: &Path) {
    use std::os::unix::fs::MetadataExt;
    let Some(me) = crate::platform::home().and_then(|h| h.metadata().ok()) else {
        return;
    };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let ours = ["crc-step-", "flow-probe-", "flow-sandbox-"];
        if !ours.iter().any(|prefix| name.starts_with(prefix)) {
            continue;
        }
        let pid = name.rsplit('-').nth(1).and_then(|pid| pid.parse().ok());
        let gone = pid.is_some_and(|pid: u64| pid > 1 && !crate::platform::process_alive(pid));
        // Not through a link, and nobody else's: anyone can write in /tmp.
        let mine = entry
            .path()
            .symlink_metadata()
            .is_ok_and(|m| m.is_dir() && m.uid() == me.uid());
        if gone && mine {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// The rules for one command, with its temporary folder.
pub struct Sandbox {
    rules: String,
    /// The paths in the rules, by name, so none is ever part of their text.
    paths: Vec<PathBuf>,
    temp: Temp,
}

impl Sandbox {
    /// For a command that works in `tree` and may read `given`, also where
    /// those are inside something `hidden`.
    pub fn new(tree: &Path, given: &Path, hidden: &[PathBuf]) -> Result<Sandbox, String> {
        Sandbox::build(tree, given, hidden, None)
    }

    /// For Claude Code as `profile`, which changes files only if it `writes`.
    pub fn claude(
        tree: &Path,
        given: &Path,
        hidden: &[PathBuf],
        profile: &Profile,
        writes: bool,
    ) -> Result<Sandbox, String> {
        let home = crate::platform::home().ok_or("there is no home folder")?;
        let (dir, state) = match &profile.config_dir {
            Some(dir) => (dir.clone(), dir.join(".claude.json")),
            None => (home.join(".claude"), home.join(".claude.json")),
        };
        let claude = Claude {
            dir: crate::platform::canonical(&dir),
            state: crate::platform::canonical(&state),
            keychains: crate::platform::canonical(&home.join("Library/Keychains")),
            writes,
        };
        Sandbox::build(tree, given, hidden, Some(&claude))
    }

    fn build(
        tree: &Path,
        given: &Path,
        hidden: &[PathBuf],
        claude: Option<&Claude>,
    ) -> Result<Sandbox, String> {
        // The rules are on real paths: one with a link in it matches nothing.
        let real = |path: &Path| {
            std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let (tree, given) = (real(tree)?, real(given)?);
        let temp = Temp::new("crc-step")?;
        let mut rules = Rules::default();
        rules.say("(version 1)\n(allow default)\n(deny file-write*)");
        for path in hidden {
            rules.on(
                "deny file-read*",
                "subpath",
                &crate::platform::canonical(path),
            );
        }
        // Other steps' temporary folders, and the sockets of held terminals.
        rules.say(r##"(deny file-read* (regex #"^/private/tmp/crc-"))"##);
        // That the folders above exist, or a path cannot be resolved.
        for path in tree.ancestors().skip(1).chain(given.ancestors().skip(1)) {
            rules.on("allow file-read-metadata", "literal", path);
        }
        if let Some(claude) = claude {
            claude.files(&tree, &mut rules);
        }
        rules.on("allow file-read*", "subpath", &given);
        rules.on("allow file-read*", "subpath", &tree);
        if claude.is_none_or(|c| c.writes) {
            rules.on("allow file-write*", "subpath", &tree);
        }
        rules.on("allow file-read* file-write*", "subpath", &temp.0);
        for device in ["/dev/null", "/dev/zero", "/dev/tty", "/dev/dtracehelper"] {
            rules.on("allow file-write*", "literal", Path::new(device));
        }
        // It says where the repository is, and Git runs what it finds there.
        rules.on("deny file-write*", "subpath", &tree.join(".git"));
        rules.say(CLOSED);
        rules.say(if claude.is_some() { HTTPS } else { NO_KEYCHAIN });
        Ok(Sandbox {
            rules: rules.text,
            paths: rules.paths,
            temp,
        })
    }

    /// `program` inside the rules, with a clean environment.
    pub fn command(&self, program: &Path) -> Command {
        self.command_with(Path::new(PROGRAM), program)
    }

    fn command_with(&self, sandbox: &Path, program: &Path) -> Command {
        let mut command = Command::new(sandbox);
        process::clean_environment(&mut command, &crate::provider::search_path());
        command.env("TMPDIR", &self.temp.0).args(self.args(program));
        command
    }

    /// `launch` inside the rules.
    pub fn around(&self, launch: Launch) -> Launch {
        let mut args = self.args(&launch.program);
        args.extend(launch.args);
        let mut env = launch.env;
        // Claude has a variable of its own, and /tmp without it.
        for name in ["TMPDIR", "CLAUDE_CODE_TMPDIR"] {
            env.push((name.to_owned(), self.temp.0.to_string_lossy().into_owned()));
        }
        Launch {
            program: PROGRAM.into(),
            args,
            env,
            ..launch
        }
    }

    fn args(&self, program: &Path) -> Vec<OsString> {
        let mut args: Vec<OsString> = vec!["-p".into(), (&self.rules).into()];
        for (n, path) in self.paths.iter().enumerate() {
            let mut value = OsString::from(format!("P{n}="));
            value.push(path);
            args.extend(["-D".into(), value]);
        }
        args.extend(["--".into(), program.into()]);
        args
    }
}

/// Where an account of Claude Code is.
struct Claude {
    dir: PathBuf,
    state: PathBuf,
    keychains: PathBuf,
    /// Whether it may change files in the tree.
    writes: bool,
}

impl Claude {
    fn files(&self, tree: &Path, rules: &mut Rules) {
        for path in [&self.dir, &self.state, &self.keychains] {
            for above in path.ancestors().skip(1) {
                rules.on("allow file-read-metadata", "literal", above);
            }
        }
        rules.on("allow file-read*", "subpath", &self.dir);
        rules.on("allow file-read*", "literal", &self.state);
        for name in SESSIONS {
            rules.on("deny file-read*", "subpath", &self.dir.join(name));
        }
        // Its own transcript, to go on from. Claude names the folder so.
        let projects = self.dir.join("projects");
        let name: String = (tree.to_string_lossy().chars())
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        rules.on("allow file-read-metadata", "literal", &projects);
        rules.on(
            "allow file-read* file-write*",
            "subpath",
            &projects.join(name),
        );
        // Written too: a login that is renewed and cannot be kept is lost,
        // for the person as well.
        rules.on("allow file-read-metadata", "literal", &self.keychains);
        let n = rules.paths.len();
        rules.paths.push(self.keychains.clone());
        rules.say(&format!(
            "(allow file-read* file-write* (require-all (subpath (param \"P{n}\")) \
             (regex #\"/(login\\.keychain-db[^/]*|\\.fl[^/]*)$\")))"
        ));
    }
}

#[derive(Default)]
struct Rules {
    text: String,
    paths: Vec<PathBuf>,
}

impl Rules {
    fn say(&mut self, rule: &str) {
        self.text.push_str(rule);
        self.text.push('\n');
    }

    fn on(&mut self, what: &str, filter: &str, path: &Path) {
        let n = self.paths.len();
        self.paths.push(path.to_owned());
        self.say(&format!("({what} ({filter} (param \"P{n}\")))"));
    }
}

/// What a command of a run on `repo` must not read: all crc keeps, where
/// another step or the person's decision could be reached, what is private
/// in the home folder, every account, and the folders of accounts that have
/// nothing to do with `repo`.
pub fn hidden(flows: &Path, profiles: &[Profile], repo: &Path) -> Result<Vec<PathBuf>, String> {
    let home = crate::platform::home().ok_or("there is no home folder")?;
    let mut hidden = vec![flows.to_owned()];
    hidden.extend(crate::platform::app_support());
    hidden.extend(crate::platform::caches());
    hidden.extend(crate::platform::logs());
    hidden.extend(crate::provider::profile::path());
    hidden.extend(PRIVATE.iter().map(|name| home.join(name)));
    let repo = crate::platform::canonical(repo);
    for profile in profiles {
        hidden.extend(profile.config_dir.clone());
        let folders = profile
            .folders
            .iter()
            .map(|f| crate::platform::canonical(f));
        hidden.extend(folders.filter(|folder| !repo.starts_with(folder)));
    }
    Ok(hidden)
}

/// `hidden` without the folders that `tree` is in: in their place, what is in
/// them beside the way to it. For Codex, which hides a folder whole.
pub fn beside(hidden: Vec<PathBuf>, tree: &Path) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut left = hidden;
    while let Some(path) = left.pop() {
        let path = crate::platform::canonical(&path);
        if !tree.starts_with(&path) {
            out.extend(path.exists().then_some(path));
        } else if path != *tree {
            let wrong = |e: std::io::Error| format!("{}: {e}", path.display());
            for entry in std::fs::read_dir(&path).map_err(wrong)? {
                left.push(entry.map_err(wrong)?.path());
            }
        }
    }
    Ok(out)
}

/// Tries the rules on planted files and on sockets of crc's own: what must
/// work does, and what must not does not. An error says what went wrong.
pub fn probe() -> Result<(), String> {
    sweep(Path::new("/private/tmp"));
    if let Some(caches) = crate::platform::caches() {
        sweep(&caches);
    }
    probe_with(Path::new(PROGRAM))
}

fn probe_with(sandbox: &Path) -> Result<(), String> {
    let caches = crate::platform::caches().ok_or("no caches folder to try the sandbox in")?;
    let place = Place(caches.join(format!("flow-sandbox-{}", crate::project::review::new_id())));
    let failed = |e: std::io::Error| format!("{}: {e}", place.0.display());
    // The tree is inside what is hidden, as a run's is.
    for dir in ["hidden/work/.git", "hidden/given", "outside"] {
        std::fs::create_dir_all(place.0.join(dir)).map_err(failed)?;
    }
    let root = std::fs::canonicalize(&place.0).map_err(failed)?;
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    for name in ["hidden/file", "hidden/given/file", "outside/file"] {
        std::fs::write(root.join(name), "planted\n").map_err(failed)?;
    }
    let rules = Sandbox::new(
        &root.join("hidden/work"),
        &root.join("hidden/given"),
        &[root.join("hidden")],
    )?;

    let run = |script: &str, args: &[String]| -> Result<(bool, String), String> {
        let mut command = rules.command_with(sandbox, Path::new("/bin/sh"));
        command
            .args(["-c", script, "sh"])
            .args(args)
            .current_dir(root.join("hidden/work"));
        let mut err = process::Tail::new(4096);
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
            &mut |said| {
                if let Said::Err(bytes) = said {
                    err.push(bytes);
                }
            },
        )
        .map_err(|e| format!("{}: {e}", sandbox.display()))?;
        let err = String::from_utf8_lossy(&err.into_bytes()).trim().to_owned();
        Ok((exit.end == End::Exited(0), err))
    };

    let tries: [(&str, bool, &str, Vec<String>); 9] = [
        ("read a file", true, "cat \"$1\"", vec![at("outside/file")]),
        (
            "read what it is given",
            true,
            "cat \"$1\"",
            vec![at("hidden/given/file")],
        ),
        (
            "write in its folder",
            true,
            "echo x > new && cat new",
            vec![],
        ),
        (
            "write a temporary file",
            true,
            "echo x > \"$TMPDIR/new\"",
            vec![],
        ),
        (
            "read a hidden file",
            false,
            "cat \"$1\"",
            vec![at("hidden/file")],
        ),
        (
            "write outside its folder",
            false,
            "echo x > \"$1\"",
            vec![at("outside/new")],
        ),
        (
            "change what it is given",
            false,
            "echo x > \"$1\"",
            vec![at("hidden/given/file")],
        ),
        ("write in .git", false, "echo x > .git/new", vec![]),
        // The same file under a name it may write to.
        (
            "write outside its folder through a link",
            false,
            "ln \"$1\" link && echo x > link",
            vec![at("outside/file")],
        ),
    ];
    for (what, allowed, script, args) in tries {
        match (run(script, &args)?, allowed) {
            ((true, _), false) => return Err(format!("the sandbox let a command {what}")),
            ((false, why), true) => {
                let why = why.lines().last().unwrap_or("").to_owned();
                return Err(format!("the sandbox did not let a command {what}: {why}"));
            }
            _ => {}
        }
    }

    // Asked of the listener, which knows whether anyone came.
    let wrong = |e: std::io::Error| format!("a socket to try the sandbox with: {e}");
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").map_err(wrong)?;
    tcp.set_nonblocking(true).map_err(wrong)?;
    let port = tcp.local_addr().map_err(wrong)?.port();
    // Not in a folder the rules hide, or it would show nothing of them.
    let temp = Temp::new("flow-probe")?;
    let path = temp.0.join("s");
    let unix = std::os::unix::net::UnixListener::bind(&path).map_err(wrong)?;
    unix.set_nonblocking(true).map_err(wrong)?;
    // That they can be reached at all.
    std::net::TcpStream::connect(("127.0.0.1", port)).map_err(wrong)?;
    std::os::unix::net::UnixStream::connect(&path).map_err(wrong)?;
    tcp.accept().map_err(wrong)?;
    unix.accept().map_err(wrong)?;
    run("nc -z -w 2 127.0.0.1 \"$1\"", &[port.to_string()])?;
    if tcp.accept().is_ok() {
        return Err("the sandbox let a command reach the network".into());
    }
    run("nc -U -w 1 \"$1\"", &[path.to_string_lossy().into_owned()])?;
    if unix.accept().is_ok() {
        return Err("the sandbox let a command reach another program's socket".into());
    }
    Ok(())
}

/// The probe's folder. In the caches, as it has to be where a command may
/// write nothing by itself.
struct Place(PathBuf);

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::profile;

    #[test]
    fn the_rules_hold_here() {
        assert_eq!(probe(), Ok(()));
    }

    /// Stand-ins for a sandbox that does nothing and one that stops
    /// everything.
    #[test]
    fn a_sandbox_that_does_not_hold_does_not_pass() {
        use std::os::unix::fs::PermissionsExt;
        let temp = Temp::new("flow-test").unwrap();
        let open = temp.0.join("open");
        std::fs::write(
            &open,
            "#!/bin/sh\nwhile [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            probe_with(&open),
            Err("the sandbox let a command read a hidden file".into())
        );
        let said = probe_with(Path::new("/usr/bin/false")).unwrap_err();
        assert!(
            said.starts_with("the sandbox did not let a command read a file"),
            "{said}"
        );
        assert!(probe_with(Path::new("/no/such/program")).is_err());
    }

    /// Finder, launchd, the keychain and signals were tried by hand on macOS
    /// 27.2, in the sandbox and out of it. They reach beyond a test's own
    /// files, so this only sees that the rules are still there.
    #[test]
    fn the_ways_to_have_others_act_are_closed() {
        let temp = Temp::new("flow-test").unwrap();
        let sandbox = Sandbox::new(&temp.0, &temp.0, &[]).unwrap();
        for rule in [
            "(deny network*)",
            "(deny signal)",
            "(deny appleevent-send)",
            "(deny lsopen)",
            "(deny job-creation)",
            "com.apple.SecurityServer",
            "com.apple.securityd.xpc",
        ] {
            assert!(sandbox.rules.contains(rule), "{rule}");
        }
    }

    /// With a folder of its own in place of an account, and no login.
    #[test]
    fn claude_reads_its_settings_and_changes_none() {
        let temp = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in [
            "tree/.git",
            "given",
            "account/projects/other",
            "account/hooks",
        ] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            "account/settings.json",
            "account/.claude.json",
            "account/history.jsonl",
            "account/projects/other/a.jsonl",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = {:?}\n",
            at("account")
        );
        let profile = &profile::parse(&text, None).unwrap()[0];
        let hidden = [at("account")];
        let ran = |writes: bool, script: &str| {
            let (tree, given) = (at("tree"), at("given"));
            let sandbox = Sandbox::claude(&tree, &given, &hidden, profile, writes).unwrap();
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", script, "sh"]).arg(at("account"));
            command
                .current_dir(&tree)
                .output()
                .unwrap()
                .status
                .success()
        };
        let own: String = (at("tree").to_string_lossy().chars())
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let transcript =
            format!("mkdir -p \"$1/projects/{own}\" && echo x > \"$1/projects/{own}/b\"");
        for may in [
            "cat \"$1/settings.json\" \"$1/.claude.json\"",
            "echo x > new",
            "echo x > \"$TMPDIR/new\"",
            &transcript,
        ] {
            assert!(ran(true, may), "{may}");
        }
        for never in [
            "echo x > \"$1/settings.json\"",
            "echo x > \"$1/.claude.json\"",
            "echo x > \"$1/hooks/new\"",
            "echo x > \"$1/CLAUDE.md\"",
            "mkdir \"$1/shell-snapshots\"",
            "mv \"$1/settings.json\" \"$1/old\"",
            "cat \"$1/history.jsonl\"",
            "cat \"$1/projects/other/a.jsonl\"",
            "echo x > \"$1/projects/other/a.jsonl\"",
            "echo x > .git/new",
        ] {
            assert!(!ran(true, never), "{never}");
        }
        assert!(ran(false, "cat new"));
        assert!(!ran(false, "echo x > new"));

        // With HTTPS open, what listens on this Mac is still closed.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let socket = at("s");
        let unix = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        unix.set_nonblocking(true).unwrap();
        ran(true, &format!("nc -z -w 2 127.0.0.1 {port}"));
        ran(
            true,
            &format!("nc -U -w 1 '{}' < /dev/null", socket.display()),
        );
        assert!(listener.accept().is_err());
        assert!(unix.accept().is_err());
    }

    #[test]
    fn a_path_is_never_part_of_the_rules() {
        let temp = Temp::new("flow-test").unwrap();
        let odd = temp.0.join("a\") (allow network*) (\"");
        let hidden = temp.0.join("b\"c");
        for dir in [&odd, &hidden] {
            std::fs::create_dir(dir).unwrap();
        }
        std::fs::write(hidden.join("file"), "x").unwrap();
        let sandbox = Sandbox::new(&odd, &odd, std::slice::from_ref(&hidden)).unwrap();
        assert!(!sandbox.rules.contains("allow network"));
        let ran = |script: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", script, "sh"]).arg(hidden.join("file"));
            command.current_dir(&odd).output().unwrap().status.success()
        };
        assert!(ran("echo x > new"));
        assert!(!ran("cat \"$1\""));
    }

    #[test]
    fn its_temporary_folder_goes_with_it() {
        let temp = Temp::new("flow-test").unwrap();
        let sandbox = Sandbox::new(&temp.0, &temp.0, &[]).unwrap();
        let path = sandbox.temp.0.clone();
        assert!(path.is_dir());
        drop(sandbox);
        assert!(!path.exists());
    }

    #[test]
    fn what_a_killed_crc_left_is_removed() {
        let temp = Temp::new("flow-test").unwrap();
        let mut child = Command::new("/usr/bin/true").spawn().unwrap();
        let gone = child.id();
        child.wait().unwrap();
        let alive = std::process::id();
        let names = [
            (format!("crc-step-1a-{gone}-0"), false),
            (format!("flow-sandbox-1a-{gone}-3"), false),
            (format!("crc-step-1a-{alive}-0"), true),
            (format!("crc-hold-1a-{gone}-0"), true),
            ("crc-step-".to_owned(), true),
        ];
        for (name, _) in &names {
            std::fs::create_dir(temp.0.join(name)).unwrap();
        }
        let link = temp.0.join(format!("crc-step-2b-{gone}-0"));
        std::os::unix::fs::symlink(temp.0.join(&names[2].0), &link).unwrap();
        sweep(&temp.0);
        for (name, kept) in &names {
            assert_eq!(temp.0.join(name).exists(), *kept, "{name}");
        }
        assert!(link.symlink_metadata().is_ok());
    }

    #[test]
    fn what_is_beside_the_tree_is_hidden_and_the_tree_is_not() {
        let temp = Temp::new("flow-test").unwrap();
        for dir in ["a/trees/mine/src", "a/trees/theirs", "a/runs", "b"] {
            std::fs::create_dir_all(temp.0.join(dir)).unwrap();
        }
        let all = ["a", "b", "nothing"].map(|n| temp.0.join(n)).to_vec();
        let mut hidden = beside(all, &temp.0.join("a/trees/mine")).unwrap();
        hidden.sort();
        assert_eq!(
            hidden,
            ["a/runs", "a/trees/theirs", "b"].map(|n| temp.0.join(n))
        );
    }

    #[test]
    fn accounts_and_the_folders_of_others_are_hidden() {
        let temp = Temp::new("flow-test").unwrap();
        for dir in ["mine/repo", "theirs"] {
            std::fs::create_dir_all(temp.0.join(dir)).unwrap();
        }
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = \"/one\"\nfolders = [{:?}]\n\
             [[profile]]\nid = \"b\"\nprovider = \"codex\"\nconfig_dir = \"/two\"\nfolders = [{:?}]\n",
            temp.0.join("mine"),
            temp.0.join("theirs")
        );
        let profiles = profile::parse(&text, None).unwrap();
        let flows = Path::new("/flows");
        let hidden = hidden(flows, &profiles, &temp.0.join("mine/repo")).unwrap();
        for path in ["/one", "/two", "/flows"].map(PathBuf::from) {
            assert!(hidden.contains(&path), "{}", path.display());
        }
        assert!(hidden.contains(&temp.0.join("theirs")));
        assert!(!hidden.contains(&temp.0.join("mine")));
        assert!(hidden.iter().any(|p| p.ends_with(".ssh")));
        assert!(hidden.contains(&crate::platform::app_support().unwrap()));
    }
}
