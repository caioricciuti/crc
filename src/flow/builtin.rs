//! The flows that come with crc: a change, a fix, and a review. They are
//! text like any flow file, read by the same parser, and are the person's
//! own by construction: nobody else wrote them.
//!
//! A check is a step only when there is a command for it. The commit of a
//! flow with one requires it fresh; a flow without one has no step that
//! could be skipped and still be required, so its commit shows as
//! unverified instead of waiting for a check that never runs.

use super::api::{self, Definition};
use super::def::{self, Flow};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Builtin {
    Change,
    Fix,
    Review,
}

/// The top of a flow that takes a task, and a check command when `check`.
fn head(name: &str, check: bool) -> String {
    let mut text = format!(
        "version = 1\nname = \"{name}\"\n\n[inputs.task]\ntype = \"text\"\nrequired = true\n"
    );
    if check {
        text += "\n[inputs.check]\ntype = \"text\"\nrequired = true\n";
    }
    text
}

const CHANGE_PROMPT: &str = r#"prompt = """
{{inputs.task}}

Make this change in this repository. Keep it to what the task asks, follow \
the code around it, and add or update tests where the repository has them. \
Do not commit: crc commits the result once it is approved.""""#;

const FIX_PROMPT: &str = r#"prompt = """
Fix this problem:

{{inputs.task}}

Reproduce it first. When the repository has tests, write one that fails \
because of the problem and run it to see it fail. Then fix the cause, keep \
the change as small as the fix allows, and run the test again to see it \
pass. Do not commit: crc commits the result once it is approved.""""#;

/// The builder, after the prompt that says what it does.
fn build(prompt: &str) -> String {
    format!(
        "\n[[step]]\nid = \"build\"\nkind = \"agent\"\nrole = \"builder\"\naccess = \"write\"\n\
         worktree = \"work\"\ntimeout_minutes = 60\n{prompt}\n"
    )
}

/// Runs the command the person gave, as a shell would, in the worktree. A
/// command line is not a file's to have a `{{ }}` in, so it is read from
/// the run's inputs.
const CHECK: &str = r#"
[[step]]
id = "check"
kind = "shell"
needs = ["build"]
worktree = "work"
timeout_minutes = 60
run = ["/bin/sh", "-c", "exec /bin/sh \"$CRC_FLOW_INPUTS/inputs/check\""]
verifies = "check"
clean = true
"#;

fn review(needs: &str) -> String {
    format!(
        r#"
[[step]]
id = "review"
kind = "agent"
needs = ["{needs}"]
role = "reviewer"
access = "read"
worktree = "work"
output = "review"
prompt = """
Review the change in this folder: git status and git diff HEAD show it. \
The task was:

{{{{inputs.task}}}}

Approve it when it does the task and nothing it should not. Otherwise ask \
for a change, with each problem at its file and line."""
"#
    )
}

fn commit(check: bool) -> String {
    let fresh = if check {
        "requires_fresh = [\"check\"]\n"
    } else {
        ""
    };
    format!(
        "\n[[step]]\nid = \"commit\"\nkind = \"git\"\ndo = \"commit\"\nneeds = [\"review\"]\n\
         worktree = \"work\"\n{fresh}message = \"{{{{inputs.task}}}}\"\n"
    )
}

const REVIEW: &str = r#"
[[step]]
id = "review"
kind = "agent"
role = "reviewer"
access = "read"
output = "review"
prompt = """
Review the code in this folder, which may hold several repositories, for \
this:

{{inputs.task}}

Change nothing. Say what holds up and what does not, with each problem at \
its file and line."""
"#;

impl Builtin {
    pub const ALL: [Builtin; 3] = [Builtin::Change, Builtin::Fix, Builtin::Review];

    /// What it is called on the command line and in a run's list.
    pub fn name(self) -> &'static str {
        match self {
            Builtin::Change => "change",
            Builtin::Fix => "fix",
            Builtin::Review => "review",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Builtin::Change => "Change",
            Builtin::Fix => "Fix",
            Builtin::Review => "Review only",
        }
    }

    pub fn named(name: &str) -> Option<Builtin> {
        Builtin::ALL.into_iter().find(|b| b.name() == name)
    }

    /// Whether it can run a check command before its commit.
    pub fn checks(self) -> bool {
        self != Builtin::Review
    }

    /// Its file, with a check step when `check` and it takes one.
    pub fn text(self, check: bool) -> String {
        let check = check && self.checks();
        let prompt = match self {
            Builtin::Change => CHANGE_PROMPT,
            Builtin::Fix => FIX_PROMPT,
            Builtin::Review => return head(self.name(), false) + REVIEW,
        };
        let mut text = head(self.name(), check) + &build(prompt);
        if check {
            text += CHECK;
        }
        text += &review(if check { "check" } else { "build" });
        text + &commit(check)
    }

    pub fn flow(self, check: bool) -> Flow {
        // The tests read every one of them.
        def::parse(&self.text(check)).expect("a built-in flow reads")
    }

    pub fn definition(self, check: bool) -> Definition {
        Definition::builtin(self, check)
    }

    /// The roles a person names an account for, in the order they work.
    pub fn roles(self) -> Vec<String> {
        api::roles_of(&self.definition(false))
    }

    /// What it would do, as `crc --flow check` prints a file's.
    pub fn plan(self, check: bool) -> String {
        super::cli::plan(&self.flow(check))
    }
}
