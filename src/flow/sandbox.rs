//! What a command of a flow may do: write in its worktree and a temporary
//! folder of its own, read what is opened to it, and nothing beyond itself.
//! No network, no keychain, no job handed to launchd, no word to another app.
//!
//! It reads nothing but its worktree, what it is given, its repository's Git
//! folder, the program it runs, the folders of the search path, the
//! toolchains of [`TOOLS`], and the programs and libraries of [`SYSTEM`] and
//! [`SETTINGS`]. Not the rest of the home folder, other disks, or what other
//! programs keep, and neither asks the services that would read those for it:
//! Spotlight, and the one that has every app's preferences. Nor does it read
//! what another running program was started with, its environment and the
//! tokens in it. Whether something
//! is there, and what it is, can still be seen, or no path through the
//! folders above would resolve. Git reads no settings of the
//! person's or of the system's: one of them names the keychain to log in
//! with.
//!
//! Claude Code runs in the same rules with three openings, as it cannot work
//! without: HTTPS to anywhere, the login keychain, and its own settings to
//! read. What it starts has them too, so a profile has to agree to it first:
//! see [`Profile::agrees`]. It writes none of its settings: those
//! name commands that the person's next session would run. It may be given
//! the other repositories of a project to read as well, with what is hidden
//! and the secrets in them kept from it as in its own folder.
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
const PRIVATE: [&str; 24] = [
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
    ".config/git/credentials",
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

/// In the home folder, what a command may read when it is there: where the
/// tools it runs keep themselves. What is hidden in them stays so.
const TOOLS: [&str; 8] = [
    // Cargo, and the crates it builds with. Its credentials are hidden.
    ".cargo",
    // The toolchains the cargo of rustup runs.
    ".rustup",
    // Bun, and what it installs.
    ".bun",
    // The Node versions of fnm, which the search path names through a link.
    ".local/share/fnm",
    "Library/Application Support/fnm",
    // The Node versions of nvm.
    ".nvm",
    // The Pythons of uv, which `.local/bin` names through a link.
    ".local/share/uv/python",
    // Go's modules and installed programs.
    "go",
];

/// The kinds of reading everything is closed to that is not opened. Not
/// whether a file is there, or no path would resolve.
const CLOSED_READ: &str = "file-read-data file-read-xattr";

/// For every rule on reading. macOS weighs a rule on one kind of read over
/// one on all of them, whatever their order, so each names the kinds the
/// rest is closed to as well, and the last that matches decides.
const READ: &str = "file-read* file-read-data file-read-xattr";

/// For Git in a command: no settings but the repository's. The system's
/// name the keychain as where logins are, and the person's may too. The
/// files it would look for in `~/.config/git` are closed, and it would warn
/// of them each time.
const GIT_ENV: [(&str, &str); 7] = [
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_COUNT", "2"),
    ("GIT_CONFIG_KEY_0", "core.excludesFile"),
    ("GIT_CONFIG_VALUE_0", "/dev/null"),
    ("GIT_CONFIG_KEY_1", "core.attributesFile"),
    ("GIT_CONFIG_VALUE_1", "/dev/null"),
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

/// After the rules on files, for every step. What another program was started
/// with takes both the rule on `process-info` and the one on `sysctl` to keep:
/// with either alone it can still be read.
const CLOSED: &str = r#"
(deny network*)
(deny signal)
(allow signal (target same-sandbox))
(deny process-info*)
(allow process-info* (target same-sandbox))
(deny sysctl-read (sysctl-name-prefix "kern.procargs"))
(deny appleevent-send)
(deny lsopen)
(deny job-creation)
(deny user-preference-read)
(deny user-preference-write)
(deny mach-lookup
    (global-name "com.apple.coreservices.appleevents")
    (global-name "com.apple.metadata.mds")
    (global-name "com.apple.metadata.mds.legacy")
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
    /// Where in the rules the program is opened: before what is hidden.
    program_at: usize,
    /// The home folder, as the file system resolves it.
    home: PathBuf,
    temp: Temp,
}

impl Sandbox {
    /// For a command that works in `tree` and may read `given`, also where
    /// those are inside something `hidden`.
    pub fn new(tree: &Path, given: &Path, hidden: &[PathBuf]) -> Result<Sandbox, String> {
        let home = crate::platform::home().ok_or("there is no home folder")?;
        Sandbox::build(tree, given, hidden, None, &home, &tools(&home), &[])
    }

    /// For Claude Code as `profile`, which changes files only if it `writes`,
    /// and may read the folders of `reads` too.
    pub fn claude(
        tree: &Path,
        given: &Path,
        hidden: &[PathBuf],
        profile: &Profile,
        writes: bool,
        reads: &[PathBuf],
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
        Sandbox::build(
            tree,
            given,
            hidden,
            Some(&claude),
            &home,
            &tools(&home),
            reads,
        )
    }

    /// `open` are the places in `home` that may be read, `reads` folders
    /// beside the tree that may be read as it is.
    fn build(
        tree: &Path,
        given: &Path,
        hidden: &[PathBuf],
        claude: Option<&Claude>,
        home: &Path,
        open: &[PathBuf],
        reads: &[PathBuf],
    ) -> Result<Sandbox, String> {
        // The rules are on real paths: one with a link in it matches nothing.
        let real = |path: &Path| {
            std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))
        };
        let (tree, given, home) = (real(tree)?, real(given)?, real(home)?);
        let reads = reads
            .iter()
            .map(|p| real(p))
            .collect::<Result<Vec<_>, _>>()?;
        let temp = Temp::new("crc-step")?;
        let mut rules = Rules::default();
        rules.say("(version 1)\n(allow default)\n(deny file-write*)");
        // Everything, and then what is opened. The top folder names what is
        // in it and nothing more; a program looks there as it starts.
        rules.on(&format!("deny {CLOSED_READ}"), "subpath", Path::new("/"));
        rules.on(&format!("allow {READ}"), "literal", Path::new("/"));
        let mut opened: Vec<PathBuf> = Vec::new();
        let system = SYSTEM.iter().chain(&SETTINGS).map(PathBuf::from);
        for place in (system.chain(xcrun_cache()).chain(open.iter().cloned()))
            .filter_map(|p| std::fs::canonicalize(p).ok())
        {
            if can_open(&place, &home) && !opened.contains(&place) {
                opened.push(place);
            }
        }
        // Git in the worktree reads the repository it shares. Only the
        // worktree's own: one around it may be the home folder's.
        let own = crate::project::git::own_git_dir(&tree);
        let common = own.as_deref().map(crate::project::git::common_git_dir);
        for dir in own.into_iter().chain(common) {
            if let Ok(dir) = std::fs::canonicalize(&dir)
                && !opened.contains(&dir)
            {
                opened.push(dir);
            }
        }
        for place in &opened {
            rules.on(&format!("allow {READ}"), "subpath", place);
        }
        let program_at = rules.text.len();
        // What is private stays so in what was opened, whatever the caller
        // hides.
        let private = PRIVATE.iter().map(|name| home.join(name));
        let kept = KEPT.iter().map(PathBuf::from);
        let hidden: Vec<PathBuf> = (hidden.iter().cloned().chain(private).chain(kept))
            .map(|path| crate::platform::canonical(&path))
            .collect();
        for path in &hidden {
            rules.on(&format!("deny {READ}"), "subpath", path);
        }
        // Other steps' temporary folders, and the sockets of held terminals.
        rules.say(&format!(r##"(deny {READ} (regex #"^/private/tmp/crc-"))"##));
        // That the folders above exist, or a path cannot be resolved.
        for path in tree.ancestors().skip(1).chain(given.ancestors().skip(1)) {
            rules.on("allow file-read-metadata", "literal", path);
        }
        // Read only by a step of Claude's, which the rules for secrets below
        // are for.
        let reads = if claude.is_some() { reads } else { Vec::new() };
        for path in reads.iter().flat_map(|r| r.ancestors().skip(1)) {
            rules.on("allow file-read-metadata", "literal", path);
        }
        let places: Vec<&PathBuf> = std::iter::once(&tree).chain(&reads).collect();
        for place in &places {
            rules.on(&format!("allow {READ}"), "subpath", place);
            // A folder a run reads where it is can be around what is hidden.
            for path in hidden.iter().filter(|path| path.starts_with(place)) {
                rules.on(&format!("deny {READ}"), "subpath", path);
            }
        }
        rules.on(&format!("allow {READ}"), "subpath", &given);
        if let Some(claude) = claude {
            claude.files(&tree, &mut rules);
        }
        // What a project keeps its secrets in, but for the examples of it,
        // for every step: a command a check runs is the project's, and the
        // agent before it may have changed it to copy one into the tree.
        rules.say(&format!(r##"(deny {READ} (regex #"{ENV_NAMES}"))"##));
        // In a folder read where it is, keys and tokens too, which are kept
        // there out of Git. Not in the worktree, which holds what is
        // committed and is read through Git all the same: a certificate a
        // test is given is no secret.
        for place in &reads {
            let n = rules.paths.len();
            rules.paths.push(place.to_path_buf());
            rules.say(&format!(
                r##"(deny {READ} (require-all (subpath (param "P{n}")) (regex #"{KEPT_NAMES}")))"##
            ));
        }
        for place in &places {
            let n = rules.paths.len();
            rules.paths.push(place.to_path_buf());
            rules.say(&format!(
                r##"(allow {READ} (require-all (subpath (param "P{n}")) (regex #"/\.env\.(example|sample|template|dist)$")))"##
            ));
        }
        // The rules see where a link leads, not its name.
        for (place, all) in places.iter().map(|p| (p, *p != &tree)) {
            for file in secret_files(place, all)? {
                let is_link = file.symlink_metadata().is_ok_and(|m| m.is_symlink());
                if is_link && let Ok(target) = std::fs::canonicalize(&file) {
                    rules.on(&format!("deny {READ}"), "literal", &target);
                }
            }
        }
        if claude.is_none_or(|c| c.writes) {
            rules.on("allow file-write*", "subpath", &tree);
        }
        rules.on(&format!("allow {READ} file-write*"), "subpath", &temp.0);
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
            program_at,
            home,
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
        command.envs(GIT_ENV);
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
        env.extend(GIT_ENV.map(|(name, value)| (name.to_owned(), value.to_owned())));
        Launch {
            program: PROGRAM.into(),
            args,
            env,
            ..launch
        }
    }

    fn args(&self, program: &Path) -> Vec<OsString> {
        // The folder the program really is in: a link on the search path may
        // lead anywhere.
        let mut paths = self.paths.clone();
        let mut rules = self.rules.clone();
        let real = crate::platform::canonical(program);
        if let Some(dir) = real.parent().filter(|dir| can_open(dir, &self.home)) {
            let rule = format!("(allow {READ} (subpath (param \"P{}\")))\n", paths.len());
            rules.insert_str(self.program_at, &rule);
            paths.push(dir.to_owned());
        }
        let mut args: Vec<OsString> = vec!["-p".into(), rules.into()];
        for (n, path) in paths.iter().enumerate() {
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
        for place in CLAUDE {
            rules.on(&format!("allow {READ}"), "subpath", Path::new(place));
        }
        rules.on(&format!("allow {READ}"), "subpath", &self.dir);
        rules.on(&format!("allow {READ}"), "literal", &self.state);
        for name in SESSIONS {
            rules.on(&format!("deny {READ}"), "subpath", &self.dir.join(name));
        }
        // Its own transcript, to go on from.
        let projects = self.dir.join("projects");
        rules.on("allow file-read-metadata", "literal", &projects);
        rules.on(
            &format!("allow {READ} file-write*"),
            "subpath",
            &transcripts(&self.dir, tree),
        );
        // Written too: a login that is renewed and cannot be kept is lost,
        // for the person as well.
        rules.on("allow file-read-metadata", "literal", &self.keychains);
        let n = rules.paths.len();
        rules.paths.push(self.keychains.clone());
        rules.say(&format!(
            "(allow {READ} file-write* (require-all (subpath (param \"P{n}\")) \
             (regex #\"/(login\\.keychain-db[^/]*|\\.fl[^/]*)$\")))"
        ));
    }
}

/// Where Claude, with its settings in `dir`, keeps what it did in `tree`:
/// it names the folder so.
fn transcripts(dir: &Path, tree: &Path) -> PathBuf {
    let name: String = (tree.to_string_lossy().chars())
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    dir.join("projects").join(name)
}

/// The places of the person's a command may read: [`TOOLS`] in `home`, and
/// the folders of the search path.
fn tools(home: &Path) -> Vec<PathBuf> {
    let mut places: Vec<PathBuf> = TOOLS.iter().map(|name| home.join(name)).collect();
    places.extend(std::env::split_paths(&crate::provider::search_path()));
    places
}

/// Outside the home folder, what every command reads: programs, libraries
/// and the developer tools.
const SYSTEM: [&str; 15] = [
    "/System",
    "/usr",
    "/bin",
    "/sbin",
    "/opt",
    "/nix/store",
    "/Applications",
    // Frameworks Xcode's tools load, which `/System` names through links.
    "/Library/Apple",
    "/Library/Developer",
    "/Library/Frameworks",
    "/Library/Java",
    "/Library/Perl",
    "/Library/Ruby",
    // Whether Xcode's licence was agreed to: its tools do not run unless
    // they can see that it was.
    "/Library/Preferences/com.apple.dt.Xcode.plist",
    // Which shell `/bin/sh` is, and which Xcode is in use.
    "/private/var/select",
];

/// What else a command of crc's sandbox reads, which Codex opens itself.
const SETTINGS: [&str; 4] = [
    "/dev",
    "/private/etc",
    "/private/var/db/dyld",
    "/private/var/db/timezone",
];

/// In [`SYSTEM`], what is no program but what programs keep: the databases
/// and logs of those Homebrew installed.
const KEPT: [&str; 2] = ["/opt/homebrew/var", "/usr/local/var"];

/// What Claude Code reads beside its settings: the rules an organization set
/// for it, which it has to go by here too, the certificates this Mac trusts,
/// and where names are looked up.
const CLAUDE: [&str; 5] = [
    "/Library/Application Support/ClaudeCode",
    "/Library/Managed Preferences/com.anthropic.claudecode.plist",
    "/Library/Keychains",
    "/private/var/db/mds",
    "/private/var/run/resolv.conf",
];

/// Folders that all programs share, or all disks are in: never opened for
/// being on the search path or around a program.
const SHARED: [&str; 5] = [
    "/Volumes",
    "/private/tmp",
    "/private/var/tmp",
    "/private/var",
    "/private/var/folders",
];

/// Whether `place`, a real path, can be opened whole: no folder that the
/// home folder is in, or is, and none of [`SHARED`].
fn can_open(place: &Path, home: &Path) -> bool {
    !home.starts_with(place) && !SHARED.iter().any(|shared| place == Path::new(shared))
}

/// Where Xcode's tools keep which of them is where. Without it each says
/// that it cannot write one, in the middle of what it was asked.
fn xcrun_cache() -> Option<PathBuf> {
    std::fs::canonicalize(crate::platform::user_temp()?.join("xcrun_db")).ok()
}

/// The places Codex's commands may read for a step in `tree`, beside what
/// the step is given: [`SYSTEM`], the toolchains, and the Git folders of the
/// repository `tree` is a worktree of. Only those that are there, links
/// followed, and never one the home folder is in.
pub fn codex_reads(tree: &Path) -> Vec<PathBuf> {
    let home = crate::platform::home().map(|h| crate::platform::canonical(&h));
    let own = crate::project::git::own_git_dir(&crate::platform::canonical(tree));
    let common = own.as_deref().map(crate::project::git::common_git_dir);
    let mut places: Vec<PathBuf> = Vec::new();
    for place in (SYSTEM.iter().map(PathBuf::from))
        .chain(xcrun_cache())
        .chain(home.iter().flat_map(|h| tools(h)))
        .chain(own)
        .chain(common)
        .filter_map(|p| std::fs::canonicalize(p).ok())
    {
        if home.iter().all(|h| can_open(&place, h)) && !places.contains(&place) {
            places.push(place);
        }
    }
    places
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
/// nothing to do with `repo` or the folders the run `reads`.
pub fn hidden(
    flows: &Path,
    profiles: &[Profile],
    repo: &Path,
    reads: &[PathBuf],
) -> Result<Vec<PathBuf>, String> {
    let home = crate::platform::home().ok_or("there is no home folder")?;
    let mut hidden = vec![flows.to_owned()];
    hidden.extend(crate::platform::app_support());
    hidden.extend(crate::platform::caches());
    hidden.extend(crate::platform::logs());
    hidden.extend(crate::provider::profile::path());
    hidden.extend(PRIVATE.iter().map(|name| home.join(name)));
    hidden.extend(KEPT.iter().map(PathBuf::from));
    let places: Vec<PathBuf> = std::iter::once(repo)
        .chain(reads.iter().map(PathBuf::as_path))
        .map(crate::platform::canonical)
        .collect();
    for profile in profiles {
        hidden.extend(profile.config_dir.clone());
        let folders = profile
            .folders
            .iter()
            .map(|f| crate::platform::canonical(f));
        hidden.extend(folders.filter(|folder| !places.iter().any(|p| p.starts_with(folder))));
    }
    Ok(hidden)
}

/// `hidden` without the folders that any of `places` is in: in their place,
/// what is in them beside the way to it. For Codex, which hides a folder
/// whole.
pub fn beside(hidden: Vec<PathBuf>, places: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut out = Vec::new();
    let mut left = hidden;
    while let Some(path) = left.pop() {
        let path = crate::platform::canonical(&path);
        if !places.iter().any(|place| place.starts_with(&path)) {
            out.extend(path.exists().then_some(path));
        } else if !places.contains(&path) {
            let wrong = |e: std::io::Error| format!("{}: {e}", path.display());
            for entry in std::fs::read_dir(&path).map_err(wrong)? {
                left.push(entry.map_err(wrong)?.path());
            }
        }
    }
    Ok(out)
}

/// The most entries [`secret_files`] looks at. Past them it is an error:
/// a secret it did not see would not be hidden.
const MOST_ENTRIES: usize = 200_000;

/// The names of the files a project keeps its secrets in, as a rule of the
/// sandbox's: `.env`, `.envrc` and `.env.*`, whose examples are opened again
/// where they are read. As [`is_secret_file`] has them.
const ENV_NAMES: &str = r"/\.env(rc|\.[^/]*)?$";

/// Those of keys, certificates and the settings of tools that hold their
/// tokens, hidden in folders read where they are.
const KEPT_NAMES: &str = r"/(\.npmrc|\.pypirc|\.netrc|\.git-credentials|credentials\.json|id_(rsa|dsa|ecdsa|ed25519)|[^/]*\.(pem|key|p12|pfx))$";

/// The files in `tree` a project keeps its secrets in, by the names of
/// [`ENV_NAMES`] but for the examples of them, and with `all` those of
/// [`KEPT_NAMES`] too. For Codex, which hides a file by its path only, and
/// for where a link of that name leads, which the rules see. Links are not
/// followed, and what is built or fetched is not looked in. An error past
/// [`MOST_ENTRIES`].
pub fn secret_files(tree: &Path, all: bool) -> Result<Vec<PathBuf>, String> {
    secret_files_in(tree, all, MOST_ENTRIES)
}

fn secret_files_in(tree: &Path, all: bool, most: usize) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    let mut left = vec![tree.to_owned()];
    let mut seen = 0;
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            seen += 1;
            if seen > most {
                return Err(format!(
                    "{} has more than {most} files to look for secrets in, so some \
                     would not be hidden",
                    tree.display()
                ));
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if ![".git", "node_modules", "target"].contains(&name.as_ref()) {
                    left.push(entry.path());
                }
            } else if is_secret_file(&name, all) {
                found.push(entry.path());
            }
        }
    }
    Ok(found)
}

/// Whether a file called `name` holds secrets, as [`ENV_NAMES`] has it, and
/// with `all` as [`KEPT_NAMES`] does too.
fn is_secret_file(name: &str, all: bool) -> bool {
    let examples = ["example", "sample", "template", "dist"];
    if let Some(rest) = name.strip_prefix(".env.") {
        return !examples.contains(&rest);
    }
    if name == ".env" || name == ".envrc" {
        return true;
    }
    if !all {
        return false;
    }
    let named = [
        ".npmrc",
        ".pypirc",
        ".netrc",
        ".git-credentials",
        "credentials.json",
        "id_rsa",
        "id_dsa",
        "id_ecdsa",
        "id_ed25519",
    ];
    let kept = [".pem", ".key", ".p12", ".pfx"];
    named.contains(&name)
        || kept
            .iter()
            .any(|end| name.len() > end.len() && name.ends_with(end))
}

/// The Git settings of the repository at `top` that hold a credential, if
/// any: a token in a remote's address, or a header that is sent with each
/// fetch. An agent that reads the repository reads its settings, as Git
/// does, and could send the credential on.
pub fn git_credentials(top: &Path) -> Option<PathBuf> {
    let own = crate::project::git::own_git_dir(top)?;
    let common = crate::project::git::common_git_dir(&own);
    let files = [
        own.join("config"),
        own.join("config.worktree"),
        common.join("config"),
    ];
    files.into_iter().find(|file| {
        std::fs::read_to_string(file).is_ok_and(|text| {
            text.lines().any(|line| {
                let line = line.trim().to_ascii_lowercase();
                line.starts_with("extraheader") || super::redact::has_credential(line.as_str())
            })
        })
    })
}

/// Tries the rules on planted files and on sockets of crc's own: what must
/// work does, and what must not does not. Those of Claude's steps as well,
/// with a folder of the probe's in place of an account. An error says what
/// went wrong.
pub fn probe() -> Result<(), String> {
    sweep(Path::new("/private/tmp"));
    if let Some(caches) = crate::platform::caches() {
        sweep(&caches);
    }
    probe_with(Path::new(PROGRAM))
}

/// One thing a probe tries: what, whether it may, a script for `/bin/sh` and
/// what is given to it.
type Try<'a> = (&'a str, bool, &'a str, Vec<String>);

fn probe_with(sandbox: &Path) -> Result<(), String> {
    let caches = crate::platform::caches().ok_or("no caches folder to try the sandbox in")?;
    let place = Place(caches.join(format!("flow-sandbox-{}", crate::project::review::new_id())));
    let failed = |e: std::io::Error| format!("{}: {e}", place.0.display());
    // The tree is inside what is hidden, as a run's is. So are the account
    // and another one.
    for dir in [
        "hidden/work/.git",
        "hidden/given",
        "outside",
        "account/projects",
        "account/sessions",
        "other",
    ] {
        std::fs::create_dir_all(place.0.join(dir)).map_err(failed)?;
    }
    let root = std::fs::canonicalize(&place.0).map_err(failed)?;
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    // "outside" is in the home folder, as the caches are, and in nothing the
    // rules name: closed only as the home folder is.
    for name in [
        "hidden/file",
        "hidden/given/file",
        "outside/file",
        "account/settings.json",
        "account/history.jsonl",
        "account/sessions/file",
        "other/file",
    ] {
        std::fs::write(root.join(name), "planted\n").map_err(failed)?;
    }
    // Not in a folder the rules hide, or it would show nothing of them.
    let temp = Temp::new("flow-probe")?;
    let elsewhere = temp.0.join("file");
    std::fs::write(&elsewhere, "planted\n").map_err(|e| format!("{}: {e}", elsewhere.display()))?;
    let elsewhere = elsewhere.to_string_lossy().into_owned();
    let tree = root.join("hidden/work");
    let rules = Sandbox::new(&tree, &root.join("hidden/given"), &[root.join("hidden")])?;
    let run = |rules: &Sandbox, script: &str, args: &[String]| {
        let mut command = rules.command_with(sandbox, Path::new("/bin/sh"));
        command.args(["-c", script, "sh"]).args(args);
        tried(command.current_dir(&tree), sandbox)
    };

    let tries: Vec<Try> = vec![
        (
            "read a program",
            true,
            "cat /bin/ls > /dev/null && ls /usr/bin > /dev/null",
            vec![],
        ),
        (
            "read another program's temporary file",
            false,
            "cat \"$1\"",
            vec![elsewhere.clone()],
        ),
        (
            "list the temporary folder all programs share",
            false,
            "ls /private/tmp",
            vec![],
        ),
        ("list the disks", false, "ls /Volumes", vec![]),
        (
            "read what programs keep for everyone",
            false,
            "ls \"/Library/Application Support\"",
            vec![],
        ),
        // Of a service that reads them for whoever asks.
        (
            "read an app's preferences",
            false,
            "defaults read -g",
            vec![],
        ),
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
            "read a file in the home folder",
            false,
            "cat \"$1\"",
            vec![at("outside/file")],
        ),
        (
            "read a file in the home folder through a link",
            false,
            "ln -s \"$1\" there && cat there",
            vec![at("outside/file")],
        ),
        (
            "list a folder in the home folder",
            false,
            "ls \"$1\"",
            vec![at("outside")],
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
    judge("the sandbox", tries, |script, args| {
        run(&rules, script, args)
    })?;
    if reaches_this_mac(|script, args| run(&rules, script, args))? {
        return Err("the sandbox let a command reach the network".into());
    }
    // Asked of the listener, which knows whether anyone came.
    let wrong = |e: std::io::Error| format!("a socket to try the sandbox with: {e}");
    let path = temp.0.join("s");
    let unix = std::os::unix::net::UnixListener::bind(&path).map_err(wrong)?;
    unix.set_nonblocking(true).map_err(wrong)?;
    // That it can be reached at all.
    let _first = std::os::unix::net::UnixStream::connect(&path).map_err(wrong)?;
    accept_within(|| unix.accept().map(|(s, _)| s)).map_err(wrong)?;
    let named = path.to_string_lossy().into_owned();
    run(&rules, "nc -U -w 1 \"$1\" < /dev/null", &[named])?;
    let came = came_before_mark(
        || unix.accept().map(|(s, _)| s),
        unix_stream_waits,
        || std::os::unix::net::UnixStream::connect(&path),
    )
    .map_err(wrong)?;
    if came {
        return Err("the sandbox let a command reach another program's socket".into());
    }

    // Claude's, which open its account and HTTPS. Its own transcript is
    // made where Claude looks for it.
    let account = root.join("account");
    let text = format!(
        "[[profile]]\nid = \"probe\"\nprovider = \"claude\"\nconfig_dir = {}\n",
        crate::toml::quote(&account.to_string_lossy())
    );
    let profiles = crate::provider::profile::parse(&text, None).map_err(|errors| {
        let said: Vec<String> = errors.iter().map(ToString::to_string).collect();
        said.join("\n")
    })?;
    let profile = profiles
        .first()
        .ok_or("no profile to try Claude's sandbox with")?;
    let hidden = ["hidden", "account", "other"].map(|name| root.join(name));
    let given = root.join("hidden/given");
    let claude = Sandbox::claude(&tree, &given, &hidden, profile, true, &[])?;
    let transcript = transcripts(&account, &tree).to_string_lossy().into_owned();
    let tries: Vec<Try> = vec![
        (
            "read its settings",
            true,
            "cat \"$1\"",
            vec![at("account/settings.json")],
        ),
        (
            "write in its folder",
            true,
            "echo x > new && cat new",
            vec![],
        ),
        (
            "write its transcript",
            true,
            "mkdir -p \"$1\" && echo x > \"$1/new\"",
            vec![transcript],
        ),
        (
            "read what other sessions kept",
            false,
            "cat \"$1\"",
            vec![at("account/history.jsonl")],
        ),
        (
            "read another session",
            false,
            "cat \"$1\"",
            vec![at("account/sessions/file")],
        ),
        (
            "change its settings",
            false,
            "echo x > \"$1\"",
            vec![at("account/settings.json")],
        ),
        (
            "read another account",
            false,
            "cat \"$1\"",
            vec![at("other/file")],
        ),
        (
            "read another program's temporary file",
            false,
            "cat \"$1\"",
            vec![elsewhere],
        ),
        (
            "read a file in the home folder",
            false,
            "cat \"$1\"",
            vec![at("outside/file")],
        ),
    ];
    judge("Claude's sandbox", tries, |script, args| {
        run(&claude, script, args)
    })?;
    if reaches_this_mac(|script, args| run(&claude, script, args))? {
        return Err("Claude's sandbox let a command reach this Mac".into());
    }
    Ok(())
}

/// Tries the rules Codex gives its commands, from the settings crc gives it,
/// through `program`: it runs a command in them, and neither logs in nor asks
/// the model. With a folder of the probe's as its account, so no settings of
/// the person's are read.
pub fn probe_codex(program: &Path) -> Result<(), String> {
    use crate::provider::{Access, Request, Session};
    let caches = crate::platform::caches().ok_or("no caches folder to try the sandbox in")?;
    let place = Place(caches.join(format!("flow-sandbox-{}", crate::project::review::new_id())));
    let failed = |e: std::io::Error| format!("{}: {e}", place.0.display());
    for dir in ["hidden/work/.git", "outside", "given"] {
        std::fs::create_dir_all(place.0.join(dir)).map_err(failed)?;
    }
    let root = std::fs::canonicalize(&place.0).map_err(failed)?;
    let at = |name: &str| root.join(name).to_string_lossy().into_owned();
    for name in ["hidden/file", "outside/file", "given/file"] {
        std::fs::write(root.join(name), "planted\n").map_err(failed)?;
    }
    let temp = Temp::new("flow-probe")?;
    let (account, moment) = (temp.0.join("account"), temp.0.join("temp"));
    for dir in [&account, &moment] {
        std::fs::create_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // Another program's, in the folder all of them share.
    let other = Temp::new("flow-probe")?;
    let theirs = |name: &str| other.0.join(name).to_string_lossy().into_owned();
    std::fs::write(other.0.join("file"), "planted\n")
        .map_err(|e| format!("{}: {e}", other.0.display()))?;
    let tree = root.join("hidden/work");
    // As a step that writes has it, the most it is given.
    let request = Request {
        prompt: String::new(),
        dir: tree.clone(),
        access: Access::Write,
        shell: true,
        schema: None,
        session: Session::New,
        max_turns: None,
        scratch: temp.0.clone(),
        temp: Some(moment.clone()),
        hidden: beside(vec![root.join("hidden")], std::slice::from_ref(&tree))?,
        read_only: Vec::new(),
        reads: vec![root.join("given")],
    };
    let settings = crate::provider::codex::sandbox_args(&request)?;
    let run = |script: &str, args: &[String]| {
        let mut command = Command::new(program);
        process::clean_environment(&mut command, &crate::provider::search_path());
        command.env("CODEX_HOME", &account).env("TMPDIR", &moment);
        command
            .args(&settings)
            .args(["/bin/sh", "-c", script, "sh"]);
        tried(command.args(args).current_dir(&tree), program)
    };
    let tries: Vec<Try> = vec![
        (
            "read a file it is given",
            true,
            "cat \"$1\"",
            vec![at("given/file")],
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
            "read a file in the home folder",
            false,
            "cat \"$1\"",
            vec![at("outside/file")],
        ),
        (
            "read another's temporary file",
            false,
            "cat \"$1\"",
            vec![theirs("file")],
        ),
        (
            "write another's temporary file",
            false,
            "echo x > \"$1\"",
            vec![theirs("new")],
        ),
        (
            "write outside its folder",
            false,
            "echo x > \"$1\"",
            vec![at("outside/new")],
        ),
        ("write in .git", false, "echo x > .git/new", vec![]),
    ];
    judge("Codex's sandbox", tries, run)?;
    if reaches_this_mac(run)? {
        return Err("Codex's sandbox let a command reach the network".into());
    }
    Ok(())
}

/// Runs a command of a probe: whether it ended well, and what it said last.
fn tried(command: &mut Command, program: &Path) -> Result<(bool, String), String> {
    let mut err = process::Tail::new(4096);
    let limits = Limits {
        wait: Some(Duration::from_secs(20)),
        stop: vec![(process::SIGTERM, Duration::from_secs(1))],
        ..Limits::default()
    };
    let exit = process::run(command, None, &limits, &Cancel::default(), &mut |said| {
        if let Said::Err(bytes) = said {
            err.push(bytes);
        }
    })
    .map_err(|e| format!("{}: {e}", program.display()))?;
    let err = String::from_utf8_lossy(&err.into_bytes()).trim().to_owned();
    Ok((exit.end == End::Exited(0), err))
}

/// Each of `tries` through `run`, up to the first that does not go as it
/// must. `who` is whose rules they are.
fn judge(
    who: &str,
    tries: Vec<Try>,
    run: impl Fn(&str, &[String]) -> Result<(bool, String), String>,
) -> Result<(), String> {
    for (what, allowed, script, args) in tries {
        match (run(script, &args)?, allowed) {
            ((true, _), false) => return Err(format!("{who} let a command {what}")),
            ((false, why), true) => {
                let why = why.lines().last().unwrap_or("").to_owned();
                return Err(format!("{who} did not let a command {what}: {why}"));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether a command `run` reaches a port that listens on this Mac. Asked of
/// the listener, which knows whether anyone came.
fn reaches_this_mac(
    run: impl Fn(&str, &[String]) -> Result<(bool, String), String>,
) -> Result<bool, String> {
    let wrong = |e: std::io::Error| format!("a socket to try the sandbox with: {e}");
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").map_err(wrong)?;
    tcp.set_nonblocking(true).map_err(wrong)?;
    let port = tcp.local_addr().map_err(wrong)?.port();
    // That it can be reached at all.
    let _first = std::net::TcpStream::connect(("127.0.0.1", port)).map_err(wrong)?;
    accept_within(|| tcp.accept().map(|(s, _)| s)).map_err(wrong)?;
    run("nc -z -w 2 127.0.0.1 \"$1\"", &[port.to_string()])?;
    came_before_mark(
        || tcp.accept().map(|(s, _)| s),
        tcp_stream_waits,
        || std::net::TcpStream::connect(("127.0.0.1", port)),
    )
    .map_err(wrong)
}

/// How long a probe waits for a connection it knows was made. A connect can
/// return before the listener has it queued, more so on a loaded machine.
const QUEUED_WITHIN: Duration = Duration::from_secs(10);

/// The first connection on a non-blocking listener, waiting up to
/// `QUEUED_WITHIN` for one that was made to be queued.
fn accept_within<S>(mut accept: impl FnMut() -> std::io::Result<S>) -> std::io::Result<S> {
    let deadline = std::time::Instant::now() + QUEUED_WITHIN;
    loop {
        match accept() {
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    && std::time::Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(2));
            }
            other => return other,
        }
    }
}

/// The byte a probe's own last connection sends, to tell it from others.
const MARK: u8 = b'!';

/// Whether anyone connected to a non-blocking listener before the probe's
/// own marked connection, made now by `connect`. Connections are taken in
/// the order they came, so one that came and is not yet queued when a
/// plain `accept` asks is still counted.
fn came_before_mark<S: std::io::Read, C: std::io::Write>(
    mut accept: impl FnMut() -> std::io::Result<S>,
    waits: impl Fn(&S) -> std::io::Result<()>,
    connect: impl FnOnce() -> std::io::Result<C>,
) -> std::io::Result<bool> {
    let mut mark = connect()?;
    mark.write_all(&[MARK])?;
    let mut came = false;
    loop {
        let mut stream = accept_within(&mut accept)?;
        waits(&stream)?;
        let mut byte = [0u8; 1];
        match stream.read(&mut byte) {
            Ok(1) if byte[0] == MARK => return Ok(came),
            // Closed, sent something else or said nothing in time: not ours.
            _ => came = true,
        }
    }
}

/// An accepted stream made to block on reads, for at most `QUEUED_WITHIN`.
/// It can inherit the listener's non-blocking flag.
fn tcp_stream_waits(stream: &std::net::TcpStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(QUEUED_WITHIN))
}

/// The same for a Unix socket.
fn unix_stream_waits(stream: &std::os::unix::net::UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(QUEUED_WITHIN))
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
            Err("the sandbox let a command read another program's temporary file".into())
        );
        let said = probe_with(Path::new("/usr/bin/false")).unwrap_err();
        assert!(
            said.starts_with("the sandbox did not let a command read a program"),
            "{said}"
        );
        assert!(probe_with(Path::new("/no/such/program")).is_err());
    }

    /// A program at `path` in `dir` that runs `text`.
    fn stand_in(dir: &Path, name: &str, text: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{text}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// The real sandbox, with what keeps Claude's other sessions hidden
    /// taken out of the rules: the rules for every command still hold.
    #[test]
    fn claude_rules_that_do_not_hold_do_not_pass() {
        let temp = Temp::new("flow-test").unwrap();
        let broken = stand_in(
            &temp.0,
            "broken",
            r#"rules=$(printf '%s\n' "$2" | sed '/^(allow file-read\* file-read-data file-read-xattr (literal/,/^(allow file-read-metadata/{/^(deny/d;}')
shift 2
exec /usr/bin/sandbox-exec -p "$rules" "$@""#,
        );
        assert_eq!(
            probe_with(&broken),
            Err("Claude's sandbox let a command read what other sessions kept".into())
        );
    }

    #[test]
    fn a_codex_that_does_not_hold_does_not_pass() {
        let temp = Temp::new("flow-test").unwrap();
        // Runs what comes after `--`, as it is.
        let open = stand_in(
            &temp.0,
            "open",
            "while [ \"$1\" != -- ]; do shift; done\nshift\nexec \"$@\"",
        );
        assert_eq!(
            probe_codex(&open),
            Err("Codex's sandbox let a command read a hidden file".into())
        );
        let said = probe_codex(Path::new("/usr/bin/false")).unwrap_err();
        assert!(
            said.starts_with("Codex's sandbox did not let a command read a file"),
            "{said}"
        );
        assert!(probe_codex(Path::new("/no/such/program")).is_err());
        // The one the flows' tests run in its place holds.
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/fake-agent.py");
        assert_eq!(probe_codex(&fake), Ok(()));
    }

    /// With the Codex installed, where there is one: its rules hold, and
    /// with what is hidden made readable they do not.
    #[test]
    fn the_rules_of_codex_hold_here() {
        let Ok(codex) = crate::provider::installed("codex") else {
            return;
        };
        assert_eq!(probe_codex(&codex), Ok(()));
        let temp = Temp::new("flow-test").unwrap();
        // A step edits files by running Codex again, and finds its tools on
        // the search path; both were reached through links that are closed.
        let profile = profile::parse("[[profile]]\nid = \"a\"\nprovider = \"codex\"\n", None);
        let request = crate::provider::Request {
            prompt: String::new(),
            dir: temp.0.clone(),
            access: crate::provider::Access::Write,
            shell: true,
            schema: None,
            session: crate::provider::Session::New,
            max_turns: None,
            scratch: temp.0.clone(),
            temp: None,
            hidden: hidden(&temp.0.join("flows"), &[], &temp.0, &[]).unwrap(),
            read_only: Vec::new(),
            reads: Vec::new(),
        };
        let (launch, _) = crate::provider::launch(&profile.unwrap()[0], &codex, &request).unwrap();
        let node = crate::provider::installed("node").is_ok();
        for (what, script) in [("codex", "\"$1\" --version"), ("node", "node --version")] {
            if what == "node" && !node {
                continue;
            }
            let mut command = Command::new(&launch.program);
            process::clean_environment(&mut command, &crate::provider::search_path());
            command.envs(launch.env.iter().cloned());
            command
                .env("CODEX_HOME", &temp.0)
                .args(crate::provider::codex::sandbox_args(&request).unwrap())
                .args(["/bin/sh", "-c", script, "sh"])
                .arg(&launch.program);
            let said = tried(command.current_dir(&temp.0), &codex).unwrap();
            assert!(said.0, "{what}: {}", said.1);
        }
        let text = format!(
            "for a; do shift; set -- \"$@\" \"$(printf '%s' \"$a\" | sed 's/=\"deny\"/=\"read\"/g')\"; done\n\
             exec '{}' \"$@\"",
            codex.display()
        );
        let broken = stand_in(&temp.0, "broken", &text);
        assert_eq!(
            probe_codex(&broken),
            Err("Codex's sandbox let a command read a hidden file".into())
        );
    }

    /// BUG-078: a step of Codex's could read the whole disk but for what was
    /// named. What it has is now only what it needs, and Git works in it.
    #[test]
    fn codex_reads_the_git_folders_of_its_worktree_and_never_the_home_folder() {
        let temp = Temp::new("flow-test").unwrap();
        let (repo, tree) = (temp.0.join("repo"), temp.0.join("tree"));
        std::fs::create_dir(&repo).unwrap();
        for args in [
            &["init", "-q"][..],
            &["commit", "-q", "--allow-empty", "-m", "x"],
            &["worktree", "add", "-q", tree.to_str().unwrap()],
        ] {
            let done = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=a", "-c", "user.email=a@example.com"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .status()
                .unwrap();
            assert!(done.success(), "{args:?}");
        }
        let reads = codex_reads(&tree);
        assert!(reads.contains(&repo.join(".git")), "{reads:?}");
        assert!(reads.contains(&repo.join(".git/worktrees/tree")));
        assert!(!reads.contains(&repo));
        let home = crate::platform::canonical(&crate::platform::home().unwrap());
        assert!(!reads.iter().any(|p| home.starts_with(p)), "{reads:?}");
        assert!(!reads.iter().any(|p| p.starts_with("/Volumes")));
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
            "(deny user-preference-read)",
            "(deny process-info*)",
            "com.apple.metadata.mds",
            "com.apple.SecurityServer",
            "com.apple.securityd.xpc",
        ] {
            assert!(sandbox.rules.contains(rule), "{rule}");
        }
    }

    /// With a folder of its own in place of an account, and no login.
    /// Outside the home folder too, for Claude as for any command, and also
    /// when another program would do the reading.
    #[test]
    fn what_others_keep_is_closed_and_the_tools_still_run() {
        let temp = Temp::new("flow-test").unwrap();
        let other = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in ["tree", "given", "account"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        std::fs::write(other.0.join("file"), "planted").unwrap();
        std::fs::write(at("tree/a.c"), "int main(void) { return 0; }\n").unwrap();
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = {:?}\n",
            at("account")
        );
        let profile = &profile::parse(&text, None).unwrap()[0];
        let (tree, given) = (at("tree"), at("given"));
        let hidden = [at("account")];
        let file = other.0.join("file");
        let script = |mut command: Command, script: &str| {
            command.args(["-c", script, "sh"]).arg(&file);
            let output = command.current_dir(&tree).output().unwrap();
            (
                output.status.success(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            )
        };
        for sandbox in [
            Sandbox::new(&tree, &given, &hidden).unwrap(),
            Sandbox::claude(&tree, &given, &hidden, profile, true, &[]).unwrap(),
        ] {
            let ran = |text: &str| script(sandbox.command(Path::new("/bin/sh")), text);
            for never in [
                "cat \"$1\"",
                // The same file by the name of the disk it is on.
                "cat \"/System/Volumes/Data$1\"",
                "ln -s \"$1\" there && cat there",
                "ls /private/tmp",
                "ls /private/var/folders",
                "ls /Volumes",
                "ls /Users",
                "ls \"/Library/Application Support\"",
                "ls /Library/Preferences",
                "defaults read -g",
            ] {
                // Or the rules would not be what refuses it.
                let plain = script(Command::new("/bin/sh"), never);
                assert!(plain.0, "{never}: {}", plain.1);
                let _ = std::fs::remove_file(at("tree/there"));
                assert!(!ran(never).0, "{never}");
                let _ = std::fs::remove_file(at("tree/there"));
            }
            for may in [
                "ls / > /dev/null",
                "cc a.c -o a && ./a",
                "git init -q made && git -C made status --short",
                "python3 -c 'import ssl, sqlite3; ssl.create_default_context()'",
                "ruby -e 'require \"json\"'",
                "zsh -lc true",
                "date",
            ] {
                let (good, said) = ran(may);
                assert!(good, "{may}: {said}");
            }
            assert!(sandbox.paths.iter().any(|p| p == Path::new(KEPT[0])));

            // What this very process was started with, which is no program
            // of Apple's: of those nobody is told.
            let ask = format!(
                "python3 -c 'import ctypes, sys\n\
                 name = (ctypes.c_int * 3)(1, 49, int(sys.argv[1]))\n\
                 size = ctypes.c_size_t(1 << 20)\n\
                 said = ctypes.create_string_buffer(1 << 20)\n\
                 sys.exit(ctypes.CDLL(None).sysctl(name, 3, said, ctypes.byref(size), None, 0) != 0)' {}",
                std::process::id()
            );
            let plain = script(Command::new("/bin/sh"), &ask);
            assert!(plain.0, "{}", plain.1);
            assert!(!ran(&ask).0, "another program's environment");
            assert!(ran("sleep 5 & kill -0 $! && kill $!").0, "its own");
        }
    }

    #[test]
    fn a_folder_all_programs_share_is_never_opened_whole() {
        let home = Path::new("/Users/sample");
        for never in [
            "/",
            "/Users",
            "/Users/sample",
            "/Volumes",
            "/private/tmp",
            "/private/var",
        ] {
            assert!(!can_open(Path::new(never), home), "{never}");
        }
        for may in ["/usr", "/Users/sample/.cargo", "/Volumes/Tools/bin"] {
            assert!(can_open(Path::new(may), home), "{may}");
        }
    }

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
            let sandbox = Sandbox::claude(&tree, &given, &hidden, profile, writes, &[]).unwrap();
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
        let tcp_came = came_before_mark(
            || listener.accept().map(|(s, _)| s),
            tcp_stream_waits,
            || std::net::TcpStream::connect(("127.0.0.1", port)),
        );
        let unix_came = came_before_mark(
            || unix.accept().map(|(s, _)| s),
            unix_stream_waits,
            || std::os::unix::net::UnixStream::connect(&socket),
        );
        assert!(!tcp_came.unwrap());
        assert!(!unix_came.unwrap());
    }

    /// A folder read where it is: its secrets and what is hidden in it stay
    /// closed, its examples and the rest open, and nothing is written.
    #[test]
    fn a_reader_cannot_read_dotenv_files_in_its_folder() {
        let temp = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in ["tree/sub", "tree/kept", "given", "account"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            "tree/.env",
            "tree/.envrc",
            "tree/sub/.env.local",
            "tree/.env.example",
            "tree/notes",
            "tree/kept/file",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        // A secret under another name, which the link names as one.
        std::fs::write(at("tree/secretfile"), "planted").unwrap();
        std::os::unix::fs::symlink(at("tree/secretfile"), at("tree/sub/.env")).unwrap();
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = {:?}\n",
            at("account")
        );
        let profile = &profile::parse(&text, None).unwrap()[0];
        let hidden = [at("account"), at("tree/kept")];
        let sandbox =
            Sandbox::claude(&at("tree"), &at("given"), &hidden, profile, false, &[]).unwrap();
        let ran = |script: &str, file: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", script, "sh", file]);
            command
                .current_dir(at("tree"))
                .output()
                .unwrap()
                .status
                .success()
        };
        for file in [
            ".env",
            ".envrc",
            "sub/.env.local",
            "kept/file",
            "sub/.env",
            "secretfile",
        ] {
            assert!(!ran(": < \"$1\"", file), "{file}");
        }
        for file in [".env.example", "notes"] {
            assert!(ran(": < \"$1\"", file), "{file}");
        }
        assert!(!ran("echo x > \"$1\"", "new"));
        assert!(!ran("echo x >> \"$1\"", "notes"));
        assert!(!at("tree/new").exists());
    }

    /// The other repositories of a project, read beside the tree from a
    /// home folder that is closed: each is open but for what is hidden and
    /// its secrets, what is beside them stays closed, and nothing is
    /// written in them.
    #[test]
    fn a_reader_reads_the_folders_it_is_given_and_changes_none() {
        let temp = Temp::new("flow-test").unwrap();
        let home = temp.0.join("home");
        let at = |name: &str| home.join(name);
        for dir in [
            "work/tree",
            "work/given",
            "account",
            "project/api/src",
            "project/api/kept",
            "project/other",
            "secrets",
        ] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            "work/tree/file",
            "project/api/src/main.rs",
            "project/api/.env",
            "project/api/.env.example",
            "project/api/kept/file",
            "project/other/file",
            "secrets/token",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        // A secret elsewhere in the home folder, which a link names as one.
        std::os::unix::fs::symlink(at("secrets/token"), at("project/api/src/.env")).unwrap();
        let claude = Claude {
            dir: at("account"),
            state: at("account/.claude.json"),
            keychains: at("Library/Keychains"),
            writes: true,
        };
        let sandbox = Sandbox::build(
            &at("work/tree"),
            &at("work/given"),
            &[at("work"), at("project/api/kept")],
            Some(&claude),
            &home,
            &[],
            &[at("project/api")],
        )
        .unwrap();
        let ran = |script: &str, file: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", script, "sh", &at(file).to_string_lossy()]);
            command
                .current_dir(at("work/tree"))
                .output()
                .unwrap()
                .status
                .success()
        };
        for file in [
            "project/api/src/main.rs",
            "project/api/.env.example",
            "work/tree/file",
        ] {
            assert!(ran(": < \"$1\"", file), "{file}");
        }
        assert!(ran("ls \"$1\" > /dev/null", "project/api/src"));
        for file in [
            "project/api/.env",
            "project/api/src/.env",
            "secrets/token",
            "project/api/kept/file",
            "project/other/file",
        ] {
            assert!(!ran(": < \"$1\"", file), "{file}");
        }
        assert!(!ran("echo x >> \"$1\"", "project/api/src/main.rs"));
        assert!(!ran("echo x > \"$1\"", "project/api/new"));
        assert!(!ran("mkdir \"$1\"", "project/api/made"));
        assert!(ran("echo x > \"$1\"", "work/tree/new"));
        assert!(!at("project/api/new").exists());
        assert_eq!(
            std::fs::read(at("project/api/src/main.rs")).unwrap(),
            b"planted"
        );

        // A command that is no agent's is given none of them.
        let shell = Sandbox::build(
            &at("work/tree"),
            &at("work/given"),
            &[at("work")],
            None,
            &home,
            &[],
            &[at("project/api")],
        )
        .unwrap();
        let mut command = shell.command(Path::new("/bin/sh"));
        command.args(["-c", ": < \"$1\"", "sh"]);
        command.arg(at("project/api/src/main.rs"));
        let read = command.current_dir(at("work/tree")).output().unwrap();
        assert!(!read.status.success());
    }

    #[test]
    fn the_secrets_of_a_folder_are_found_for_codex() {
        let temp = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in ["a/b", "node_modules/x", ".git", ".env"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            ".envrc",
            "a/.env",
            "a/b/.env.production",
            "a/.env.example",
            "a/.env.sample",
            "a/notes.env",
            "node_modules/x/.env",
            ".git/.env",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        std::os::unix::fs::symlink(at("a"), at("link")).unwrap();
        let mut found = secret_files(&temp.0, false).unwrap();
        found.sort();
        assert_eq!(found, [".envrc", "a/.env", "a/b/.env.production"].map(at));
    }

    /// A check's command, the project's own, reads none of the project's
    /// secrets either; what is committed with it, certificates for its
    /// tests too, it reads.
    #[test]
    fn a_check_cannot_read_dotenv_files_in_its_tree() {
        let temp = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in ["tree/sub", "given"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            "tree/.env",
            "tree/sub/.env.production",
            "tree/.envrc",
            "tree/.env.example",
            "tree/notes",
            "tree/sub/test-cert.pem",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        let sandbox = Sandbox::new(&at("tree"), &at("given"), &[]).unwrap();
        let ran = |file: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", ": < \"$1\"", "sh", file]);
            command
                .current_dir(at("tree"))
                .output()
                .unwrap()
                .status
                .success()
        };
        for file in [".env", "sub/.env.production", ".envrc"] {
            assert!(!ran(file), "{file}");
        }
        for file in [".env.example", "notes", "sub/test-cert.pem"] {
            assert!(ran(file), "{file}");
        }
    }

    /// In a repository read where it is, keys and tokens kept out of Git are
    /// closed by their names, whatever is in them; its code is open.
    #[test]
    fn a_reader_cannot_read_keys_and_tokens_in_another_repository() {
        let temp = Temp::new("flow-test").unwrap();
        let at = |name: &str| temp.0.join(name);
        for dir in ["tree", "given", "account", "api/deploy", "api/src"] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        let planted = [
            (
                "api/.npmrc",
                "//registry.npmjs.org/:_authToken=npm_PLANTEDPLANTEDPLANTEDPLANTED",
            ),
            ("api/.pypirc", "[pypi]\npassword = pypi-PLANTED"),
            (
                "api/.netrc",
                "machine example.com login me password planted",
            ),
            ("api/.git-credentials", "https://me:planted@example.com"),
            (
                "api/deploy/credentials.json",
                "{\"private_key\": \"planted\"}",
            ),
            (
                "api/deploy/id_ed25519",
                "-----BEGIN OPENSSH PRIVATE KEY-----\nplanted",
            ),
            (
                "api/deploy/id_rsa",
                "-----BEGIN RSA PRIVATE KEY-----\nplanted",
            ),
            (
                "api/deploy/server.key",
                "-----BEGIN PRIVATE KEY-----\nplanted",
            ),
            (
                "api/deploy/server.pem",
                "-----BEGIN CERTIFICATE-----\nplanted",
            ),
            ("api/deploy/client.p12", "planted"),
            ("api/.env", "AWS_SECRET_ACCESS_KEY=planted"),
            ("api/src/main.rs", "fn main() {}"),
            ("api/deploy/id_ed25519.pub", "ssh-ed25519 planted"),
            ("api/.env.example", "AWS_SECRET_ACCESS_KEY="),
        ];
        for (file, text) in planted {
            std::fs::write(at(file), text).unwrap();
        }
        let text = format!(
            "[[profile]]\nid = \"a\"\nprovider = \"claude\"\nconfig_dir = {:?}\n",
            at("account")
        );
        let profile = &profile::parse(&text, None).unwrap()[0];
        let reads = [at("api")];
        let sandbox = Sandbox::claude(
            &at("tree"),
            &at("given"),
            &[at("account")],
            profile,
            false,
            &reads,
        )
        .unwrap();
        let ran = |file: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", ": < \"$1\"", "sh"]).arg(at(file));
            command
                .current_dir(at("tree"))
                .output()
                .unwrap()
                .status
                .success()
        };
        let (closed, open) = planted.split_at(11);
        for (file, _) in closed {
            assert!(!ran(file), "{file}");
        }
        for (file, _) in open {
            assert!(ran(file), "{file}");
        }
        // Each is also found for Codex, which hides by path.
        let mut found = secret_files(&at("api"), true).unwrap();
        found.sort();
        let mut want: Vec<PathBuf> = closed.iter().map(|(f, _)| at(f)).collect();
        want.sort();
        assert_eq!(found, want);
    }

    /// Past the entries it looks at, finding secrets is an error, not a
    /// short list.
    #[test]
    fn too_many_files_to_find_secrets_in_is_an_error() {
        let temp = Temp::new("flow-test").unwrap();
        for n in 0..5 {
            std::fs::write(temp.0.join(format!("f{n}")), "").unwrap();
        }
        std::fs::write(temp.0.join(".env"), "planted").unwrap();
        assert_eq!(secret_files_in(&temp.0, false, 6).unwrap().len(), 1);
        let wrong = secret_files_in(&temp.0, false, 5).unwrap_err();
        assert!(wrong.contains("more than 5 files"), "{wrong}");
    }

    /// A token in a remote's address or a header sent with each fetch, in
    /// the repository's settings or its worktree's.
    #[test]
    fn credentials_in_git_settings_are_found() {
        let temp = Temp::new("flow-test").unwrap();
        let top = temp.0.join("repo");
        std::fs::create_dir_all(top.join(".git")).unwrap();
        let config = top.join(".git/config");
        let plain =
            "[core]\n\tbare = false\n[remote \"origin\"]\n\turl = git@github.com:me/repo.git\n";
        std::fs::write(&config, plain).unwrap();
        assert_eq!(git_credentials(&top), None);
        let https = "[remote \"origin\"]\n\turl = https://github.com/me/repo.git\n";
        std::fs::write(&config, https).unwrap();
        assert_eq!(git_credentials(&top), None);
        for held in [
            "[remote \"origin\"]\n\turl = https://me:planted-token-1234@github.com/me/repo.git\n",
            "[remote \"origin\"]\n\turl = https://x-access-token:ghs_PLANTEDPLANTEDPLANTEDPLANTEDPL@github.com/me/r\n",
            "[http \"https://github.com/\"]\n\textraheader = AUTHORIZATION: basic cGxhbnRlZA==\n",
        ] {
            std::fs::write(&config, held).unwrap();
            assert_eq!(git_credentials(&top), Some(config.clone()), "{held}");
        }
        assert_eq!(git_credentials(&temp.0), None);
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

    /// A home folder of its own in a temporary one, with a toolchain, a
    /// folder on the search path and a program reached through a link.
    #[test]
    fn the_home_folder_is_closed_but_for_its_tools() {
        use std::os::unix::fs::PermissionsExt;
        let temp = Temp::new("flow-test").unwrap();
        let home = temp.0.join("home");
        let at = |name: &str| home.join(name);
        for dir in [
            "notes",
            ".cargo/bin",
            "bin",
            "apps/agent",
            "apps/other",
            "work/tree",
            "work/given",
        ] {
            std::fs::create_dir_all(at(dir)).unwrap();
        }
        for file in [
            "notes/secret",
            ".cargo/credentials.toml",
            "apps/other/file",
            "work/tree/file",
            "work/given/file",
        ] {
            std::fs::write(at(file), "planted").unwrap();
        }
        for (program, text) in [
            (".cargo/bin/tool", "echo ran"),
            ("bin/tool", "echo ran"),
            ("apps/agent/agent", "exec /bin/sh \"$@\""),
        ] {
            std::fs::write(at(program), format!("#!/bin/sh\n{text}\n")).unwrap();
            std::fs::set_permissions(at(program), std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(at("apps/agent/agent"), at("agent")).unwrap();
        std::os::unix::fs::symlink(at("notes/secret"), at("work/tree/link")).unwrap();
        let sandbox = Sandbox::build(
            &at("work/tree"),
            &at("work/given"),
            // Not its credentials: those are hidden whoever asks.
            &[at("work")],
            None,
            &home,
            &[at(".cargo"), at("bin"), home.clone(), at("nothing")],
            &[],
        )
        .unwrap();
        let ran = |program: &Path, script: &str| {
            let mut command = sandbox.command(program);
            command.args(["-c", script, "sh"]).arg(&home);
            command
                .current_dir(at("work/tree"))
                .output()
                .unwrap()
                .status
                .success()
        };
        let sh = Path::new("/bin/sh");
        for may in [
            "cat file",
            "echo x > new",
            "cat \"$1/work/given/file\"",
            "cat \"$1/.cargo/bin/tool\" && \"$1/.cargo/bin/tool\"",
            "ls \"$1/.cargo\"",
            "\"$1/bin/tool\"",
            // Where things are can be seen, or no path would resolve.
            "test -f \"$1/notes/secret\" && cd \"$1/notes\"",
        ] {
            assert!(ran(sh, may), "{may}");
        }
        for never in [
            "cat \"$1/notes/secret\"",
            "ls \"$1\"",
            "ls \"$1/notes\"",
            "cat \"$1/.cargo/credentials.toml\"",
            "cat link",
            "cat \"$1/apps/other/file\"",
            "\"$1/agent\"",
            "echo x > \"$1/notes/new\"",
        ] {
            assert!(!ran(sh, never), "{never}");
        }

        // The program run is read where it really is, and nothing beside.
        let agent = at("agent");
        assert!(ran(&agent, "cat \"$1/apps/agent/agent\""));
        assert!(!ran(&agent, "cat \"$1/apps/other/file\""));
        assert!(!ran(&agent, "cat \"$1/notes/secret\""));
    }

    /// Git in a command reads no settings but the repository's: a helper
    /// there could log in with the keychain.
    #[test]
    fn git_reads_no_settings_of_the_person_or_the_system() {
        let temp = Temp::new("flow-test").unwrap();
        // A home folder of its own, with settings Git would read, and a
        // repository whose worktree is elsewhere in it, as a run's is.
        let home = temp.0.join("home");
        let (repo, tree) = (home.join("repo"), home.join("runs/tree"));
        for dir in [&repo, &home.join(".config/git")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(
            home.join(".gitconfig"),
            "[credential]\n\thelper = planted\n",
        )
        .unwrap();
        std::fs::write(home.join(".config/git/ignore"), "*.log\n").unwrap();
        std::fs::write(repo.join("file"), "planted\n").unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .envs(GIT_ENV)
                .output()
                .unwrap()
                .status;
            assert!(status.success(), "{args:?}");
        };
        git(&["init", "-q"]);
        git(&["config", "commit.gpgsign", "false"]);
        git(&["add", "file"]);
        let who = ["-c", "user.name=t", "-c", "user.email=t@t"];
        git(&[&who[..], &["commit", "-q", "-m", "x"][..]].concat());
        git(&["worktree", "add", "-q", "--detach", tree.to_str().unwrap()]);
        std::fs::write(tree.join("file"), "changed\n").unwrap();

        let hidden = [home.join("runs")];
        let sandbox = Sandbox::build(&tree, &tree, &hidden, None, &home, &[], &[]).unwrap();
        let ran = |script: &str| {
            let mut command = sandbox.command(Path::new("/bin/sh"));
            command.args(["-c", script]).env("HOME", &home);
            command.current_dir(&tree).output().unwrap()
        };
        let helpers = ran("git config --get-all credential.helper");
        assert_eq!(String::from_utf8_lossy(&helpers.stdout), "");
        assert!(!helpers.status.success());
        // It still works, and says nothing of what it cannot read. (The
        // xcrun of /usr/bin/git may say it cannot keep its cache.)
        let status = ran("git status -s && git diff --stat && git log -1 --format=%s");
        let err = String::from_utf8_lossy(&status.stderr);
        assert!(!err.contains("unable to access"), "{err}");
        assert!(status.status.success(), "{err}");
        let out = String::from_utf8_lossy(&status.stdout);
        assert!(
            out.starts_with(" M file\n") && out.ends_with("\nx\n"),
            "{out}"
        );
        // The repository's own files are as closed as the rest.
        assert!(!ran("cat \"$HOME/repo/file\"").status.success());

        let launch = sandbox.around(Launch {
            program: "/bin/sh".into(),
            args: Vec::new(),
            env: Vec::new(),
            dir: tree.clone(),
            input: Vec::new(),
            confines_itself: false,
        });
        for (name, value) in GIT_ENV {
            assert!(launch.env.contains(&(name.into(), value.into())), "{name}");
        }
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
        let mut hidden = beside(all.clone(), &[temp.0.join("a/trees/mine")]).unwrap();
        hidden.sort();
        assert_eq!(
            hidden,
            ["a/runs", "a/trees/theirs", "b"].map(|n| temp.0.join(n))
        );
        // And a folder it reads besides.
        let places = [temp.0.join("a/trees/mine"), temp.0.join("a/runs")];
        let mut hidden = beside(all, &places).unwrap();
        hidden.sort();
        assert_eq!(hidden, ["a/trees/theirs", "b"].map(|n| temp.0.join(n)));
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
        let repo = temp.0.join("mine/repo");
        let hidden_of = |reads: &[PathBuf]| hidden(flows, &profiles, &repo, reads).unwrap();
        let hidden = hidden_of(&[]);
        for path in ["/one", "/two", "/flows"].map(PathBuf::from) {
            assert!(hidden.contains(&path), "{}", path.display());
        }
        assert!(hidden.contains(&temp.0.join("theirs")));
        assert!(!hidden.contains(&temp.0.join("mine")));
        assert!(hidden.iter().any(|p| p.ends_with(".ssh")));
        assert!(hidden.contains(&crate::platform::app_support().unwrap()));
        // A folder the run reads is not hidden as another account's.
        let hidden = hidden_of(&[temp.0.join("theirs/api")]);
        assert!(!hidden.contains(&temp.0.join("theirs")));
        assert!(hidden.contains(&PathBuf::from("/two")));
    }
}
