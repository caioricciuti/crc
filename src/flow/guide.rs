//! The guide to flows, `docs/flows.md`, and the examples in it. The window
//! links to it, and the tests read its examples, so the guide cannot drift
//! from what crc reads.

#[cfg(test)]
const TEXT: &str = include_str!("../../docs/flows.md");

/// Where the guide is read in a browser.
pub const URL: &str = "https://github.com/caioricciuti/crc/blob/main/docs/flows.md";

/// The code in the block between `<!-- guide:name -->` and
/// `<!-- /guide:name -->`, without its fence.
#[cfg(test)]
fn block(name: &str) -> Option<&'static str> {
    let start = format!("<!-- guide:{name} -->");
    let end = format!("<!-- /guide:{name} -->");
    let from = TEXT.find(&start)? + start.len();
    let inside = &TEXT[from..from + TEXT[from..].find(&end)?];
    // The fence's first line, then the code, then the closing fence.
    let code = &inside[inside.find("```")?..];
    let code = &code[code.find('\n')? + 1..];
    Some(&code[..code.rfind("```")?])
}

/// The example flow, a whole file.
#[cfg(test)]
pub fn example_flow() -> &'static str {
    block("flow").unwrap_or_default()
}

/// The command that runs the example flow, on one line.
#[cfg(test)]
pub fn run_command() -> &'static str {
    block("run").unwrap_or_default().trim()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::def::{self, Node, Work};
    use crate::provider::profile::{self, Profile};
    use std::path::Path;

    fn profiles() -> Vec<Profile> {
        let text = block("profiles").expect("the guide's profiles");
        profile::parse(text, Some(Path::new("/tmp/sample-home"))).expect("they are read")
    }

    #[test]
    fn the_guides_examples_are_read_as_they_are() {
        for name in ["flow", "loop"] {
            let text = block(name).unwrap_or_else(|| panic!("no block {name}"));
            if let Err(errors) = def::parse(text) {
                panic!("{name}: {errors:?}");
            }
        }
        let all = profiles();
        assert_eq!(all.len(), 2);
        assert_ne!(all[0].provider, all[1].provider);
    }

    /// The plan the guide shows is what `crc --flow check` prints.
    #[test]
    fn the_guides_plan_is_what_check_prints() {
        let flow = def::parse(example_flow()).unwrap();
        let shown = block("plan").expect("the guide's plan");
        assert_eq!(crate::flow::cli::plan(&flow), shown);
    }

    /// The run command names the example's file, and gives each of its roles
    /// a profile of the guide, of another provider where the flow says so.
    #[test]
    fn the_run_command_fits_the_example() {
        let flow = def::parse(example_flow()).unwrap();
        let command = run_command();
        assert!(!command.contains('\n'), "{command}");
        let file = format!(" --flow run ~/.config/crc/flows/{}.toml ", flow.name);
        assert!(command.contains(&file), "{command}");
        let all = profiles();
        let words: Vec<&str> = command.split_whitespace().collect();
        let mut bound = Vec::new();
        for pair in words.windows(2).filter(|w| w[0] == "--as") {
            let (role, id) = pair[1].split_once('=').unwrap();
            let profile = all
                .iter()
                .find(|p| p.id == id)
                .expect("a profile of the guide");
            bound.push((role, profile.provider));
        }
        let agents = flow
            .nodes
            .iter()
            .flat_map(Node::steps)
            .filter_map(|s| match &s.work {
                Work::Agent(agent) => Some((s.id.as_str(), agent)),
                _ => None,
            });
        let agents: Vec<_> = agents.collect();
        let provider = |role: &str| bound.iter().find(|(r, _)| *r == role).map(|b| b.1);
        for (_, agent) in &agents {
            assert!(
                provider(&agent.role).is_some(),
                "no --as for {}",
                agent.role
            );
            if let Some(other) = &agent.different_provider_from {
                let theirs = agents.iter().find(|(id, _)| id == other).unwrap().1;
                assert_ne!(provider(&agent.role), provider(&theirs.role));
            }
        }
        assert!(words.contains(&"task=\"Describe"), "{command}");
    }

    #[test]
    fn the_guide_is_where_the_window_sends_people() {
        assert!(URL.ends_with("/docs/flows.md"));
        assert!(example_flow().starts_with("version = 1\n"));
    }
}
