//! `~/.config/crc/profiles.toml`: the accounts a flow's agents may run as.
//!
//! ```toml
//! [[profile]]
//! id = "claude-personal"
//! provider = "claude"
//! folders = ["~/code/mine"]
//!
//! [[profile]]
//! id = "claude-work"
//! provider = "claude"
//! config_dir = "~/.claude-work"
//! folders = ["~/code/work"]
//! ```
//!
//! A profile names a login that is already there; it holds none. It runs
//! only on repositories under its `folders`, and without any it runs
//! nowhere, so one account never works on another's code. One thing wrong
//! with the file and none of it is used.

use crate::toml::{self, Error, Table};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Claude,
    Codex,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Claude, Kind::Codex];

    /// As the file has it, and the program's own name.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Claude => "claude",
            Kind::Codex => "codex",
        }
    }

    /// The variable that points the program at a configuration folder.
    pub fn config_variable(self) -> &'static str {
        match self {
            Kind::Claude => "CLAUDE_CONFIG_DIR",
            Kind::Codex => "CODEX_HOME",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Profile {
    pub id: String,
    pub provider: Kind,
    /// The program to run, or `None` for the installed one.
    pub executable: Option<PathBuf>,
    /// Where the account's settings and login are, or `None` for the
    /// program's usual place.
    pub config_dir: Option<PathBuf>,
    pub model: Option<String>,
    /// Extra arguments, each one [`allowed_args`] lets through.
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// The folders whose repositories it may work on.
    pub folders: Vec<PathBuf>,
    /// The servers of `mcp.json` it may use, by name.
    pub mcp: Vec<String>,
    /// Whether the person agreed to what Claude Code needs beyond the
    /// sandbox every other step has. See [`Profile::agrees`].
    pub wider_sandbox: bool,
}

/// What [`Profile::wider_sandbox`] is in the file.
const WIDER: &str = "wider_sandbox";

const KEYS: [&str; 10] = [
    "id",
    "provider",
    "executable",
    "config_dir",
    "model",
    "args",
    "env",
    "folders",
    "mcp",
    WIDER,
];

/// Where the file is: beside `config.toml`.
pub fn path() -> Option<PathBuf> {
    crate::platform::settings::Settings::path()
        .and_then(|p| p.parent().map(|d| d.join("profiles.toml")))
}

/// The profiles in the file at `path`, none when there is no file, or
/// everything wrong with it.
pub fn load(path: &Path) -> Result<Vec<Profile>, Vec<String>> {
    let Some(text) = read_file(path).map_err(|why| vec![why])? else {
        return Ok(Vec::new());
    };
    let home = std::env::var_os("HOME").map(PathBuf::from);
    parse(&text, home.as_deref()).map_err(|errors| {
        errors
            .iter()
            .map(|e| format!("{}, {e}", path.display()))
            .collect()
    })
}

/// The file's text, `None` when there is none, or why it cannot be used.
fn read_file(path: &Path) -> Result<Option<String>, String> {
    use std::os::unix::fs::PermissionsExt;
    let one = |why: String| format!("{}: {why}", path.display());
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(one(e.to_string())),
    };
    // It says which program runs with which login.
    let mode = std::fs::metadata(path).map_err(|e| one(e.to_string()))?;
    if mode.permissions().mode() & 0o022 != 0 {
        return Err(one("other users can change it; run chmod go-w on it".into()));
    }
    Ok(Some(text))
}

/// The profiles in `text`, with a leading `~/` in a path read as `home`.
pub fn parse(text: &str, home: Option<&Path>) -> Result<Vec<Profile>, Vec<Error>> {
    let root = toml::parse(text).map_err(|e| vec![e])?;
    let mut errors = root.unknown(&["profile"]);
    let mut profiles: Vec<Profile> = Vec::new();
    match root.tables("profile") {
        Ok(tables) => {
            for table in tables {
                let Some(profile) = read(table, home, &mut errors) else {
                    continue;
                };
                if profiles.iter().any(|p| p.id == profile.id) {
                    errors.push(Error::new(
                        table.line,
                        format!("there are two profiles called {}", profile.id),
                    ));
                }
                profiles.push(profile);
            }
        }
        Err(e) => errors.push(e),
    }
    if errors.is_empty() {
        Ok(profiles)
    } else {
        errors.sort_by_key(|e| e.line);
        Err(errors)
    }
}

