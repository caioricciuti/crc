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
}

const KEYS: [&str; 9] = [
    "id",
    "provider",
    "executable",
    "config_dir",
    "model",
    "args",
    "env",
    "folders",
    "mcp",
];

/// Where the file is: beside `config.toml`.
pub fn path() -> Option<PathBuf> {
    crate::platform::settings::Settings::path()
        .and_then(|p| p.parent().map(|d| d.join("profiles.toml")))
}

/// The profiles in the file at `path`, none when there is no file, or
/// everything wrong with it.
pub fn load(path: &Path) -> Result<Vec<Profile>, Vec<String>> {
    use std::os::unix::fs::PermissionsExt;
    let one = |why: String| vec![format!("{}: {why}", path.display())];
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(one(e.to_string())),
    };
    // It says which program runs with which login.
    let mode = std::fs::metadata(path).map_err(|e| one(e.to_string()))?;
    if mode.permissions().mode() & 0o022 != 0 {
        return Err(one("other users can change it; run chmod go-w on it".into()));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    parse(&text, home.as_deref()).map_err(|errors| {
        errors
            .iter()
            .map(|e| format!("{}, {e}", path.display()))
            .collect()
    })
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

/// Whether a profile may set the variable `name`.
fn allowed_variable(name: &str) -> Result<(), String> {
    let upper = name.to_ascii_uppercase();
    let secret = upper.split('_').any(|word| {
        matches!(
            word,
            "KEY"
                | "APIKEY"
                | "TOKEN"
                | "SECRET"
                | "PASSWORD"
                | "PASSWD"
                | "CREDENTIAL"
                | "CREDENTIALS"
                | "AUTH"
        )
    });
    if secret {
        return Err(format!(
            "{name} looks like a secret; sign in with the program itself instead"
        ));
    }
    if upper == "CLAUDE_CONFIG_DIR" || upper == "CODEX_HOME" {
        return Err(format!("{name} is set by config_dir"));
    }
    // Who the program takes itself to be, and what gets loaded into it.
    if matches!(
        upper.as_str(),
        "HOME" | "PATH" | "NODE_OPTIONS" | "BUN_OPTIONS"
    ) || upper.starts_with("DYLD_")
    {
        return Err(format!("{name} cannot be set by a profile"));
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

    /// Changes when anything that decides how it runs does. A run keeps it,
    /// and does not go on as a profile that is no longer the one it began
    /// with. Which folders it may work on is asked each time instead.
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
        } = self;
        // Debug quotes and separates every part, so no two run together.
        let all = format!(
            "{id:?} {provider:?} {executable:?} {config_dir:?} {model:?} {args:?} {env:?} {mcp:?}"
        );
        crate::platform::fnv1a(all.as_bytes())
    }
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
HTTPS_PROXY = "http://proxy.example:3128"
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
        assert_eq!(work.env[0].0, "HTTPS_PROXY");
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
        for name in [
            "ANTHROPIC_API_KEY",
            "OPENAI_API_KEY",
            "GH_TOKEN",
            "my_secret",
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "HOME",
            "PATH",
            "DYLD_INSERT_LIBRARIES",
            "NODE_OPTIONS",
        ] {
            let text = claude(&format!("[profile.env]\n{name} = \"x\""));
            assert!(wrong(&text).contains(name), "{name}");
        }
        // A word that only holds one of those is not one.
        parsed(&claude("[profile.env]\nKEYBOARD = \"us\""));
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
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_pin_follows_what_decides_how_it_runs() {
        let before = parsed(&claude("folders = [\"~/a\"]")).remove(0);
        let mut other = before.clone();
        other.folders.push("/b".into());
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
}
