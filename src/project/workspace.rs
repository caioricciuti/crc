//! A workspace: the folder that is open and the Git repositories in it.
//!
//! A plain repository is a workspace of one. A folder that holds several
//! repositories next to notes about them (a `docs/` folder, an
//! `AGENTS.md`) is a workspace of several, and Source Control shows one of
//! them at a time. Everything not inside a member repository is a note.
//!
//! Members are found by looking for `.git` (a folder, or the file a linked
//! worktree or submodule has) in the open folder and two levels below it.
//! Nothing is run: the walk only reads directories.

use std::path::{Path, PathBuf};

/// How deep below the open folder repositories are looked for.
const DEPTH: usize = 2;
/// A folder with more repositories than this is not a workspace someone
/// keeps by hand (a home folder, a checkout cache); the rest are ignored.
const LIMIT: usize = 64;

#[derive(Clone, Debug, Default)]
pub struct Workspace {
    root: PathBuf,
    /// Member repositories, the open folder first when it is one, then the
    /// rest by path.
    repos: Vec<PathBuf>,
    /// Which member Source Control shows.
    selected: usize,
}

impl Workspace {
    /// Reads `root` for repositories. Cheap: a few directory listings.
    pub fn open(root: &Path) -> Workspace {
        Workspace {
            root: root.to_path_buf(),
            repos: find_repos(root),
            selected: 0,
        }
    }

    /// The folder Source Control falls back to when no project is open:
    /// not read for repositories, since it may be `/` or the home folder.
    pub fn unopened(dir: &Path) -> Workspace {
        Workspace {
            root: dir.to_path_buf(),
            ..Workspace::default()
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn repos(&self) -> &[PathBuf] {
        &self.repos
    }

    /// Whether Source Control needs a repository picker.
    pub fn has_several(&self) -> bool {
        self.repos.len() > 1
    }

    /// The folder Source Control reads: the selected member, or the open
    /// folder itself when it holds none (Git then finds the repository
    /// around it, as it always has).
    pub fn git_dir(&self) -> &Path {
        self.repos.get(self.selected).unwrap_or(&self.root)
    }

    /// Selects the member at `repo`. False when it is not one.
    pub fn select(&mut self, repo: &Path) -> bool {
        match self.repos.iter().position(|r| r == repo) {
            Some(index) => {
                self.selected = index;
                true
            }
            None => false,
        }
    }

    /// The member that holds `path`, the innermost when they nest.
    pub fn repo_of(&self, path: &Path) -> Option<&Path> {
        self.repos
            .iter()
            .filter(|repo| path.starts_with(repo))
            .max_by_key(|repo| repo.components().count())
            .map(PathBuf::as_path)
    }

    /// How a member is named in the picker: its path under the open
    /// folder, or the folder's own name for the open folder.
    pub fn label(&self, repo: &Path) -> String {
        match repo.strip_prefix(&self.root) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
            _ => repo.file_name().map_or_else(
                || repo.display().to_string(),
                |n| n.to_string_lossy().into_owned(),
            ),
        }
    }

    /// The selected member's label, when there is a choice to show.
    pub fn selected_label(&self) -> Option<String> {
        self.has_several().then(|| self.label(self.git_dir()))
    }
}

fn is_repo(dir: &Path) -> bool {
    dir.join(".git").exists()
}

/// Folders a repository is never looked for in.
fn skipped(name: &str) -> bool {
    name.starts_with('.') || super::BUILD_DIRS.contains(&name)
}

fn find_repos(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(root, 1, &mut found);
    found.sort();
    found.truncate(LIMIT);
    if is_repo(root) {
        found.insert(0, root.to_path_buf());
    }
    found
}

fn walk(dir: &Path, depth: usize, found: &mut Vec<PathBuf>) {
    if depth > DEPTH || found.len() >= LIMIT {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| !skipped(&e.file_name().to_string_lossy()))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    for child in dirs {
        if is_repo(&child) {
            found.push(child.clone());
        }
        // A repository can hold others (a notes repository with code
        // repositories ignored inside it), so the walk goes on below it.
        walk(&child, depth + 1, found);
    }
}

/// The workspace file, under the open folder, when that folder is not
/// inside a repository: settings that belong to the workspace and to no
/// one repository.
pub const SETTINGS_FILE: &str = ".crc/workspace.toml";

/// Notes crc knows the role of, from `.crc/workspace.toml`, or found by
/// their usual names when the file says nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    /// The short doc saying where things stand, rewritten each session.
    pub state: Option<PathBuf>,
    /// The running log, added to each session.
    pub log: Option<PathBuf>,
    /// Words that mark the state doc's heading for what waits on you;
    /// matched without case. Empty: the usual ones.
    pub waiting_heading: Option<String>,
    /// Text that must never be committed into a member repository:
    /// the notes' names, a home folder, a client's name.
    pub private_markers: Vec<String>,
}