/// One profile, with what is wrong with it added to `errors`. `None` when
/// it has no id or provider to speak of.
fn read(table: &Table, home: Option<&Path>, errors: &mut Vec<Error>) -> Option<Profile> {
    errors.extend(table.unknown(&KEYS));
    let mut keep = |error: Error| errors.push(error);
    let line = |key: &str| table.entry(key).map_or(table.line, |e| e.line);
    let text = |key: &str, keep: &mut dyn FnMut(Error)| {
        table.text(key).unwrap_or_else(|e| {
            keep(e);
            None
        })
    };
    let list = |key: &str, keep: &mut dyn FnMut(Error)| -> Vec<String> {
        match table.texts(key) {
            Ok(items) => items
                .unwrap_or_default()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            Err(e) => {
                keep(e);
                Vec::new()
            }
        }
    };
    let id = text("id", &mut keep).unwrap_or_default().to_owned();
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if id.is_empty() || !id.chars().all(plain) {
        keep(Error::new(
            line("id"),
            "a profile needs an id of small letters, digits and -",
        ));
    }
    let named = text("provider", &mut keep).unwrap_or_default();
    let provider = Kind::ALL.into_iter().find(|k| k.name() == named);
    if provider.is_none() {
        keep(Error::new(
            line("provider"),
            "provider is \"claude\" or \"codex\"",
        ));
    }
    let provider = provider?;

    let place = |key: &str, given: &str, keep: &mut dyn FnMut(Error)| {
        let path = absolute(given, home);
        if path.is_none() {
            keep(Error::new(
                line(key),
                format!("{key}: {given:?} is not a full path, nor one from ~/"),
            ));
        }
        path
    };
    let executable = text("executable", &mut keep).and_then(|p| place("executable", p, &mut keep));
    let config_dir = text("config_dir", &mut keep).and_then(|p| place("config_dir", p, &mut keep));
    let folders = list("folders", &mut keep)
        .iter()
        .filter_map(|p| place("folders", p, &mut keep))
        .collect();

    let args = list("args", &mut keep);
    if let Err(why) = allowed_args(provider, &args) {
        keep(Error::new(line("args"), why));
    }
    let mut env = Vec::new();
    match table.table("env") {
        Ok(Some(vars)) => {
            for entry in &vars.entries {
                if let Err(why) = allowed_variable(&entry.key) {
                    keep(Error::new(entry.line, why));
                }
                match vars.text(&entry.key) {
                    Ok(value) => env.push((entry.key.clone(), value.unwrap_or("").to_owned())),
                    Err(e) => keep(e),
                }
            }
        }
        Ok(None) => {}
        Err(e) => keep(e),
    }
    let model = text("model", &mut keep).map(str::to_owned);
    if model
        .as_deref()
        .is_some_and(|m| m.is_empty() || m.starts_with('-'))
    {
        keep(Error::new(line("model"), "model is a model's name"));
    }
    let mcp = list("mcp", &mut keep);
    let wider_sandbox = table.bool(WIDER).unwrap_or_else(|e| {
        keep(e);
        None
    });
    let wider_sandbox = wider_sandbox.unwrap_or(false);
    if wider_sandbox && provider != Kind::Claude {
        keep(Error::new(
            line(WIDER),
            "only a profile of claude has a wider_sandbox to agree to",
        ));
    }
    Some(Profile {
        id,
        provider,
        executable,
        config_dir,
        model,
        args,
        env,
        folders,
        mcp,
        wider_sandbox,
    })
}

/// A full path, with `~` or a leading `~/` as `home`. One with `..` in it is
/// not taken: which folder it names depends on links along the way.
fn absolute(given: &str, home: Option<&Path>) -> Option<PathBuf> {
    let path = match given.strip_prefix('~') {
        Some("") => home?.to_path_buf(),
        Some(rest) => home?.join(rest.strip_prefix('/')?),
        None => PathBuf::from(given),
    };
    let plain = path
        .components()
        .all(|c| !matches!(c, std::path::Component::ParentDir));
    (path.is_absolute() && plain).then_some(path)
}

/// Whether `args` are ones a profile may add. These few and no others: what
/// a step may do is crc's to say, and a list of the flags that are not
/// allowed would miss the next one a program grows.
fn allowed_args(provider: Kind, args: &[String]) -> Result<(), String> {
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        let value = rest.next().map(String::as_str);
        let fine = match (provider, arg.as_str(), value) {
            (_, _, None) => false,
            (Kind::Claude, "--effort" | "--append-system-prompt" | "--betas", Some(value)) => {
                !value.starts_with('-')
            }
            (Kind::Codex, "-c" | "--config", Some(setting)) => {
                setting.split_once('=').is_some_and(|(key, _)| {
                    matches!(
                        key,
                        "model_reasoning_effort" | "model_reasoning_summary" | "model_verbosity"
                    )
                })
            }
            _ => false,
        };
        if !fine {
            return Err(match provider {
                Kind::Claude => format!(
                    "args: {arg} is not one a profile can add; those are --effort, \
                     --append-system-prompt and --betas, each with its value after it"
                ),
                Kind::Codex => format!(
                    "args: {arg} is not one a profile can add; those are -c with \
                     model_reasoning_effort, model_reasoning_summary or model_verbosity"
                ),
            });
        }
    }
    Ok(())
}

