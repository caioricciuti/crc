//! Project-level state: the file tree and the fuzzy file finder.

pub mod conflict;
pub mod duckdb;
pub mod fileops;
pub mod finder;
pub mod git;
pub mod history;
pub mod icons;
pub mod marks;
pub mod naming;
pub mod receipt;
pub mod review;
pub mod snapshot;
pub mod tree;
pub mod watch;
pub mod workspace;
pub mod worktree;

/// Names build output and fetched packages usually have. A name alone does
/// not say so, a project can keep its own sources in a `target`: the sidebar
/// shows them all, and the finder and the watcher leave one out only when
/// Git ignores it or no repository can say (see [`git::not_ignored`]).
pub const BUILD_DIRS: &[&str] = &["target", "node_modules", "vendor"];

/// A throwaway folder for tests, removed on drop, so a failing test leaves
/// nothing behind in the temporary directory.
#[cfg(test)]
pub(crate) struct TempTree(pub std::path::PathBuf);

#[cfg(test)]
impl TempTree {
    /// `entries` are paths under the folder with their text; a path ending
    /// in `/` is an empty folder.
    pub(crate) fn new(name: &str, entries: &[(&str, &str)]) -> TempTree {
        let root = std::env::temp_dir().join(format!("crc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir");
        for (path, text) in entries {
            let at = root.join(path);
            if path.ends_with('/') {
                std::fs::create_dir_all(&at).expect("mkdir");
            } else {
                std::fs::create_dir_all(at.parent().expect("parent")).expect("mkdir");
                std::fs::write(&at, text).expect("write");
            }
        }
        TempTree(root)
    }
}

#[cfg(test)]
impl Drop for TempTree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
