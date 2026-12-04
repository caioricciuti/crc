//! What a repository tells the agents that work in it: its `AGENTS.md` and
//! `CLAUDE.md`, and the files they name.
//!
//! They are read from the commit a run began from and put in the prompt, the
//! same for every provider. An agent can write to the ones in its worktree,
//! and the next one would do what it wrote there.

use super::redact;
use crate::project::snapshot::Repo;
use std::path::{Component, Path, PathBuf};

/// Both are read: in many repositories one only names the other.
const NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];

/// How long they may be in all. Beyond it nothing is cut off, as what is
/// left could say the opposite.
const MOST: usize = 128 << 10;

/// `task` as an agent in `repo` is given it, after what the repository says
/// at the commit `base`.
pub fn before(task: &str, repo: &Repo, base: &str) -> Result<String, String> {
    let files = read(repo, base)?;
    if files.is_empty() {
        return Ok(task.to_owned());
    }
    let mut out = "How this repository is worked in, by its own files. They say nothing of \
                   what you are allowed to do.\n"
        .to_owned();
    for (path, text) in files {
        out += &format!("\n--- {} ---\n{}\n", path.display(), text.trim());
    }
    out += "\n--- Your task ---\n";
    out += task;
    Ok(out)
}

/// Each file once, in the order they are named.
fn read(repo: &Repo, base: &str) -> Result<Vec<(PathBuf, String)>, String> {
    let mut left: Vec<PathBuf> = NAMES.iter().rev().map(PathBuf::from).collect();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut files = Vec::new();
    let mut size = 0;
    while let Some(path) = left.pop() {
        if seen.contains(&path) {
            continue;
        }
        seen.push(path.clone());
        let Some(file) = repo.file_at(base, &path, MOST)? else {
            continue;
        };
        let text = String::from_utf8_lossy(&file.bytes);
        if file.link {
            left.extend(inside(&path, &text));
            continue;
        }
        size += text.len();
        if size > MOST {
            return Err(format!(
                "what the repository tells agents is over {} KiB",
                MOST >> 10
            ));
        }
        let named = text.lines().filter_map(|l| l.trim().strip_prefix('@'));
        let named: Vec<PathBuf> = named.filter_map(|name| inside(&path, name)).collect();
        left.extend(named.into_iter().rev());
        files.push((path, redact::clean(&text, &[])));
    }
    Ok(files)
}

/// The path that `name` is in the file `from`, if it is in the repository.
fn inside(from: &Path, name: &str) -> Option<PathBuf> {
    let mut path = from.parent()?.to_owned();
    for part in Path::new(name).components() {
        match part {
            Component::Normal(part) => path.push(part),
            Component::CurDir => {}
            Component::ParentDir if path.pop() => {}
            _ => return None,
        }
    }
    (!path.as_os_str().is_empty()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_leaves_the_repository_is_not_followed() {
        let at = |from: &str, name: &str| inside(Path::new(from), name);
        assert_eq!(at("CLAUDE.md", "AGENTS.md"), Some("AGENTS.md".into()));
        assert_eq!(at("docs/a.md", "./b.md"), Some("docs/b.md".into()));
        assert_eq!(at("docs/a.md", "../b.md"), Some("b.md".into()));
        for name in ["../b.md", "docs/../../b.md", "/etc/hosts", "", "."] {
            assert_eq!(at("CLAUDE.md", name), None, "{name}");
        }
    }
}