/// Where the state doc usually is, first match wins.
const STATE_NAMES: &[&str] = &["docs/state.md", "docs/STATE.md", "STATE.md", "state.md"];
/// Where the log usually is.
const LOG_NAMES: &[&str] = &["docs/log.md", "docs/LOG.md", "LOG.md", "log.md"];
/// Headings that usually hold what waits on the person.
const WAITING_WORDS: &[&str] = &[
    "waiting",
    "open for",
    "open, for",
    "blocked on",
    "needs you",
];

impl Settings {
    /// Reads the workspace file under `root`, then fills in what it left
    /// out from the usual names. Paths in the file are relative to `root`;
    /// one that leaves it is ignored.
    pub fn load(root: &Path) -> Settings {
        let text = std::fs::read_to_string(root.join(SETTINGS_FILE)).unwrap_or_default();
        let mut settings = Settings::parse(root, &text);
        let first = |names: &[&str]| names.iter().map(|n| root.join(n)).find(|p| p.is_file());
        if settings.state.is_none() {
            settings.state = first(STATE_NAMES);
        }
        if settings.log.is_none() {
            settings.log = first(LOG_NAMES);
        }
        settings
    }

    fn parse(root: &Path, text: &str) -> Settings {
        use crate::platform::settings::{split_line, unquote};
        let mut settings = Settings::default();
        let inside = |value: &str| {
            let rel = unquote(value)?;
            let rel = Path::new(rel.as_ref());
            let clean = rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
            (clean && !rel.as_os_str().is_empty()).then(|| root.join(rel))
        };
        for line in text.lines() {
            let Some((key, value)) = split_line(line) else {
                continue;
            };
            match key.trim() {
                "state" => settings.state = inside(value),
                "log" => settings.log = inside(value),
                "private_markers" => {
                    settings.private_markers = unquote(value)
                        .map(|v| {
                            v.split('|')
                                .map(str::trim)
                                .filter(|m| !m.is_empty())
                                .map(str::to_owned)
                                .collect()
                        })
                        .unwrap_or_default();
                }
                "waiting_heading" => {
                    settings.waiting_heading = unquote(value)
                        .map(|v| v.into_owned())
                        .filter(|v| !v.is_empty());
                }
                _ => {}
            }
        }
        settings
    }
}

impl Workspace {
    /// What a commit into a member repository must not add: the
    /// workspace's private markers, and its own folder's path, which only
    /// a note would mention. Empty, and no check, when the workspace file
    /// names no markers.
    pub fn guard(&self) -> Vec<String> {
        let mut markers = Settings::load(&self.root).private_markers;
        if !markers.is_empty() {
            markers.push(self.root.to_string_lossy().into_owned());
        }
        markers
    }
}

/// [`Workspace::guard`] for the repository at `repo`, by every workspace
/// file in it and above it.
pub fn guard_above(repo: &Path) -> Vec<String> {
    let mut markers = Vec::new();
    for root in repo.ancestors() {
        let own = Settings::load(root).private_markers;
        if !own.is_empty() {
            markers.extend(own);
            markers.push(root.to_string_lossy().into_owned());
        }
    }
    markers
}

/// The first staged line that holds a marker, said the way the refusal
/// reads: `docs/a.md:12 mentions “secret-client”`.
pub fn leak(added: &[super::git::Added], markers: &[String]) -> Option<String> {
    added.iter().find_map(|a| {
        markers
            .iter()
            .find(|m| a.text.contains(m.as_str()))
            .map(|m| format!("{}:{} mentions \u{201c}{m}\u{201d}", a.path, a.line))
    })
}