/// Whether a profile may set the variable `name`. It reaches the program and
/// every command it runs, so whole families are refused rather than single
/// names, which would miss the next one a program grows: anything holding a
/// secret, saying which account or server is used, or loading code into
/// what runs. A project's own plain settings, such as `LANG` or `RUST_LOG`,
/// are left.
fn allowed_variable(name: &str) -> Result<(), String> {
    let plain = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !plain {
        return Err(format!(
            "{name:?} is not a variable's name; those are letters, digits and _"
        ));
    }
    let upper = name.to_ascii_uppercase();
    let words: Vec<&str> = upper.split('_').collect();
    let word = |list: &[&str]| words.iter().any(|w| list.contains(w));
    let starts = |list: &[&str]| list.iter().any(|p| upper.starts_with(p));
    let holds = |list: &[&str]| list.iter().any(|p| upper.contains(p));
    if word(&[
        "KEY",
        "APIKEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "CREDENTIALS",
        "AUTH",
    ]) {
        return Err(format!(
            "{name} looks like a secret; sign in with the program itself instead"
        ));
    }
    if upper == "CLAUDE_CONFIG_DIR" || upper == "CODEX_HOME" {
        return Err(format!("{name} is set by config_dir"));
    }
    // The programs' own settings, the clouds and forges they can sign in
    // to, and where their requests go and which certificates they trust.
    if starts(&[
        "CLAUDE",
        "CODEX",
        "ANTHROPIC",
        "OPENAI",
        "AWS_",
        "AZURE_",
        "GOOGLE_",
        "CLOUDSDK_",
        "CLOUD_ML_",
        "VERTEX_",
        "GH_",
        "GITHUB_",
        "SSH_",
        "GPG",
        "GNUPG",
    ]) || holds(&["PROXY", "CERT"])
        || word(&["URL", "ENDPOINT", "HOST", "CA", "BUNDLE", "SSL", "TLS"])
        || matches!(upper.as_str(), "USER" | "LOGNAME")
    {
        return Err(format!(
            "{name} decides which account is used or where requests go, \
             so a profile cannot set it"
        ));
    }
    // What runs, and what gets loaded into it: shells' startup files,
    // interpreters' and linkers' search paths and options, Git's settings.
    if starts(&[
        "LD_", "DYLD_", "BASH_", "NODE_", "NPM_", "BUN_", "DENO_", "GIT_", "PYTHON", "PERL",
        "RUBY", "GEM_", "JAVA", "_JAVA", "JDK_", "XDG_", "CARGO_", "RUSTC",
    ]) || ["PATH", "HOME", "FLAGS"].iter().any(|s| upper.ends_with(s))
        || holds(&["PRELOAD"])
        || word(&["OPTIONS", "OPTS", "CONFIG"])
        || matches!(
            upper.as_str(),
            "ENV"
                | "ZDOTDIR"
                | "PROMPT_COMMAND"
                | "PS1"
                | "PS2"
                | "PS4"
                | "SHELL"
                | "SHELLOPTS"
                | "BASHOPTS"
                | "IFS"
                | "TMPDIR"
                | "EDITOR"
                | "VISUAL"
                | "PAGER"
                | "MANPAGER"
                | "BROWSER"
                | "LESSOPEN"
                | "LESSCLOSE"
                | "SUDO_ASKPASS"
                | "CC"
                | "CXX"
                | "LD"
                | "AR"
                | "GOTOOLCHAIN"
        )
    {
        return Err(format!(
            "{name} changes what runs or what is loaded into it, \
             so a profile cannot set it"
        ));
    }
    Ok(())
}

impl Profile {
    /// Whether it may work on the repository at `repo`: the main checkout,
    /// as a worktree of it is kept elsewhere. Links are followed on both
    /// sides, and a folder that is not there allows nothing.
    pub fn allows(&self, repo: &Path) -> bool {
        let Ok(repo) = std::fs::canonicalize(repo) else {
            return false;
        };
        self.folders
            .iter()
            .filter_map(|folder| std::fs::canonicalize(folder).ok())
            .any(|folder| repo.starts_with(folder))
    }

    /// Whether a step may run as it. Claude Code does not work without HTTPS
    /// to anywhere and the login keychain, and what it starts has both, so
    /// what a step reads it could also send. The person has to have said in
    /// the file that this is fine. The error says how.
    pub fn agrees(&self) -> Result<(), String> {
        if self.provider != Kind::Claude || self.wider_sandbox {
            return Ok(());
        }
        Err(format!(
            "the profile {} has not agreed to Claude's wider sandbox: Claude Code and what it \
             runs can reach any site over HTTPS and use the login keychain. If that is fine, \
             add {WIDER} = true to it in profiles.toml",
            self.id
        ))
    }

    /// Changes when anything that decides how it runs does. A run keeps it,
    /// and does not go on as a profile that is no longer the one it began
    /// with. Which folders it may work on, and what it agreed to, is asked
    /// each time instead.
    pub fn pin(&self) -> u64 {
        let Profile {
            id,
            provider,
            executable,
            config_dir,
            model,
            args,
            env,
            folders: _,
            mcp,
            wider_sandbox: _,
        } = self;
        // Debug quotes and separates every part, so no two run together.
        let all = format!(
            "{id:?} {provider:?} {executable:?} {config_dir:?} {model:?} {args:?} {env:?} {mcp:?}"
        );
        crate::platform::fnv1a(all.as_bytes())
    }
}

/// Lets an agent of `provider` work in `folder`, as the user's usual login,
/// in the file at [`path`]; answers the id of the profile that now does. One
/// of Claude's agrees to its wider sandbox with it, so the person is told of
/// that where they say yes.
///
/// Which profile: one of `provider`'s that already allows `folder`, the
/// usual login before others, which keeps its folders; else the first in the file with no `config_dir`, the
/// usual login, which gets the folder added; else a new profile with no
/// `config_dir`. One with a `config_dir` of its own is another account and
/// never gets a folder this way. A file with anything wrong in it is left
/// as it is.
pub fn allow(provider: Kind, folder: &Path) -> Result<String, String> {
    let path = path().ok_or("there is no home folder")?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    allow_in(&path, home.as_deref(), provider, folder)
}

fn allow_in(
    path: &Path,
    home: Option<&Path>,
    provider: Kind,
    folder: &Path,
) -> Result<String, String> {
    let text = read_file(path)?.unwrap_or_default();
    let profiles = parse(&text, home).map_err(|errors| refused(Some(path), &errors))?;
    let (folder, _) = written(folder)?;
    let mine: Vec<&Profile> = profiles.iter().filter(|p| p.provider == provider).collect();
    let usual = |p: &&&Profile| p.config_dir.is_none();
    let allowing = || mine.iter().filter(|p| p.allows(&folder));
    let profile = (allowing().find(usual))
        .or_else(|| allowing().next())
        .or_else(|| mine.iter().find(usual));
    let (after, id) = match profile {
        Some(profile) => {
            let text = with_folder(&text, home, &profile.id, &folder)?;
            let text = match profile.agrees() {
                Ok(()) => text,
                Err(_) => with_wider_sandbox(&text, home, &profile.id)?,
            };
            (text, profile.id.clone())
        }
        None => with_profile(&text, home, provider, &folder)?,
    };
    if after != text {
        save_in(path, &after, home)?;
    }
    Ok(id)
}

