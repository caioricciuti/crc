//! `crc --flow ...`: flows from the command line.
//!
//! It changes a run only by asking its runner, as the window will.

use super::acts::{Act, End};
use super::api::{self, Definition, Error, Review, Seen};
use super::builtin::Builtin;
use super::deed::Deed;
use super::def::{Flow, Git, Node, Step, Work};
use super::remove::Kept;
use super::runner;
use super::state::{Key, RunStatus, Status};
use super::store::Store;
use crate::provider::Access;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: crc --flow check <file>
       crc --flow run <file> [input=value]... [--as role=profile]... [--repo folder] [--read folder]...
       crc --flow run change|fix task=... [check=command] [--as role=profile]... [--repo folder] [--read folder]...
       crc --flow run review task=... [--as reviewer=profile] [--repo folder]
       crc --flow trust <file>
       crc --flow list
       crc --flow show <run>
       crc --flow log <run> <step>
       crc --flow approve <run> <step>
       crc --flow reject <run> <step> [why]
       crc --flow more <run> <loop>
       crc --flow take <run> <loop>
       crc --flow cancel <run>
       crc --flow resume <run> [step]
       crc --flow remove <run> [--discard]
       crc --flow probe [profile]";

/// Runs one command and gives the exit code: 0 when it was done, 1 when it
/// could not be, 2 for one that is not a command.
pub fn run(args: &[&str]) -> i32 {
    let done = match args {
        ["check", file] => check(Path::new(file)),
        ["run", file, rest @ ..] => begin(file, rest),
        ["trust", file] => trust(Path::new(file)),
        ["list"] => list(),
        ["show", id] => show(id),
        ["log", id, step] => log(id, step),
        ["approve", id, step] => decide(id, |store| api::approve(store, id, key(step)?)),
        ["reject", id, step] => reject(id, step, "rejected"),
        ["reject", id, step, why] => reject(id, step, why),
        ["more", id, name] => decide(id, |store| api::one_more(store, id, name)),
        ["take", id, name] => decide(id, |store| api::take(store, id, name)),
        ["cancel", id] => decide(id, |store| api::cancel(store, id)),
        ["resume", id] => decide(id, |store| api::resume(store, id)),
        ["resume", id, step] => decide(id, |store| api::retry(store, id, key(step)?)),
        ["remove", id] => remove(id, false),
        ["remove", id, "--discard"] => remove(id, true),
        // The runner itself, started by the others.
        ["runner", id] => api::open().and_then(|store| runner::carry_out(&store, id)),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match done {
        Ok(()) => 0,
        Err(why) => {
            eprintln!("crc: {why}");
            1
        }
    }
}

fn key(step: &str) -> Result<Key, String> {
    step.parse()
}

fn reject(id: &str, step: &str, why: &str) -> Result<(), String> {
    decide(id, |store| {
        let run = api::load(store, id)?.run;
        // No step of a flow has the name of a loop.
        match run.asking().iter().any(|(l, _)| l.id == step) {
            true => api::give_up(store, id, step, why),
            false => api::reject(store, id, key(step)?, why),
        }
    })
}

fn decide(id: &str, what: impl FnOnce(&Store) -> Result<(), Error>) -> Result<(), String> {
    what(&api::open()?).map_err(|why| said(why, id))
}

/// `why`, with the command that helps.
fn said(why: Error, id: &str) -> String {
    match why {
        Error::NotAgreed => "you have not agreed to this flow as it is now".into(),
        Error::Unbound(role) => format!("who is the {role}? Say --as {role}=profile"),
        Error::NoAnswer => {
            format!("asked, and not answered yet; crc --flow show {id} says how it stands")
        }
        Error::Said(why) => why,
    }
}

fn check(file: &Path) -> Result<(), String> {
    print!("{}", plan(api::read(file)?.flow()));
    Ok(())
}

/// Shows what the flow does, which is what can be agreed to from then on.
fn introduce(store: &Store, file: &Path, definition: &Definition) -> Result<(), String> {
    eprint!("{}", plan(definition.flow()));
    store.note_shown(definition.text())?;
    Err(format!(
        "you have not agreed to this flow as it is now. If it may do the above:\n\
         crc --flow trust {}",
        crate::platform::remote::quote(&file.to_string_lossy())
    ))
}

fn trust(file: &Path) -> Result<(), String> {
    let definition = api::read(file)?;
    let store = api::open()?;
    match store.trust(definition.text())? {
        true => Ok(()),
        false => introduce(&store, file, &definition),
    }
}

/// What the flow would do, in full.
pub(crate) fn plan(flow: &Flow) -> String {
    let limits = &flow.limits;
    let mut out = format!(
        "{}: at most {} at once, {} agent runs, {} minutes\n",
        flow.name, limits.parallel, limits.agent_runs, limits.wall_minutes
    );
    for node in &flow.nodes {
        match node {
            Node::Step(step) => out += &line(step, "  "),
            Node::Loop(l) => {
                let then = if l.asks { ", then asks you," } else { "" };
                let after = after(&l.needs);
                out += &format!("  {}{after}: up to {} passes{then} of\n", l.id, l.max);
                for step in &l.steps {
                    out += &line(step, "    ");
                }
            }
        }
    }
    out
}

fn after(needs: &[String]) -> String {
    match needs {
        [] => String::new(),
        _ => format!(", after {}", needs.join(", ")),
    }
}

fn line(step: &Step, indent: &str) -> String {
    let what = match &step.work {
        Work::Agent(agent) => {
            let may = match (agent.access, agent.shell) {
                (Access::Read, _) => "reads",
                (Access::Write, false) => "writes",
                (Access::Write, true) => "writes and runs commands",
            };
            format!("the {} {may}", agent.role)
        }
        // Quoted, so where an argument ends is never a guess.
        Work::Shell(shell) => format!("runs {:?}", shell.run),
        Work::Human { .. } => "asks you".to_owned(),
        Work::Git(Git::Integrate { trees, .. }) => {
            format!("puts together what was done in {}", trees.join(" and "))
        }
        Work::Git(Git::Commit { .. }) => "asks you, then commits what is".to_owned(),
        Work::Git(Git::Push { commit, remote }) => {
            format!("asks you, then pushes {commit} to {remote}")
        }
        Work::Git(Git::OpenPr { push, .. }) => {
            format!("asks you, then opens a pull request for {push}")
        }
    };
    let tree = step
        .tree()
        .map(|(name, _)| format!(" in {name}"))
        .unwrap_or_default();
    format!("{indent}{}{}: {what}{tree}\n", step.id, after(&step.needs))
}

/// The flow crc comes with that `name` is, unless it is the path of a file.
/// A path with a `/` in it, or one that ends in `.toml`, is always a file.
fn builtin(name: &str) -> Result<Option<Builtin>, String> {
    if name.contains('/') || name.ends_with(".toml") {
        return Ok(None);
    }
    match Builtin::named(name) {
        Some(_) if Path::new(name).exists() => Err(format!(
            "{name} is a flow crc comes with and a file here; say ./{name} for the file"
        )),
        found => Ok(found),
    }
}

fn begin(file: &str, rest: &[&str]) -> Result<(), String> {
    if let Some(builtin) = builtin(file)? {
        return begin_builtin(builtin, rest);
    }
    let file = Path::new(file);
    let definition = api::read(file)?;
    let store = api::open()?;
    if !api::is_agreed(&store, &definition)? {
        return introduce(&store, file, &definition);
    }
    let Given {
        inputs,
        roles,
        repo,
        reads,
    } = given(rest)?;
    let started = api::start(&store, &definition, &repo, &reads, inputs, &roles)
        .map_err(|why| said(why, ""))?;
    started_it(&started);
    Ok(())
}

fn begin_builtin(builtin: Builtin, rest: &[&str]) -> Result<(), String> {
    let Given {
        mut inputs,
        roles,
        repo,
        reads,
    } = given(rest)?;
    let task = inputs
        .remove("task")
        .ok_or_else(|| format!("{} needs task=\"what to do\"", builtin.name()))?;
    let check = inputs.remove("check");
    if let Some(name) = inputs.keys().next() {
        return Err(format!("{} has no input called {name}", builtin.name()));
    }
    let store = api::open()?;
    let started = api::start_builtin(&store, builtin, &repo, &reads, &task, check, &roles)
        .map_err(|why| said(why, ""))?;
    started_it(&started);
    Ok(())
}

fn started_it(started: &api::Started) {
    if started.without_changes {
        eprintln!("crc: it starts from the last commit, without what is not committed yet");
    }
    println!("{}", started.id);
}

/// What a run is begun with: its inputs, its roles, the repository, and
/// the other folders its agents may read.
struct Given {
    inputs: BTreeMap<String, String>,
    roles: BTreeMap<String, String>,
    repo: PathBuf,
    reads: Vec<PathBuf>,
}

fn given(rest: &[&str]) -> Result<Given, String> {
    let mut inputs = BTreeMap::new();
    let mut roles = BTreeMap::new();
    let mut repo = PathBuf::from(".");
    let mut reads = Vec::new();
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let mut next = |what: &str| rest.next().copied().ok_or(format!("{arg} takes {what}"));
        let (into, pair) = match *arg {
            "--repo" => {
                repo = next("a folder")?.into();
                continue;
            }
            "--read" => {
                reads.push(next("a folder")?.into());
                continue;
            }
            "--as" => (&mut roles, next("role=profile")?),
            pair => (&mut inputs, pair),
        };
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| format!("{pair:?} is not name=value"))?;
        if into.insert(name.to_owned(), value.to_owned()).is_some() {
            return Err(format!("{name} is given twice"));
        }
    }
    Ok(Given {
        inputs,
        roles,
        repo,
        reads,
    })
}