/// The files a new workspace starts with, relative to its folder.
const SKELETON: &[(&str, &str)] = &[
    (
        "AGENTS.md",
        "# Instructions for agents\n\n\
         Read by Codex and, through CLAUDE.md, by Claude Code. Write here how\n\
         this workspace is worked on: the repositories and how they connect,\n\
         the commands that build and test them, and what must never happen.\n\n\
         ## Starting a session\n\n\
         Read docs/state.md first, then check it against the repositories:\n\
         the state doc can be out of date.\n\n\
         ## Ending a session\n\n\
         Rewrite docs/state.md (where things stand, what is next, what waits\n\
         on the person) and add an entry to docs/log.md.\n\n\
         ## Private notes\n\n\
         Nothing in this folder outside the repositories is ever committed\n\
         into one of them.\n",
    ),
    ("CLAUDE.md", "@AGENTS.md\n"),
    (
        "docs/state.md",
        "# State\n\nWhere things stand. Rewritten, not added to, at the end of\n\
         each session.\n\n## Now\n\n## Next\n\n## Waiting on you\n\n",
    ),
    (
        "docs/log.md",
        "# Log\n\nOne entry per session, newest first: what was done and why.\n",
    ),
    (
        "runbooks/README.md",
        "# Runbooks\n\nOne file per procedure that is done more than once: the\n\
         steps, in order, with the commands.\n",
    ),
    (
        SETTINGS_FILE,
        "# This workspace, for crc. Paths are relative to this folder.\n\n\
         state = \"docs/state.md\"\n\
         log = \"docs/log.md\"\n\
         # The state doc's heading that lists what waits on you.\n\
         waiting_heading = \"waiting on you\"\n\
         # Text never to commit into a repository here, separated by |.\n\
         # Setting it turns on the check before each commit from crc.\n\
         # private_markers = \"docs/state.md|runbooks/\"\n",
    ),
];

