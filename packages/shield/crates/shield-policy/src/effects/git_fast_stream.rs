//! Bounded local `git fast-export` / `git fast-import` argv recognition.
use super::arguments::{self, Syntax};
use std::collections::{BTreeMap, BTreeSet};

/// Environment variables that redirect Git repositories, configuration, or
/// executables and therefore invalidate a local `fast-export | fast-import`
/// boundary when set.
const GIT_OVERRIDE_ENV: &[&str] = &[
    "GIT_CONFIG",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_SYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_EXEC_PATH",
    "GIT_EXTERNAL_DIFF",
    "GIT_DIR",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_GRAFT_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_TEMPLATE_DIR",
];

/// Parsed destination selectors from a verified `git fast-import` consumer.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) struct ConsumerTarget {
    pub(crate) dirs: Vec<String>,
    pub(crate) git_dir: Option<String>,
}

/// Whether at least one environment source was observed and neither source sets
/// a Git override variable that redirects repositories, config, or executables.
#[must_use]
pub(crate) fn git_env_clean(
    reported: Option<&BTreeMap<String, String>>,
    nonempty: Option<&BTreeSet<String>>,
) -> bool {
    if reported.is_none() && nonempty.is_none() {
        return false;
    }
    let matches_name = |actual: &str, expected: &str| {
        if cfg!(windows) {
            actual.eq_ignore_ascii_case(expected)
        } else {
            actual == expected
        }
    };
    let reported_dirty = reported.is_some_and(|env| {
        env.iter().any(|(key, value)| {
            !value.is_empty()
                && GIT_OVERRIDE_ENV
                    .iter()
                    .any(|expected| matches_name(key, expected))
        })
    });
    let observed_dirty = nonempty.is_some_and(|names| {
        names.iter().any(|key| {
            GIT_OVERRIDE_ENV
                .iter()
                .any(|expected| matches_name(key, expected))
        })
    });
    !reported_dirty && !observed_dirty
}

/// Split `--opt=value` into `("--opt", Some("value"))` or `(word, None)`.
fn split_option(word: &str) -> (&str, Option<&str>) {
    match word.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value)),
        _ => (word, None),
    }
}

/// Read the value of a valued option from `inline` (`--opt=val`) or the next arg.
fn take_value<'a>(
    inline: Option<&'a str>,
    iter: &mut std::slice::Iter<'a, String>,
) -> Option<&'a str> {
    match inline {
        Some(value) if !value.is_empty() => Some(value),
        Some(_) => None,
        None => iter.next().map(String::as_str).filter(|v| !v.is_empty()),
    }
}

/// Whether `arguments` (without the `git` executable) form a bounded, read-only
/// `git fast-export` invocation that writes no mark files and uses no `-c` or
/// executable overrides.
#[must_use]
pub(crate) fn is_verified_fast_export_args(arguments: &[String]) -> bool {
    parse_fast_export_args(arguments).is_some()
}

fn parse_fast_export_args(arguments: &[String]) -> Option<()> {
    let globals = arguments::parse(
        arguments,
        &["-C", "--git-dir", "--work-tree"],
        &[
            "--bare",
            "--no-pager",
            "-P",
            "--no-optional-locks",
            "--no-replace-objects",
            "--no-advice",
            "--literal-pathspecs",
        ],
        Syntax::Git,
    );
    if globals.query || globals.unresolved.is_some() {
        return None;
    }
    if globals
        .options
        .iter()
        .any(|option| option.value.as_deref() == Some(""))
    {
        return None;
    }
    if arguments.get(globals.command_at).map(String::as_str) != Some("fast-export") {
        return None;
    }

    let mut iter = arguments[globals.command_at + 1..].iter();
    while let Some(word) = iter.next().map(String::as_str) {
        if word == "--" {
            break;
        }
        if !word.starts_with('-') {
            continue;
        }
        check_fast_export_option(word, &mut iter)?;
    }
    Some(())
}