fn list() -> Result<(), String> {
    for run in api::open()?.list()? {
        println!(
            "{}  {:<9}  {}  {}",
            run.id,
            run.status,
            run.flow,
            run.repo.display()
        );
    }
    Ok(())
}

fn remove(id: &str, discard: bool) -> Result<(), String> {
    let left = api::remove(&api::open()?, id, discard).map_err(|why| match why {
        Kept::NotOver => format!("it is not over; crc --flow cancel {id}"),
        Kept::OnlyHere(only) => format!(
            "what was done in {} is in no commit and would be gone:\n  {}\n\
             If that is fine: crc --flow remove {id} --discard",
            if only.len() == 1 { "this" } else { "these" },
            only.join("\n  ")
        ),
        Kept::Unknown(why) => {
            format!("{why}\nTo forget the run anyway: crc --flow remove {id} --discard")
        }
        Kept::Said(why) => why,
    })?;
    for folder in left {
        eprintln!(
            "crc: {} is no worktree Git knows, and was left",
            folder.display()
        );
    }
    Ok(())
}

fn show(id: &str) -> Result<(), String> {
    let seen = api::load(&api::open()?, id)?;
    let cut_off = seen.is_cut_off();
    let Seen { run, beginning, .. } = seen;
    let status = run.status();
    let word = if cut_off { "cut off" } else { status.word() };
    println!(
        "{} in {}: {word}",
        run.flow().name,
        beginning.repo.display()
    );
    let changed = api::changed_since(&beginning);
    for (n, folder) in beginning.context.iter().enumerate() {
        let mut line = format!("  reads {}", folder.display());
        if let Some(was) = beginning.seen.get(n) {
            let head = was.head.get(..12).unwrap_or(&was.head);
            line += &format!(" at {}", if head.is_empty() { "no commit" } else { head });
            if !was.changes.is_empty() {
                line += " with changes in no commit";
            }
        }
        if changed.contains(folder) {
            line += ", changed since";
        }
        println!("{line}");
    }
    if let RunStatus::Failed(why) = &status {
        println!("  {why}");
    }
    for (key, place) in run.places() {
        let tries = match place.attempts {
            0 | 1 => String::new(),
            n => format!(", {n} attempts"),
        };
        let why = match &place.status {
            Status::Failed(why) => format!(": {why}"),
            Status::Running if place.deed.is_some() => {
                ", and may wait for a touch on your key".to_owned()
            }
            Status::Succeeded => match place.output.as_ref().and_then(|o| o.get("url")) {
                Some(url) => format!(": {}", url.as_str().unwrap_or_default()),
                None => String::new(),
            },
            _ => String::new(),
        };
        println!("  {key}: {}{tries}{why}", place.status.word());
        if let Some(review) = place.output.as_ref().and_then(api::review) {
            print!("{}", reviewed(&review));
        }
    }
    for (key, place) in run.places() {
        if place.status == Status::Waiting && status == RunStatus::Waiting {
            let asked = match &place.deed {
                Some(deed) => Deed::read(deed)
                    .ok_or_else(|| format!("what {key} would do cannot be read"))?
                    .says(),
                None => run.prompt(key)?,
            };
            println!("\n{}\n", asked.trim_end());
            println!("crc --flow approve {id} {key}");
            println!("crc --flow reject {id} {key} \"why\"");
        }
    }
    for (l, passes) in run.asking() {
        if status == RunStatus::Waiting {
            println!(
                "\n{} took {passes} passes, and its end was not reached.\n\n\
                 One more, and the agent runs it takes:\ncrc --flow more {id} {}\n\
                 Go on with what is there:\ncrc --flow take {id} {}\n\
                 End the run:\ncrc --flow reject {id} {} \"why\"",
                l.id, l.id, l.id, l.id
            );
        }
    }
    if cut_off || status == RunStatus::Paused {
        println!("\ncrc --flow resume {id}");
    }
    Ok(())
}

