//! Worktrees that something else works in, and what it left there.
//!
//! An agent or a command has a worktree to itself and commits nothing. What
//! it made is read here, with an index of its own, into a tree: the id of
//! that tree is what a check ran on and what a person approves, and any
//! change gives another one. Nothing here moves a branch, or writes to the
//! user's own checkout.
//!
//! Nothing in such a worktree is believed. Its `.git` file could name a
//! repository whose settings run a program, so Git is told where the
//! repository is instead of looking, and runs no hooks.

use super::git::{self, Changed};
use crate::platform::path_from_bytes;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Where the commits that keep a snapshot are named. Not a branch, so
/// neither `git branch` nor a push shows or sends them.
const REFS: &str = "refs/crc/flows";

/// What an environment could redirect Git with.
const REDIRECTS: [&str; 8] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CONFIG_PARAMETERS",
];

/// A repository, by the Git directory all its worktrees share.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    common: PathBuf,
}

/// The files of a worktree at one moment.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    /// The id of their tree. Files Git ignores are not in it.
    pub tree: String,
    /// New files that look like credentials, which are not in it either.
    pub left_out: Vec<PathBuf>,
}

/// A file in a commit.
pub struct File {
    pub bytes: Vec<u8>,
    /// A symbolic link, its bytes being where it points.
    pub link: bool,
}

/// What came of putting two snapshots together.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Merged {
    /// The tree with both.
    Clean(String),
    /// The files where they disagree.
    Conflicts(Vec<PathBuf>),
}

/// The commit the checkout at `dir` is on, empty when it has none yet, and
/// a fingerprint of what it has that is in no commit, empty when nothing
/// is: what Git says of each changed or new file, with the size and the
/// time each was changed. Nothing is written in the repository, not even
/// its index: it may be one a run only reads.
pub fn as_it_is(dir: &Path) -> Result<(String, String), String> {
    let git = || {
        let mut cmd = git::command(dir);
        for name in REDIRECTS {
            cmd.env_remove(name);
        }
        cmd.args(["-c", "core.hooksPath=/dev/null"]);
        cmd
    };
    let head = git()
        .args(["rev-parse", "-q", "--verify", "HEAD^{commit}"])
        .output()
        .map_err(|e| format!("git in {}: {e}", dir.display()))?;
    let head = if head.status.success() {
        String::from_utf8_lossy(head.stdout.trim_ascii_end()).into_owned()
    } else {
        String::new()
    };
    let mut seen = output(git().args([
        "status",
        "--porcelain=v2",
        "-z",
        "--untracked-files=all",
        "--ignore-submodules=none",
    ]))?;
    if seen.is_empty() {
        return Ok((head, String::new()));
    }
    // Changed again, a file Git already said was changed says the same.
    let names = output(git().args([
        "ls-files",
        "-z",
        "--modified",
        "--others",
        "--exclude-standard",
    ]))?;
    for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
        seen.extend_from_slice(name);
        if let Ok(meta) = dir.join(path_from_bytes(name)).symlink_metadata() {
            seen.extend_from_slice(&meta.len().to_le_bytes());
            let at = meta.modified().ok();
            let at = at.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
            seen.extend_from_slice(&at.unwrap_or_default().as_nanos().to_le_bytes());
        }
        seen.push(0);
    }
    Ok((head, format!("{:016x}", crate::platform::fnv1a(&seen))))
}

/// The top folder of the checkout `dir` is in.
pub fn top(dir: &Path) -> Result<PathBuf, String> {
    let out = output(git::command(dir).args(["rev-parse", "--show-toplevel"]))?;
    Ok(path_from_bytes(out.trim_ascii_end()))
}

impl Repo {
    /// The repository the folder `dir` is in.
    pub fn at(dir: &Path) -> Result<Repo, String> {
        let own = git::git_dirs(dir)
            .pop()
            .ok_or_else(|| format!("{} is not in a Git repository", dir.display()))?;
        let common = std::fs::canonicalize(&own).map_err(|e| format!("{}: {e}", own.display()))?;
        Ok(Repo { common })
    }