/// `text` with the profile called `id` agreeing to Claude's wider sandbox.
/// Only its line for that changes, or is added under its `[[profile]]`.
fn with_wider_sandbox(text: &str, home: Option<&Path>, id: &str) -> Result<String, String> {
    let before = parse(text, home).map_err(|errors| refused(None, &errors))?;
    let root = toml::parse(text).map_err(|e| refused(None, &[e]))?;
    let tables = root.tables("profile").map_err(|e| refused(None, &[e]))?;
    let table = tables
        .iter()
        .find(|t| t.text("id") == Ok(Some(id)))
        .ok_or_else(|| format!("there is no profile called {id}"))?;
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    let line = format!("{WIDER} = true\n");
    match table.entry(WIDER) {
        Some(entry) => lines[entry.line - 1] = line,
        None => {
            let header = table.line - 1;
            if !lines[header].ends_with('\n') {
                lines[header].push('\n');
            }
            lines.insert(header + 1, line);
        }
    }
    let out = lines.concat();
    let after = parse(&out, home).map_err(|errors| refused(None, &errors))?;
    let mut wanted = before;
    for profile in wanted.iter_mut().filter(|p| p.id == id) {
        profile.wider_sandbox = true;
    }
    if after != wanted {
        return Err("agreeing to the sandbox would not have done what it should".into());
    }
    Ok(out)
}

/// `text` with a profile for `provider`'s usual login added at its end,
/// allowed in `folder` alone, and the new profile's id: the provider's name
/// and the first number not taken. Everything already there stays as it
/// was, comments included.
pub fn with_profile(
    text: &str,
    home: Option<&Path>,
    provider: Kind,
    folder: &Path,
) -> Result<(String, String), String> {
    let before = parse(text, home).map_err(|errors| refused(None, &errors))?;
    let (folder, quoted) = written(folder)?;
    let id = (1..)
        .map(|n| format!("{}-{n}", provider.name()))
        .find(|id| before.iter().all(|p| p.id != *id))
        .unwrap_or_default();
    let mut out = text.to_owned();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.trim().is_empty() {
        out.push('\n');
    }
    out.push_str(&format!(
        "[[profile]]\nid = {}\nprovider = {}\nfolders = [{quoted}]\n",
        toml::quote(&id),
        toml::quote(provider.name())
    ));
    let wider_sandbox = provider == Kind::Claude;
    if wider_sandbox {
        out.push_str(&format!("{WIDER} = true\n"));
    }
    let after = parse(&out, home).map_err(|errors| refused(None, &errors))?;
    let added = Profile {
        id: id.clone(),
        provider,
        executable: None,
        config_dir: None,
        model: None,
        args: Vec::new(),
        env: Vec::new(),
        folders: vec![folder.clone()],
        mcp: Vec::new(),
        wider_sandbox,
    };
    let fine = after.len() == before.len() + 1
        && after[..before.len()] == before[..]
        && after[before.len()] == added
        && added.allows(&folder);
    if !fine {
        return Err("adding the profile would not have done what it should".into());
    }
    Ok((out, id))
}

/// `text` with `folder` added to the folders of the profile called `id`,
/// or as it was when the profile already allows it. Only that profile's
/// `folders` lines change, or one is added under its `[[profile]]`; a
/// comment on those lines is not kept, every other one is.
pub fn with_folder(
    text: &str,
    home: Option<&Path>,
    id: &str,
    folder: &Path,
) -> Result<String, String> {
    let before = parse(text, home).map_err(|errors| refused(None, &errors))?;
    let (folder, quoted) = written(folder)?;
    let at = before
        .iter()
        .position(|p| p.id == id)
        .ok_or_else(|| format!("there is no profile called {id}"))?;
    if before[at].allows(&folder) {
        return Ok(text.to_owned());
    }
    // It parsed, so it has its tables and this one.
    let root = toml::parse(text).map_err(|e| refused(None, &[e]))?;
    let tables = root.tables("profile").map_err(|e| refused(None, &[e]))?;
    let table = tables
        .iter()
        .find(|t| t.text("id") == Ok(Some(id)))
        .ok_or_else(|| format!("there is no profile called {id}"))?;
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
    match table.entry("folders") {
        Some(entry) => {
            // The fewest lines from the key's that read alone as the list.
            let start = entry.line - 1;
            let (end, mut items) = (start..lines.len())
                .find_map(|end| {
                    let alone = toml::parse(&lines[start..=end].concat()).ok()?;
                    let items: Vec<String> = alone
                        .texts("folders")
                        .ok()??
                        .into_iter()
                        .map(toml::quote)
                        .collect();
                    (alone.entries.len() == 1).then_some((end, items))
                })
                .ok_or("the folders of that profile could not be found in the file")?;
            items.push(quoted);
            let indent: String = lines[start]
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let line = format!("{indent}folders = [{}]\n", items.join(", "));
            lines.splice(start..=end, [line]);
        }
        None => {
            let header = table.line - 1;
            if !lines[header].ends_with('\n') {
                lines[header].push('\n');
            }
            lines.insert(header + 1, format!("folders = [{quoted}]\n"));
        }
    }
    let out = lines.concat();
    let after = parse(&out, home).map_err(|errors| refused(None, &errors))?;
    let mut wanted = before.clone();
    wanted[at].folders.push(folder.clone());
    if after != wanted || !after[at].allows(&folder) {
        return Err("adding the folder would not have done what it should".into());
    }
    Ok(out)
}