/// Writes the files a workspace starts with into `root`, leaving every
/// existing file alone. Returns the ones written. A folder inside a
/// repository is refused: a workspace holds repositories, and its notes
/// would end up committed.
pub fn scaffold(root: &Path) -> Result<Vec<PathBuf>, String> {
    if super::git::toplevel(root).is_ok() {
        return Err(
            "this folder is inside a Git repository; choose the folder that holds it".into(),
        );
    }
    let mut written = Vec::new();
    for (rel, text) in SKELETON {
        let path = root.join(rel);
        if path.exists() {
            continue;
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        // create_new: a file that appeared since the check is kept.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                file.write_all(text.as_bytes())
                    .map_err(|e| format!("{}: {e}", path.display()))?;
                written.push(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
    }
    Ok(written)
}

/// How many waiting items Home lists.
const WAITING_LIMIT: usize = 8;

/// The list items under the state doc's "waiting on you" heading: the
/// first heading whose text holds `heading` (or one of the usual words),
/// down to the next heading at its level or above. An item's wrapped
/// lines are joined; Markdown emphasis, code marks and link targets go.
pub fn waiting_items(markdown: &str, heading: Option<&str>) -> Vec<String> {
    let matches = |title: &str| {
        let title = title.to_lowercase();
        match heading {
            Some(words) => title.contains(&words.to_lowercase()),
            None => WAITING_WORDS.iter().any(|w| title.contains(w)),
        }
    };
    let mut items: Vec<String> = Vec::new();
    let mut section: Option<usize> = None;
    let mut fenced = false;
    for line in markdown.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let level = line.chars().take_while(|&c| c == '#').count();
        if level > 0 && line[level..].starts_with(' ') {
            match section {
                Some(at) if level <= at => break,
                Some(_) => continue,
                None if matches(line[level..].trim()) => section = Some(level),
                None => {}
            }
            continue;
        }
        if section.is_none() {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        let text = line.trim();
        let bullet = ["- ", "* ", "+ "]
            .iter()
            .find_map(|b| text.strip_prefix(b))
            .or_else(|| {
                let digits = text.chars().take_while(char::is_ascii_digit).count();
                (digits > 0)
                    .then(|| text[digits..].strip_prefix(". "))
                    .flatten()
            });
        match bullet {
            Some(rest) if indent < 2 => {
                if items.len() == WAITING_LIMIT {
                    break;
                }
                items.push(rest.trim().to_owned());
            }
            _ if !text.is_empty() && indent > 0 => {
                if let Some(last) = items.last_mut() {
                    last.push(' ');
                    last.push_str(text);
                }
            }
            _ => {}
        }
    }
    items.into_iter().map(|i| plain(&i)).collect()
}

/// Markdown inline marks taken out: `**`, `__`, backticks, and links
/// down to their text.
fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        match after.find("](").and_then(|close| {
            after[close + 2..]
                .find(')')
                .map(|end| (close, close + 2 + end + 1))
        }) {
            Some((close, end)) => {
                out.push_str(&after[..close]);
                rest = &after[end..];
            }
            None => {
                out.push('[');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out.replace("**", "").replace("__", "").replace('`', "")
}

/// How deep notes are looked at for "changed since you were last here".
const NOTES_DEPTH: usize = 4;
/// How many changed notes Home lists.
const NOTES_LIMIT: usize = 6;

impl Workspace {
    /// Notes (files under the open folder outside every member repository
    /// below it) modified after `since`, newest first. The open folder's
    /// own repository, when it is one, holds notes; repositories inside it
    /// do not.
    pub fn notes_changed_since(&self, since: u64) -> Vec<PathBuf> {
        let mut found: Vec<(u64, PathBuf)> = Vec::new();
        let skip: Vec<&PathBuf> = self.repos.iter().filter(|r| **r != self.root).collect();
        notes_walk(&self.root, 0, &skip, since, &mut found);
        found.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        found
            .into_iter()
            .take(NOTES_LIMIT)
            .map(|(_, p)| p)
            .collect()
    }
}

fn notes_walk(
    dir: &Path,
    depth: usize,
    skip: &[&PathBuf],
    since: u64,
    found: &mut Vec<(u64, PathBuf)>,
) {
    if depth > NOTES_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if skipped(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let path = entry.path();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if !skip.contains(&&path) {
                notes_walk(&path, depth + 1, skip, since, found);
            }
        } else if kind.is_file()
            && let Some(at) = entry
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
            && at > since
        {
            found.push((at, path));
        }
    }
}

/// When the workspace at `root` was last opened, in Unix seconds, from
/// crc's own folder (never the workspace's).
pub fn last_seen(root: &Path) -> Option<u64> {
    let text = std::fs::read_to_string(seen_file(root)?).ok()?;
    text.trim().parse().ok()
}

/// Records that the workspace at `root` was opened at `now`.
pub fn mark_seen(root: &Path, now: u64) {
    if let Some(file) = seen_file(root) {
        if let Some(dir) = file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = crate::platform::write_atomically(&file, now.to_string().as_bytes());
    }
}

fn seen_file(root: &Path) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let key = crate::platform::fnv1a(root.as_os_str().as_bytes());
    Some(crate::platform::app_support()?.join(format!("workspaces/{key:016x}.seen")))
}

/// One repository as Home lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoSummary {
    pub path: PathBuf,
    pub label: String,
    /// `main ↑1`, or why it could not be read.
    pub status: String,
    pub changes: usize,
    /// Subjects of the commits since the last visit, newest first.
    pub commits: Vec<String>,
}

/// What Home shows for a workspace, read on a worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub settings: Settings,
    pub waiting: Vec<String>,
    pub repos: Vec<RepoSummary>,
    /// Notes changed since the last visit, newest first.
    pub notes: Vec<PathBuf>,
    /// The last visit, before this one, in Unix seconds.
    pub since: Option<u64>,
    /// MCP calls saved in the workspace's `calls/` folder.
    pub calls: Vec<SavedCall>,
}

/// A call document saved as a file, as Home lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedCall {
    pub path: PathBuf,
    /// The file's name without `.json`.
    pub name: String,
    /// What it calls: `garden · add`.
    pub target: String,
}