fn check_fast_export_option<'a>(
    word: &'a str,
    iter: &mut std::slice::Iter<'a, String>,
) -> Option<()> {
    let (name, inline) = split_option(word);
    match name {
        "--use-done-feature"
        | "--no-use-done-feature"
        | "--full-tree"
        | "--no-full-tree"
        | "--data"
        | "--no-data"
        | "--fake-missing-tagger"
        | "--no-fake-missing-tagger"
        | "--anonymize"
        | "--no-anonymize"
        | "--reference-excluded-parents"
        | "--no-reference-excluded-parents"
        | "--show-original-ids"
        | "--no-show-original-ids"
        | "--mark-tags"
        | "--no-mark-tags"
        | "--no-progress"
        | "--no-refspec"
        | "--all"
        | "--date-order"
        | "--topo-order"
        | "--author-date-order"
        | "--reverse"
        | "--first-parent"
        | "--merges"
        | "--no-merges"
        | "-M"
        | "-C"
        | "--find-renames"
        | "--find-copies"
        | "--find-copies-harder"
            if inline.is_none() => {}
        // Rev-list ref selectors accept either bare flag or `=<glob>`.
        "--branches" | "--tags" | "--remotes" | "--glob" => {
            if inline.is_some_and(str::is_empty) {
                return None;
            }
        }
        "--exclude" | "--refspec" | "--anonymize-map" => {
            take_value(inline, iter)?;
        }
        "--progress" => {
            let val = take_value(inline, iter)?;
            if !val.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
        }
        "--signed-tags" | "--signed-commits" => {
            let val = take_value(inline, iter)?;
            if !matches!(val, "verbatim" | "warn" | "warn-strip" | "strip" | "abort") {
                return None;
            }
        }
        "--tag-of-filtered-object" => {
            let val = take_value(inline, iter)?;
            if !matches!(val, "abort" | "drop" | "rewrite") {
                return None;
            }
        }
        "--reencode" => {
            let val = take_value(inline, iter)?;
            if !matches!(val, "yes" | "no" | "abort") {
                return None;
            }
        }
        _ => return None,
    }
    Some(())
}

/// Whether literal argv `words` (`words[0]` = executable) form a verified local
/// read-only `git fast-export` producer.
#[must_use]
pub(crate) fn is_verified_fast_export_producer(words: &[String]) -> bool {
    let Some((executable, arguments)) = words.split_first() else {
        return false;
    };
    crate::location::system_leaf(executable) == "git" && is_verified_fast_export_args(arguments)
}

