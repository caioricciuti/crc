//! What a run does that stays: a commit on a branch, a push, a pull request.
//!
//! Each is worked out to the last detail first, shown to a person as it is
//! written here, and done as written when they say yes. A yes is for this
//! commit, this branch and this address. When any of them is another by
//! then, nothing is done.
//!
//! Each can be asked for again after a crash: what is there already, and is
//! the same, is taken for done. Nothing is ever forced or replaced.

use super::redact;
use crate::json::{self, Value};
use crate::project::git;
use crate::project::snapshot::Repo;
use crate::project::{workspace, worktree};
use std::path::Path;
use std::process::Command;

/// How many changed files are listed, and how many lines are warned of.
const LISTED: usize = 200;
const WARNED: usize = 10;

#[derive(Clone, Debug, PartialEq)]
pub enum Deed {
    Commit {
        tree: String,
        /// Its parent.
        base: String,
        branch: String,
        message: String,
        files: Vec<String>,
        /// How many there are, when not all are listed.
        total: usize,
        /// What a person should know of them.
        warnings: Vec<String>,
    },
    Push {
        commit: String,
        branch: String,
        remote: String,
        /// Where the remote is, without a password.
        url: String,
        /// The settings that say how it is pushed to, and as whom, as
        /// [`Repo::push_settings`] has them.
        settings: String,
    },
    OpenPr {
        commit: String,
        branch: String,
        remote: String,
        /// `owner/name` on GitHub.
        repo: String,
        base: String,
        /// Whose login `gh` has.
        account: String,
        title: String,
        body: String,
    },
}

impl Deed {
    /// The commit of `tree`, the files a worktree has now, on `base`.
    pub fn commit(
        checkout: &Path,
        base: &str,
        tree: &str,
        branch: String,
        message: &str,
        left_out: &[std::path::PathBuf],
    ) -> Result<Deed, String> {
        let repo = Repo::at(checkout)?;
        let changed = repo.changed(base, tree)?;
        if changed.is_empty() {
            return Err("there is nothing to commit: no file was changed".into());
        }
        let added = repo.additions(base, tree)?;
        let markers = workspace::guard_above(checkout);
        if let Some(hit) = workspace::leak(&added, &markers) {
            return Err(format!("it is not committed: {hit}"));
        }
        let mut warnings: Vec<String> = left_out
            .iter()
            .map(|path| {
                format!(
                    "{} is not in it, as it is named like a credential",
                    line(&path.to_string_lossy())
                )
            })
            .collect();
        let odd = added.iter().filter(|a| redact::has_credential(&a.text));
        warnings.extend(
            odd.take(WARNED)
                .map(|a| format!("{}:{} looks like a credential", line(&a.path), a.line)),
        );
        let message = commit_message(&redact::clean(message, &[]));
        if message.is_empty() {
            return Err("the commit message is empty".into());
        }
        keeps_private("the message", &message, &markers)?;
        let file = |c: &git::Changed| format!("{} {}", c.kind, line(&c.path.to_string_lossy()));
        Ok(Deed::Commit {
            tree: tree.to_owned(),
            base: base.to_owned(),
            branch,
            message,
            files: changed.iter().take(LISTED).map(file).collect(),
            total: changed.len(),
            warnings,
        })
    }

