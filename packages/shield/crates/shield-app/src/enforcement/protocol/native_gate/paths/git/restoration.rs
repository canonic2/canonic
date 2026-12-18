//! Complete literal Git restoration forms eligible for exact human review.
use super::Invocation;

/// `verified_layout`: the invocation's `--git-dir` and `--work-tree` name a
/// repository and worktree in the project or one of its verified Hub
/// checkouts, so the restoration runs where Shield inspects it.
pub(super) fn paths<'a>(
    invocation: &Invocation<'a>,
    verified_layout: bool,
) -> Option<&'a [&'a str]> {
    if !invocation.ordinary_with(verified_layout)
        || invocation.execution_override
        || (invocation.elsewhere && !verified_layout)
    {
        return None;
    }
    let Some(separator) = invocation.rest.iter().position(|word| *word == "--") else {
        // Git accepts explicit paths without a separator for index-only restore.
        // A later option could change the destination or how paths are selected.
        return match (invocation.subcommand, invocation.rest) {
            ("restore", ["--staged" | "-S", paths @ ..])
                if !paths.is_empty()
                    && paths
                        .iter()
                        .all(|path| !path.is_empty() && !path.starts_with('-')) =>
            {
                Some(paths)
            }
            _ => None,
        };
    };
    let (options, paths) = invocation.rest.split_at(separator);
    let paths = &paths[1..];
    if paths.is_empty() || paths.iter().any(|path| path.is_empty()) {
        return None;
    }
    let mut words = options.iter().copied();
    let mut revisions = 0;
    while let Some(word) = words.next() {
        let supported = match invocation.subcommand {
            "checkout" => {
                if ["--ours", "--theirs", "--force", "-f", "--quiet", "-q"].contains(&word) {
                    true
                } else if !word.starts_with('-') && revisions == 0 {
                    revisions += 1;
                    true
                } else {
                    false
                }
            }
            "restore" => {
                if [
                    "--ours",
                    "--theirs",
                    "--staged",
                    "-S",
                    "--worktree",
                    "-W",
                    "--quiet",
                    "-q",
                ]
                .contains(&word)
                {
                    true
                } else {
                    let source = if ["--source", "-s"].contains(&word) {
                        words.next()
                    } else {
                        word.strip_prefix("--source=")
                            .or_else(|| word.strip_prefix("-s"))
                    };
                    source.is_some_and(|value| !value.is_empty() && !value.starts_with('-'))
                }
            }
            "checkout-index" => [
                "--force",
                "-f",
                "--quiet",
                "-q",
                "--stage=1",
                "--stage=2",
                "--stage=3",
            ]
            .contains(&word),
            _ => false,
        };
        if !supported {
            return None;
        }
    }
    ["checkout", "restore", "checkout-index"]
        .contains(&invocation.subcommand)
        .then_some(paths)
}