/// Where a workspace keeps its saved calls.
pub const CALLS_DIR: &str = "calls";
/// How many saved calls Home lists.
const CALLS_LIMIT: usize = 12;

impl Workspace {
    /// The call documents in `calls/`, by name.
    pub fn saved_calls(&self) -> Vec<SavedCall> {
        let Ok(entries) = std::fs::read_dir(self.root.join(CALLS_DIR)) else {
            return Vec::new();
        };
        let mut calls: Vec<SavedCall> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "json"))
            .filter_map(|path| {
                // A call is a small file; anything large is not one.
                if std::fs::metadata(&path).ok()?.len() > 256 * 1024 {
                    return None;
                }
                let text = std::fs::read_to_string(&path).ok()?;
                let call = crate::mcp_client::call::parse(&text).ok()?;
                Some(SavedCall {
                    name: path.file_stem()?.to_string_lossy().into_owned(),
                    target: call.title(),
                    path,
                })
            })
            .collect();
        calls.sort_by(|a, b| a.name.cmp(&b.name));
        calls.truncate(CALLS_LIMIT);
        calls
    }

    /// Writes `text`, a call document, into `calls/` as `stem.json`, or
    /// `stem-2.json` and so on when that name is taken. Refused when the
    /// open folder is inside a repository: the call would be committed.
    pub fn save_call(&self, stem: &str, text: &str) -> Result<PathBuf, String> {
        if super::git::toplevel(&self.root).is_ok() {
            return Err(
                "the open folder is in a repository; save the call with Save As where it belongs"
                    .into(),
            );
        }
        let dir = self.root.join(CALLS_DIR);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let stem: String = stem
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        for n in 1..1000 {
            let name = if n == 1 {
                format!("{stem}.json")
            } else {
                format!("{stem}-{n}.json")
            };
            let path = dir.join(name);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut file) => {
                    use std::io::Write;
                    file.write_all(text.as_bytes())
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    return Ok(path);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("{}: {e}", path.display())),
            }
        }
        Err("too many calls with that name".into())
    }
}

/// How many commits a repository lists under "since you were last here".
const COMMITS_LIMIT: usize = 20;

