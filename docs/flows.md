# Flows

A flow gives a coding agent a task and keeps the work, checks and review
together. Use it to find a regression, fix a bug or get a patch you can
review before you approve a commit.

## Try a read-only review

1. Open a project and select **Flows**. If a run is open, select **New flow**.
2. Select **Try a review** in the empty sidebar, or choose **Review only**
   and **Use example**. Edit the task to focus on a feature you care about.
3. Check the folder and reviewer. Sign in to Claude Code or Codex if needed,
   then select **Check again**. A review can read a folder without Git.
4. Select **Start review**. If crc asks for folder access, read the scope
   before allowing it. The review reads files and produces a report.
5. Open the review step. Click a finding to jump to the file and line.
   **Draft a fix** turns the findings into a task you can edit before
   starting a separate run.

## Get a patch

Choose **Make a change** for a feature or **Fix a bug** for a problem
you want the agent to reproduce. Describe the expected behavior and pick
the Git repository. The builder makes edits in a separate worktree.
Enter a test command if you want crc to run it on a clean copy of the
proposed files. The reviewer checks the patch. Inspect the changes and
check results before deciding whether to approve the commit.

**New flow** returns to the form without stopping a running job. Select
a run in the sidebar to return to its progress, output and decisions.

## Custom flows from the command line

A TOML file can combine agents, shell commands, questions and Git actions.
The following examples show how to configure accounts and run custom steps.
crc's tests read the examples in this guide.

## Step 1: accounts

A flow never names an account. It names roles, such as `builder` and
`reviewer`, and you say which account plays each role when you start a
run. The accounts are profiles in `~/.config/crc/profiles.toml` (or
`$XDG_CONFIG_HOME/crc/profiles.toml`).

A profile points at a login you already have; it holds no password or
key. Sign in with the program itself first (`claude auth login`,
`codex login`).

<!-- guide:profiles -->
```toml
[[profile]]
id = "claude-garden"
provider = "claude"
wider_sandbox = true
folders = ["~/code/garden"]

[[profile]]
id = "codex-garden"
provider = "codex"
folders = ["~/code/garden"]
```
<!-- /guide:profiles -->

The keys of a profile:

| Key | What it is |
| --- | --- |
| `id` | The name you use with `--as`. Small letters, digits and `-`. Required. |
| `provider` | `"claude"` or `"codex"`. Required. |
| `folders` | The folders whose repositories this account may work on. A profile with none runs nowhere, so one account never works on another's code. |
| `wider_sandbox` | For Claude only, and `true` before a step may run as it: you agree that Claude Code, and anything it starts, can reach any site over HTTPS and use your login keychain. It cannot work without either. The window asks and writes this for you. |
| `config_dir` | Where this account's settings and login are, for a second account of the same program (it becomes `CLAUDE_CONFIG_DIR` or `CODEX_HOME`). Leave it out for the program's usual place. |
| `executable` | The program to run, when it is not the installed `claude` or `codex`. |
| `model` | The model to ask for. |
| `args` | Extra arguments, only these: for Claude `--effort`, `--append-system-prompt` and `--betas`, each with its value; for Codex `-c` with `model_reasoning_effort`, `model_reasoning_summary` or `model_verbosity`. |
| `env` | A table of variables, `[profile.env]`. Anything that looks like a secret (`*_KEY`, `*_TOKEN`, `*SECRET*`, ...), that decides the account or where requests go (`ANTHROPIC_*`, `OPENAI_*`, `*_PROXY`, `*_URL`, ...), or that changes what runs (`PATH`, `HOME`, `NODE_OPTIONS`, `GIT_*`, ...) is refused. Plain settings such as `LANG` or `RUST_LOG` are fine. |
| `mcp` | The servers of the project's `.mcp.json` this account may use, by name. |

Paths are full paths or start with `~/`; a path with `..` in it is
refused. The file must not be writable by other users: `chmod 600` it.
One thing wrong in the file and none of it is used, so a run never
quietly goes on as another account.

Check the accounts:

```sh
/Applications/crc.app/Contents/MacOS/crc --flow probe
```

It asks no model anything. For each profile it says whether the program
is there and which version, whether it is signed in and as whom, and
whether the sandbox holds, each line marked `ok`, `note` or `BAD`. For
example:

```text
claude-garden (claude)
  ok    2.1.336 (Claude Code) at /opt/homebrew/bin/claude
  ok    signed in as you@example.com
  ok    crc's sandbox holds; inside it Claude still has HTTPS and the login keychain
codex-garden (codex)
  ok    codex-cli 0.173.0 at /opt/homebrew/bin/codex
  ok    Logged in using ChatGPT
  ok    its sandbox hides what it should, writes only its folder and a temporary one, and has no network
```

