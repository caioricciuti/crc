//! What an agent says it does while it works: the commands it runs and the
//! files it reads and edits, in the order it reports them.
//!
//! It is the agent's program that says so, and it can leave things out: Codex
//! says nothing of a command it was refused. So this is for a person to
//! follow along and never counts as proof of anything. What commands printed
//! is not in it, credentials are taken out, and it goes after a week with
//! the other logs.

use super::redact;
use crate::json::{self, Value};
use crate::provider::Event;
use std::io::Write;
use std::path::{Path, PathBuf};

/// The most that is kept of one command.
const ABOUT: usize = 2 * 1024;

/// The most that is kept of one attempt.
const ALL: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Act {
    /// As its program calls it: `Bash`, `Edit`, `command_execution`.
    pub tool: String,
    /// The command or the file.
    pub about: Option<String>,
    /// `None` while it works, and when it was stopped in it.
    pub end: Option<End>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct End {
    pub failed: bool,
    pub code: Option<i32>,
}

/// Writes the list of one attempt, a line for each thing that happens, so it
/// can be read while the agent works.
pub struct Writer {
    path: PathBuf,
    file: Option<std::fs::File>,
    /// The worktree, whose name says nothing to anyone.
    tree: String,
    known: Vec<String>,
    /// What the program calls each act that has begun, in order.
    ids: Vec<String>,
    left: usize,
}

impl Writer {
    /// For an agent that works in `tree` and was given the credentials
    /// `known`.
    pub fn new(path: &Path, tree: &Path, known: &[String]) -> Writer {
        Writer {
            path: path.to_owned(),
            file: None,
            tree: format!("{}/", tree.display()),
            known: known.to_vec(),
            ids: Vec::new(),
            left: ALL,
        }
    }

    pub fn take(&mut self, event: &Event) {
        let line = match event {
            Event::ToolStarted { id, name, about } => {
                self.ids.push(id.clone());
                let mut members = vec![("tool", json::string(&self.clean(name)))];
                if let Some(about) = about {
                    members.push(("about", json::string(&self.clean(about))));
                }
                members
            }
            Event::ToolEnded { id, failed, code } => {
                let Some(n) = self.ids.iter().rposition(|known| known == id) else {
                    return;
                };
                let mut members =
                    vec![("ended", json::number(n)), ("failed", Value::Bool(*failed))];
                if let Some(code) = code {
                    members.push(("code", json::number(*code)));
                }
                members
            }
            _ => return,
        };
        let line = line.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
        let line = json::compact(&Value::Object(line)) + "\n";
        if line.len() > self.left {
            // Nor anything shorter after it: the numbers would be off.
            self.left = 0;
            return;
        }
        self.left -= line.len();
        // A run is not worse for a list that could not be written.
        if self.file.is_none() {
            self.file = create(&self.path).ok();
        }
        if let Some(file) = &mut self.file {
            let _ = file.write_all(line.as_bytes());
        }
    }

    /// Cleaned before it is cut: half a credential has no form to know it by.
    fn clean(&self, text: &str) -> String {
        let mut text = redact::clean(text, &self.known).replace(&self.tree, "");
        if text.len() > ABOUT {
            text.truncate(text.floor_char_boundary(ABOUT));
            text.push('\u{2026}');
        }
        text
    }
}

/// An empty file at `path`, private to the user, in a folder that is too.
pub fn create(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    std::fs::File::options()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
}

/// The list at `path`, `None` when there is none. A line that is not whole
/// is one being written.
pub fn read(path: &Path) -> Option<Vec<Act>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut acts: Vec<Act> = Vec::new();
    for line in text.lines() {
        let Ok(line) = json::parse(line) else {
            continue;
        };
        let word = |name: &str| Some(line.get(name)?.as_str()?.to_owned());
        if let Some(tool) = word("tool") {
            acts.push(Act {
                tool,
                about: word("about"),
                end: None,
            });
        } else if let Some(n) = line.get("ended").and_then(Value::as_u64)
            && let Some(act) = acts.get_mut(n as usize)
        {
            let code = line.get("code").and_then(Value::as_i64);
            act.end = Some(End {
                failed: line.get("failed").and_then(Value::as_bool) == Some(true),
                code: code.and_then(|code| i32::try_from(code).ok()),
            });
        }
    }
    Some(acts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(id: &str, about: &str) -> Event {
        Event::ToolStarted {
            id: id.into(),
            name: "Bash".into(),
            about: Some(about.into()),
        }
    }

    #[test]
    fn it_reads_back_clean_and_in_order() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("crc-acts-{}", std::process::id()));
        let path = dir.join("logs/a-0-1.acts");
        let tree = Path::new("/work/tree");
        let mut writer = Writer::new(&path, tree, &["hunter22".to_owned()]);
        assert_eq!(read(&path), None);
        let token = "ghp_".to_owned() + &"a1B2".repeat(9);
        writer.take(&started("1", "cat /work/tree/src/a.rs"));
        writer.take(&started("2", &format!("x {token} hunter22")));
        writer.take(&started(
            "3",
            &format!("{} {token}", "y".repeat(ABOUT - 10)),
        ));
        let ended = |id: &str, failed, code| Event::ToolEnded {
            id: id.into(),
            failed,
            code,
        };
        writer.take(&ended("2", true, Some(2)));
        writer.take(&ended("nobody", false, None));
        writer.take(&Event::Text("not kept".into()));
        writer.take(&ended("1", false, None));
        // Being written just now.
        std::fs::File::options()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"tool\":\"Re")
            .unwrap();
        let acts = read(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();

        // Far more than is kept, and what is kept still fits together.
        let mut writer = Writer::new(&path, tree, &[]);
        for n in 0..2000 {
            writer.take(&started(&n.to_string(), &"z".repeat(ABOUT)));
            writer.take(&ended(&n.to_string(), n % 2 == 1, None));
        }
        let size = std::fs::metadata(&path).unwrap().len();
        let many = read(&path).unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        let about: Vec<&str> = acts.iter().filter_map(|a| a.about.as_deref()).collect();
        assert_eq!(about[..2], ["cat src/a.rs", "x [removed] [removed]"]);
        assert_eq!(about.len(), 3);
        assert!(!text.contains("ghp_") && !text.contains("not kept"));
        let end = |failed, code| Some(End { failed, code });
        let ends: Vec<Option<End>> = acts.iter().map(|a| a.end).collect();
        assert_eq!(ends, [end(false, None), end(true, Some(2)), None]);
        assert_eq!(mode & 0o777, 0o600);
        assert!(size <= ALL as u64 && many.len() > 400, "{}", many.len());
        for (n, act) in many.iter().enumerate().take(many.len() - 1) {
            assert_eq!(act.end, end(n % 2 == 1, None), "{n}");
        }
    }
}
