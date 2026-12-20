# crc

[![CI](https://github.com/caioricciuti/crc/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/caioricciuti/crc/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/caioricciuti/crc?include_prereleases&label=release)](https://github.com/caioricciuti/crc/releases/latest)
[![License: GPL-3.0](https://img.shields.io/github/license/caioricciuti/crc)](LICENSE)
[![Website](https://img.shields.io/badge/website-crceditor.com-2ea44f)](https://crceditor.com)

A text editor for macOS, drawn on the GPU straight from Metal and CoreText,
with a terminal, local Git and Claude Code built in.

**Alpha.** It is used daily by its author. Passing tests are not a stability
guarantee; known problems are in
the [issue tracker](https://github.com/caioricciuti/crc/issues). Why the
project exists is in [docs/vision.md](docs/vision.md).

## The number

Measured on 2026-09-24 for `v0.2.0-alpha.1`, with a 100 MiB file and the
caret halfway through 2.7 million lines:

| Scope | Keystroke to GPU completion, p99 | Budget |
|---|---:|---:|
| Editor viewport | 0.803 ms | 8.333 ms |
| Editor with native toolbar, sidebar, tabs and status | 1.009 ms | 8.333 ms |

Reproduce both:

```sh
cargo run --release --offline --example frame_latency
cargo run --release --offline --example frame_latency -- --chrome
```

The harness measures buffer mutation, layout, draw encoding and GPU
completion. It excludes event delivery before the app and display scanout, so
it is not a camera-measured input-to-photon result. Results vary by machine.

## Requirements

- An Apple Silicon Mac on macOS 14 or later. There is no Intel build in the
  alpha and no plan for Linux or Windows; see [Design decisions](#design-decisions).
- Nothing else. Language servers are optional and found if installed.

## Install

Download the DMG from the latest release, open it, drag crc to Applications.
The app is signed with a Developer ID and notarized, so it opens without a
Gatekeeper warning. Check the download against `SHA256SUMS` from the same
release if you like.

To build it yourself instead, with Rust 1.98 or newer:

```sh
git clone https://github.com/caioricciuti/crc
cd crc
scripts/bundle.sh --install
```

That puts a `crc.app` in `/Applications`, ad-hoc signed unless your
keychain holds a Developer ID Application certificate. Either way:

```sh
open -a crc path/to/file    # open a file
open -a crc .               # open the current folder as a project
```

## Settings

Open **crc > Color Theme…** or press `Cmd-P`, type `> theme` and press
Return. Use the arrow keys to preview the workspace, Return to keep a theme
or Escape to cancel. You can also open the picker from Settings. System
follows macOS. Dark, Forest, Ember, [Dracula](https://draculatheme.com/contribute) and
[Tokyo Night](https://marketplace.visualstudio.com/items?itemName=enkia.tokyo-night)
have dark backgrounds. The last two adapt the original palettes for crc. Light, Sand and
Glacier have light backgrounds.

crc > Settings (`Cmd-,`) opens a page listing every setting with what it
does, its value and its default. They live in `~/.config/crc/config.toml`,
created from a commented template the first time: `font`, `font_size`,
`theme` (`system`, `dark`, `forest`, `ember`, `dracula`, `tokyo-night`, `light`, `sand` or `glacier`), `caret_blink`, `update_check`,
`format_on_save`, `organize_imports_on_save`, `word_wrap`, `ssh_auth_sock`,
`conflict_view` (`inline` or `side-by-side`), `agent_review` and the
`phone` settings. On/off
settings are switches, the font size is a stepper and settings with a few
values are segmented choices: a change rewrites only that line of the file
and applies at once, and is refused while config.toml has unsaved edits in
a tab. Text settings have Edit, which opens the file at that line, and
Open config.toml opens it whole. Saving the file applies it; a line crc
cannot use is said in the status line with its number. `Cmd-=`, `Cmd--` and `Cmd-0` change
the size and write it back.

## What works

- **Syntax highlighting** via tree-sitter, compiled from vendored C: Rust,
  Python, C, C++, Go, HTML, CSS, JavaScript and JSX, TypeScript and TSX,
  JSON, TOML, YAML and shell. Languages embedded in one another are parsed
  as themselves. Indent guides, bracket-pair highlight, and Git marks in the
  gutter for lines that differ from HEAD. Git > Next Change (`Option-F5`)
  and Previous Change (`Shift-Option-F5`) step through them; click a mark
  to see what HEAD had there, then revert it as an edit you can undo or
  stage just that change. Git > File History (`Cmd-Option-Y`) walks the
  file back through every commit that touched it, renames included, in a
  read-only tab beside it: Left and Right step, Home and End go to the
  oldest version and back to your working text, or drag along the
  timeline above it; each step washes in what changed and fades out what
  went. Escape returns. The versions local history kept sit between the
  commits by time, as dots with a Local pill that says why and when each
  was kept (saved, idle, before reload, closed without saving and the
  like); the filter beside Newer steps through All, Commits or Local
  alone, and the window keeps it for the next history. A file Git does
  not track has its local versions alone. Restore (or Git > Restore This
  Version) puts the version shown into the file's own tab as one edit: Undo takes it back, nothing is
  written until you save, and the text it replaced is kept in local
  history first. vs Working Tree marks what a version changed against
  your text instead of against the version before it. Git > Blame Heat (off by default, `blame_heat` in
  the settings) draws a thin strip beside the line numbers, strongest for
  lines changed today and fading out past a year; hover it for the commit,
  and Cmd-click it (or click where no change mark is) to open File History
  at that commit. Unsigned commits draw it dashed; a signed commit's
  signature is checked the first time its tooltip shows.
- **Tabs per branch**: switching a Git branch remembers its open files and
  active tab, and restores them when you return, including switches from
  a terminal. Each checkout and worktree keeps its own sets. A new branch
  starts with the files already open. Dirty and untitled documents stay
  open across switches; files outside the checkout stay too. Saved sets
  survive a restart; an explicitly opened file wins at launch. Panes come
  back as one set of tabs, and missing files are skipped.
- **Completion that learns, in every language**: the best guess appears as
  ghost text at the caret (Tab takes it) and the alternatives as a single
  row of chips under the line, with a line saying why the picked one is
  offered: where it is defined, how often it is used, how often you picked
  it after the same receiver. Suggestions come from the language server,
  a SQLite index of what the whole project defines and uses
  (`~/Library/Caches/crc/index/`), words near the caret, paths (any
  `.gitignore`, `./` imports, quoted paths), and your own history
  (`~/Library/Application Support/crc/completion.db`, local only;
  Go > Forget Completion History clears it). Typing a `.gitignore` line
  shows in the Explorer what it would ignore before you save.
- **HTML and CSS complete without a server**: no language server is
  started for them, so crc carries the names itself. In `.html`,
  `.svelte` and `.vue` files, `<` offers the HTML elements, a space
  inside an opening tag offers that element's attributes and the global
  ones (an accepted attribute arrives as `name=""` with the caret between
  the quotes, a boolean one as the bare name), and the quotes of `type`
  on `input` and `button`, `rel`, `target`, `method` and `loading` offer
  their values. In `.css` files and inside a `<style>` element, a
  declaration offers property names (accepted as `name: `) and eighteen
  common properties such as `display`, `position` and `justify-content`
  offer their keywords. These are fixed lists: no Emmet abbreviations, no
  snippets, nothing about your own classes or ids beyond the words
  already in the file, and nothing for JSX, SCSS or Less files.
- **Language servers**: completion as part of the above,
  diagnostics underlined with counts in the status line, go to definition
  (`F12` or `Cmd`-click) and hover (`F1`). One server per language per
  project, started when the first file of that language opens:
  rust-analyzer, gopls, pyright, typescript-language-server and clangd,
  found in the usual install locations without reading your shell profile.
  HTML and CSS have none; see the entry above for what they get instead.
  Find references (`Shift-F12`), rename (`F2`), format (`Shift-Option-F`,
  or on save), signature help, and code actions: a lightbulb where the
  caret rests on a line with fixes, Go > Quick Fix (`Cmd-.`) and Organize
  Imports (`Shift-Option-O`).
- **Claude Code inside crc**: type `claude` in any crc terminal and it
  connects to the window by itself, or press `Cmd-Shift-C` for a Claude tab.
  Claude sees the file and selection you are on and the language server
  diagnostics. An edit proposed through its IDE bridge opens as a diff tab: Accept
  (`Cmd-Return`) or Reject (`Esc`). Files Claude writes to disk show up in
  their tabs at once. The bridge listens on 127.0.0.1 only, behind a random
  token in a lock file readable by you alone; `CRC_NO_CLAUDE=1` turns it off.
  The Claude tab crc starts also runs crc's own hooks, passed with
  `--settings` so nothing in `~/.claude` changes: each file is kept as it
  was before Claude's first edit to it, in
  `~/Library/Application Support/crc/sessions/`; closing the terminal removes
  its copies, and copies older than two days are pruned. Claude's
  questions mark its tab. `agent_review = false` turns them off.
- **Agents mode** (`Cmd-Shift-A`, or the Editor / Agents switch in the
  toolbar; crc opens on it unless launched on a file or folder): the
  terminal takes the editor column, the activity bar goes,
  and the sidebar lists workspaces, one row each: its name (a folder
  workspace shows its folder's name, the full path on hover), and under
  it what a session waiting on you asks, what a working agent says, or
  its branch, changes and what is left to push and pull; at the right how
  many wait on you and its pull request, coloured by its checks. The terminal's tabs are the selected
  workspace's sessions. The list is one for the whole app, not the
  folder open in the editor. New Workspace (`Cmd-Shift-N`) adds one on
  a folder you choose (a folder can hold several), with no folder at all
  (its terminals start in your home folder), or starts
  a task on a new branch of its repository in a worktree under
  `~/Library/Application Support/crc/worktrees/`; each opens a terminal
  in it. A workspace holds the Git repositories in its folder (the
  folder itself and the folders directly in it), and their worktrees
  are listed too. A folder workspace follows the terminal showing: after
  a `cd` it is that folder, and the inspector and status line follow.
  In Editor, click the project name in the toolbar to switch between local
  Agents folders. A checkmark shows the current project. Picking a folder
  also selects its workspace for the next time you open Agents.
  Every terminal belongs to a workspace: the first time,
  the open folder becomes one, named after it, and a double-click on
  the empty part of the list makes another with a terminal. Drag a
  workspace to reorder the list, pin one to keep it on top, and
  double-click one to rename it in place (a worktree keeps its branch);
  the order, pins and names are kept. `Cmd-N` in Agents mode is New
  Workspace. Terminals run your login
  shell; type `claude` to start Claude Code. `Cmd-T` (or the tab bar's
  +) opens another terminal in the selected workspace; `Ctrl-1..9` show
  a workspace and `Cmd-Shift-U` the next session waiting on you, which
  the Dock icon counts. Drag a terminal's tab to put it elsewhere among
  its workspace's tabs, or right-click it to move it or close the
  others; a long title is shortened in its middle, a strip too crowded
  to show whole scrolls with the + still in reach, and the order of the
  tabs is kept across a relaunch.
  The list keeps your order (pinned, then dragged,
  then as made); nothing a terminal does moves a row. It is read again
  every minute, and pull requests on their own: every 20 s while checks
  run, every minute with open ones, and right after a push.
  `Cmd-P` in Agents mode switches sessions and workspaces, the most
  recent first and the one you came from on top, so `Cmd-P` then Return
  goes back; `>` still runs commands and `/` opens files. crc also sits
  in the menu bar with the number of sessions waiting on you; its menu
  lists every workspace, those waiting first, and a pick brings crc
  forward on it. A session that starts waiting while it is not the one
  in front of you posts a macOS notification: reply from it to type the
  answer into the session, or click it to go there (`notify_waiting` in
  Settings turns it off).
- **Claude Code sessions** started by crc report through its hooks.
  Each prompt you send leaves a tick on a thin track at the terminal's
  right edge: click one, or `Cmd-Shift-Up/Down` in the terminal, to go
  between your prompts, and hover one to see it. A turn that ends on a
  temporary API error (overloaded, a server error, a dropped connection)
  is continued for you after 20, 40 and 80 s, three times at most, and
  the row says retrying; usage limits, sign-in and billing errors never
  are, and anything you type into the session first cancels it
  (`auto_continue` in Settings turns it off). Sessions started before an
  update keep their old hooks until started again.
- **Workspaces on a server**: type `host:/path` in New Workspace (an
  `~/.ssh/config` alias or `user@host`). Its terminals and Claude
  sessions open over `ssh` in that folder, one connection shared per
  host; its repositories and worktrees are listed and its inspector
  cards read over `ssh` in the background, never prompting. Commit,
  pull, push, merge base in, new tasks (worktrees beside the repository
  on the host), clean up and prune run on the host; pull requests are
  asked of `gh` on this Mac by the repository's GitHub name. A host that
  does not answer keeps its rows and says so.
- **The workspace inspector** (right of the terminal in Agents mode,
  `Cmd-Option-I` or the toolbar button to hide or show it) says where
  each repository of the selected workspace stands, one card each: commits ahead of and behind
  main, the lines it changes, what is left to push or pull, and its
  uncommitted files; for a main checkout, the latest tag and the
  commits since. Each card's buttons act on its own repository. The
  buttons commit everything (the message is typed in the palette),
  merge main into the branch (a merge, never a rebase; on a conflict
  nothing changes), pull (fast-forward only) and push. With `gh`
  installed it shows the branch's pull request (title, author, commits,
  lines, each check) and opens one, or merges it on GitHub: squash,
  merge commit or rebase, chosen each time and confirmed. Under each
  card of a repository on GitHub, Load Issues shows its open issues
  (the newest ten, Show all for the rest), read with `gh` then and
  every five minutes after; the choice is kept per repository, and the
  button beside them hides them again. Click one to read it in a tab;
  Start Task there makes an `issue-N-title` worktree and starts Claude
  in it on that issue. In a folder of several repositories, a click on
  a repository's name folds its card to one row (its branch, and a dot
  for uncommitted work, as last read); a folded card is not read until
  you open it again, and stays folded across launches. The same
  operations are on a workspace's right-click menu, with opening it in
  the editor, merging its branch into the main checkout, removing it
  (refused while it has uncommitted changes), and renaming or forgetting
  a folder workspace; on a session the menu offers another session
  beside it, or closes it. Releases stay outside crc. A workspace's
  sessions show in panes, as many as you split: `Cmd-\` cuts the pane
  with the keyboard in two side by side, `Cmd-Shift-\` stacks a new one
  under it, and a tab's menu has Split Right and Split Down to put that
  session in a pane of its own. The new pane shows another session of
  the workspace, or a new shell in its folder. Drag the line between two
  panes to resize them (a pane keeps at least twenty columns by five
  rows; a double click evens the split), click a pane or use View >
  Focus Pane Left, Right, Up and Down to move the keyboard, and
  `Cmd-Option-W` closes the pane with the keyboard and keeps its session
  as a tab. A tab that is in no pane shows in the pane with the keyboard
  when clicked. Drag a tab down out of the strip onto a pane to arrange
  them: let go near an edge and the tab gets that half of the pane, in
  the middle and it shows in the pane's place, and a tab that is a pane
  already moves there (Escape gives the drag up). Each pane scrolls and
  selects on its own, each workspace
  keeps its own panes, and a program is told its new size once a drag is
  let go, not on every step. Panes are not kept across a relaunch. A
  session's state comes from the
  agent itself when it reports it (Claude Code 2.1.295 and later speak
  the Program Status Protocol, OSC 7501): working, waiting on a
  permission, a question or a login, finished, or failed, with its
  message. With agent teams on in Claude Code, the session's task list
  shows under it, each task with its teammate and a check when done.
  Above the repositories, the Receipt card lists what the session
  showing actually ran, as Claude Code's hooks report it rather than as
  the agent tells it: how many shell commands and how many failed, then
  the newest six with their result (ok, exit N, stopped, background)
  and when; hover a row for the whole command. A test run (cargo test,
  vitest, jest, pytest, go test) shows how many tests passed and
  failed instead, read from its output as it ends; the output itself
  is not kept. Package installs (npm, pnpm, yarn and bun add or
  install, cargo add or install, pip, uv and brew install) are listed
  under the commands with the packages named and whether they failed;
  an install with no packages shows as from the lockfile. When the
  agent finishes
  a turn saying the tests pass, the code builds or the lint is clean, a
  card above it holds each claim up to the newest command of that kind
  the turn ran: checked, the failing exit code, not run, before last
  edit (it passed, then the agent wrote a file), or unseen (it ran in
  the background). Hover a claim for the sentence and the command
  behind it. Only Claude sessions crc starts, with `agent_review` on.
  Closing a session's terminal keeps what it ran: the card goes on
  counting the workspace's closed sessions for 30 days. Only the
  commands and their results are kept, never their output.
  Copy Handoff puts the card on the clipboard as plain text for a chat
  or a pull request: the claims, the commits made since the session
  started with whether each is signed, the installs, the test counts,
  the files written and the failed commands.
  Under it, Rewind lists the workspace's sessions, newest first, turn by
  turn: each prompt with when it started, how many files it wrote and
  commands it ran, and how many failed. Click a turn to list its files
  and commands; click a file to open it in File History at the version
  the agent left in that turn (a file local history skips, such as a
  secret, opens as it is and says so). Restore Files to Turn N, under a
  selected turn, puts every file the session wrote back as it was when
  that turn ended: a file the agent created later is removed, one it
  changed later goes back to how it was before the session. crc asks
  first, naming the files changed since the agent left them and the
  ones with no saved version, which stay as they are. The text each
  file had is kept in File History, so a restore can be undone from
  there. A file open with unsaved changes stops the restore. Closing a
  session's terminal keeps its copies from before each first write for
  30 days, with its commands. View > Show Rewind opens the inspector on
  it.
  At the bottom of the Agents sidebar, the Activity panel shows the
  whole Mac every two seconds: CPU with a short history, memory used
  and its pressure, disk and network rates, and the three processes
  using the most CPU with their memory. Click its title to fold it;
  folded, it reads nothing.
- **Drop files and images** anywhere on the window. On the terminal
  the paths are typed into the session, quoted, which is how an agent
  gets a screenshot; on the editor the files open. An image with no
  file (dragged from a browser) is saved as a PNG under
  `~/Library/Application Support/crc/drops/` for a week. `Cmd-V` with
  an image on the clipboard in a terminal tab works the same way; a
  Claude tab takes it from the clipboard directly.
- **Changed by agents**: the terminal tab says how many files its agent
  changed are waiting, and Source Control lists them in a last group,
  Changed by agents, each with the terminal's title and how long ago it
  wrote the file. A row opens the file's diff as a Changes row does; its
  menu keeps the change (the copy kept before the agent's first edit is
  forgotten) or undoes it (the file goes back to that copy, or is
  removed when the agent created it). Undo is refused while the file
  has unsaved edits in crc, or when it changed since the agent wrote it;
  an open clean file reloads, and `Cmd-Z` there brings the agent's
  version back. Files changed by shell commands while the terminal
  works are listed as well, to keep only. The counts are read in the
  background, so an agent writing never stalls crc.
- **Workspaces**: open a folder that holds several repositories and the
  notes about them, and Source Control shows one repository at a time
  with a menu to switch. Home becomes the workspace's front page: what
  waits on you (from the state doc you name in `.crc/workspace.toml`),
  each repository's branch and changes, saved MCP calls, and what changed
  since you were last here. File > New Workspace writes the usual notes
  (`AGENTS.md`, a state doc, a log, runbooks) without touching existing
  files. `private_markers` in the workspace file stops a commit from
  Source Control whose staged lines mention one.
- **MCP servers you use yourself** (the plug in the activity bar): a
  page explains what a server is and shows each one as a card with its
  command, status and Start/Stop; a card opens its tools, resources and
  prompts with their descriptions. Add Server picks an installed program
  with the Open panel, Add by URL takes a Streamable HTTP address, and
  both write to `~/.config/crc/mcp.json`, which has the shape Claude
  Code's `.mcp.json` uses and is read again whenever it is saved in crc.
  A server starts when you click Start, never before, and launchers that
  download code to run it (`npx`, `bunx`, `uvx`, `pnpm dlx`) are
  refused. A tool opens a call document whose arguments you edit and run
  with `Cmd-Return`, and a tool marked as able to change things asks
  first. Saved calls run again from Home.
- **Attention Inbox** in View and the menu bar lists sessions and flows
  that need you, active work and recent runs. Choose a row to open the
  session or run. Opening a run never approves it.
- **Copy Terminal Diagnostics** in the tab's right-click menu copies queue
  size, received bytes, process and screen status without terminal text.
  Compare two samples during a stall to see whether output is arriving.
- **Sessions on your phone**: with `phone = true`, crc serves a page on
  this computer (`127.0.0.1:47800`) that lists the agent sessions it
  holds, grouped by workspace. A session shows its conversation, read
  from Claude Code's own record, and its live screen, and takes what you
  type: a message box and keys for Enter, Esc, the arrows, Tab and
  `Ctrl-C`, enough to answer a permission prompt. A window session that
  reports a permission request gets a badge. Drafts stay in memory per
  session until crc accepts the input, including through reconnects.
  An acknowledgement means input was queued. If delivery is uncertain,
  check Screen before sending again. Reloading the page clears drafts.
  Reload an older phone page after upgrading crc.
  To let paired devices see recent Flow titles, step status and source
  changes across repositories, enable `phone_flows = true` and restart.
  This defaults to off. The Flows button shows up to 40 runs, the last
  80 steps of a run and a read-only diff preview at a gate. Refresh to
  update. Flow decisions stay on the Mac.
  The `+` starts a
  terminal or Claude Code in any local workspace without moving anything
  in the window on the computer. View > Copy Phone Pairing Link copies
  the address with the token a browser must present; without it the page
  shows nothing. A phone reaches it through a server of yours: set
  `phone_host` to a name you own and `phone_tunnel` to an ssh destination: crc keeps
  `ssh -N -R` open to your server with a key you put in its folder, and
  your reverse proxy there adds TLS and your sign-in. crc refuses a
  request under that name unless the proxy sends the secret crc made for
  it (`X-Crc-Proxy-Secret`), and refuses any other host name or origin.
  The tunnel ends at a listener of its own, on a port picked at each
  start, where `127.0.0.1` and `localhost` are refused too: a program on
  your server cannot skip the proxy by saying one of them.
  Plain terminals opened on the computer are offered only with
  `phone_shells`. Off unless turned on.
- **crc as an MCP server for agents**: `crc --mcp [folder]` answers on
  stdio, without a window, with the project's symbols and files from the
  index, bounded reads of files inside the folder, and the workspace's
  state and repositories. It only reads. Run > Copy crc MCP Server
  Command gives the line to add to an agent's settings.
- **Flows** ([guide](docs/flows.md)) lets you start with **Review only**
  and **Use example**. Check the folder and reviewer, then select **Start
  review** to get a read-only report. Open findings at their file and line
  or select **Draft a fix**. **Make a change** and **Fix a bug** use a
  separate Git worktree. An optional test command checks a clean copy of
  the proposed files, an agent reviews them and you decide whether to
  approve the commit. You can also write your own flow. `crc --flow run <file>` carries
  out a TOML file of steps: Claude Code and Codex, commands, questions to
  you, and Git. Steps run one after another, side by side or in a loop
  with a limit, in worktrees of their own, and the run goes on after a
  restart. A step that failed, was cut off or gave an answer of the wrong
  shape never counts as done. A loop that reaches its limit fails, or with
  `on_exhausted = "ask"` lets you allow one more pass or go on with what
  is there. Agents use the logins you have: accounts are
  named in `~/.config/crc/profiles.toml`, each with the folders it may work
  in, and a run never changes to another account. Agents and commands run
  in a sandbox. Commits, pushes and pull requests are shown to you first
  and wait for your approval, in the Flows window or with
  `crc --flow approve`. A flow that is not in
  `~/.config/crc/flows/` is shown to you before it can run at all.
  `crc --flow` lists the commands:

  ```sh
  /Applications/crc.app/Contents/MacOS/crc --flow
  ```
- **Terminal panel** (`` Ctrl-` `` or `Cmd-J`): sessions under the editor
  running your login shell in the project folder, on an xterm-compatible
  emulator of our own with 24-bit colour, scroll regions, alternate screen
  and bracketed paste. In Editor mode the panel is hidden until you open
  it: `` Ctrl-` ``, `Cmd-J`, View > Terminal or the terminal button in the
  toolbar, which stays lit while the panel shows. The same keys hide it
  again and leave its sessions running. `` Ctrl-Shift-` `` (View > New
  Terminal, or the + after the tabs) starts another session, showing the
  panel if it was hidden. Drag the panel's top edge to resize it; the
  button before Hide Panel in its header (View > Maximize Panel) gives it
  all the editor can spare, and the same button or a drag of the edge
  gives its own height back. The height, and whether the panel was
  showing, are remembered for the next launch; a panel left showing with
  no session to take back starts hidden rather than starting a shell.
  Each session runs in a small helper process of its
  own, so quitting crc (or a crash, or Restart to Update) leaves it
  running: the next crc on the same project takes its sessions back with
  what they printed, agents included; closing a tab ends its session.
  `Cmd`-click a path such as `src/main.rs:42:7` in the output to open it
  at that line, or a web address or a link a program marks (OSC 8) to
  open it in your browser; with `Cmd` held, the link under the pointer
  is underlined. Drag to select (past the top or bottom scrolls the
  history under the pointer), `Cmd-A` selects everything the session
  printed, `Cmd-C` copies, `Cmd-V` pastes. `Cmd-F` searches what the
  session printed (history and screen) from a small bar at the top
  right of the session: the match you are on is the strong amber, every
  match is a tick on the right-edge track (click one to go there),
  `Cmd-G` steps through them, and `Cmd-K` clears the screen and history
  without sending anything to the program. A program
  that asks for the mouse gets clicks, drags, the wheel and focus
  changes; hold Option or Shift to select text in it instead. A program
  can copy to the clipboard (OSC 52, as Claude Code does with what you
  drag over it), but never read it. A session that sends a notification
  (OSC 9, 777 or 99) or rings the bell gets a dot and a line in the status
  bar saying what it asked, until you type into it (a bell right after
  your keystroke is the program answering you, and is not counted); Home
  lists the waiting ones first.
- **Local Git** (`Cmd-Option-G`): branch and status, changed files, staged
  and working-tree diffs, whole-file, hunk and line stage/unstage (Space in
  the diff stages the hunk under the cursor or the selected lines), Stage All and
  Unstage All per section, commit with a message that can have a body
  (the subject counted against 50 characters, body lines against 72),
  amending the last commit while it is
  not yet pushed, and a right-click menu on every change.
  Git runs on workers and reads saved disk state; hooks and signing stay
  as Git has them. Branches switched, created, renamed and deleted from
  Source Control's branch menu, the palette or the branch in the status
  bar, an unmerged one only after asking; fetch, pull (fast-forward, or
  with rebase or merge when the branches have diverged) and push (never
  forced) from the buttons beside the branch, which count the commits to
  pull and push and say when the branch was last checked, or from the Git
  menu; and the caret line's blame in the status line.
- **Merge conflicts**, however the merge, rebase, cherry-pick or stash pop
  that left them was run: conflicted files get their own group in Source
  Control and the status bar says `MERGING` or `REBASING`. In the file,
  each conflict is washed in its side's colour with Accept Current,
  Incoming, Both and (with `diff3` or `zdiff3` markers) Base on its first
  line; or switch to side by side, where the current, base and incoming
  versions sit in aligned columns with the same buttons. Every accept is
  one undo step. Mark Resolved saves and stages the file once no markers
  are left, and refuses while any are. Git > Abort Merge or Rebase gives
  the operation up after asking, and Continue Rebase goes on once the
  conflicts are resolved.
- **Files you can trust**: ordinary saves use atomic replacement, keeping
  mode, links and symlink targets (preserving hard links can require an
  in-place write); a file changed by another program reloads if the tab is clean,
  and Save asks Overwrite, Cancel or Reload if it is not; a deleted file
  marks its tab unsaved; unsaved-changes prompts on close and quit; crash
  recovery of unsaved text; UTF-8 and UTF-16 BOMs, Windows-1252 and every
  line ending preserved. Files over 512 MB open read-only and files over
  2 GB are refused, both saying why. Local history keeps past versions of
  the files you edit, up to 2 MB each, for 30 days
  (`~/Library/Application Support/crc/history.db`): as opened, at each
  save, before a reload, when closed unsaved and after 30 seconds without
  typing. Each file an agent in a crc terminal writes is kept too, open
  or not, as that session's version. `.env` files, keys and `~/.ssh` are
  never kept; `local_history_exclude` leaves out more, and
  `local_history = false` turns it off. Undo and redo survive a restart: reopen a file that has
  not changed on disk since crc last saw it and they come back. Git >
  Recover Deleted File opens a deleted file's last
  version again, and Git > Clear History for This File or Clear All
  Local History deletes what was kept, after asking.
- **Split panes** (`Cmd-\`), up to four, each with its own tabs.
- **Explorer** in the sidebar: the project's files as a tree. A changed
  file's name takes the colour of its Git status, with a letter at the
  row's right edge: `M` modified, `A` added, `U` untracked, `D` deleted,
  `R` renamed, `C` in conflict. A folder with changes inside has a dot,
  in the conflict's colour when it holds one, and ignored files are
  dimmed. In a folder of several repositories the marks are for the one
  Source Control shows. The name field of New File, New Folder and
  Rename checks the name as you type and says what is wrong right under
  itself: a name that is taken or empty, `.` and `..`, a `/` in a
  rename. Return does nothing until the name is put right; spaces at
  either end are allowed, with a warning. Several
  items can be selected (`Cmd`-click, Shift-click) and moved to the Trash
  or have their paths copied together, with one question for all of them.
  A click on a file opens it and the keyboard stays in the document; a
  click on a folder, or View > Focus Explorer, puts it in the tree, where
  the arrows move, Return renames and typing jumps to a name. There,
  `Cmd-C`, `Cmd-X` and `Cmd-V` copy, cut and paste the selected files
  and folders, and Duplicate (the context menu, or File > Duplicate) puts
  a copy beside each. They go through the system clipboard, so a copy
  pastes in the Finder and files copied in the Finder paste into the
  cursor's folder. Nothing is ever replaced: a name that is taken gets
  `-copy`, then `-copy-2`. A cut item is dimmed until it is pasted,
  something else is copied or Escape calls it off, and its open tabs and
  local history move with it. A large copy runs in the background, and
  Escape in the tree stops it. Dragging moves: a drag that starts on a
  selected item takes the whole selection, on any other item that item
  alone, and what is carried shows beside the pointer. Picking an item
  up opens nothing: a file opens, and a folder opens or closes, when the
  press is let go where it went down. The folder it
  would go into lights up: a folder's row is that folder, a file's row
  the folder it is in, and the empty part of the list the project root.
  Hold Option to copy instead of move. Resting on a closed folder opens
  it, the tree scrolls near its top and bottom edges, and Escape calls
  the drag off. A folder cannot go into itself, and an item whose name
  is taken where it is dropped stays where it was while the rest go.
  A drag can leave the tree as well. Over the terminal the pane under
  the pointer lights up, and letting go types the paths there, quoted
  for the shell, moving nothing; over the editor the files open, in the
  pane under the pointer. Out of the window the drag goes on to the
  Finder and other apps, which can copy what it carries and never move
  it out of the project; brought back, it drops as if it had never left.
  Files and folders dragged in from the Finder, or from any app that
  drags files, are copied into the folder they are dropped on in the
  tree, never moved; dropped on the editor they open, as before. Where
  names they bring are taken, the drop asks once for all of them:
  Replace moves what is there to the Trash first, Keep Both copies
  under `-copy`, and Cancel copies nothing. What was done to the files
  can be taken back: with the keyboard in the tree, `Cmd-Z` undoes the
  last file operation (a new file or folder, a rename, a move, a copy, a
  duplicate, a move to the Trash, a drop that replaced an item), every
  item of it at once, and `Cmd-Shift-Z` does it again; Edit > Undo and
  Redo say which. Nothing is deleted or written over on the way: what
  an undo takes away goes to the Trash, and what went to the Trash
  comes back from it. An item that is no longer as the operation left
  it, or whose old place is taken, is skipped and said so, and nothing
  moves while a tab on it holds unsaved work or a copy is running. With
  the keyboard in a document, `Cmd-Z` is the document's.
- **Search view** (`Cmd-Shift-F`) in the sidebar: the project searched as
  you type, listed by file and line with each match marked, folding
  files, files to include and exclude, and Replace All; `Cmd-P` fuzzy
  file open, and `>` in the same box to run any menu command.
- **HTTP requests from `.http` files** (`Cmd-Return`) in the JetBrains and
  VS Code REST Client format, with environments and a response tab.
- **Markdown** is styled where it is written: its syntax hidden on lines
  the caret is not on, table columns lined up, fenced code coloured by its
  language, with a rendered preview beside it (`Cmd-E`, the divider
  dragged to size) or in the whole tab (`Cmd-Shift-E`), rendered by crc's
  own Markdown parser; images, PDFs, audio, video and office files open as
  Quick Look previews.
- **CSV and TSV open as a grid**: a header that stays put, row numbers,
  columns sized from the first rows, and a Table strip that says the
  file's shape and switches between Grid and Text (Escape goes to text).
  Click or arrow to a cell, press Return or just type to edit it, Return
  or Tab to commit; the Table menu and the right-click menu insert and
  delete rows and columns and clear a cell. Each change is one undo step
  in the file's own text, with its delimiter (comma, semicolon, tab or
  pipe), quoting and line endings kept, so Save writes what you see.
- **A native, themed UI** with a compact switch for Editor, Agents and
  Flows. Light and dark themes cover the editor and terminal. Choose one
  or follow the system. Selection animations respect macOS Reduce Motion.
  Home puts recent projects and common shortcuts together.
- Everything an editor needs: multiple cursors (`Cmd-D`, Option-click,
  Option-drag for a box), find and replace with regex in a small panel
  over the text (the current match in a stronger colour, a tick per
  match on the scrollbar, the last search offered again), go to line,
  comment toggle, line move and
  duplicate, auto-indent and auto-close, word-wise and Emacs motions, full
  Unicode with emoji and CJK, session restore, Dock and Finder integration.
- **Typing that knows the file.** Brackets and quotes close themselves. In
  HTML, Svelte, Vue, JSX and TSX a `>` that completes an opening tag adds
  its closing tag (not for void elements like `<br>` or a self-closing
  `/>`), `</` fills in the tag that is still open, and Return between a
  pair of tags puts the closing one on its own line. In HTML and Markdown
  `'` and a backtick type as themselves. Tab and Return indent by the same
  step: the one from `.editorconfig`, else the one the file already uses,
  else two spaces for HTML, CSS, JavaScript, TypeScript, JSON and YAML,
  tabs for Go and Makefiles, and four spaces elsewhere. `Cmd-/` uses the
  language's line comment, or wraps each line in `<!-- -->` in HTML and
  `/* */` in CSS; JSON has no comments, so it does nothing there.
- **A breadcrumb that fits.** A file outside the open project is shown
  from `~`, or by its last three folders when it is not under your home
  folder, instead of the whole path from `/`.

## What does not

- **Language coverage is the list above.** A grammar is vendored generated C
  pinned in `third_party/CHECKSUMS`; there is no SQL grammar, and Svelte
  and Vue files are highlighted as HTML.
- **MCP is the core of it.** crc does not answer a server's requests for
  sampling, elicitation or roots, does not sign in to an HTTP server
  (OAuth), and shows interactive MCP Apps as nothing: their results show
  as text. `crc --mcp` has no live editor state yet, only what is on disk
  and in the index.
- **The window starts the three built-in flows only.** One from a file of
  your own starts from the command line, and the window follows and decides
  it. There are no steps that call MCP tools, and only Claude Code and
  Codex can play a role.
  Pushing and opening a pull request from one were tried only against
  stand-ins for GitHub.
- **Git history is per file.** File History and Blame Heat walk one
  file's commits; there is no log of the whole repository or commit
  graph, and no merge or
  rebase of your own branches from the menus (start one in the terminal;
  crc resolves, aborts and continues it). Hunk and line staging cover tracked text
  changes; other change types use whole-file actions. Gutter marks compare
  with HEAD, not the index. Conflict markers must be Git's default seven
  characters.
- **Agent review keeps copies for file tools only.** Claude's Write and
  Edit calls in the Claude tab crc starts are copied first and can be
  undone. Files changed any other way while a terminal is busy (a shell
  command, an agent without hooks, or you in another editor) are listed
  too, compared with Git's staged copy, but can only be kept: no copy from
  before exists. `claude` typed in a crc shell gets the hooks only if you
  add them to its settings.
- **Agents mode is mostly local.** A workspace's sessions outlive crc;
  after a reboot they are started again (a new shell in the same folder, and
  `claude --continue`, which picks the folder's latest conversation, so
  two Claude sessions in one folder both resume the same one; the
  scrollback is gone). A session taken back after a restart has lost its link to the
  editor (`/ide` in Claude Code reconnects it), and pull requests and
  checks are polled rather than live. Only the terminals of the folder
  open in the editor come back after a reboot. On a server workspace,
  Claude runs without crc's review hooks (no Changed by agents group
  or undo for it), the editor cannot open its files, and nothing about
  the server itself (load, disk) is read. An ssh session typed in a
  local terminal is shown from its command line and `~/.ssh/config`
  alone.
- **The phone page is a remote keyboard, so guard it like one.** Whoever
  passes the sign-in in front of it and holds the pairing token can type
  into your sessions. crc does no sign-in of its own: the proxy on your
  server must, and TLS ends there, so that server is trusted. The screen
  is text without colour, the conversation is Claude Code's only, and
  with two agents in one folder the page says the conversation may be the
  other's. An agent is recognised by a process named `claude`. Sessions
  on a server workspace cannot be started from the page. There is no
  notification when an agent waits for you.
- **Office files use Quick Look.** xlsx, docx and pptx still open as
  read-only Quick Look previews. With DuckDB installed, Parquet, JSONL,
  NDJSON and SQLite files open as read-only grids (the first SQLite table).
  The Table strip's Query field runs SQL over the saved source as `here`;
  results are read-only grids with Back to file and Export CSV. DuckDB
  runs as an installed command, with a 30-second timeout and bounded
  output; crc does not bundle or install it.
- **No minimap.** Folding is by indentation, not by syntax.
- **Markdown styling has edges.** Italic is not drawn on lines with
  non-ASCII text, and bold there is the regular face drawn twice; a line
  with right-to-left text shows its syntax; a wrapped row breaks by the
  raw text's width, hidden syntax included; heading sizes are the body
  size.
- **Panes are a way of looking.** A file is open in one pane at a time, and
  a session restores every pane's files into one pane.
- **Bounded by design.** Project search skips files over 2 MiB and shows the
  first 500 matches; gutter marks stop at 2 MiB; the bracket matcher counts
  its own pair only and does not skip strings or comments.
- **Text input is new.** Dead keys and IME go through macOS text input and
  need wider testing across layouts.
- **Updates install when you ask, not before.** Once a day crc asks GitHub
  for the list of releases and says in the status line if a newer one
  exists; `update_check = false` turns that off, and it downloads nothing.
  Help > Check for Updates downloads the release's DMG and checks it: its
  SHA256SUMS, a signature from crc's developer with crc's bundle id,
  Gatekeeper's notarization check, and a version newer than the running
  one. Then Help > Restart to Update, or the row on Home, quits the way
  Cmd-Q does (unsaved documents ask first), puts the new app where the old
  one was and opens it. If that cannot be done (an app in a folder you
  cannot write to), crc keeps running and the status line says why.
  Help > Restart crc quits the same way and opens the app as it is on
  disk; when crc.app was replaced under a running crc (an install from
  one of its own terminals), the status line says so with a Restart
  button and Home offers Restart crc, since macOS withholds the app's
  permissions from the old process until it is reopened.
- **macOS only, and deliberately so.**

## Keys

| | |
|---|---|
| arrows, Home/End, PageUp/PageDown | move |
| shift + any of those | extend the selection |
| click, drag, shift-click | position and select |
| `Cmd-A` | select all |
| `Cmd-C` / `Cmd-X` / `Cmd-V` | copy, cut, paste |
| `Cmd-Z` / `Cmd-Shift-Z` | undo, redo |
| `Cmd-F` | find; Tab switches to replace; Enter cycles or replaces |
| `Cmd-/` | toggle comment |
| `Cmd-Shift-D` | duplicate line |
| `Cmd-Shift-Up/Down` | move line; in a terminal, the previous / next prompt sent to Claude Code |
| Tab / Shift-Tab | indent / outdent selection |
| `Cmd-P` | fuzzy file open; in Agents mode, switch sessions (`/` for files) |
| `Cmd-Option-G` | local Source Control |
| `Cmd-Return` in Source Control | commit staged changes |
| `Cmd-Return` in a `.http` file | send the request under the caret |
| `Cmd-\` | split the editor to the right |
| `Cmd-Option-[` / `Cmd-Option-]` | focus the previous / next pane |
| `Cmd-Option-W` | close the pane |
| `Cmd-\` / `Cmd-Shift-\` (Agents mode) | split the terminal pane with the keyboard to the right / down |
| drag the line between two terminal panes, or double-click it | resize them / even the split |
| `F12`, Cmd-click | go to definition |
| `F1` | hover information for the symbol at the caret |
| `Ctrl-Space` | completion; Tab takes the suggestion, Up/Down pick another (then Return takes it too), Option-1 to 9 take one directly, Escape closes |
| Escape in a picker/panel | dismiss |
| `Cmd-F` / `Cmd-Shift-F` | find in file / the Search view in the sidebar |
| `Cmd-Option-F` | find in every terminal's history; Return shows the session with its find bar on the match |
| Option-Return in a terminal's find bar | list the lines with a match over the screen (or the bar's Filter chip); Up/Down choose, Return or a click jumps, Escape closes the list |
| `Cmd-L` | go to line |
| `Cmd-D` | select word, then next occurrence as another cursor |
| Option-click | add a cursor |
| Option-drag | select a box: the same columns on every row, a cursor each |
| Escape | back to one cursor |
| `Cmd-O` / `Cmd-Shift-O` | open file / open folder |
| `Cmd-S` / `Cmd-Shift-S` | save / save as; File > Revert to Saved goes back to disk |
| `Cmd-,` | Settings page |
| `Cmd-=` / `Cmd--` / `Cmd-0` | zoom the code font in, out, back to 13 |
| `Cmd-Shift-C` | Claude Code tab |
| `Cmd-Option-C` in a terminal | copy the selection as one line, joining the rows a program broke a long command over |
| `Cmd-Shift-A` | Editor / Agents |
| `Cmd-Shift-N` | new workspace: a folder, or a branch in its own worktree, with a terminal |
| `Cmd-T` (Agents mode) | another terminal in the selected workspace |
| `Ctrl-1..9`, `Cmd-Shift-U` | show a workspace / the next agent waiting on you |
| `Cmd-Option-I` (Agents mode) | hide or show the workspace inspector |
| `` Ctrl-` `` / `Cmd-J` | show or hide the terminal panel |
| `` Ctrl-Shift-` `` | new terminal, showing the panel if it is hidden |
| `>` in `Cmd-P` | run a menu command |
| `Cmd-N` | new file: a name field in the sidebar |
| `Cmd-B` | toggle sidebar |
| View > Focus Explorer | the keyboard in the Explorer's tree, on the open file's row |
| `Cmd`-click, Shift-click in the Explorer | select several items |
| arrows, Left / Right in the Explorer | move; close or open a folder, step out of it or into it |
| Return or `F2` in the Explorer | rename in place |
| Space / `Cmd-Down` in the Explorer | open and stay in the tree / open and move to the document |
| type in the Explorer | jump to the next name that starts with it |
| `Cmd-Delete` in the Explorer | move the selection to the Trash, after asking |
| `Cmd-C` / `Cmd-X` / `Cmd-V` in the Explorer | copy or cut the selected files and folders, paste into the cursor's folder; also to and from the Finder |
| `Cmd-Z` / `Cmd-Shift-Z` in the Explorer | undo the last file operation, every item of it, and redo it |
| Escape in the Explorer | stop a copy that is running, or call off a cut |
| drag in the Explorer | move the selection, or the item pressed, into the folder under the pointer |
| Option-drag in the Explorer | copy there instead; a name that is taken gets `-copy` |
| Escape while dragging in the Explorer | call the drag off |
| `Cmd-1..9`, `Cmd-[`, `Cmd-]` | switch tabs |
| `Cmd-Shift-[`, `Cmd-Shift-]` | move the tab left or right: the terminal's while it has the keyboard, else the document's |
| drag a tab, or right-click it | reorder or manage tabs |
| scroll over the tab strip | reveal overflowed tabs |
| double-click empty tab strip | new file |
| `Cmd-W` / `Cmd-Q` | close tab, quit |
| Option-arrows, Option-Backspace | word-wise motion and deletion |
| `Ctrl-A/E/K/D/B/F/P/N` | the macOS Emacs bindings |

## Design decisions

**macOS only, no wgpu.** Going straight to Metal via `objc2` costs ~10 crates
instead of ~200, and one build script instead of ~40. The price is that a
Linux or Windows port means writing a second backend from scratch. That was a
deliberate trade, not an oversight.

**CoreText, not a Rust font stack.** It ships with the OS, handles hinting and
complex-script shaping better than anything we would write, and costs zero
dependencies.

**Our own rope.** `src/text/rope.rs` is a persistent B-tree. Not
[Not Invented Here]: the rope's API shape dictates undo, multi-cursor,
syntax-tree sync and eventual CRDT merging, so it is core to the product
rather than plumbing. Because it is persistent, `Rope::clone` is O(1) and
shares structure, which is what makes whole-buffer undo snapshots cheap and
will let a background thread parse a consistent snapshot while you keep
typing.

**One draw call per frame.** Every glyph is an instance of one quad. Drawing a
screen of text is a single `drawPrimitives` with no per-frame geometry work.

## Supply chain

The dependency tree is **14 crates, one vendored build script, zero proc
macros**, and that build script has been read line by line.

tree-sitter is compiled from C checked into `third_party/` with our own
`build.rs`, rather than taken as a crate. The crate would have cost 29 crates,
10 build scripts and a proc macro, because `serde_json` is one of its *build*
dependencies.

This is not incidental. Cargo runs arbitrary code at build time via `build.rs`
and at compile time via proc macros, with no allowlist, no `--ignore-scripts`,
and no minimum release age. Every dependency is pinned exactly (`=x.y.z`), and
CI fails if a new build script or any proc-macro crate enters the tree.

Details, including the review of every build script, are in
[`docs/dependency-review.md`](docs/dependency-review.md). Read it before
proposing a dependency.

The phone page is the one place with npm packages. `web/phone/` builds
it with Svelte, Vite and Tailwind: 13 development dependencies pinned
exactly, 109 packages in the lockfile, installed with `npm ci` and install
scripts off. Its output is one file with no outside references,
committed as `src/phone/page.html`, so building crc needs no Node and
runs none of that code, and `scripts/check-phone-page.sh` fails when the
committed page is not what the sources build.

`vendor/` is not committed (16MB against 132KB of source). Run
`scripts/vendor.sh` for a fully offline, auditable build.

## Layout

```
src/text/rope.rs        persistent B-tree rope
src/text/buffer/        cursor, selection, undo, files, edit tracking
src/text/documents.rs   open tabs
src/syntax/             tree-sitter parsing and highlight queries
src/project/tree.rs     sidebar file tree
src/project/finder.rs   Cmd-P fuzzy matching
src/project/git.rs      local Git commands, status parsing and bounded diffs
src/platform/git_panel.rs native Source Control panel and workers
src/http/               .http request files, environments, curl runner
src/json.rs             JSON reader and printer, shared by HTTP and LSP
src/project/workspace.rs workspaces: member repositories, notes, Home's summary
src/mcp_client/         MCP servers crc talks to: config, both eras, stdio and HTTP
src/mcp_server.rs       crc --mcp: the project and workspace for agents
src/provider/           Claude Code and Codex as programs: accounts, launch, results
src/flow/               crc --flow: definitions, the run's state, its runner, sandbox
src/lsp/                language servers: registry, stdio transport, client
src/phone/              the phone page's server, its ssh tunnel, the built page
web/phone/              sources of the phone page (Svelte), built into src/phone/page.html
src/project/watch.rs    FSEvents watcher for the project root
src/platform/dispatch.rs main-thread wake-ups from other threads
src/render/font.rs      CoreText shaping and paged glyph rasterization
src/render/layout/      visible lines to glyph quads, hit testing
src/render/metal.rs     pipeline, instance buffer, one draw call
src/render/shader.metal vertex + fragment
src/platform/window.rs  NSWindow, input, event loop
src/platform/latency.rs keystroke-to-present timing
src/platform/session.rs what was open last time
examples/               benchmarks and headless render dumps
```

## Reporting a problem

Help > Report a Problem opens a new GitHub issue in your browser with the
version, your macOS version and the last crash (if any) filled in; crc
sends nothing itself. Crash logs are in `~/Library/Logs/crc` (Help > Show
Crash Logs), and so is `jank.log`, one line for each moment the window
took longer than 33 ms, with what took the time and the functions it
was in. Or open an issue by hand with what you did, what you
expected, what happened, and the version from crc > About crc or
`crc --version`. A screenshot helps more than a long description.

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md). The short version: a dependency needs
a real argument, and performance claims need a measurement.

## Licence

GPL-3.0-or-later. See [LICENSE](LICENSE).