    /// Waits until no other crc adds, removes or merges worktrees here, and
    /// keeps others out while the file is open.
    pub fn lock(&self, wait: Duration) -> Result<std::fs::File, String> {
        let path = self.common.join("crc.lock");
        let until = Instant::now() + wait;
        loop {
            if let Some(lock) = crate::platform::lock(&path) {
                return Ok(lock);
            }
            if Instant::now() >= until {
                return Err(format!(
                    "another crc is busy with {}",
                    self.common.display()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn git(&self) -> Command {
        let mut cmd = git::command(&self.common);
        for name in REDIRECTS {
            cmd.env_remove(name);
        }
        cmd.args(["-c", "core.hooksPath=/dev/null"])
            .arg("--git-dir")
            .arg(&self.common);
        cmd
    }

    fn ask(&self, args: &[&str]) -> Result<String, String> {
        line(self.git().args(args))
    }

    /// The commit `rev` names, as the checkout at `dir` sees it.
    pub fn commit_at(&self, dir: &Path, rev: &str) -> Result<String, String> {
        let mut cmd = git::command(dir);
        cmd.args(["rev-parse", "--verify", "--end-of-options"]);
        line(cmd.arg(format!("{rev}^{{commit}}")))
    }

    /// The id of the tree of `commit`.
    pub fn tree_of(&self, commit: &str) -> Result<String, String> {
        let tree = format!("{commit}^{{tree}}");
        self.ask(&["rev-parse", "--verify", "--end-of-options", &tree])
    }

    /// Makes the worktree `path` with the files of the commit `from`, its
    /// HEAD at `base` and on no branch. `from` is `base` or a snapshot made
    /// from it.
    pub fn add(&self, path: &Path, base: &str, from: &str) -> Result<Tree, String> {
        if path.exists() {
            return Err(format!("{} already exists", path.display()));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        output(
            self.git()
                .args(["worktree", "add", "--quiet", "--detach"])
                .arg(path)
                .arg(base),
        )?;
        let tree = self.tree(path)?;
        if !self.changed(base, from)?.is_empty() {
            // The index stays at the base, so whoever works there sees
            // what was changed since.
            let source = format!("--source={from}");
            output(
                tree.git(base)
                    .args(["restore", "--worktree", &source, "--", "."]),
            )?;
        }
        Ok(tree)
    }

    /// The worktree of this repository at `path`.
    pub fn tree(&self, path: &Path) -> Result<Tree, String> {
        let path = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let dot_git = path.join(".git");
        let entries = std::fs::read_dir(self.common.join("worktrees"));
        // From the repository's side: what the worktree says of itself is
        // not asked.
        let git_dir = entries
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .find(|dir| {
                std::fs::read(dir.join("gitdir")).is_ok_and(|named| {
                    let named = path_from_bytes(named.trim_ascii_end());
                    // Relative to the entry with worktree.useRelativePaths.
                    let parent = dir.join(named);
                    let parent = parent.parent().map(std::fs::canonicalize);
                    matches!(parent, Some(Ok(p)) if p.join(".git") == dot_git)
                })
            })
            .ok_or_else(|| format!("{} is not a worktree of the repository", path.display()))?;
        Ok(Tree {
            repo: self.clone(),
            git_dir,
            path,
        })
    }

    /// Takes the worktree at `path` away with everything in it. Only for
    /// one made by [`Repo::add`].
    pub fn remove(&self, path: &Path) -> Result<(), String> {
        self.tree(path)?;
        output(self.git().args(["worktree", "remove", "--force"]).arg(path)).map(|_| ())
    }

    /// Keeps `tree` as a commit on `parent`, named `name` under the
    /// snapshots of `run` until [`Repo::forget`]. It is not signed and on no
    /// branch. Replaces an earlier one of the name.
    pub fn keep(&self, run: &str, name: &str, tree: &str, parent: &str) -> Result<String, String> {
        let commit = self.wrap(tree, parent, &format!("crc flow {run}: {name}"))?;
        self.ask(&["update-ref", &format!("{REFS}/{run}/{name}"), &commit])?;
        Ok(commit)
    }

    fn wrap(&self, tree: &str, parent: &str, message: &str) -> Result<String, String> {
        let mut cmd = self.git();
        for who in ["AUTHOR", "COMMITTER"] {
            cmd.env(format!("GIT_{who}_NAME"), "crc")
                .env(format!("GIT_{who}_EMAIL"), "crc@localhost");
        }
        line(cmd.args([
            "commit-tree",
            "--no-gpg-sign",
            "-p",
            parent,
            "-m",
            message,
            tree,
        ]))
    }

    /// Drops the names of all snapshots of `run`; Git clears them away in
    /// its own time.
    pub fn forget(&self, run: &str) -> Result<(), String> {
        let under = format!("{REFS}/{run}/");
        let names = self.ask(&["for-each-ref", "--format=%(refname)", &under])?;
        for name in names.lines() {
            self.ask(&["update-ref", "-d", name])?;
        }
        Ok(())
    }

    /// The files that differ between two commits or trees. A renamed file is
    /// one gone and one new.
    pub fn changed(&self, from: &str, to: &str) -> Result<Vec<Changed>, String> {
        let out = output(self.git().args([
            "diff-tree",
            "-r",
            "-z",
            "--name-status",
            "--no-renames",
            from,
            to,
        ]))?;
        Ok(git::parse_name_status(&out))
    }

    /// The file `path` in `commit`, if it has one. One of more than `most`
    /// bytes is an error.
    pub fn file_at(&self, commit: &str, path: &Path, most: usize) -> Result<Option<File>, String> {
        let mut cmd = self.git();
        cmd.args(["ls-tree", "--full-tree", "-l", "-z", commit, "--"]);
        let out = output(cmd.arg(path))?;
        let said = String::from_utf8_lossy(&out);
        // Mode, kind, id and size, before a tab and the name.
        let entry = said.split('\t').next().unwrap_or_default();
        let [mode, "blob", id, size] = entry.split_whitespace().collect::<Vec<_>>()[..] else {
            return Ok(None);
        };
        if size.parse::<usize>().map_or(true, |size| size > most) {
            return Err(format!("{} is over {} KiB", path.display(), most >> 10));
        }
        Ok(Some(File {
            bytes: output(self.git().args(["cat-file", "blob", id]))?,
            link: mode == "120000",
        }))
    }

    /// The lines `to` has and `from` does not.
    pub fn additions(&self, from: &str, to: &str) -> Result<Vec<git::Added>, String> {
        let out = output(self.git().args([
            "diff-tree",
            "-r",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "-U0",
            from,
            to,
        ]))?;
        Ok(git::parse_additions(&String::from_utf8_lossy(&out)))
    }

    /// What changed from `from` to `to`, as a patch with a few lines around
    /// each change: the first `most` bytes of it, and whether there was more.
    pub fn patch(&self, from: &str, to: &str, most: usize) -> Result<(String, bool), String> {
        let out = output(self.git().args([
            "diff-tree",
            "-r",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            from,
            to,
        ]))?;
        let mut text = String::from_utf8_lossy(&out).into_owned();
        let cut = text.len() > most;
        if cut {
            // At a line's end: half a line would read as a whole one.
            let end = text[..text.floor_char_boundary(most)]
                .rfind('\n')
                .map_or(0, |n| n + 1);
            text.truncate(end);
        }
        Ok((text, cut))
    }

    /// Commits `tree` on `parent` as the person, signed when their settings
    /// sign commits, on no branch yet. No hook runs: one that is a file of
    /// the repository could be an agent's by now.
    pub fn commit(
        &self,
        tree: &str,
        parent: &str,
        message: &str,
        agent: Option<&Path>,
    ) -> Result<String, String> {
        let signs = self.signs();
        let mut cmd = self.git();
        cmd.args(["commit-tree", "-p", parent, "-F", "-"]);
        cmd.arg(if signs { "-S" } else { "--no-gpg-sign" });
        cmd.arg(tree);
        git::with_agent(&mut cmd, agent);
        let message = format!("{}\n", message.trim_end());
        let ended = git::bounded(&mut cmd, Some(message.into_bytes()), "commit")?;
        let id = String::from_utf8_lossy(&ended.stdout).trim().to_owned();
        git::ended_ok(ended)?;
        Ok(id)
    }

    /// Whether the person's settings sign commits, so that making one may
    /// wait for the touch of a key.
    pub fn signs(&self) -> bool {
        self.ask(&["config", "--type=bool", "--get", "commit.gpgsign"])
            .is_ok_and(|said| said == "true")
    }

    /// Whether `commit` is of `tree`, with `parent` as its only one.
    pub fn is_commit_of(&self, commit: &str, tree: &str, parent: &str) -> Result<bool, String> {
        let said = self.ask(&["show", "--no-patch", "--format=%T %P", commit])?;
        Ok(said == format!("{tree} {parent}"))
    }

    /// Where the local branch `name` is.
    pub fn branch(&self, name: &str) -> Result<Option<String>, String> {
        let full = format!("refs/heads/{name}");
        let said = self.ask(&["for-each-ref", "--format=%(objectname) %(refname)", &full])?;
        Ok(commit_of(&said, &full))
    }

    /// Makes the branch `name`, which must not be there, at `commit`.
    pub fn new_branch(&self, name: &str, commit: &str) -> Result<(), String> {
        // An empty old value is one that is not there.
        self.ask(&["update-ref", &format!("refs/heads/{name}"), commit, ""])
            .map(|_| ())
    }

    /// The one address a push to `remote` goes to.
    pub fn remote_url(&self, remote: &str) -> Result<String, String> {
        let said = self.ask(&["remote", "get-url", "--push", "--all", remote])?;
        match said.lines().collect::<Vec<_>>()[..] {
            [url] if !url.is_empty() => Ok(url.to_owned()),
            _ => Err(format!("{remote} has not one address but several")),
        }
    }

    /// The address of `remote` as it was set, before any rewriting.
    pub fn remote_name(&self, remote: &str) -> Result<String, String> {
        self.ask(&["config", "--get", &format!("remote.{remote}.url")])
            .map_err(|_| format!("there is no remote {remote}"))
    }

    /// `remote`'s main branch, as this repository last heard.
    pub fn default_branch(&self, remote: &str) -> Option<String> {
        let head = format!("refs/remotes/{remote}/HEAD");
        let full = self.ask(&["symbolic-ref", "--quiet", &head]).ok()?;
        let name = full.strip_prefix(&format!("refs/remotes/{remote}/"))?;
        Some(name.to_owned())
    }

    /// What, of Git's settings, says where a push to `remote` goes, as whom,
    /// and with what program: a fingerprint of them, which another setting
    /// changes. The address itself is [`Repo::remote_url`].
    pub fn push_settings(&self, remote: &str) -> Result<String, String> {
        let quoted: String = remote
            .chars()
            .flat_map(|c| match c.is_ascii_alphanumeric() {
                true => vec![c],
                false => vec!['\\', c],
            })
            .collect();
        let names = format!(
            "^(core\\.(sshcommand|askpass|gitproxy)|credential\\..*|http\\..*|url\\..*|\
             push\\..*|remote\\.{quoted}\\..*)$"
        );
        let out = self
            .git()
            .args(["config", "-z", "--get-regexp", &names])
            .output()
            .map_err(|e| format!("git config: {e}"))?;
        // 1 is for none.
        if !matches!(out.status.code(), Some(0 | 1)) {
            return Err(format!("git config: {}", said(&out.stderr)));
        }
        Ok(format!("{:016x}", crate::platform::fnv1a(&out.stdout)))
    }

    /// Where the branch `name` is at `url`, asked there.
    pub fn remote_branch(
        &self,
        url: &str,
        name: &str,
        agent: Option<&Path>,
    ) -> Result<Option<String>, String> {
        let full = format!("refs/heads/{name}");
        let mut cmd = self.git();
        cmd.args(["ls-remote", "--", url, &full]);
        git::with_agent(&mut cmd, agent);
        let ended = git::bounded(&mut cmd, None, "ls-remote")?;
        let said = String::from_utf8_lossy(&ended.stdout).into_owned();
        git::ended_ok(ended)?;
        Ok(commit_of(&said, &full))
    }

    /// Pushes `commit` to `remote` as its branch `name` and nothing else,
    /// without force and without hooks.
    pub fn push(
        &self,
        remote: &str,
        commit: &str,
        name: &str,
        agent: Option<&Path>,
    ) -> Result<(), String> {
        let mut cmd = self.git();
        cmd.args([
            "push",
            "--quiet",
            "--no-follow-tags",
            "--recurse-submodules=no",
            remote,
            &format!("{commit}:refs/heads/{name}"),
        ]);
        git::with_agent(&mut cmd, agent);
        git::ended_ok(git::bounded(&mut cmd, None, "push")?)
    }

    /// Puts together two snapshots made from the same commit, without a
    /// worktree.
    pub fn merge(&self, a: &str, b: &str) -> Result<Merged, String> {
        let out = self
            .git()
            .args([
                "merge-tree",
                "--write-tree",
                "-z",
                "--name-only",
                "--no-messages",
            ])
            .args([a, b])
            .output()
            .map_err(|e| e.to_string())?;
        let mut fields = out.stdout.split(|b| *b == 0).filter(|f| !f.is_empty());
        let tree = fields
            .next()
            .map(|id| String::from_utf8_lossy(id).into_owned());
        match (out.status.code(), tree) {
            (Some(0), Some(tree)) => Ok(Merged::Clean(tree)),
            (Some(1), Some(_)) => Ok(Merged::Conflicts(fields.map(path_from_bytes).collect())),
            _ => Err(said(&out.stderr)),
        }
    }
}

/// A worktree made by [`Repo::add`].
#[derive(Clone, Debug)]
pub struct Tree {
    repo: Repo,
    git_dir: PathBuf,
    path: PathBuf,
}

impl Tree {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Git in the worktree, with the attributes `base` has. Ones written
    /// there could name a filter of the person's settings, which would run
    /// here, out of any sandbox, on what an agent chose.
    fn git(&self, base: &str) -> Command {
        let mut cmd = git::command(&self.path);
        for name in REDIRECTS {
            cmd.env_remove(name);
        }
        cmd.args(["-c", "core.hooksPath=/dev/null"])
            .arg(format!("--attr-source={base}"))
            .arg("--git-dir")
            .arg(&self.git_dir)
            .arg("--work-tree")
            .arg(&self.path);
        cmd
    }

    /// The files as they are now, `base` being the commit the worktree was
    /// made from. Nothing may be writing to it.
    ///
    /// A new file that looks like a credential stays out, so it is in no
    /// commit made of this. One that `base` has already is like any other.
    pub fn state(&self, base: &str) -> Result<State, String> {
        let index = Index::copy(&self.git_dir)?;
        let with = |args: &[&str]| {
            let mut cmd = self.git(base);
            cmd.env("GIT_INDEX_FILE", &index.0).args(args);
            cmd
        };
        output(&mut with(&["add", "--update", "--", "."]))?;
        let new = output(&mut with(&[
            "ls-files",
            "--others",
            "--exclude-standard",
            "-z",
        ]))?;
        let mut left_out = Vec::new();
        let mut add = Vec::new();
        for name in new.split(|b| *b == 0).filter(|name| !name.is_empty()) {
            let path = path_from_bytes(name);
            if name.ends_with(b"/") {
                return Err(own_repository(&path));
            }
            if crate::history::recorder::is_secret(&path) {
                left_out.push(path);
            } else {
                add.extend_from_slice(name);
                add.push(0);
            }
        }
        fed(&mut with(&["update-index", "--add", "-z", "--stdin"]), &add)?;
        let tree = line(&mut with(&["write-tree"]))?;
        // A folder that was a submodule, with another commit in it now, is
        // in no list of new files.
        let moved = output(
            self.repo
                .git()
                .args(["diff-tree", "-r", "-z", "--raw", "--no-renames", base])
                .arg(&tree),
        )?;
        let mut fields = moved.split(|b| *b == 0);
        while let (Some(modes), Some(name)) = (fields.next(), fields.next()) {
            if modes.split(|b| *b == b' ').nth(1) == Some(b"160000") {
                return Err(own_repository(&path_from_bytes(name)));
            }
        }
        Ok(State { tree, left_out })
    }
}

fn own_repository(path: &Path) -> String {
    format!(
        "{} is a Git repository of its own, whose files cannot be kept",
        path.display()
    )
}

/// A copy of a worktree's index, gone when dropped. The worktree's own
/// stays at the base, so `git diff` there shows what was done.
struct Index(PathBuf);

impl Index {
    fn copy(git_dir: &Path) -> Result<Index, String> {
        let from = git_dir.join("index");
        let copy = Index(git_dir.join(format!("crc-index-{}", super::review::new_id())));
        let wrong = |e: std::io::Error| format!("{}: {e}", from.display());
        std::fs::copy(&from, &copy.0).map_err(wrong)?;
        // Git reads a file again when it changed no earlier than the index
        // was written. With the time of the copy, a file changed in the
        // second of the checkout would pass for unchanged.
        let written = std::fs::metadata(&from)
            .and_then(|m| m.modified())
            .map_err(wrong)?;
        std::fs::File::options()
            .write(true)
            .open(&copy.0)
            .and_then(|file| file.set_modified(written))
            .map_err(wrong)?;
        Ok(copy)
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        let mut lock = self.0.clone().into_os_string();
        lock.push(".lock");
        let _ = std::fs::remove_file(lock);
    }
}

/// The commit of the ref `full` in lines of a commit and a ref.
fn commit_of(lines: &str, full: &str) -> Option<String> {
    lines.lines().find_map(|line| {
        let (commit, name) = line.split_once([' ', '\t'])?;
        (name == full).then(|| commit.to_owned())
    })
}

fn said(stderr: &[u8]) -> String {
    match String::from_utf8_lossy(stderr).trim() {
        "" => "git failed without a word".into(),
        text => text.to_owned(),
    }
}

fn output(cmd: &mut Command) -> Result<Vec<u8>, String> {
    let out = cmd.output().map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(said(&out.stderr))
    }
}

fn line(cmd: &mut Command) -> Result<String, String> {
    let out = output(cmd)?;
    Ok(String::from_utf8_lossy(&out).trim_end().to_owned())
}

fn fed(cmd: &mut Command, input: &[u8]) -> Result<(), String> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    // It reads all of it before it says anything, or fails and says why.
    let wrote = child
        .stdin
        .take()
        .map_or(Ok(()), |mut pipe| pipe.write_all(input));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(said(&out.stderr));
    }
    wrote.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::TempTree;

    /// A checkout as it is: its commit, and what it has in no commit, which
    /// changes with each change, a file changed twice too, and nothing of it
    /// written.
    #[test]
    fn a_checkout_as_it_is_changes_with_each_change_and_is_not_written() {
        let fixture = Fixture::new("snapshot-as-it-is");
        let dir = fixture.dir();
        let index = dir.join(".git/index");
        let index_before = std::fs::read(&index).unwrap();
        let (head, clean) = as_it_is(&dir).unwrap();
        assert_eq!(head, fixture.base);
        assert_eq!(clean, "");
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        let (_, once) = as_it_is(&dir).unwrap();
        assert_ne!(once, "");
        assert_eq!(as_it_is(&dir).unwrap().1, once);
        std::fs::write(dir.join("a.txt"), "changed again\n").unwrap();
        let (_, twice) = as_it_is(&dir).unwrap();
        assert_ne!(twice, once);
        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        let (_, more) = as_it_is(&dir).unwrap();
        assert_ne!(more, twice);
        // Ignored, it is not looked at.
        std::fs::create_dir_all(dir.join("out")).unwrap();
        std::fs::write(dir.join("out/built"), "x").unwrap();
        assert_eq!(as_it_is(&dir).unwrap().1, more);
        assert_eq!(std::fs::read(&index).unwrap(), index_before);
        for args in [&["add", "."][..], &["commit", "-qm", "two"]] {
            output(git::command(&dir).args(args)).expect("git");
        }
        let (moved, none) = as_it_is(&dir).unwrap();
        assert_ne!(moved, head);
        assert_eq!(none, "");
    }

    /// A repository with one commit, a folder for worktrees beside it, and
    /// that commit.
    struct Fixture {
        temp: TempTree,
        repo: Repo,
        base: String,
    }

    impl Fixture {
        fn new(name: &str) -> Fixture {
            let temp = TempTree::new(
                name,
                &[
                    ("repo/a.txt", "one\ntwo\nthree\nfour\nfive\n"),
                    ("repo/b.txt", "bee\n"),
                    ("repo/.gitignore", "out/\n"),
                ],
            );
            let dir = temp.0.join("repo");
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["config", "user.name", "t"],
                &["config", "user.email", "t@t"],
                &["config", "commit.gpgsign", "false"],
                // What this machine ignores is not part of the test.
                &["config", "core.excludesFile", "/dev/null"],
                &["add", "."],
                &["commit", "-qm", "one"],
            ] {
                output(git::command(&dir).args(args)).expect("git");
            }
            let repo = Repo::at(&dir).expect("repo");
            let base = repo.commit_at(&dir, "HEAD").expect("base");
            Fixture { temp, repo, base }
        }

        fn dir(&self) -> PathBuf {
            self.temp.0.join("repo")
        }

        fn add(&self, name: &str) -> Tree {
            self.repo
                .add(&self.temp.0.join(name), &self.base, &self.base)
                .expect("worktree")
        }

        fn kept(&self, tree: &Tree, name: &str) -> String {
            let state = tree.state(&self.base).expect("state");
            self.repo
                .keep("r1", name, &state.tree, &self.base)
                .expect("keep")
        }

        fn names(&self, commit: &str) -> Vec<(char, String)> {
            self.repo
                .changed(&self.base, commit)
                .expect("changed")
                .into_iter()
                .map(|c| (c.kind, c.path.to_string_lossy().into_owned()))
                .collect()
        }
    }

    fn write(tree: &Tree, name: &str, text: &str) {
        let at = tree.path().join(name);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, text).unwrap();
    }

    #[test]
    fn a_worktree_starts_at_its_commit_whatever_the_checkout_does() {
        let f = Fixture::new("snap-base");
        std::fs::write(f.dir().join("a.txt"), "later\n").unwrap();
        output(git::command(&f.dir()).args(["commit", "-qam", "later"])).unwrap();
        std::fs::write(f.dir().join("b.txt"), "not committed\n").unwrap();
        let tree = f.add("t");
        let a = std::fs::read_to_string(tree.path().join("a.txt")).unwrap();
        assert!(a.starts_with("one\n"));
        let b = std::fs::read_to_string(tree.path().join("b.txt")).unwrap();
        assert_eq!(b, "bee\n");
        let branches = output(git::command(&f.dir()).args(["branch", "--format=%(refname)"]));
        let branches = String::from_utf8(branches.unwrap()).unwrap();
        assert!(!branches.contains("flow"), "{branches}");
        assert!(f.repo.add(tree.path(), &f.base, &f.base).is_err());
    }

    #[test]
    fn every_change_gives_another_tree_and_undoing_it_the_same() {
        let f = Fixture::new("snap-states");
        let tree = f.add("t");
        let at = || tree.state(&f.base).unwrap().tree;
        let first = at();
        assert!(f.repo.changed(&f.base, &first).unwrap().is_empty());
        let mut seen = vec![first.clone()];
        let mut other = |what: &str| {
            let now = at();
            assert!(!seen.contains(&now), "{what}");
            seen.push(now);
        };
        // The same length in the same second: only reading it tells.
        write(&tree, "b.txt", "BEE\n");
        other("changed");
        write(&tree, "new/c.txt", "sea\n");
        other("added");
        std::fs::remove_file(tree.path().join("a.txt")).unwrap();
        other("deleted");
        std::fs::create_dir(tree.path().join("a.txt")).unwrap();
        write(&tree, "a.txt/inside", "x\n");
        other("a folder where a file was");
        std::os::unix::fs::symlink("/etc/hosts", tree.path().join("link")).unwrap();
        other("a link");
        {
            use std::os::unix::fs::PermissionsExt;
            let run = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(tree.path().join("b.txt"), run).unwrap();
        }
        other("made executable");
        let last = at();
        write(&tree, "out/built", "ignored\n");
        assert_eq!(at(), last);

        std::fs::remove_dir_all(tree.path().join("a.txt")).unwrap();
        std::fs::remove_dir_all(tree.path().join("new")).unwrap();
        std::fs::remove_file(tree.path().join("link")).unwrap();
        output(tree.git(&f.base).args(["restore", "--", "."])).unwrap();
        assert_eq!(at(), first);
        let left = std::fs::read_dir(&tree.git_dir).unwrap().flatten();
        let left: Vec<_> = left.map(|e| e.file_name()).collect();
        assert!(
            !left
                .iter()
                .any(|n| n.to_string_lossy().starts_with("crc-index"))
        );
    }

    #[test]
    fn clean_worktrees_restore_the_proposal_without_ignored_files() {
        let f = Fixture::new("clean-check");
        let builder = f.add("builder");
        write(&builder, "out/result", "stale");
        write(&builder, "new.txt", "proposed");
        let commit = f.kept(&builder, "build");
        for attempt in ["first", "retry"] {
            let check = f
                .repo
                .add(&f.temp.0.join(attempt), &f.base, &commit)
                .unwrap();
            assert_eq!(
                check.state(&f.base).unwrap().tree,
                f.repo.tree_of(&commit).unwrap()
            );
            assert!(!check.path().join("out/result").exists());
            assert_eq!(
                std::fs::read(check.path().join("new.txt")).unwrap(),
                b"proposed"
            );
            write(&check, "out/result", "different");
        }
        assert_eq!(
            std::fs::read(builder.path().join("out/result")).unwrap(),
            b"stale"
        );
    }

    #[test]
    fn a_snapshot_comes_back_in_another_worktree() {
        let f = Fixture::new("snap-back");
        let tree = f.add("t");
        write(&tree, "a.txt", "changed\n");
        write(&tree, "new/c.txt", "sea\n");
        std::fs::remove_file(tree.path().join("b.txt")).unwrap();
        let commit = f.kept(&tree, "build");
        let want = [
            ('M', "a.txt".to_owned()),
            ('D', "b.txt".into()),
            ('A', "new/c.txt".into()),
        ];
        assert_eq!(f.names(&commit), want);
        // As a patch, between trees as well as commits, and cut at a line.
        let tree_id = f.repo.tree_of(&commit).unwrap();
        let base_tree = f.repo.tree_of(&f.base).unwrap();
        let (patch, cut) = f.repo.patch(&base_tree, &tree_id, 1 << 20).unwrap();
        assert!(!cut);
        assert_eq!(patch.matches("diff --git ").count(), 3, "{patch}");
        assert!(patch.contains("-one\n") && patch.contains("+changed\n"));
        let (short, cut) = f.repo.patch(&f.base, &commit, 60).unwrap();
        assert!(
            cut && short.len() <= 60 && short.ends_with('\n'),
            "{short:?}"
        );
        assert!(patch.starts_with(&short));
        // The index there was left alone: the work shows as work.
        let status = output(tree.git(&f.base).args(["status", "--porcelain"])).unwrap();
        assert_eq!(
            String::from_utf8(status).unwrap(),
            " M a.txt\n D b.txt\n?? new/\n"
        );

        let again = f
            .repo
            .add(&f.temp.0.join("again"), &f.base, &commit)
            .unwrap();
        assert_eq!(again.state(&f.base), tree.state(&f.base));
        assert!(!again.path().join("b.txt").exists());

        f.repo.remove(tree.path()).unwrap();
        assert!(!tree.path().exists());
        f.repo.forget("r1").unwrap();
        assert_eq!(f.repo.ask(&["for-each-ref", REFS]).unwrap(), "");
        // The user's own checkout is not for removing.
        assert!(f.repo.remove(&f.dir()).is_err());
        assert!(f.dir().join("a.txt").exists());
    }

    #[test]
    fn a_new_credential_is_left_out_and_named() {
        let f = Fixture::new("snap-secret");
        let tree = f.add("t");
        let clean = tree.state(&f.base).unwrap();
        write(&tree, "conf/.env", "TOKEN=1\n");
        write(&tree, "key.pem", "x\n");
        let state = tree.state(&f.base).unwrap();
        assert_eq!(state.tree, clean.tree);
        assert_eq!(
            state.left_out,
            [PathBuf::from("conf/.env"), PathBuf::from("key.pem")]
        );
    }

    #[test]
    fn nothing_the_worktree_holds_is_run() {
        let f = Fixture::new("snap-trust");
        let tree = f.add("t");
        let ran = f.temp.0.join("ran");
        let script = f.temp.0.join("script");
        std::fs::write(&script, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // A repository whose settings run it, in place of the worktree's.
        let evil = f.temp.0.join("evil");
        std::fs::create_dir(&evil).unwrap();
        output(git::command(&evil).args(["init", "-q"])).unwrap();
        for (key, value) in [("core.fsmonitor", &script), ("filter.x.clean", &script)] {
            output(git::command(&evil).args(["config", key]).arg(value)).unwrap();
        }
        write(&tree, ".gitattributes", "* filter=x\n");
        write(&tree, "a.txt", "work\n");
        let named = format!("gitdir: {}\n", evil.join(".git").display());
        std::fs::write(tree.path().join(".git"), named).unwrap();
        let commit = f.kept(&tree, "build");
        assert_eq!(f.names(&commit).len(), 2);
        assert!(!ran.exists());

        // A hook of the repository does not run for crc's own worktrees.
        let hook = f.repo.common.join("hooks/post-checkout");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::copy(&script, hook).unwrap();
        f.add("u");
        assert!(!ran.exists());
    }

    #[test]
    fn no_program_the_persons_settings_name_runs_on_the_worktrees_say() {
        let f = Fixture::new("snap-attributes");
        let ran = f.temp.0.join("ran");
        let script = f.temp.0.join("script");
        let text = format!("#!/bin/sh\ntouch '{}'\ncat \"$@\"\n", ran.display());
        std::fs::write(&script, text).unwrap();
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        // Programs the person's own settings define, as Git LFS does.
        for key in ["filter.x.clean", "filter.x.smudge", "diff.x.textconv"] {
            output(git::command(&f.dir()).args(["config", key]).arg(&script)).unwrap();
        }
        let tree = f.add("t");
        write(&tree, ".gitattributes", "* filter=x diff=x\n");
        write(&tree, "a.txt", "work\n");
        let commit = f.kept(&tree, "build");
        assert_eq!(f.names(&commit).len(), 2);
        f.repo.patch(&f.base, &commit, 1 << 20).unwrap();
        f.repo.additions(&f.base, &commit).unwrap();
        let again = f.repo.add(&f.temp.0.join("u"), &f.base, &commit).unwrap();
        let a = std::fs::read_to_string(again.path().join("a.txt")).unwrap();
        assert_eq!(a, "work\n");
        assert!(!ran.exists());
    }

    #[test]
    fn a_repository_inside_is_an_error() {
        let f = Fixture::new("snap-nested");
        let tree = f.add("t");
        write(&tree, "inner/x", "x\n");
        output(git::command(&tree.path().join("inner")).args(["init", "-q"])).unwrap();
        let why = tree.state(&f.base).unwrap_err();
        assert!(why.contains("inner"), "{why}");
    }

    #[test]
    fn two_snapshots_are_put_together_or_their_conflicts_named() {
        let f = Fixture::new("snap-merge");
        let (one, two, three) = (f.add("one"), f.add("two"), f.add("three"));
        write(&one, "a.txt", "ONE\ntwo\nthree\nfour\nfive\n");
        write(&two, "a.txt", "one\ntwo\nthree\nfour\nFIVE\n");
        write(&two, "new.txt", "new\n");
        write(&three, "a.txt", "uno\ntwo\nthree\nfour\nfive\n");
        let (a, b, c) = (f.kept(&one, "a"), f.kept(&two, "b"), f.kept(&three, "c"));
        let Merged::Clean(tree) = f.repo.merge(&a, &b).unwrap() else {
            panic!("a conflict");
        };
        let text = f.repo.ask(&["show", &format!("{tree}:a.txt")]).unwrap();
        assert_eq!(text, "ONE\ntwo\nthree\nfour\nFIVE");
        assert_eq!(f.repo.changed(&f.base, &tree).unwrap().len(), 2);
        assert_eq!(
            f.repo.merge(&a, &c).unwrap(),
            Merged::Conflicts(vec!["a.txt".into()])
        );
        assert!(f.repo.merge(&a, "no-such").is_err());
        let a = std::fs::read_to_string(f.dir().join("a.txt")).unwrap();
        assert!(a.starts_with("one\n"));
    }

    #[test]
    fn one_at_a_time() {
        let f = Fixture::new("snap-lock");
        let held = f.repo.lock(Duration::ZERO).unwrap();
        let tree = f.add("t");
        // The same repository, seen from another of its worktrees.
        let same = Repo::at(tree.path()).unwrap();
        assert_eq!(same, f.repo);
        assert!(same.lock(Duration::from_millis(60)).is_err());
        drop(held);
        // A process another test starts has the file for a moment too.
        same.lock(Duration::from_secs(5)).unwrap();
    }
}