`crc --flow probe codex-garden` checks one profile. It exits with 0 only
when nothing is `BAD`.

## Step 2: a first flow file

Put flows in `~/.config/crc/flows/`. A file there is yours, and runs
without asking. A file anywhere else (one that came with a repository,
say) is shown to you first: `crc --flow run` prints what it would do and
stops, and runs it only after `crc --flow trust <file>`. That agreement is
for the file's exact text; change one character and you are asked again.

This flow has an agent make a change, runs the tests on it, has an agent
of another provider review it, and commits it once you approve:

<!-- guide:flow -->
```toml
version = 1
name = "small-change"

[inputs.task]
type = "text"
required = true

[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "write"
worktree = "work"
prompt = "{{inputs.task}}\n\nKeep the change small and add a test for it."

[[step]]
id = "test"
kind = "shell"
needs = ["build"]
worktree = "work"
run = ["cargo", "test"]
verifies = "tests"

[[step]]
id = "review"
kind = "agent"
needs = ["test"]
role = "reviewer"
different_provider_from = "build"
access = "read"
worktree = "work"
output = "review"
prompt = "Review the change in this folder. The task was: {{inputs.task}}"

[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["review"]
worktree = "work"
requires_fresh = ["test"]
message = "{{inputs.task}}"
```
<!-- /guide:flow -->

Save it as `~/.config/crc/flows/small-change.toml` and check it:

```sh
/Applications/crc.app/Contents/MacOS/crc --flow check ~/.config/crc/flows/small-change.toml
```

`check` reads the whole file and starts nothing. Every mistake is reported
with its line: a step that needs one that does not exist, a circle, a
loop without an end, two steps that could write one worktree at once. A
good file prints the plan:

<!-- guide:plan -->
```text
small-change: at most 2 at once, 12 agent runs, 120 minutes
  build: the builder writes and runs commands in work
  test, after build: runs ["cargo", "test"] in work
  review, after test: the reviewer reads in work
  commit, after review: asks you, then commits what is in work
```
<!-- /guide:plan -->

### Fixing until the review passes

A loop runs its steps again until a condition holds, `max` passes at
most. Here the reviewer and a fixer take turns until the review says
`approve`, and the tests run once the loop is over:

<!-- guide:loop -->
```toml
version = 1
name = "review-until-approved"

[inputs.task]
type = "text"
required = true

[[step]]
id = "build"
kind = "agent"
role = "builder"
access = "write"
worktree = "work"
prompt = "{{inputs.task}}"

[[loop]]
id = "polish"
needs = ["build"]
max = 3
until = "steps.review.output.verdict == 'approve'"
on_exhausted = "ask"

[[loop.step]]
id = "review"
kind = "agent"
role = "reviewer"
different_provider_from = "build"
access = "read"
worktree = "work"
output = "review"
prompt = "Review the change. The task was: {{inputs.task}}"

[[loop.step]]
id = "fix"
kind = "agent"
needs = ["review"]
when = "steps.review.output.verdict != 'approve'"
role = "builder"
access = "write"
worktree = "work"
prompt = "Fix what the review found:\n{{steps.review.output.summary}}"

[[step]]
id = "test"
kind = "shell"
needs = ["polish"]
worktree = "work"
run = ["cargo", "test"]
verifies = "tests"

[[step]]
id = "commit"
kind = "git"
do = "commit"
needs = ["test"]
worktree = "work"
requires_fresh = ["test"]
message = "{{inputs.task}}"
```
<!-- /guide:loop -->

### Reference

The top of the file:

| Key | What it is |
| --- | --- |
| `version` | Always `1`. |
| `name` | The flow's name: a small letter, then letters, digits, `-` or `_`. |
| `[inputs.<name>]` | A value given on the command line as `name=value`. `type = "text"`, and `required = true` or a `default`. An input called `task` is what the window shows as the run's title. |
| `[limits]` | `parallel` (steps at once, default 2, at most 8), `agent_runs` (default 12, at most 100), `wall_minutes` (default 120, at most a day). |
| `[[step]]` | A step. Steps run in parallel unless one `needs` another. |
| `[[loop]]` | Steps that run again; its own steps are `[[loop.step]]`. |

Every step:

