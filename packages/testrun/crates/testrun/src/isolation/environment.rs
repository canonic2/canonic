//! The allowlisted environment of a run: run-root directories, deterministic
//! defaults, explicitly inherited host variables and declared values.

use super::RunRoot;
use crate::program::config::{EnvironmentSpec, HomeMode};
use std::collections::BTreeMap;

/// The kind of program, which selects terminal-related defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Command,
    Terminal,
    Mcp,
}

/// The fixed `SOURCE_DATE_EPOCH`: 2024-01-01T00:00:00Z.
pub(crate) const SOURCE_DATE_EPOCH: &str = "1704067200";

/// Host variables every run inherits because programs cannot start without
/// them.
#[cfg(unix)]
const ALWAYS_INHERITED: &[&str] = &["PATH"];
#[cfg(windows)]
const ALWAYS_INHERITED: &[&str] = &[
    "PATH",
    "PATHEXT",
    "SystemRoot",
    "SystemDrive",
    "windir",
    "ComSpec",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
];

/// Builds the environment in precedence order: defaults, inherited host
/// variables, the project's `env`, then `extra` (fixtures, services, goal).
pub(crate) fn build(
    root: &RunRoot,
    spec: &EnvironmentSpec,
    profile: Profile,
    extra: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut env = BTreeMap::new();
    for name in ALWAYS_INHERITED
        .iter()
        .copied()
        .chain(spec.inherit_env.iter().map(String::as_str))
    {
        // Test bindings are host-only. Inheriting one would bypass the
        // operation grant and hand its authentication material to the child.
        if name.to_ascii_uppercase().starts_with("TESTRUN_CONNECTION_") {
            continue;
        }
        if let Some(value) = std::env::var_os(name) {
            env.insert(name.to_owned(), value.to_string_lossy().into_owned());
        }
    }
    let path = env.remove("PATH").unwrap_or_default();
    let separator = if cfg!(windows) { ";" } else { ":" };
    let bin = root.bin().to_string_lossy().into_owned();
    env.insert(
        "PATH".into(),
        if path.is_empty() {
            bin
        } else {
            format!("{bin}{separator}{path}")
        },
    );
    let home = match spec.home {
        HomeMode::Seeded => root.home(),
        HomeMode::Strict => root.absent_home(),
    };
    let text = |path: std::path::PathBuf| path.to_string_lossy().into_owned();
    let tmp = text(root.tmp());
    let defaults: Vec<(&str, String)> = vec![
        ("HOME", text(home.clone())),
        ("USERPROFILE", text(home)),
        ("XDG_CONFIG_HOME", text(root.xdg("config"))),
        ("XDG_DATA_HOME", text(root.xdg("data"))),
        ("XDG_CACHE_HOME", text(root.xdg("cache"))),
        ("XDG_STATE_HOME", text(root.xdg("state"))),
        ("APPDATA", text(root.xdg("appdata/roaming"))),
        ("LOCALAPPDATA", text(root.xdg("appdata/local"))),
        ("TMPDIR", tmp.clone()),
        ("TMP", tmp.clone()),
        ("TEMP", tmp),
        ("TZ", "UTC".into()),
        ("SOURCE_DATE_EPOCH", SOURCE_DATE_EPOCH.into()),
        ("GIT_CEILING_DIRECTORIES", text(root.path().to_owned())),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
    ];
    for (name, value) in defaults {
        env.insert(name.into(), value);
    }
    if let Some(locale) = locale() {
        env.insert("LC_ALL".into(), locale.into());
        env.insert("LANG".into(), locale.into());
    }
    match profile {
        // Like a terminal emulator, leave the size to the PTY: programs that
        // prefer COLUMNS and LINES (such as tput) would otherwise keep the
        // launch size after a resize.
        Profile::Terminal => {
            env.insert("TERM".into(), "xterm-256color".into());
            env.insert("COLORTERM".into(), "truecolor".into());
        }
        // Pipes have no size to read, so the environment gives one.
        Profile::Command | Profile::Mcp => {
            env.insert("TERM".into(), "dumb".into());
            env.insert("COLUMNS".into(), "80".into());
            env.insert("LINES".into(), "24".into());
        }
    }
    for (name, value) in spec.env.iter().chain(extra) {
        env.insert(name.clone(), value.clone());
    }
    env
}

/// The deterministic UTF-8 locale for the host: `C.UTF-8` where the C
/// library provides it, `en_US.UTF-8` on macOS, which has no `C.UTF-8`.
fn locale() -> Option<&'static str> {
    if cfg!(target_os = "macos") {
        Some("en_US.UTF-8")
    } else if cfg!(unix) {
        Some("C.UTF-8")
    } else {
        None
    }
}

/// Names of host variables the run does not receive, for evidence. Values
/// are never included, so host secrets stay out of results.
pub(crate) fn removed_names(env: &BTreeMap<String, String>) -> Vec<String> {
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .filter(|name| !env.contains_key(name))
        .collect();
    names.sort();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_deterministic_allowlisted_environment() {
        let base = tempfile::tempdir().unwrap();
        let root = RunRoot::create(base.path(), "env").unwrap();
        let spec = EnvironmentSpec {
            env: BTreeMap::from([
                ("ACME_MODE".into(), "test".into()),
                ("TZ".into(), "Europe/Paris".into()),
            ]),
            ..EnvironmentSpec::default()
        };
        let extra = BTreeMap::from([("ACME_MODE".into(), "goal".into())]);
        let env = build(&root, &spec, Profile::Terminal, &extra);
        assert_eq!(env["HOME"], root.home().to_string_lossy());
        assert_eq!(env["TERM"], "xterm-256color");
        // The PTY is the only source of a terminal's size, so it stays
        // current after a resize.
        assert!(
            !env.contains_key("COLUMNS") && !env.contains_key("LINES"),
            "{env:?}"
        );
        assert_eq!(
            env["TZ"], "Europe/Paris",
            "project values override defaults"
        );
        assert_eq!(
            env["ACME_MODE"], "goal",
            "goal values override project values"
        );
        assert_eq!(env["SOURCE_DATE_EPOCH"], SOURCE_DATE_EPOCH);
        assert!(env["PATH"].starts_with(&*root.bin().to_string_lossy()));
        assert!(
            !env.contains_key("CARGO_MANIFEST_DIR"),
            "unlisted host variables are dropped"
        );
        let strict = EnvironmentSpec {
            home: HomeMode::Strict,
            ..EnvironmentSpec::default()
        };
        let env = build(&root, &strict, Profile::Command, &BTreeMap::new());
        assert!(!std::path::Path::new(&env["HOME"]).exists());
        assert_eq!(env["TERM"], "dumb");
        assert_eq!((&*env["COLUMNS"], &*env["LINES"]), ("80", "24"));
    }
}