/// Writes `text` to the file at `path`, readable by the user alone, and
/// makes its folder, private too, when it is not there. Text that is not a
/// good profiles file is not written. A link is written through, so a file
/// kept with others stays where it is.
pub fn save(path: &Path, text: &str) -> Result<(), String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    save_in(path, text, home.as_deref())
}

fn save_in(path: &Path, text: &str, home: Option<&Path>) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    parse(text, home).map_err(|errors| refused(None, &errors))?;
    let failed = |e: std::io::Error| format!("{}: {e}", path.display());
    let dir = path.parent().ok_or("the profiles file has no folder")?;
    if !dir.is_dir() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(failed)?;
    }
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path).map_err(failed)?,
        _ => path.to_owned(),
    };
    crate::platform::write_atomically_with(&target, 0o600, |file| file.write_all(text.as_bytes()))
        .map_err(failed)?;
    std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).map_err(failed)
}

/// Why a file is not changed: what is wrong with it.
fn refused(path: Option<&Path>, errors: &[Error]) -> String {
    let all: Vec<String> = errors.iter().map(ToString::to_string).collect();
    match path {
        Some(path) => format!(
            "{} has to be fixed first: {}",
            path.display(),
            all.join("; ")
        ),
        None => format!(
            "the profiles file has to be fixed first: {}",
            all.join("; ")
        ),
    }
}