impl Workspace {
    /// Reads everything Home shows. Runs Git, so call it on a worker.
    pub fn summary(&self, since: Option<u64>) -> Summary {
        let settings = Settings::load(&self.root);
        let waiting = settings
            .state
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|text| waiting_items(&text, settings.waiting_heading.as_deref()))
            .unwrap_or_default();
        let repos = self
            .repos
            .iter()
            .map(|repo| {
                let (status, changes) = match super::git::snapshot(repo) {
                    Ok(s) => (
                        crate::platform::git_panel::snapshot_status(&s),
                        s.changes.len(),
                    ),
                    Err(e) => (e, 0),
                };
                let commits = since
                    .and_then(|t| super::git::commits_since(repo, t, COMMITS_LIMIT).ok())
                    .unwrap_or_default();
                RepoSummary {
                    path: repo.clone(),
                    label: self.label(repo),
                    status,
                    changes,
                    commits,
                }
            })
            .collect();
        let notes = since
            .map(|t| self.notes_changed_since(t))
            .unwrap_or_default();
        Summary {
            settings,
            waiting,
            repos,
            notes,
            since,
            calls: self.saved_calls(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::TempTree;

    #[test]
    fn settings_come_from_the_file_then_the_usual_names() {
        let t = TempTree::new(
            "ws-settings",
            &[
                (
                    ".crc/workspace.toml",
                    "state = \"notes/now.md\"\nwaiting_heading = \"For me\"\nlog = \"../outside.md\"\n",
                ),
                ("notes/now.md", ""),
                ("docs/log.md", ""),
            ],
        );
        let s = Settings::load(&t.0);
        assert_eq!(s.state, Some(t.0.join("notes/now.md")));
        // A path leaving the workspace is ignored; the usual name is used.
        assert_eq!(s.log, Some(t.0.join("docs/log.md")));
        assert_eq!(s.waiting_heading.as_deref(), Some("For me"));

        let bare = TempTree::new("ws-settings-bare", &[("STATE.md", "")]);
        let s = Settings::load(&bare.0);
        assert_eq!(s.state, Some(bare.0.join("STATE.md")));
        assert_eq!(s.log, None);
    }

    #[test]
    fn the_guard_finds_a_marker_in_a_staged_line() {
        use crate::project::git::Added;
        let t = TempTree::new(
            "ws-guard",
            &[(
                ".crc/workspace.toml",
                "private_markers = \"docs/state.md | secret-client\"\n",
            )],
        );
        let ws = Workspace::open(&t.0);
        let markers = ws.guard();
        assert_eq!(markers[..2], ["docs/state.md", "secret-client"]);
        assert_eq!(markers[2], t.0.to_string_lossy());
        let line = |path: &str, line, text: &str| Added {
            path: path.into(),
            line,
            text: text.into(),
        };
        let clean = [line("src/a.rs", 3, "let x = 1;")];
        assert_eq!(leak(&clean, &markers), None);
        let dirty = [
            line("src/a.rs", 3, "let x = 1;"),
            line("README.md", 9, "see docs/state.md"),
        ];
        assert_eq!(
            leak(&dirty, &markers).as_deref(),
            Some("README.md:9 mentions \u{201c}docs/state.md\u{201d}")
        );
        // No markers named: no check at all.
        let none = TempTree::new("ws-guard-none", &[]);
        assert!(Workspace::open(&none.0).guard().is_empty());
    }

    #[test]
    fn scaffold_writes_what_is_missing_and_refuses_a_repository() {
        let t = TempTree::new("ws-scaffold", &[("AGENTS.md", "mine")]);
        let written = scaffold(&t.0).unwrap();
        assert!(!written.contains(&t.0.join("AGENTS.md")));
        assert_eq!(
            std::fs::read_to_string(t.0.join("AGENTS.md")).unwrap(),
            "mine"
        );
        assert_eq!(
            std::fs::read_to_string(t.0.join("CLAUDE.md")).unwrap(),
            "@AGENTS.md\n"
        );
        let s = Settings::load(&t.0);
        assert_eq!(s.state, Some(t.0.join("docs/state.md")));
        assert_eq!(s.log, Some(t.0.join("docs/log.md")));
        let doc = std::fs::read_to_string(t.0.join("docs/state.md")).unwrap();
        assert!(waiting_items(&doc, s.waiting_heading.as_deref()).is_empty());
        // Again: nothing left to write.
        assert!(scaffold(&t.0).unwrap().is_empty());

        let repo = TempTree::new("ws-scaffold-repo", &[]);
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repo.0)
                .status()
                .unwrap()
                .success()
        );
        assert!(scaffold(&repo.0).is_err());
        assert!(!repo.0.join("AGENTS.md").exists());
    }

