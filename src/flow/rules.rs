//! What a repository tells the agents that work in it: its `AGENTS.md` and
//! `CLAUDE.md`, and the files they name.
//!
//! They are read from the commit a run began from and put in the prompt, the
//! same for every provider. An agent can write to the ones in its worktree,
//! and the next one would do what it wrote there.
//!
//! The other repositories of a project an agent may read are named before
//! all of it.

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

/// `prompt` after the other repositories of the project, each by its name
/// and where it is: the agent works in a worktree of its own, so only a
/// whole path leads there. As it is without any.
pub fn besides(prompt: &str, context: &[PathBuf]) -> String {
    if context.is_empty() {
        return prompt.to_owned();
    }
    let mut out =
        "Other repositories of this project, which you may read but not change:\n".to_owned();
    for folder in context {
        let name = folder.file_name().unwrap_or(folder.as_os_str());
        out += &format!("- {}: {}\n", name.to_string_lossy(), folder.display());
    }
    out + "\n" + prompt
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
    fn the_other_repositories_come_before_the_task() {
        assert_eq!(besides("Do it", &[]), "Do it");
        let context = [PathBuf::from("/p/api"), PathBuf::from("/p/infra")];
        assert_eq!(
            besides("Do it", &context),
            "Other repositories of this project, which you may read but not change:\n\
             - api: /p/api\n- infra: /p/infra\n\nDo it"
        );
    }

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