/// `folder` with links resolved, and as it goes in the file.
fn written(folder: &Path) -> Result<(PathBuf, String), String> {
    let found = std::fs::canonicalize(folder)
        .ok()
        .filter(|f| f.is_dir())
        .ok_or_else(|| format!("{} is not a folder", folder.display()))?;
    let text = found
        .to_str()
        .ok_or_else(|| format!("{} is not a name the file can hold", found.display()))?;
    let quoted = toml::quote(text);
    Ok((found, quoted))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/Users/sample";

    fn parsed(text: &str) -> Vec<Profile> {
        parse(text, Some(Path::new(HOME))).unwrap()
    }

    fn wrong(text: &str) -> String {
        let errors = parse(text, Some(Path::new(HOME))).unwrap_err();
        let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
        lines.join("\n")
    }

    /// A Claude profile with `more` in it.
    fn claude(more: &str) -> String {
        format!("[[profile]]\nid = \"a\"\nprovider = \"claude\"\n{more}\n")
    }

    #[test]
    fn two_accounts_of_one_provider_stay_apart() {
        let all = parsed(
            r#"
[[profile]]
id = "claude-personal"
provider = "claude"
folders = ["~/code/mine"]

[[profile]]
id = "claude-work"
provider = "claude"
config_dir = "~/.claude-work"
executable = "/opt/tools/claude"
model = "opus"
args = ["--effort", "high"]
folders = ["~/code/work", "/srv/work"]
mcp = ["notes"]
[profile.env]
LANG = "en_GB.UTF-8"
"#,
        );
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].config_dir, None);
        assert!(all[0].env.is_empty() && all[0].mcp.is_empty());
        let work = &all[1];
        assert_eq!(
            work.config_dir.as_deref(),
            Some(Path::new("/Users/sample/.claude-work"))
        );
        assert_eq!(work.folders[1], Path::new("/srv/work"));
        assert_eq!(work.env[0].0, "LANG");
        assert_ne!(all[0].pin(), work.pin());
        assert!(parsed("").is_empty());
    }

    #[test]
    fn everything_wrong_is_said_with_its_line() {
        let said = wrong(
            "[[profile]]\nid = \"A b\"\nprovider = \"gemini\"\n\n\
             [[profile]]\nid = \"x\"\nprovider = \"codex\"\nfolder = \"~/a\"\nfolders = [\"code\"]\n\n\
             [[profile]]\nid = \"x\"\nprovider = \"codex\"\n",
        );
        for part in [
            "line 2: a profile needs an id",
            "line 3: provider is",
            "line 8: nothing here is called folder",
            "line 9: folders: \"code\" is not a full path",
            "line 11: there are two profiles called x",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        assert!(wrong(&claude("folders = [\"~/a/../b\"]")).contains("not a full path"));
        assert!(wrong(&claude("folders = [\"~other/a\"]")).contains("not a full path"));
    }

    #[test]
    fn only_listed_arguments_are_taken() {
        for args in [
            r#""--dangerously-skip-permissions""#,
            r#""--effort""#,
            r#""--effort", "--dangerously-skip-permissions""#,
            r#""--effort=high""#,
            r#""--permission-mode", "bypassPermissions""#,
            r#""--settings", "x.json""#,
            r#""--effort", "high", "--add-dir", "/""#,
        ] {
            let said = wrong(&claude(&format!("args = [{args}]")));
            assert!(said.contains("is not one a profile can add"), "{args}");
        }
        let codex = |args: &str| {
            format!("[[profile]]\nid = \"a\"\nprovider = \"codex\"\nargs = [{args}]\n")
        };
        for args in [
            r#""--dangerously-bypass-approvals-and-sandbox""#,
            r#""-c", "sandbox_mode=danger-full-access""#,
            r#""-c", "model_reasoning_effort""#,
            r#""--sandbox", "danger-full-access""#,
            r#""--trust", "x""#,
            r#""--effort", "high""#,
        ] {
            assert!(wrong(&codex(args)).contains("is not one"), "{args}");
        }
        parsed(&codex(r#""-c", "model_reasoning_effort=high""#));
    }

    #[test]
    fn no_secret_and_nothing_that_changes_who_runs() {
        let said = |name: &str| wrong(&claude(&format!("[profile.env]\n{name} = \"x\"")));
        for (name, why) in [
            ("ANTHROPIC_API_KEY", "looks like a secret"),
            ("OPENAI_API_KEY", "looks like a secret"),
            ("GH_TOKEN", "looks like a secret"),
            ("my_secret", "looks like a secret"),
            ("CLAUDE_CONFIG_DIR", "is set by config_dir"),
            ("CODEX_HOME", "is set by config_dir"),
            ("ANTHROPIC_BASE_URL", "which account"),
            ("OPENAI_BASE_URL", "which account"),
            ("CLAUDE_CODE_USE_BEDROCK", "which account"),
            ("CODEX_SANDBOX", "which account"),
            ("AWS_PROFILE", "which account"),
            ("HTTPS_PROXY", "which account"),
            ("http_proxy", "which account"),
            ("ALL_PROXY", "which account"),
            ("NO_PROXY", "which account"),
            ("SSL_CERT_FILE", "which account"),
            ("NODE_EXTRA_CA_CERTS", "which account"),
            ("REQUESTS_CA_BUNDLE", "which account"),
            ("DOCKER_HOST", "which account"),
            ("SSH_ASKPASS", "which account"),
            ("HOME", "what runs"),
            ("PATH", "what runs"),
            ("DYLD_INSERT_LIBRARIES", "what runs"),
            ("LD_PRELOAD", "what runs"),
            ("NODE_OPTIONS", "what runs"),
            ("BUN_OPTIONS", "what runs"),
            ("BASH_ENV", "what runs"),
            ("ENV", "what runs"),
            ("ZDOTDIR", "what runs"),
            ("PROMPT_COMMAND", "what runs"),
            ("GIT_SSH_COMMAND", "what runs"),
            ("GIT_CONFIG_COUNT", "what runs"),
            ("PYTHONSTARTUP", "what runs"),
            ("PYTHONPATH", "what runs"),
            ("PERL5OPT", "what runs"),
            ("RUBYOPT", "what runs"),
            ("JAVA_TOOL_OPTIONS", "what runs"),
            ("_JAVA_OPTIONS", "what runs"),
            ("RUSTC_WRAPPER", "what runs"),
            ("RUSTFLAGS", "what runs"),
            ("npm_config_registry", "what runs"),
            ("XDG_CONFIG_HOME", "what runs"),
            ("EDITOR", "what runs"),
            ("TMPDIR", "what runs"),
        ] {
            let said = said(name);
            assert!(said.contains(name) && said.contains(why), "{name}: {said}");
        }
        assert!(said("\"A=B\"").contains("is not a variable's name"));
        // A word that only holds one of those is not one, and a project's
        // own plain settings stay.
        for name in [
            "KEYBOARD",
            "LANG",
            "LC_ALL",
            "TZ",
            "NO_COLOR",
            "RUST_LOG",
            "RUST_BACKTRACE",
            "SAMPLE_LEVEL",
        ] {
            parsed(&claude(&format!("[profile.env]\n{name} = \"x\"")));
        }
    }

    /// One refused variable and no profile in the file is used, the others
    /// in it included: a run fails and says why rather than going on as
    /// another account.
    #[test]
    fn a_file_with_a_refused_variable_is_not_used_at_all() {
        use std::os::unix::fs::PermissionsExt;
        let path =
            std::env::temp_dir().join(format!("crc-profiles-env-{}.toml", std::process::id()));
        let text = format!(
            "{}\n[[profile]]\nid = \"b\"\nprovider = \"codex\"\n[profile.env]\nOPENAI_BASE_URL = \"x\"\n",
            claude("")
        );
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        let errors = load(&path).unwrap_err();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains("line 10: OPENAI_BASE_URL decides which account"),
            "{errors:?}"
        );
    }

    #[test]
    fn it_works_only_under_its_folders() {
        let dir = std::env::temp_dir().join(format!("crc-profile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["work/repo", "workshop", "mine"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        std::os::unix::fs::symlink(dir.join("mine"), dir.join("work/link")).unwrap();
        let mut profile = parsed(&claude("")).remove(0);
        assert!(!profile.allows(&dir.join("work/repo")), "no folders");
        profile.folders = vec![dir.join("work")];
        assert!(profile.allows(&dir.join("work")));
        assert!(profile.allows(&dir.join("work/repo")));
        assert!(!profile.allows(&dir.join("workshop")), "a name's start");
        assert!(!profile.allows(&dir.join("mine")));
        assert!(!profile.allows(&dir.join("work/link")), "a link out");
        assert!(!profile.allows(&dir.join("work/../mine")));
        assert!(!profile.allows(&dir.join("work/gone")));
        // A folder inside one is allowed, never the one around it.
        profile.folders = vec![dir.join("work/repo")];
        assert!(profile.allows(&dir.join("work/repo")));
        assert!(!profile.allows(&dir.join("work")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_pin_follows_what_decides_how_it_runs() {
        let before = parsed(&claude("folders = [\"~/a\"]")).remove(0);
        let mut other = before.clone();
        other.folders.push("/b".into());
        other.wider_sandbox = true;
        assert_eq!(before.pin(), other.pin());
        other.config_dir = Some("/c".into());
        assert_ne!(before.pin(), other.pin());
    }

    #[test]
    fn a_file_others_can_change_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("crc-profiles-{}.toml", std::process::id()));
        assert_eq!(load(&path), Ok(Vec::new()));
        std::fs::write(&path, claude("")).unwrap();
        let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o600);
        assert_eq!(load(&path).unwrap().len(), 1);
        mode(0o664);
        assert!(load(&path).unwrap_err()[0].contains("other users can change it"));
        std::fs::remove_file(&path).unwrap();
    }

    /// A folder of its own for a test, with `home` and two folders in it.
    struct Place(PathBuf);

    impl Place {
        fn new(name: &str) -> Place {
            let dir = std::env::temp_dir().join(format!("crc-write-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for sub in ["home/garden", "one", "two"] {
                std::fs::create_dir_all(dir.join(sub)).unwrap();
            }
            Place(std::fs::canonicalize(dir).unwrap())
        }

        fn home(&self) -> PathBuf {
            self.0.join("home")
        }

        fn at(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The shape of a file written by hand: a comment first, two accounts.
    const BY_HAND: &str = "# Agents for flows.\n\
        [[profile]]\n\
        id = \"claude-personal\"\n\
        provider = \"claude\"\n\
        folders = [\"~/garden\"]\n\
        \n\
        [[profile]]\n\
        id = \"codex-personal\"\n\
        provider = \"codex\"\n\
        folders = [\"~/garden\"]\n";

    #[test]
    fn a_new_profile_is_added_at_the_end_and_the_rest_kept() {
        let place = Place::new("profile");
        let home = place.home();
        let home = Some(home.as_path());
        let (text, id) = with_profile(BY_HAND, home, Kind::Claude, &place.at("one")).unwrap();
        assert_eq!(id, "claude-1");
        assert!(text.starts_with(BY_HAND), "{text}");
        let all = parse(&text, home).unwrap();
        assert_eq!(all.len(), 3);
        assert!(all[2].allows(&place.at("one")) && !all[2].allows(&place.at("two")));
        assert_eq!(all[2].config_dir, None);
        // The next number when it is taken, and a file with no end of line.
        let (text, id) = with_profile(&text, home, Kind::Claude, &place.at("two")).unwrap();
        assert_eq!(id, "claude-2");
        let (_, id) = with_profile(text.trim_end(), home, Kind::Codex, &place.at("two")).unwrap();
        assert_eq!(id, "codex-1");
        let (text, id) = with_profile("", home, Kind::Codex, &place.at("two")).unwrap();
        assert_eq!(id, "codex-1");
        assert!(text.starts_with("[[profile]]\n"), "{text}");
        assert!(with_profile(BY_HAND, home, Kind::Claude, &place.at("gone")).is_err());
    }

    #[test]
    fn a_folder_is_added_to_the_profile_it_is_asked_of_alone() {
        let place = Place::new("folder");
        let home = place.home();
        let home = Some(home.as_path());
        let one = place.at("one");
        let text = with_folder(BY_HAND, home, "claude-personal", &one).unwrap();
        let line = format!(
            "folders = [\"~/garden\", {}]\n",
            toml::quote(one.to_str().unwrap())
        );
        assert_eq!(
            text,
            BY_HAND.replacen("folders = [\"~/garden\"]\n", &line, 1)
        );
        let all = parse(&text, home).unwrap();
        assert!(all[0].allows(&one) && all[0].allows(&place.home().join("garden")));
        assert!(!all[1].allows(&one), "the other profile");
        // Twice is once, and a folder inside one it has is already allowed.
        assert_eq!(
            with_folder(&text, home, "claude-personal", &one).unwrap(),
            text
        );
        let inside = one.join("repo");
        std::fs::create_dir(&inside).unwrap();
        assert_eq!(
            with_folder(&text, home, "claude-personal", &inside).unwrap(),
            text
        );
        assert!(with_folder(&text, home, "nobody", &one).is_err());
        assert!(with_folder(&text, home, "codex-personal", &place.at("gone")).is_err());
    }

    #[test]
    fn a_folders_line_is_made_or_rewritten_whatever_its_shape() {
        let place = Place::new("lines");
        let one = place.at("one");
        let two = place.at("two");
        let quoted = toml::quote(two.to_str().unwrap());
        // No folders line, and a table of its own after it.
        let text = "[[profile]]\nid = \"a\"\nprovider = \"claude\"\n[profile.env]\nLANG = \"C\"\n";
        let out = with_folder(text, None, "a", &two).unwrap();
        assert_eq!(
            out,
            format!(
                "[[profile]]\nfolders = [{quoted}]\nid = \"a\"\nprovider = \"claude\"\n[profile.env]\nLANG = \"C\"\n"
            )
        );
        // Over several lines, with a comment kept above it.
        let text = format!(
            "# mine\n[[profile]]\nid = \"a\"\nprovider = \"claude\"\n  folders = [\n    {},\n  ]\nmodel = \"opus\"\n",
            toml::quote(one.to_str().unwrap())
        );
        let out = with_folder(&text, None, "a", &two).unwrap();
        let profile = parse(&out, None).unwrap().remove(0);
        assert_eq!(profile.folders, vec![one.clone(), two.clone()]);
        assert_eq!(profile.model.as_deref(), Some("opus"));
        assert!(
            out.starts_with("# mine\n") && out.contains("\n  folders = [\""),
            "{out}"
        );
    }

    #[test]
    fn a_file_with_a_mistake_is_refused_and_left_as_it_was() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new("refused");
        let path = place.at("profiles.toml");
        let wrong = "[[profile]]\nid = \"a\"\nprovider = \"gemini\"\nfolders = [\"/\"]\n";
        let one = place.at("one");
        assert!(
            with_profile(wrong, None, Kind::Claude, &one)
                .unwrap_err()
                .contains("line 3")
        );
        assert!(with_folder(wrong, None, "a", &one).is_err());
        assert!(with_profile("[[profile", None, Kind::Claude, &one).is_err());
        std::fs::write(&path, wrong).unwrap();
        let mode = |m| std::fs::set_permissions(&path, std::fs::Permissions::from_mode(m)).unwrap();
        mode(0o600);
        let said = allow_in(&path, None, Kind::Claude, &one).unwrap_err();
        assert!(said.contains("has to be fixed first"), "{said}");
        assert!(save_in(&path, wrong, None).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), wrong);
        // Nor is one others can change.
        std::fs::write(&path, "").unwrap();
        mode(0o666);
        assert!(
            allow_in(&path, None, Kind::Claude, &one)
                .unwrap_err()
                .contains("chmod go-w")
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn saving_makes_a_private_folder_and_file() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new("save");
        let path = place.at("config/crc/profiles.toml");
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        save_in(&path, BY_HAND, Some(&place.home())).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), BY_HAND);
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(path.parent().unwrap()), 0o700);
        // One that was open to others is not after.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_in(&path, "", None).unwrap();
        assert_eq!(mode(&path), 0o600);
        // A link is written through and stays a link.
        let kept = place.at("two/profiles.toml");
        std::fs::write(&kept, "").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&kept, &path).unwrap();
        save_in(&path, BY_HAND, Some(&place.home())).unwrap();
        assert!(
            std::fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), BY_HAND);
        assert_eq!(mode(&kept), 0o600);
    }

    #[test]
    fn claude_runs_only_where_its_wider_sandbox_is_agreed_to() {
        let home = Some(Path::new(HOME));
        let all = parsed(BY_HAND);
        let why = all[0].agrees().unwrap_err();
        assert!(
            why.contains("claude-personal") && why.contains("wider_sandbox = true"),
            "{why}"
        );
        // Codex has no such thing to agree to.
        assert!(all[1].agrees().is_ok());
        assert!(
            wrong(&BY_HAND.replace("\"codex\"\n", "\"codex\"\nwider_sandbox = true\n"))
                .contains("only a profile of claude")
        );
        assert!(wrong(&claude("wider_sandbox = \"yes\"")).contains("wider_sandbox"));

        let text = with_wider_sandbox(BY_HAND, home, "claude-personal").unwrap();
        assert_eq!(
            text,
            BY_HAND.replacen("[[profile]]\n", "[[profile]]\nwider_sandbox = true\n", 1)
        );
        assert!(parsed(&text)[0].agrees().is_ok());
        // A no in the file becomes the yes, in its place.
        let no = text.replace("= true", "= false");
        assert!(parsed(&no)[0].agrees().is_err());
        assert_eq!(
            with_wider_sandbox(&no, home, "claude-personal").unwrap(),
            text
        );
        assert!(with_wider_sandbox(BY_HAND, home, "codex-personal").is_err());
        assert!(with_wider_sandbox(BY_HAND, home, "nobody").is_err());
    }

    #[test]
    fn allowing_picks_the_usual_login_or_makes_one() {
        use std::os::unix::fs::PermissionsExt;
        let place = Place::new("allow");
        let home = place.home();
        let home = Some(home.as_path());
        let path = place.at("profiles.toml");
        let (one, two) = (place.at("one"), place.at("two"));
        // No file: one is made.
        assert_eq!(allow_in(&path, home, Kind::Codex, &one).unwrap(), "codex-1");
        assert_eq!(allow_in(&path, home, Kind::Codex, &one).unwrap(), "codex-1");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(parse(&text, home).unwrap().len(), 1);

        // Another account and the usual one: the usual one gets it.
        let work = format!(
            "[[profile]]\nid = \"claude-second\"\nprovider = \"claude\"\nconfig_dir = {}\nfolders = [{}]\n\n{BY_HAND}",
            toml::quote(place.home().to_str().unwrap()),
            toml::quote(two.to_str().unwrap())
        );
        std::fs::write(&path, &work).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            allow_in(&path, home, Kind::Claude, &one).unwrap(),
            "claude-personal"
        );
        // Saying yes agrees to the sandbox too, for that profile alone.
        let before = std::fs::read_to_string(&path).unwrap();
        let all = parse(&before, home).unwrap();
        assert!(all[1].allows(&one) && !all[0].allows(&one) && !all[2].allows(&one));
        assert_eq!(
            all.iter().map(|p| p.wider_sandbox).collect::<Vec<_>>(),
            [false, true, false]
        );
        // The one that already has a folder keeps it, and agrees. Asked once
        // more, nothing is written.
        for _ in 0..2 {
            assert_eq!(
                allow_in(&path, home, Kind::Claude, &two).unwrap(),
                "claude-second"
            );
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                before.replacen("[[profile]]\n", "[[profile]]\nwider_sandbox = true\n", 1)
            );
        }

        // Only another account: a new profile, not that one.
        let only = work.split("\n\n#").next().unwrap().to_owned() + "\n";
        std::fs::write(&path, &only).unwrap();
        assert_eq!(
            allow_in(&path, home, Kind::Claude, &one).unwrap(),
            "claude-1"
        );
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(&only));
    }
}
