//! Another Shield project inside this one, whose folders it doesn't own.
use std::path::Path;

/// The nearest project holding `cwd`, when it is below `root`. Both paths are
/// canonical.
pub(crate) fn find<'a>(root: &Path, cwd: &'a Path) -> Option<&'a Path> {
    if !cwd.starts_with(root) {
        return None;
    }
    cwd.ancestors()
        .take_while(|path| *path != root)
        .find(|path| crate::layout::is_project(path))
}

/// What the working folder is, in a refusal or a history entry. Naming it
/// relative to the project keeps the project's own location out of history.
pub(crate) fn summary(root: &Path, nested: &Path) -> String {
    let folder = nested
        .strip_prefix(root)
        .ok()
        .and_then(Path::to_str)
        .filter(|text| !text.contains(|c: char| c.is_control() || c == '`'))
        .map_or_else(|| "a nested folder".into(), |text| format!("`{text}`"));
    format!(
        "The working directory is in {folder}, a separate Shield project inside this one, and this session's policy doesn't cover it."
    )
}

/// The routes that work, cheapest first. Only a write access path admits a
/// command there, so an agent that asks for read access asks for nothing.
pub(crate) const RECOVERY: &str = "Run the request from this project's root and name the files by path, or start the agent in that folder, after `shield setup` there when it isn't set up yet. Worktrees made with `hub workspace create` need no extra access; a folder registered with `hub workspace attach` does. Only when this session has to run commands there, propose a write access path for that folder: read access doesn't admit commands.";