    pub fn push(
        checkout: &Path,
        commit: String,
        branch: String,
        remote: String,
    ) -> Result<Deed, String> {
        let at = Repo::at(checkout)?;
        let url = redact::clean(&at.remote_url(&remote)?, &[]);
        let settings = at.push_settings(&remote)?;
        Ok(Deed::Push {
            commit,
            branch,
            remote,
            url,
            settings,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open_pr(
        checkout: &Path,
        commit: String,
        branch: String,
        remote: String,
        base: Option<&str>,
        title: &str,
        body: &str,
    ) -> Result<Deed, String> {
        let at = Repo::at(checkout)?;
        let repo = on_github(&at, &remote)?;
        let base = match base {
            Some(base) => base.to_owned(),
            None => at.default_branch(&remote).ok_or_else(|| {
                format!("nothing says what {remote}'s main branch is; name it with base")
            })?,
        };
        let title = line(title);
        if title.is_empty() {
            return Err("the title is empty".into());
        }
        let body = redact::clean(body, &[]).trim().to_owned();
        let markers = workspace::guard_above(checkout);
        keeps_private("the title", &title, &markers)?;
        keeps_private("the text", &body, &markers)?;
        Ok(Deed::OpenPr {
            commit,
            branch,
            remote,
            repo,
            base,
            account: account()?,
            title,
            body,
        })
    }

    /// All of it, as a person is asked.
    pub fn says(&self) -> String {
        let indented =
            |text: &str| -> String { text.lines().map(|l| format!("  {l}\n")).collect() };
        match self {
            Deed::Commit {
                base,
                branch,
                message,
                files,
                total,
                warnings,
                ..
            } => {
                let mut out = format!("Commit {total} file(s) on the new branch {branch}\n");
                out += &format!("from {}:\n", short(base));
                out += &indented(&files.join("\n"));
                if *total > files.len() {
                    out += &format!("  and {} more\n", total - files.len());
                }
                out += "With the message:\n";
                out += &indented(message);
                for warning in warnings {
                    out += &format!("Note: {warning}\n");
                }
                out + "The repository's commit hooks are not run."
            }
            Deed::Push {
                commit,
                branch,
                remote,
                url,
                ..
            } => format!(
                "Push commit {} to {remote} ({url})\nas the branch {branch}.\n\
                 The repository's push hooks are not run.",
                short(commit)
            ),
            Deed::OpenPr {
                commit,
                branch,
                repo,
                base,
                account,
                title,
                body,
                ..
            } => format!(
                "Open a pull request on github.com/{repo} as {account},\n\
                 for {branch} at {} into {base}.\nTitle: {title}\n{}",
                short(commit),
                indented(body).trim_end()
            ),
        }
    }

    /// Does it, if all is still as it says. What there is after.
    pub fn carry_out(&self, checkout: &Path, agent: Option<&Path>) -> Result<Value, String> {
        let at = Repo::at(checkout)?;
        match self {
            Deed::Commit {
                tree,
                base,
                branch,
                message,
                ..
            } => {
                let commit = match at.branch(branch)? {
                    Some(there) if at.is_commit_of(&there, tree, base)? => there,
                    Some(_) => {
                        return Err(format!("there is a branch {branch} with something else"));
                    }
                    None => {
                        let commit = at.commit(tree, base, message, agent)?;
                        at.new_branch(branch, &commit)?;
                        commit
                    }
                };
                Ok(json::object([
                    ("commit", json::string(&commit)),
                    ("branch", json::string(branch)),
                ]))
            }
            Deed::Push {
                commit,
                branch,
                remote,
                url,
                settings,
            } => {
                let now = at.remote_url(remote)?;
                if redact::clean(&now, &[]) != *url {
                    return Err(format!("{remote} is not at {url} any more"));
                }
                if at.push_settings(remote)? != *settings {
                    return Err(format!(
                        "Git's settings for pushing to {remote} are not what they were \
                         when it was asked"
                    ));
                }
                match at.remote_branch(&now, branch, agent)? {
                    Some(there) if there == *commit => {}
                    Some(_) => {
                        return Err(format!(
                            "{remote} has a branch {branch} with something else"
                        ));
                    }
                    None => at.push(remote, commit, branch, agent)?,
                }
                Ok(json::object([
                    ("commit", json::string(commit)),
                    ("branch", json::string(branch)),
                    ("remote", json::string(remote)),
                ]))
            }
            Deed::OpenPr {
                commit,
                branch,
                remote,
                repo,
                base,
                account: who,
                title,
                body,
            } => {
                if on_github(&at, remote)? != *repo {
                    return Err(format!("{remote} is not {repo} any more"));
                }
                let there = at.remote_branch(&at.remote_url(remote)?, branch, agent)?;
                if there.as_ref() != Some(commit) {
                    return Err(format!("{branch} is not at {} on {remote}", short(commit)));
                }
                let now = account()?;
                if now != *who {
                    return Err(format!("gh is signed in as {now} now, not {who}"));
                }
                let url = match opened(repo, branch)? {
                    Some(url) => url,
                    None => {
                        let args = [
                            "pr", "create", "--repo", repo, "--head", branch, "--base", base,
                            "--title", title, "--body", body,
                        ];
                        let said = gh(&args)?;
                        said.lines().last().unwrap_or_default().to_owned()
                    }
                };
                if !url.starts_with("https://") {
                    return Err("gh did not say where the pull request is".into());
                }
                Ok(json::object([("url", json::string(&url))]))
            }
        }
    }

    pub fn write(&self) -> Value {
        let list = |items: &[String]| Value::Array(items.iter().map(|i| json::string(i)).collect());
        match self {
            Deed::Commit {
                tree,
                base,
                branch,
                message,
                files,
                total,
                warnings,
            } => json::object([
                ("do", json::string("commit")),
                ("tree", json::string(tree)),
                ("base", json::string(base)),
                ("branch", json::string(branch)),
                ("message", json::string(message)),
                ("files", list(files)),
                ("total", json::number(total)),
                ("warnings", list(warnings)),
            ]),
            Deed::Push {
                commit,
                branch,
                remote,
                url,
                settings,
            } => json::object([
                ("do", json::string("push")),
                ("commit", json::string(commit)),
                ("branch", json::string(branch)),
                ("remote", json::string(remote)),
                ("url", json::string(url)),
                ("settings", json::string(settings)),
            ]),
            Deed::OpenPr {
                commit,
                branch,
                remote,
                repo,
                base,
                account,
                title,
                body,
            } => json::object([
                ("do", json::string("open-pr")),
                ("commit", json::string(commit)),
                ("branch", json::string(branch)),
                ("remote", json::string(remote)),
                ("repo", json::string(repo)),
                ("base", json::string(base)),
                ("account", json::string(account)),
                ("title", json::string(title)),
                ("body", json::string(body)),
            ]),
        }
    }

    /// `None` for one that is not whole: half of what was approved is
    /// something else.
    pub fn read(value: &Value) -> Option<Deed> {
        let text = |name: &str| Some(value.get(name)?.as_str()?.to_owned());
        let list = |name: &str| -> Option<Vec<String>> {
            let items = value.get(name)?.as_array()?.iter();
            items.map(|i| Some(i.as_str()?.to_owned())).collect()
        };
        Some(match value.get("do")?.as_str()? {
            "commit" => Deed::Commit {
                tree: text("tree")?,
                base: text("base")?,
                branch: text("branch")?,
                message: text("message")?,
                files: list("files")?,
                total: value.get("total")?.as_u64()? as usize,
                warnings: list("warnings")?,
            },
            "push" => Deed::Push {
                commit: text("commit")?,
                branch: text("branch")?,
                remote: text("remote")?,
                url: text("url")?,
                settings: text("settings")?,
            },
            "open-pr" => Deed::OpenPr {
                commit: text("commit")?,
                branch: text("branch")?,
                remote: text("remote")?,
                repo: text("repo")?,
                base: text("base")?,
                account: text("account")?,
                title: text("title")?,
                body: text("body")?,
            },
            _ => return None,
        })
    }
}

/// The longest subject a commit has, as Git's tools show it whole.
const SUBJECT: usize = 72;
/// The longest the words of a branch's name are.
const SLUG: usize = 40;

/// `text` as the message of a commit: its first line that says anything is
/// the subject, without a list's mark or a colon at its end, and the rest is
/// the body after one empty line. A subject too long is cut at a word, and
/// the whole line goes first in the body.
pub fn commit_message(text: &str) -> String {
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let Some(first) = lines.iter().position(|l| !l.trim().is_empty()) else {
        return String::new();
    };
    let whole = lines[first].trim();
    let bare = (whole
        .strip_prefix("- ")
        .or_else(|| whole.strip_prefix("* ")))
    .unwrap_or(whole)
    .trim_end_matches(':')
    .trim();
    let bare = if bare.is_empty() { whole } else { bare };
    let mut rest = &lines[first + 1..];
    let gap = rest.first().is_some_and(|l| l.trim().is_empty());
    while rest.first().is_some_and(|l| l.trim().is_empty()) {
        rest = &rest[1..];
    }
    let rest = rest.join("\n");
    let (subject, body) = match bare.chars().count() > SUBJECT {
        false => (bare.to_owned(), rest),
        true => {
            let at = |n: usize| bare.char_indices().nth(n).map_or(bare.len(), |(at, _)| at);
            // The subject and its mark are at most as long as one may be.
            let cut = bare[..at(SUBJECT)].rfind(' ').unwrap_or(at(SUBJECT - 1));
            let subject = format!("{}\u{2026}", bare[..cut].trim_end());
            let body = match (rest.is_empty(), gap) {
                (true, _) => whole.to_owned(),
                (false, true) => format!("{whole}\n\n{rest}"),
                (false, false) => format!("{whole}\n{rest}"),
            };
            (subject, body)
        }
    };
    match body.is_empty() {
        true => subject,
        false => format!("{subject}\n\n{body}"),
    }
}

/// The new branch of a commit of run `run`: the subject of its `message`
/// in a few words, and a mark of the run, so that two runs with the same
/// subject do not meet.
pub fn branch_name(message: &str, run: &str) -> String {
    let subject = message.lines().next().unwrap_or_default();
    let mut slug = String::new();
    for c in subject.chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    if slug.len() > SLUG {
        // At a word's end, when there is one to cut at.
        let at_end = slug.as_bytes()[SLUG] == b'-';
        slug.truncate(SLUG);
        if !at_end && let Some(at) = slug.rfind('-') {
            slug.truncate(at);
        }
    }
    let slug = match slug.trim_end_matches('-') {
        "" => "change",
        slug => slug,
    };
    // FNV-1a: the run's id begins with its time, which is the same for
    // the runs of a quarter of an hour.
    let hash = (run.bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |hash, b| {
        (hash ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("flow/{slug}-{:06x}", hash >> 40)
}

/// `text` cleaned, on one line.
fn line(text: &str) -> String {
    let text = redact::clean(text, &[]).replace(['\n', '\t'], " ");
    text.trim().to_owned()
}

/// What an agent wrote for others to read has no more in it than a file may.
fn keeps_private(what: &str, text: &str, markers: &[String]) -> Result<(), String> {
    match markers.iter().find(|m| text.contains(m.as_str())) {
        Some(marker) => Err(format!("{what} mentions \u{201c}{marker}\u{201d}")),
        None => Ok(()),
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn on_github(repo: &Repo, remote: &str) -> Result<String, String> {
    worktree::github_repo(&repo.remote_name(remote)?)
        .ok_or_else(|| format!("{remote} is not a repository on github.com"))
}

/// Who `gh` acts as. It can be signed in as several, and picks one itself.
fn account() -> Result<String, String> {
    let login = gh(&["api", "user", "--jq", ".login"])?;
    match login.is_empty() {
        true => Err("gh did not say who is signed in".into()),
        false => Ok(login),
    }
}

/// The pull request of `branch` in `repo`, whatever became of it since:
/// one closed or merged is the one asked for all the same, and another
/// would be the same twice. Not one of a fork's branch of that name, which
/// anyone could open.
fn opened(repo: &str, branch: &str) -> Result<Option<String>, String> {
    let said = gh(&[
        "pr",
        "list",
        "--repo",
        repo,
        "--head",
        branch,
        "--state",
        "all",
        "--json",
        "url,headRefName,isCrossRepository",
    ])?;
    let list = json::parse(&said).map_err(|e| format!("gh's list of pull requests: {e}"))?;
    let list = list.as_array().ok_or("gh gave no list")?;
    let ours = list.iter().find(|pr| {
        pr.get("isCrossRepository").and_then(Value::as_bool) == Some(false)
            && pr.get("headRefName").and_then(Value::as_str) == Some(branch)
    });
    Ok(ours.and_then(|pr| Some(pr.get("url")?.as_str()?.to_owned())))
}

/// `gh` with the login it has, never asking anything.
fn gh(args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(crate::provider::installed("gh")?);
    // Away from any checkout, so none but what it is told is taken for it.
    command
        .args(args)
        .env("GH_PROMPT_DISABLED", "1")
        .env("NO_COLOR", "1")
        .current_dir("/");
    let ended = git::bounded(&mut command, None, "gh")?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if ended.status.success() {
        return Ok(text(&ended.stdout));
    }
    let said = text(&ended.stderr);
    Err(format!(
        "gh: {}",
        said.lines().last().unwrap_or("it failed")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_shown_is_on_its_line_and_in_its_order() {
        assert_eq!(line("a\nPush it\u{202e}b\u{1b}[2K"), "a Push itb");
        assert!(redact::has_credential(&format!(
            "[removed] ghp_{}",
            "a1B2".repeat(9)
        )));
        assert!(!redact::has_credential("[removed] only"));
    }

    #[test]
    fn a_short_message_is_left_as_it_is() {
        for text in ["Plant the seeds", "feat: add two\n\nWith a body."] {
            assert_eq!(commit_message(text), text);
        }
        assert_eq!(
            commit_message("\n  Plant the seeds  \n\n"),
            "Plant the seeds"
        );
        assert_eq!(commit_message("- Plant the seeds:"), "Plant the seeds");
        assert_eq!(commit_message("* Water the beds"), "Water the beds");
        assert_eq!(commit_message(""), "");
    }

    #[test]
    fn a_long_task_is_cut_at_a_word_and_kept_whole_in_the_body() {
        let task = "Plan the watering of every bed by the rain that is forecast \
                    and by who is away that week\nThen tell the neighbours.";
        let message = commit_message(task);
        let (subject, body) = message.split_once("\n\n").unwrap();
        assert_eq!(
            subject,
            "Plan the watering of every bed by the rain that is forecast and by who\u{2026}"
        );
        assert!(subject.chars().count() <= 72);
        assert_eq!(body, task);
        // With no space to cut at, at the most there is room for.
        let word = "a".repeat(100);
        let message = commit_message(&word);
        let (subject, body) = message.split_once("\n\n").unwrap();
        assert_eq!(subject, "a".repeat(71) + "\u{2026}");
        assert_eq!(body, word);
    }

    #[test]
    fn what_a_review_found_is_the_body_of_its_fix() {
        let task = "Fix 2 problems found in review\n\
                    - planner.py:3: Beds of someone who is away are still planned.\n\
                    - planner.py: No test.";
        assert_eq!(
            commit_message(task),
            "Fix 2 problems found in review\n\n\
             - planner.py:3: Beds of someone who is away are still planned.\n\
             - planner.py: No test."
        );
    }

    #[test]
    fn a_branch_is_named_by_its_subject_and_its_run() {
        let run = "18f2a3b4c5d6e7f8-123-0";
        let named = branch_name("Plant the seeds", run);
        let mark = named.rsplit('-').next().unwrap().to_owned();
        assert_eq!(named, format!("flow/plant-the-seeds-{mark}"));
        assert_eq!(mark.len(), 6);
        assert!(mark.chars().all(|c| c.is_ascii_hexdigit()));
        // Another run, started a moment later, has another mark.
        assert_ne!(
            branch_name("Plant the seeds", "18f2a3b4c5d6e7f9-123-0"),
            named
        );
        let slug = |subject: &str| {
            let named = branch_name(subject, run);
            named["flow/".len()..named.len() - 7].to_owned()
        };
        assert_eq!(slug("feat: add two"), "feat-add-two");
        assert_eq!(
            slug("  Fix 2 problems found in review "),
            "fix-2-problems-found-in-review"
        );
        assert_eq!(
            slug("Réparer l'arrosage (vite!)"),
            "r-parer-l-arrosage-vite"
        );
        assert_eq!(slug("\u{2026}"), "change");
        assert_eq!(slug(""), "change");
        // At most 40, at a word's end.
        let long = slug("Plan the watering of every bed by the rain that is forecast");
        assert_eq!(long, "plan-the-watering-of-every-bed-by-the");
        assert!(long.len() <= 40);
        assert_eq!(slug(&"b".repeat(60)), "b".repeat(40));
    }

    #[test]
    fn each_is_read_back_whole_or_not_at_all() {
        let s = |text: &str| text.to_owned();
        for deed in [
            Deed::Commit {
                tree: s("t"),
                base: s("b"),
                branch: s("flow/x/w"),
                message: s("feat: x\n\nbody"),
                files: vec![s("M a"), s("A b")],
                total: 3,
                warnings: vec![s("w")],
            },
            Deed::Push {
                commit: s("c"),
                branch: s("flow/x/w"),
                remote: s("origin"),
                url: s("git@example.com:a/b"),
                settings: s("00ff00ff00ff00ff"),
            },
            Deed::OpenPr {
                commit: s("c"),
                branch: s("flow/x/w"),
                remote: s("origin"),
                repo: s("a/b"),
                base: s("main"),
                account: s("someone"),
                title: s("t"),
                body: s(""),
            },
        ] {
            let written = deed.write();
            assert_eq!(Deed::read(&written), Some(deed));
            let Value::Object(members) = written else {
                panic!("not an object");
            };
            for n in 0..members.len() {
                let mut less = members.clone();
                less.remove(n);
                assert_eq!(Deed::read(&Value::Object(less)), None);
            }
        }
    }
}