/// Parse a bounded `git fast-import` consumer invocation, rejecting `--force`,
/// `--allow-unsafe-features`, mark files, `--cat-blob-fd`, submodule rewrites,
/// config/exec overrides, and unexpected operands.
#[must_use]
pub(crate) fn parse_fast_import_consumer(
    executable: &str,
    arguments: &[String],
) -> Option<ConsumerTarget> {
    if crate::location::system_leaf(executable) != "git" {
        return None;
    }
    let globals = arguments::parse(
        arguments,
        &["-C", "--git-dir"],
        &[
            "--no-pager",
            "-P",
            "--no-optional-locks",
            "--no-replace-objects",
            "--no-advice",
        ],
        Syntax::Git,
    );
    if globals.query || globals.unresolved.is_some() {
        return None;
    }
    let mut dirs = Vec::new();
    let mut git_dir = None;
    for option in globals.options {
        match option.name.as_str() {
            "-C" => {
                let value = option.value.filter(|value| !value.is_empty())?;
                dirs.push(value);
            }
            "--git-dir" => {
                let value = option.value.filter(|value| !value.is_empty())?;
                git_dir = Some(value);
            }
            _ => {}
        }
    }
    if arguments.get(globals.command_at).map(String::as_str) != Some("fast-import") {
        return None;
    }

    let mut iter = arguments[globals.command_at + 1..].iter();
    while let Some(word) = iter.next().map(String::as_str) {
        let (name, inline) = split_option(word);
        match name {
            "--done" | "--quiet" | "--stats" | "--no-stats" if inline.is_none() => {}
            "--date-format" => {
                let val = take_value(inline, &mut iter)?;
                if !matches!(
                    val,
                    "raw" | "raw-permissive" | "rfc2822" | "now" | "iso-strict"
                ) {
                    return None;
                }
            }
            "--max-pack-size" | "--big-file-threshold" => {
                let val = take_value(inline, &mut iter)?;
                if !val.bytes().all(|b| b.is_ascii_alphanumeric())
                    || !val.bytes().next().is_some_and(|b| b.is_ascii_digit())
                {
                    return None;
                }
            }
            "--depth" | "--active-branches" => {
                let val = take_value(inline, &mut iter)?;
                if !val.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
            }
            "--signed-commits" | "--signed-tags" => {
                let val = take_value(inline, &mut iter)?;
                if !matches!(
                    val,
                    "verbatim" | "warn-verbatim" | "warn-strip" | "strip" | "abort"
                ) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    Some(ConsumerTarget { dirs, git_dir })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn fast_export_and_fast_import_recognizers_enforce_closed_option_allowlists() {
        for accepted in [
            &["git", "fast-export", "--branches", "--tags"][..],
            &[
                "/usr/bin/git",
                "-C",
                "src",
                "--no-pager",
                "fast-export",
                "--signed-commits=verbatim",
                "--signed-tags=abort",
                "--tag-of-filtered-object=rewrite",
                "--reencode=yes",
                "--use-done-feature",
                "--progress=100",
                "--refspec=refs/heads/*:refs/heads/*",
                "--exclude=refs/stash",
                "--",
                "src/lib.rs",
            ][..],
            &["/bin/git", "--git-dir=repo.git", "fast-export", "--all"][..],
        ] {
            assert!(
                is_verified_fast_export_producer(&words(accepted)),
                "expected producer accepted: {accepted:?}"
            );
        }
        for rejected in [
            &["./git", "fast-export", "--all"][..],
            &["/opt/homebrew/bin/git", "fast-export", "--all"][..],
            &["git", "-C", "", "fast-export", "--all"][..],
            &["git", "-c", "core.fsmonitor=evil", "fast-export", "--all"][..],
            &["git", "fast-export", "--export-marks=marks.txt"][..],
            &["git", "fast-export", "--import-marks=marks.txt"][..],
            &["git", "fast-export", "--import-marks-if-exists=marks.txt"][..],
            &["git", "fast-export", "--progress=abc"][..],
            &["git", "fast-export", "--signed-commits=evil"][..],
            &["git", "fast-export", "--unknown-flag"][..],
        ] {
            assert!(
                !is_verified_fast_export_producer(&words(rejected)),
                "expected producer rejected: {rejected:?}"
            );
        }

        assert_eq!(
            parse_fast_import_consumer(
                "git",
                &words(&[
                    "-C",
                    "target/converted.git",
                    "fast-import",
                    "--done",
                    "--quiet",
                    "--date-format=raw",
                    "--max-pack-size=100m",
                    "--depth=50",
                    "--signed-commits=verbatim",
                ]),
            ),
            Some(ConsumerTarget {
                dirs: vec!["target/converted.git".into()],
                git_dir: None,
            })
        );
        assert_eq!(
            parse_fast_import_consumer(
                "/usr/bin/git",
                &words(&["--git-dir=target/converted.git", "fast-import", "--stats"]),
            ),
            Some(ConsumerTarget {
                dirs: vec![],
                git_dir: Some("target/converted.git".into()),
            })
        );
        for (exe, args) in [
            ("./git", &["fast-import"][..]),
            ("git", &["fast-import", "--force"][..]),
            ("git", &["fast-import", "--allow-unsafe-features"][..]),
            ("git", &["fast-import", "--export-marks=m"][..]),
            ("git", &["fast-import", "--import-marks=m"][..]),
            ("git", &["fast-import", "--cat-blob-fd=3"][..]),
            ("git", &["fast-import", "--rewrite-submodules-from=a:b"][..]),
            (
                "git",
                &["--bare", "-C", "target/converted.git", "fast-import"][..],
            ),
            ("git", &["--work-tree=.", "fast-import"][..]),
            ("git", &["-c", "core.bare=false", "fast-import"][..]),
            ("git", &["-C", "", "fast-import"][..]),
            ("git", &["fast-import", "extra-operand"][..]),
        ] {
            assert_eq!(
                parse_fast_import_consumer(exe, &words(args)),
                None,
                "expected consumer rejected: {exe} {args:?}"
            );
        }

        let empty_map = BTreeMap::new();
        let empty_set = BTreeSet::new();
        assert!(!git_env_clean(None, None));
        assert!(git_env_clean(Some(&empty_map), None));
        assert!(git_env_clean(None, Some(&empty_set)));
        let dirty_map = BTreeMap::from([("GIT_DIR".into(), "/tmp/x".into())]);
        let dirty_set = BTreeSet::from(["GIT_EXEC_PATH".into()]);
        assert!(!git_env_clean(Some(&dirty_map), Some(&empty_set)));
        assert!(!git_env_clean(Some(&empty_map), Some(&dirty_set)));
    }
}
