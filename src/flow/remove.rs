//! Takes a run away: its worktrees, its snapshots and what is written of it.
//! Branches it committed to, and what it pushed, stay.
//!
//! Only when a person asks, and work that is nowhere else only when they say
//! so.

use super::def::{Git, Step, Work};
use super::runner;
use super::state::{Run, RunStatus, Status};
use super::store::{Beginning, Store};
use crate::project::snapshot::Repo;
use crate::project::worktree;
use std::path::PathBuf;

/// Why a run is still there.
#[derive(Debug, PartialEq, Eq)]
pub enum Kept {
    NotOver,
    /// What was done here is in no commit and would be gone.
    OnlyHere(Vec<String>),
    /// Its repository cannot be read, so nobody knows what would be gone.
    Unknown(String),
    Said(String),
}

impl From<String> for Kept {
    fn from(why: String) -> Kept {
        Kept::Said(why)
    }
}

/// Removes run `id`. Says which folders were left, as they are not its own
/// by what Git knows.
pub fn remove(store: &Store, id: &str, discard: bool) -> Result<Vec<PathBuf>, Kept> {
    // Before its id is part of a path.
    store.summary(id)?;
    let _run = runner::hold(store, id)?;
    let (run, beginning, _) = store.load(id)?;
    if !matches!(
        run.status(),
        RunStatus::Succeeded | RunStatus::Failed(_) | RunStatus::Cancelled
    ) {
        return Err(Kept::NotOver);
    }
    let mut left = Vec::new();
    match Repo::at(&beginning.repo) {
        Ok(repo) => {
            let _lock = repo.lock(runner::BUSY)?;
            let folders = folders(&beginning, id)?;
            if !discard {
                let only = only_here(&run, &beginning, &repo, store, id)?;
                if !only.is_empty() {
                    return Err(Kept::OnlyHere(only));
                }
            }
            for folder in folders {
                match repo.tree(&folder) {
                    Ok(_) => repo.remove(&folder)?,
                    Err(_) => left.push(folder),
                }
            }
            repo.forget(id)?;
        }
        // One on a folder made nothing in it, and the folder is not its own.
        Err(_) if discard || beginning.is_folder() => left = folders(&beginning, id)?,
        Err(why) => return Err(Kept::Unknown(why)),
    }
    let dir = store.run_dir(id);
    std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Last: until then it can be asked for again.
    store.forget(id)?;
    Ok(left)
}

/// Every folder made for the run, also one its runner was killed in making.
fn folders(beginning: &Beginning, id: &str) -> Result<Vec<PathBuf>, String> {
    let home = worktree::home(&beginning.repo).ok_or("there is no home folder")?;
    let own = worktree::run_folder(id, "");
    let entries = match std::fs::read_dir(&home) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("{}: {e}", home.display())),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("{}: {e}", home.display()))?;
        if entry.file_name().to_string_lossy().starts_with(&own) {
            found.push(entry.path());
        }
    }
    Ok(found)
}

/// The folders whose files are in no commit on a branch, by themselves or put
/// together with others.
fn only_here(
    run: &Run,
    beginning: &Beginning,
    repo: &Repo,
    store: &Store,
    id: &str,
) -> Result<Vec<String>, String> {
    let done: Vec<&Git> = run
        .places()
        .iter()
        .filter(|(_, place)| place.status == Status::Succeeded)
        .filter_map(|(key, _)| match &run.step(key)?.work {
            Work::Git(git) => Some(git),
            _ => None,
        })
        .collect();
    let mut safe: Vec<&str> = Vec::new();
    for git in &done {
        if let Git::Commit { tree, .. } = git {
            safe.push(tree);
        }
    }
    // Parts of parts too, so until there are no more.
    let mut at = 0;
    while at < safe.len() {
        for git in &done {
            if let Git::Integrate { trees, into } = git
                && into == safe[at]
            {
                safe.extend(trees.iter().map(String::as_str));
            }
        }
        at += 1;
    }
    let base = repo.tree_of(&beginning.base)?;
    let steps = run.flow().nodes.iter().flat_map(|n| n.steps());
    let mut names: Vec<&str> = steps.filter_map(Step::tree).map(|t| t.0).collect();
    names.sort_unstable();
    names.dedup();
    let mut only = Vec::new();
    for name in names {
        let was = run.tree(name).files.map_or(base.clone(), |f| f.tree);
        // Gone by hand, or not a worktree any more: what the events have.
        let folder = runner::folder(store, id, run, repo, name).ok().flatten();
        // Someone can have gone on in it since.
        let now = match &folder {
            Some(tree) => tree.state(&beginning.base)?.tree,
            None => was.clone(),
        };
        if now != base && (now != was || !safe.contains(&name)) {
            only.push(match folder {
                Some(tree) => tree.path().display().to_string(),
                None => name.to_owned(),
            });
        }
    }
    Ok(only)
}
