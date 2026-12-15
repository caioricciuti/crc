//! Optional, read-only view. No logs, credentials, command arguments,
//! approval requests or actions are serialized. Diff text is source code.
use crate::flow::api;
use crate::json::{self, Value};
use crate::project::git::DiffKind;
use std::path::Path;

fn short(text: &str, limit: usize) -> Value {
    json::string(&text.chars().take(limit).collect::<String>())
}

fn preview(changes: &api::Changes) -> (String, bool) {
    let mut text = String::new();
    let mut cut = changes.more_files > 0 || changes.more_lines > 0;
    for file in &changes.files {
        if text.len() + file.path.len() + 8 > 65536 {
            cut = true;
            break;
        }
        text.push_str(&format!("\n{} {}\n", file.kind, file.path));
        for line in &file.lines {
            if text.len() + line.text.len() + 2 > 65536 {
                return (text, true);
            }
            text.push(match line.kind {
                DiffKind::Added => '+',
                DiffKind::Removed => '-',
                _ => ' ',
            });
            text.push_str(&line.text);
            text.push('\n');
        }
    }
    (text, cut)
}

fn read(dir: &Path, id: Option<&str>) -> Result<Value, String> {
    let rows = api::rows(dir)?;
    let Some(id) = id else {
        let list = rows
            .iter()
            .take(40)
            .map(|row| {
                json::object([
                    ("id", json::string(&row.id)),
                    ("place", short(&row.place, 80)),
                    ("title", short(&row.title, 160)),
                    ("status", json::string(row.standing.word())),
                ])
            })
            .collect();
        return Ok(json::object([("runs", Value::Array(list))]));
    };
    // Only a listed id may reach the page reader.
    if !rows.iter().take(40).any(|row| row.id == id) {
        return Err("unavailable".into());
    }
    let page = api::page(dir, id, None)?;
    let steps = page
        .steps
        .iter()
        .rev()
        .take(80)
        .rev()
        .map(|step| {
            json::object([
                ("name", short(&step.key.to_string(), 100)),
                ("status", json::string(step.status.word())),
            ])
        })
        .collect();
    let (diff, cut) = match page.gate.as_ref().and_then(|gate| gate.changes.as_ref()) {
        Some(Ok(changes)) => preview(changes),
        Some(Err(_)) => ("Diff unavailable".into(), false),
        None => (String::new(), false),
    };
    let detail = json::object([
        ("id", json::string(id)),
        ("status", json::string(page.standing.word())),
        ("steps", Value::Array(steps)),
        ("diff", json::string(&diff)),
        ("cut", Value::Bool(cut)),
    ]);
    Ok(json::object([("run", detail)]))
}

pub(super) fn answer(dir: &Path, id: Option<&str>) -> Value {
    read(dir, id).unwrap_or_else(|_| json::object([("runError", Value::Bool(true))]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_flows_require_a_listed_run_and_bound_the_preview() {
        let dir = std::env::temp_dir().join(crate::project::review::new_id());
        assert_eq!(
            answer(&dir, Some("../other")).get("runError"),
            Some(&Value::Bool(true))
        );
        assert!(!dir.exists());
        let changes = api::Changes {
            files: vec![api::Changed {
                path: "a".repeat(65536),
                kind: 'A',
                lines: vec![],
                added: 0,
                removed: 0,
            }],
            ..Default::default()
        };
        assert_eq!(preview(&changes), (String::new(), true));
    }
}