    #[test]
    fn calls_are_saved_without_overwriting_and_listed() {
        let t = TempTree::new("ws-calls", &[("calls/notes.md", "not a call")]);
        let ws = Workspace::open(&t.0);
        let doc = "{\"server\": \"garden\", \"tool\": \"add\", \"arguments\": {}}";
        let first = ws.save_call("garden add", doc).unwrap();
        let second = ws.save_call("garden add", doc).unwrap();
        assert_eq!(first, t.0.join("calls/garden-add.json"));
        assert_eq!(second, t.0.join("calls/garden-add-2.json"));
        std::fs::write(t.0.join("calls/broken.json"), "{").unwrap();
        let calls = ws.saved_calls();
        let names: Vec<(&str, &str)> = calls
            .iter()
            .map(|c| (c.name.as_str(), c.target.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                ("garden-add", "garden \u{b7} add"),
                ("garden-add-2", "garden \u{b7} add")
            ]
        );
        assert_eq!(ws.summary(None).calls.len(), 2);

        let repo = TempTree::new("ws-calls-repo", &[]);
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(&repo.0)
                .status()
                .unwrap()
                .success()
        );
        assert!(Workspace::open(&repo.0).save_call("x", doc).is_err());
    }

    #[test]
    fn waiting_items_are_the_list_under_the_heading() {
        let doc = "# State\n\n## Next\n\n- not this\n\n## Open, for me\n\n\
                   - Push the **release** branch\n  and tag it.\n\
                   - Read [the notes](https://example.com/n) with `care`\n\
                   \n  ```\n  - not an item\n  ```\n\
                   1. Numbered too\n### A sub-heading\n- still inside\n\
                   ## Standing rules\n- not this either\n";
        assert_eq!(
            waiting_items(doc, None),
            [
                "Push the release branch and tag it.",
                "Read the notes with care",
                "Numbered too",
                "still inside",
            ]
        );
        assert_eq!(waiting_items(doc, Some("NEXT")), ["not this"]);
        assert!(waiting_items(doc, Some("absent")).is_empty());
    }

    #[test]
    fn notes_changed_leave_out_repositories_inside() {
        let t = TempTree::new(
            "ws-changed",
            &[
                ("docs/a.md", ""),
                ("app/.git/", ""),
                ("app/code.rs", ""),
                (".crc/x", ""),
            ],
        );
        let ws = Workspace::open(&t.0);
        let changed = ws.notes_changed_since(0);
        assert_eq!(changed, [t.0.join("docs/a.md")]);
        assert!(ws.notes_changed_since(u64::MAX / 2).is_empty());
    }

    #[test]
    fn finds_the_repositories_in_a_folder_of_notes() {
        let t = TempTree::new(
            "ws-notes",
            &[
                ("AGENTS.md", "rules"),
                ("docs/state.md", "now"),
                ("app/.git/", ""),
                ("app/src/main.rs", ""),
                ("site/.git", "gitdir: elsewhere"),
                ("libs/parser/.git/", ""),
                ("libs/deep/er/.git/", ""),
                (".hidden/.git/", ""),
                ("node_modules/x/.git/", ""),
            ],
        );
        let ws = Workspace::open(&t.0);
        let labels: Vec<String> = ws.repos().iter().map(|r| ws.label(r)).collect();
        assert_eq!(labels, ["app", "libs/parser", "site"]);
        assert!(ws.has_several());
        assert_eq!(ws.git_dir(), t.0.join("app"));
        assert_eq!(ws.selected_label().as_deref(), Some("app"));
    }

    #[test]
    fn a_plain_repository_is_a_workspace_of_one() {
        let t = TempTree::new("ws-plain", &[(".git/", ""), ("src/lib.rs", "")]);
        let ws = Workspace::open(&t.0);
        assert_eq!(ws.repos(), std::slice::from_ref(&t.0));
        assert!(!ws.has_several());
        assert_eq!(ws.selected_label(), None);
        assert_eq!(ws.git_dir(), t.0);
    }

    #[test]
    fn a_repository_holding_others_comes_first() {
        let t = TempTree::new("ws-nested", &[(".git/", ""), ("code/.git/", "")]);
        let ws = Workspace::open(&t.0);
        assert_eq!(ws.repos(), [t.0.clone(), t.0.join("code")]);
        let name = t.0.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(ws.label(&t.0), name);
        assert_eq!(
            ws.repo_of(&t.0.join("code/a.rs")),
            Some(t.0.join("code").as_path())
        );
        assert_eq!(ws.repo_of(&t.0.join("notes.md")), Some(t.0.as_path()));
    }

    #[test]
    fn a_folder_without_repositories_reads_git_from_itself() {
        let t = TempTree::new("ws-none", &[("notes.md", "")]);
        let ws = Workspace::open(&t.0);
        assert!(ws.repos().is_empty());
        assert_eq!(ws.git_dir(), t.0);
        assert_eq!(ws.repo_of(&t.0.join("notes.md")), None);
    }

    #[test]
    fn selecting_switches_only_to_a_member() {
        let t = TempTree::new("ws-select", &[("a/.git/", ""), ("b/.git/", "")]);
        let mut ws = Workspace::open(&t.0);
        assert!(ws.select(&t.0.join("b")));
        assert_eq!(ws.git_dir(), t.0.join("b"));
        assert!(!ws.select(&t.0.join("c")));
        assert_eq!(ws.git_dir(), t.0.join("b"));
    }
}