| Key | What it is |
| --- | --- |
| `id` | Its name, unique in the file. |
| `kind` | `"agent"`, `"shell"`, `"human"` or `"git"`. |
| `needs` | The steps (or loops) that must be over before it starts. |
| `when` | A condition; when it does not hold the step is skipped. |
| `attempts` | How often it may be tried in all, 1 to 5 (agents and commands). |
| `timeout_minutes` | Default 30 (agents and commands). |
| `on_failure` | `"stop"` (the default) or `"continue"`: whether what needs it goes on when it fails. |
| `on_interrupt` | `"ask"` (the default) or `"retry"`, which only an agent with `access = "read"` may have: start again by itself after the run was cut off in it. |

`kind = "agent"`:

| Key | What it is |
| --- | --- |
| `role` | The role, bound to a profile with `--as role=profile` when the run starts. |
| `access` | `"read"` or `"write"`. Required, so no step writes because nobody thought of it. |
| `worktree` | The worktree it works in, by a name you choose. Required for `write`. |
| `shell` | Whether a writing agent may run commands (default `true`). A reading agent never does. |
| `prompt` | What it is asked. |
| `output` | The shape of its answer: `"text"` (the default), `"plan"`, `"findings"` or `"review"`. A `review` has `verdict` (`approve` or `change`), `summary` and `findings`. |
| `schema` | A JSON schema of your own instead of `output`. |
| `different_provider_from` | Another agent's step; this one must run on the other provider. |
| `max_turns` | A limit on the agent's turns. |

`kind = "shell"`:

| Key | What it is |
| --- | --- |
| `run` | The program and its arguments, as a list: `["cargo", "test"]`. No shell reads it and no `{{ }}` is allowed in it. A command reads the run's values from files instead: `$CRC_FLOW_INPUTS/inputs/task`, `$CRC_FLOW_INPUTS/steps/review`. |
| `worktree` | The worktree it runs in. |
| `clean` | With `verifies`, run in a fresh worktree made from the proposed snapshot. Change and Fix use this for their optional test command. Ignored files such as installed dependencies do not carry over. The command must leave the proposed files unchanged and cannot declare artifacts. Each attempt gets its own directory, removed with the run. Defaults to false in custom flows. |
| `verifies` | A name for what passing shows. A gate can require it with `requires_fresh`. |
| `artifacts` | Files it must leave in its worktree, by paths inside it. |

`kind = "human"` asks you a question: `prompt`, and `requires_fresh`.

`kind = "git"`, by `do`:

| `do` | Keys | What it does |
| --- | --- | --- |
| `"commit"` | `worktree`, `message`, `requires_fresh` | Asks you, then commits the worktree's files as one commit on a new branch. |
| `"push"` | `commit` (the commit step's id), `remote` (default `origin`) | Asks you, then pushes that branch. |
| `"open-pr"` | `push` (the push step's id), `title`, `body`, `base` | Asks you, then opens a pull request on GitHub with `gh`. `base` is the remote's main branch when left out. |
| `"integrate"` | `from` (two worktrees or more), `worktree` | Puts what was done in several worktrees together in a new one, without asking: it is only for the steps after. |

`requires_fresh` names checks (shell steps with `verifies`) that must have
passed on exactly the files being approved. If the files changed after
the check ran, approving is refused.

`[[loop]]`:

| Key | What it is |
| --- | --- |
| `id`, `needs`, `when` | As for a step. |
| `max` | The most passes, 1 to 10. Required. |
| `until` | The condition that ends it, about its own steps. Required. |
| `on_exhausted` | `"fail"` (the default) or `"ask"`: out of passes, the run fails, or asks you whether to allow one more pass, go on with what is there, or end. |

A git step cannot be inside a loop.

Values go into a `prompt`, `message`, `title` or `body` with `{{ }}`:
`{{inputs.task}}`, `{{steps.review.output}}`, or a part of a shaped
answer, `{{steps.review.output.summary}}`. A step can only use a step it
`needs`, directly or through others. Conditions compare one of those, or
`steps.<id>.status` (`'succeeded'`, `'failed'` or `'skipped'`), with
`==` or `!=` to `'text'`, a whole number, `true` or `false`, joined by all
`and` or all `or`.

## Step 3: run it

From a terminal:

<!-- guide:run -->
```sh
/Applications/crc.app/Contents/MacOS/crc --flow run ~/.config/crc/flows/small-change.toml task="Describe the change here" --as builder=claude-garden --as reviewer=codex-garden --repo ~/code/garden
```
<!-- /guide:run -->

Each role gets a profile with `--as`; there is no default account.
`--repo` is the repository, the current folder when left out. The command
prints the run's id and returns at once.

A project is often a folder of several repositories. `--read folder`, once
for each, names another one the agents may read and never change: each
prompt says where they are, and each role's profile has to allow them as
well. Their `.env` files and what the profile hides stay closed. Only the
repository of `--repo` is changed and committed.

What happens:

- The run starts from the repository's last commit. Changes you have not
  committed are not in it, and crc says so.
- A runner, a crc process with no window, carries the run out in the
  background. Closing the window or quitting crc does not stop it.
- Each worktree is a Git worktree of its own under
  `~/Library/Application Support/crc/worktrees/`. Your checkout is never
  touched.
- The runner writes down every step before and after it. If it is killed
  (a restart of the Mac, say), the run shows as interrupted, and
  `crc --flow resume <run>` goes on from where it was, never counting a
  step that was cut off as done.
- When nothing is left but your decision, the runner ends. A run can wait
  for a week.

### Built-in flows

crc comes with three flows that need no file. Name one in place of a
file; a name with a `/` in it or ending in `.toml` is always a file.

| Name | Inputs | Steps |
| --- | --- | --- |
| `change` | `task`, and `check` if you want one | `build` (the builder writes in `work`), `check` (only with a `check`), `review` (the reviewer reads `work` and answers with a review), `commit` (asks you, then commits `work`, with the task as the message) |
| `fix` | the same | As `change`, and the builder is told to reproduce the problem first (with a failing test when the repository has tests), then fix it with as small a change as it can. |
| `review` | `task` | `review` only: the reviewer reads the repository and answers with a review. Nothing is written or committed. |

`check` is a command line, such as `check="cargo test"`, run by `/bin/sh`
in `work` after the build. Given one, the commit requires it to have
passed on exactly the files it commits. Without one there is no check
step, and the commit's gate shows it as unverified.

The roles are `builder` and `reviewer`; one account can play both.

The three built-in flows are also available in the Flows window. The
first time an agent needs access to a folder, crc asks for permission.
Approval adds the folder to the agent’s profile.

```sh
crc --flow run change task="Describe the change here" check="cargo test" --as builder=claude-garden --as reviewer=codex-garden --repo ~/code/garden
```

## Step 4: follow it in the window

Switch to Flows with the Editor, Agents and Flows switch in the toolbar,
or View > Flows. The sidebar lists the runs in three groups: Waiting on
you, Running and Ended. With no run chosen, the page shows the new flow form
above a table of runs. The status line and the Dock count the runs that wait on you, and
crc notifies you when one starts to wait.

Choose a run to see its page:

- The header shows the task, progress, repository, accounts and time spent.
  Depending on the run's state, you can stop, resume, retry or remove it.
  Hover over a button to see the equivalent command.
- The steps: a timeline in the flow's order, with steps that ran side by
  side shown together, and loops by pass.
- The chosen step: what it was asked, its answer (a review's verdict and
  findings, each finding opening its file at its line), what a command
  printed, what an agent did, and the files it changed.

How a run stands:

| State | Meaning |
| --- | --- |
| Running | A runner is working on it. |
| Waiting for approval | A commit, push, pull request or question waits for you. |
| Waiting for a decision | A loop is out of passes and asks how to go on. |
| Paused | It was cut off in a step, and the next runner left that to you. |
| Interrupted | Its runner is gone while it was under way. Resume it. |
| Succeeded | Every step is over. |
| Failed | A step failed and nothing after it can go on. The page says why. |
| Cancelled | You stopped it. |

A gate also says how the files it would let in were verified:
**Verified** when every `requires_fresh` check passed on exactly these
files, **Stale verification** when one passed on files that changed
since, and **Unverified** when one failed, did not run, changed the files
itself, or no step checks them at all.

## Step 5: decide

When a run waits for you, its page shows the gate: what would be done,
in full, with the files and their changes.

- **Approve** does exactly what the gate shows and nothing else. For a
  commit: one commit of the worktree's files on a new branch, named after
  the task (`flow/plant-the-seeds-0a1b2c`), on top of the commit the run started from. Your
  branches and checkout stay as they are, and the repository's commit
  hooks are not run. For a push: that branch, to that remote, at that
  address, without push hooks. For a pull request: on that repository,
  as the account `gh` is signed in with. If any of it is different by the
  time you approve (the files changed, the remote moved, `gh` is signed
  in as someone else), nothing is done.
- **Reject** ends the step, and with it the run. It needs a reason, typed
  in the field beside it; the reason is kept with the run.
- At a loop out of passes: **One More Round**, **Take It as It Is** (go
  on as if its end had been reached; what follows still has to pass), or
  **End** (with a reason).

Return never decides. Space presses a button only after a click or Tab
gave it the focus.

The same from the command line, with the step's name as
`crc --flow show <run>` prints it (a step in a loop has its pass, as in
`fix#2`):

```sh
crc --flow show <run>
crc --flow approve <run> <step>
crc --flow reject <run> <step> "why"
crc --flow more <run> <loop>
crc --flow take <run> <loop>
crc --flow reject <run> <loop> "why"
```

## What an agent can and cannot do

Every agent and every command runs in macOS's sandbox, and crc tries the
sandbox before it relies on it: a step does not run when it does not
hold.

- It writes only in its worktree and a temporary folder of its own. A
  step with `access = "read"` writes nowhere but that temporary folder.
  The worktree's `.git` is read-only.
- It reads its worktree, the repository's Git folder, the program it
  runs, the toolchains it needs (`~/.cargo`, `~/.rustup`, `~/.bun`,
  `~/.nvm`, fnm's and uv's folders, `~/go`, and what is on your `PATH`),
  and the system's programs, libraries and developer tools. Nothing else:
  not the rest of your home folder, other disks, other programs' temporary
  files, or the databases Homebrew keeps in its `var`. Keys and logins
  (`~/.ssh`, `~/.aws`, `~/.config/gh`, `~/.config/crc`, the keychains,
  browsers' data) stay closed. It cannot ask Spotlight or read another
  app's preferences. Git in a step reads none of your Git settings.
- Commands have no network. A build that needs to download dependencies
  has to have them already (run `cargo fetch` or your package manager's
  install in your own checkout first).
- No agent pushes, commits on your branches or opens a pull request:
  those are git steps that crc does itself, after you approve.

The limits:

- Claude Code runs in crc's sandbox with three openings it cannot work
  without: HTTPS to anywhere, the login keychain, and reading its own
  settings. Anything it starts has them too, so what such a step can read
  it could also send. That is why its profile has to say
  `wider_sandbox = true`. So Claude steps of different
  accounts share the login keychain.
- Codex runs in its own sandbox, set up by crc: no network for what it
  runs, and only its worktree and a temporary folder to write. It reads
  its worktree and the repository's Git folder, the toolchains above, the
  system's programs and `/opt`, `/Applications` and the developer tools in
  `/Library`. The rest of the home folder, other disks and other programs'
  temporary files stay closed, so a tool kept elsewhere does not run there.
  Its sandbox lets a command see what your other running programs were
  started with, their environment variables too, which crc cannot change.
  Commands have no network to send it with, but the model sees what they
  print. crc's own sandbox, around Claude and every check, closes that.
- A step runs with what is in the repository. A prompt or a file in it
  can ask an agent to do things; the sandbox and the gates are what stand
  between that and anything that stays.

## Troubleshooting

**`crc --flow probe` says BAD.** Read the line: "not signed in" means run
`claude auth login` or `codex login` (with `CLAUDE_CONFIG_DIR` or
`CODEX_HOME` set to the profile's `config_dir` if it has one); "it has no
folders" means add `folders`; "other users can change it" means
`chmod 600 ~/.config/crc/profiles.toml`; a line naming a key and a line
number is a mistake in the file.

**A step cannot read a setting in your home folder.** The sandbox keeps
the home folder closed. Put what a build needs in the repository, or use
one of the toolchain folders above. A tool that insists on a file in
`~/.config` cannot read it from a flow.

**"has not agreed to Claude's wider sandbox".** Claude profiles written
before this was asked do not have the key. Start the flow from the window
and say yes there, or add `wider_sandbox = true` to the profile.

**A check cannot read a file outside the repository.** Only the places
above are open. A tool on another disk or in a folder of its own runs when
its folder is on your `PATH`.

**A command fails on the network.** Commands have none. Fetch
dependencies in your own checkout before the run.

**"who is the builder? Say --as builder=profile".** Every role needs an
`--as`. "the profile ... may not work on ..." means the repository is not
under that profile's `folders`.

**"you have not agreed to this flow as it is now".** The file is not in
`~/.config/crc/flows/`. Read the plan it printed, then
`crc --flow trust <file>`.

**The run was cut off.** It shows as Interrupted. Go on with:

```sh
crc --flow resume <run>
```

**A step failed.** Its page says why, and `crc --flow log <run> <step>`
prints what it printed or did. Try it once more with:

```sh
crc --flow resume <run> <step>
```

**Stop a run, or clean up.**

```sh
crc --flow cancel <run>
crc --flow remove <run>
```

`remove` deletes an ended run and its worktrees. When a worktree has work
that is in no commit, it lists the files and stops;
`crc --flow remove <run> --discard` removes it anyway.
`crc --flow list` lists every run with its id.

All commands: `crc --flow` with nothing after it prints them.
