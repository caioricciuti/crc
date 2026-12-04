//! `crc --flow ...`: flows from the command line.
//!
//! It changes a run only by asking its runner, as the window will.

use super::deed::Deed;
use super::def::{self, Flow, Git, Node, Step, Work};
use super::state::{Event, Key, RunStatus, Status};
use super::store::{self, Beginning, Bound, Store};
use super::{redact, runner};
use crate::project::snapshot::{self, Repo};
use crate::project::worktree;
use crate::provider::Access;
use crate::provider::profile::{self, Profile};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const USAGE: &str = "usage: crc --flow check <file>
       crc --flow run <file> [input=value]... [--as role=profile]... [--repo folder]
       crc --flow trust <file>
       crc --flow list
       crc --flow show <run>
       crc --flow log <run> <step>
       crc --flow approve <run> <step>
       crc --flow reject <run> <step> [why]
       crc --flow cancel <run>
       crc --flow resume <run> [step]
       crc --flow remove <run> [--discard]
       crc --flow probe [profile]";

/// How long a runner has to answer a request.
const ANSWER: Duration = Duration::from_secs(15);

/// After how long without a runner there will be no answer.
const GONE: Duration = Duration::from_secs(3);

/// Runs one command and gives the exit code: 0 when it was done, 1 when it
/// could not be, 2 for one that is not a command.
pub fn run(args: &[&str]) -> i32 {
    let done = match args {
        ["check", file] => check(Path::new(file)),
        ["run", file, rest @ ..] => begin(Path::new(file), rest),
        ["trust", file] => trust(Path::new(file)),
        ["list"] => list(),
        ["show", id] => show(id),
        ["log", id, step] => log(id, step),
        ["approve", id, step] => key(step).and_then(|key| ask(id, vec![Event::Approved(key)])),
        ["reject", id, step] => reject(id, step, "rejected"),
        ["reject", id, step, why] => reject(id, step, why),
        ["cancel", id] => ask(id, vec![Event::CancelAsked]),
        ["resume", id] => resume(id),
        ["resume", id, step] => key(step).and_then(|key| ask(id, vec![Event::Retried(key)])),
        ["remove", id] => remove(id, false),
        ["remove", id, "--discard"] => remove(id, true),
        // The runner itself, started by the others.
        ["runner", id] => open().and_then(|store| runner::carry_out(&store, id)),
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

fn open() -> Result<Store, String> {
    Store::open(&store::default_dir().ok_or("there is no home folder")?)
}

fn key(step: &str) -> Result<Key, String> {
    step.parse()
}

fn reject(id: &str, step: &str, why: &str) -> Result<(), String> {
    let why = redact::clean(why, &[]);
    ask(id, vec![Event::Rejected(key(step)?, why)])
}

/// The flow in `file`, with its text.
fn read(file: &Path) -> Result<(String, Flow), String> {
    let text = std::fs::read_to_string(file).map_err(|e| format!("{}: {e}", file.display()))?;
    match def::parse(&text) {
        Ok(flow) => Ok((text, flow)),
        Err(errors) => {
            let lines: Vec<String> = errors
                .iter()
                .map(|e| format!("{}:{}: {}", file.display(), e.line, e.message))
                .collect();
            Err(lines.join("\n"))
        }
    }
}

fn check(file: &Path) -> Result<(), String> {
    let (_, flow) = read(file)?;
    print!("{}", plan(&flow));
    Ok(())
}

/// Whether the person wrote the flow at `file` for themselves, so there is
/// nothing to show them. Any other came with a repository or from elsewhere.
fn is_own(file: &Path) -> bool {
    let own = profile::path().and_then(|p| Some(p.parent()?.join("flows")));
    let real = |path: &Path| std::fs::canonicalize(path).ok();
    match (real(file), own.and_then(|own| real(&own))) {
        (Some(file), Some(own)) => file.starts_with(own),
        _ => false,
    }
}

/// Shows what the flow does, which is what can be agreed to from then on.
fn introduce(store: &Store, file: &Path, definition: &str, flow: &Flow) -> Result<(), String> {
    eprint!("{}", plan(flow));
    store.note_shown(definition)?;
    Err(format!(
        "you have not agreed to this flow as it is now. If it may do the above:\n\
         crc --flow trust {}",
        crate::platform::remote::quote(&file.to_string_lossy())
    ))
}

fn trust(file: &Path) -> Result<(), String> {
    let (definition, flow) = read(file)?;
    let store = open()?;
    match store.trust(&definition)? {
        true => Ok(()),
        false => introduce(&store, file, &definition, &flow),
    }
}

/// What the flow would do, in full.
fn plan(flow: &Flow) -> String {
    let limits = &flow.limits;
    let mut out = format!(
        "{}: at most {} at once, {} agent runs, {} minutes\n",
        flow.name, limits.parallel, limits.agent_runs, limits.wall_minutes
    );
    for node in &flow.nodes {
        match node {
            Node::Step(step) => out += &line(step, "  "),
            Node::Loop(l) => {
                out += &format!("  {}{}: up to {} passes of\n", l.id, after(&l.needs), l.max);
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

fn begin(file: &Path, rest: &[&str]) -> Result<(), String> {
    // Not before real agents were seen to carry one out.
    if !cfg!(debug_assertions) {
        return Err("running a flow is not built yet; check, list and show work".into());
    }
    let (definition, flow) = read(file)?;
    let store = open()?;
    if !is_own(file) && !store.is_trusted(&definition)? {
        return introduce(&store, file, &definition, &flow);
    }
    let mut inputs = BTreeMap::new();
    let mut roles = BTreeMap::new();
    let mut repo = PathBuf::from(".");
    let mut rest = rest.iter();
    while let Some(arg) = rest.next() {
        let mut next = |what: &str| rest.next().copied().ok_or(format!("{arg} takes {what}"));
        let (into, pair) = match *arg {
            "--repo" => {
                repo = next("a folder")?.into();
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
    // What a run is given is kept with it, and goes into prompts.
    for (name, value) in &inputs {
        if redact::has_credential(value) {
            return Err(format!(
                "{name} seems to hold a credential, and a run is kept on disk; leave it out"
            ));
        }
    }
    let repo = std::fs::canonicalize(&repo).map_err(|e| format!("{}: {e}", repo.display()))?;
    let repo = snapshot::top(&repo).unwrap_or(repo);
    let roles = bind(&flow, &roles, &repo)?;
    let base = Repo::at(&repo)?.commit_at(&repo, "HEAD")?;
    if worktree::is_dirty(&repo)? {
        eprintln!("crc: it starts from the last commit, without what is not committed yet");
    }
    let id = store.begin(&Beginning {
        definition,
        repo,
        base,
        inputs,
        roles,
    })?;
    runner::launch(&store, &id)?;
    println!("{id}");
    Ok(())
}

/// The account for each role of `flow`, which the person named one by one:
/// there is no usual one to fall back on.
fn bind(
    flow: &Flow,
    given: &BTreeMap<String, String>,
    repo: &Path,
) -> Result<BTreeMap<String, Bound>, String> {
    let agents: Vec<(&Step, &def::Agent)> = flow
        .nodes
        .iter()
        .flat_map(|n| n.steps())
        .filter_map(|step| match &step.work {
            Work::Agent(agent) => Some((step, agent)),
            _ => None,
        })
        .collect();
    if let Some(role) = given
        .keys()
        .find(|role| !agents.iter().any(|(_, a)| a.role == **role))
    {
        return Err(format!("{} has no role called {role}", flow.name));
    }
    if agents.is_empty() {
        return Ok(BTreeMap::new());
    }
    let path = profile::path().ok_or("there is no home folder")?;
    let profiles = profile::load(&path).map_err(|e| e.join("\n"))?;
    let of = |role: &str| -> Result<&Profile, String> {
        let id = given
            .get(role)
            .ok_or_else(|| format!("who is the {role}? Say --as {role}=profile"))?;
        profiles
            .iter()
            .find(|p| p.id == *id)
            .ok_or_else(|| format!("{} has no profile {id}", path.display()))
    };
    let mut bound = BTreeMap::new();
    for (step, agent) in &agents {
        let profile = of(&agent.role)?;
        if !profile.allows(repo) {
            return Err(format!(
                "the profile {} may not work on {}",
                profile.id,
                repo.display()
            ));
        }
        if let Some(other) = &agent.different_provider_from
            && let Some((_, theirs)) = agents.iter().find(|(s, _)| s.id == *other)
            && of(&theirs.role)?.provider == profile.provider
        {
            return Err(format!(
                "{} and {other} are to have different providers, and both have {}",
                step.id,
                profile.provider.name()
            ));
        }
        bound.insert(
            agent.role.clone(),
            Bound {
                profile: profile.id.clone(),
                pin: profile.pin(),
            },
        );
    }
    Ok(bound)
}

fn list() -> Result<(), String> {
    for run in open()?.list()? {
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
    for folder in super::remove::remove(&open()?, id, discard)? {
        eprintln!(
            "crc: {} is no worktree Git knows, and was left",
            folder.display()
        );
    }
    Ok(())
}

fn show(id: &str) -> Result<(), String> {
    let store = open()?;
    let (run, beginning, _) = store.load(id)?;
    let active = runner::is_active(&store, id);
    let status = run.status();
    let cut_off = status == RunStatus::Running && !active;
    let word = if cut_off { "cut off" } else { status.word() };
    println!(
        "{} in {}: {word}",
        run.flow().name,
        beginning.repo.display()
    );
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
    if cut_off || status == RunStatus::Paused {
        println!("\ncrc --flow resume {id}");
    }
    Ok(())
}

/// What a command printed, at each attempt that is still kept.
fn log(id: &str, step: &str) -> Result<(), String> {
    let store = open()?;
    let (run, _, _) = store.load(id)?;
    let key = key(step)?;
    let place = (run.places().get(&key)).ok_or_else(|| format!("there is no step {key} in it"))?;
    let mut any = false;
    for attempt in 1..=place.attempts {
        if let Ok(text) = std::fs::read_to_string(runner::log_path(&store, id, &key, attempt)) {
            if place.attempts > 1 {
                println!("attempt {attempt}:");
            }
            println!("{}", text.trim_end());
            any = true;
        }
    }
    match any {
        true => Ok(()),
        false => Err(format!("nothing {key} printed is kept")),
    }
}

/// Goes on with a run that was cut off, and tries again what it was cut off
/// in. A step that failed is only tried again by name.
fn resume(id: &str) -> Result<(), String> {
    let store = open()?;
    let (run, _, _) = store.load(id)?;
    let active = runner::is_active(&store, id);
    let cut = run
        .places()
        .iter()
        .filter(|(key, place)| match place.status {
            Status::Interrupted => true,
            // The next runner finds it interrupted.
            Status::Running => !active && !run.step(key).is_some_and(|s| s.retry_interrupted),
            _ => false,
        })
        .map(|(key, _)| Event::Retried(key.clone()))
        .collect();
    ask(id, cut)
}

/// Has the run's runner do `events`, starting one if there is none, and
/// waits for what it says.
fn ask(id: &str, events: Vec<Event>) -> Result<(), String> {
    let store = open()?;
    store.summary(id)?;
    let mut numbers = Vec::new();
    for event in &events {
        numbers.push(store.request(id, event)?);
    }
    runner::launch(&store, id)?;
    let until = Instant::now() + ANSWER;
    let mut seen = Instant::now();
    for number in numbers {
        loop {
            if let Some(answer) = store.answered(number)? {
                answer?;
                break;
            }
            let now = Instant::now();
            if runner::is_active(&store, id) {
                seen = now;
            }
            if now > until || now > seen + GONE {
                return Err(format!(
                    "asked, and not answered yet; crc --flow show {id} says how it stands"
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    Ok(())
}