/// What a reviewer said, under its step.
fn reviewed(review: &Review) -> String {
    let one_line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    if let Some(verdict) = &review.verdict {
        out += &format!("    {verdict}: {}\n", one_line(&review.summary));
    } else {
        out += &format!("    {}\n", one_line(&review.summary));
    }
    for found in &review.findings {
        out += &format!(
            "    - {}, {}:{}: {}\n",
            found.severity,
            one_line(&found.file),
            found.line,
            one_line(&found.problem)
        );
    }
    out
}

/// What an agent said it did, a line for each.
fn did(acts: &[Act]) -> String {
    let line = |act: &Act| {
        let end = match act.end {
            None => " (not ended)".to_owned(),
            Some(End { failed: false, .. }) => String::new(),
            Some(End { code: Some(n), .. }) => format!(" (exit code {n})"),
            Some(_) => " (failed)".to_owned(),
        };
        let about = act.about.as_deref().unwrap_or_default();
        format!("{} {about}{end}\n", act.tool)
    };
    acts.iter().map(line).collect()
}

/// What a command printed or an agent said it did, at each attempt that is
/// still kept.
fn log(id: &str, step: &str) -> Result<(), String> {
    let key = key(step)?;
    let store = api::open()?;
    let acts = api::acts(&store, id, &key)?;
    let printed: Vec<Option<String>> = (api::printed(&store, id, &key)?.into_iter().zip(acts))
        .map(|(printed, acts)| printed.or_else(|| Some(did(&acts?))))
        .collect();
    if printed.iter().all(Option::is_none) {
        return Err(format!("nothing {key} printed or did is kept"));
    }
    for (n, text) in printed.iter().enumerate() {
        let Some(text) = text else { continue };
        if printed.len() > 1 {
            println!("attempt {}:", n + 1);
        }
        println!("{}", text.trim_end());
    }
    Ok(())
}
