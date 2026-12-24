//! Code variables: environment variables that change what a program runs.
//!
//! A literal `NAME=value` on a command, written directly or through `env`, is
//! decided on the command it launches. Shield names the variables that load
//! code for any program; a pack declares the ones that act as code for its own
//! tool. Assigning either asks and names the variable, unless a rule's
//! `command_environment` requirement explicitly covers the assignment.
use super::Error;
use serde::{Deserialize, Serialize};

pub(crate) const CAPABILITY: &str = "code-variables-v1";
/// The source of a built-in variable's match.
pub(crate) const BUILT_IN_SOURCE: &str = "shield";
/// The most declarations one pack may hold.
const MAX_DECLARATIONS: usize = 256;
const MAX_NAME_LENGTH: usize = 256;
const MAX_REASON_LENGTH: usize = 512;

/// A pack's declaration that assigning a variable acts as code for its tool.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(deny_unknown_fields)]
pub(crate) struct CodeVariable {
    /// The variable name. `*` stands for any run of name characters, as in
    /// `CARGO_TARGET_*_RUNNER` or `GIT_CONFIG_*`; the name starts with a letter
    /// or underscore.
    pub(crate) name: String,
    /// What the variable does, shown when an assignment asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) reason: Option<String>,
}

/// The variable an assignment sets, who treats it as code and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Match {
    pub(crate) name: String,
    /// `shield` for a built-in variable, otherwise the declaring pack's ID.
    pub(crate) source: String,
    pub(crate) reason: String,
}

impl Match {
    fn new(name: &str, source: &str, reason: &str) -> Self {
        Self {
            name: name.into(),
            source: source.into(),
            reason: reason.into(),
        }
    }
}

const PROGRAMS: &str = "changes which programs a command finds";
const LOADER: &str = "makes the dynamic loader load other code";
const SHELL_STARTUP: &str = "changes what a shell runs when it starts";
const CONFIGURATION: &str =
    "changes which configuration files programs read, and those files can run commands";
const HELPER: &str = "names a program that runs when a password is needed";

/// Variables that change what any program runs. zsh ties `path` to `PATH`.
const BUILT_IN: &[(&str, &str)] = &[
    ("PATH", PROGRAMS),
    ("path", PROGRAMS),
    ("DYLD_*", LOADER),
    ("LD_*", LOADER),
    ("GCONV_PATH", LOADER),
    ("GLIBC_TUNABLES", LOADER),
    ("BASH_ENV", SHELL_STARTUP),
    ("ENV", SHELL_STARTUP),
    // zsh reads $ZDOTDIR/.zshenv in every shell, including `zsh -c`.
    ("ZDOTDIR", SHELL_STARTUP),
    ("SHELLOPTS", SHELL_STARTUP),
    ("BASHOPTS", SHELL_STARTUP),
    ("PS4", SHELL_STARTUP),
    ("HOME", CONFIGURATION),
    ("XDG_CONFIG_HOME", CONFIGURATION),
    ("XDG_CONFIG_DIRS", CONFIGURATION),
    ("SSH_ASKPASS", HELPER),
    ("SUDO_ASKPASS", HELPER),
];

/// Whether `name` matches `pattern`, where `*` matches any run of characters.
fn matches(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or_default();
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// Whether assigning `name` can change which program a command starts or the
/// code loaded into it, unlike the configuration and helpers it uses later.
#[must_use]
pub fn selects_program(name: &str) -> bool {
    BUILT_IN.iter().any(|(pattern, reason)| {
        ![CONFIGURATION, HELPER].contains(reason) && matches(pattern, name)
    })
}

/// Who treats `name` as code: Shield's built-in variables, then the first
/// selected pack that declares it.
pub(crate) fn classify<'a>(
    name: &str,
    packs: impl IntoIterator<Item = (&'a str, &'a [CodeVariable])>,
) -> Option<Match> {
    if let Some((_, reason)) = BUILT_IN.iter().find(|(p, _)| matches(p, name)) {
        return Some(Match::new(name, BUILT_IN_SOURCE, reason));
    }
    packs.into_iter().find_map(|(id, declarations)| {
        let declared = declarations.iter().find(|d| matches(&d.name, name))?;
        let reason = declared
            .reason
            .as_deref()
            .unwrap_or("acts as code for this pack's tool");
        Some(Match::new(name, id, reason))
    })
}

/// Validate a pack's declarations.
///
/// # Errors
/// Rejects too many declarations, a name that is not a variable name with
/// optional `*` runs, duplicates or a blank or long reason.
pub(crate) fn validate(declarations: &[CodeVariable]) -> Result<(), Error> {
    if declarations.len() > MAX_DECLARATIONS {
        return Err(Error::Limit);
    }
    let mut seen = std::collections::BTreeSet::new();
    for declaration in declarations {
        let name = declaration.name.as_str();
        if name.len() > MAX_NAME_LENGTH {
            return Err(Error::Limit);
        }
        let valid = name.bytes().enumerate().all(|(index, byte)| {
            byte == b'_'
                || byte.is_ascii_alphabetic()
                || (index > 0 && (byte.is_ascii_digit() || byte == b'*'))
        }) && !name.is_empty()
            && !name.contains("**");
        if !valid {
            return Err(Error::Contract(
                "a code variable must be a variable name, with `*` only after its first character",
            ));
        }
        if !seen.insert(name) {
            return Err(Error::Contract("duplicate code variable"));
        }
        if let Some(reason) = &declaration.reason {
            if reason.trim().is_empty() || reason.contains('\0') {
                return Err(Error::Contract("nonempty text required"));
            }
            if reason.len() > MAX_REASON_LENGTH {
                return Err(Error::Limit);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declared(name: &str) -> CodeVariable {
        CodeVariable {
            name: name.into(),
            reason: None,
        }
    }

    #[test]
    fn patterns_match_runs_of_characters() {
        for (pattern, name, expected) in [
            ("PATH", "PATH", true),
            ("PATH", "PATHS", false),
            ("PATH", "MANPATH", false),
            ("LD_*", "LD_PRELOAD", true),
            ("LD_*", "LD_", true),
            ("LD_*", "OLD_PRELOAD", false),
            (
                "CARGO_TARGET_*_RUNNER",
                "CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER",
                true,
            ),
            ("CARGO_TARGET_*_RUNNER", "CARGO_TARGET_DIR", false),
            ("CARGO_TARGET_*_RUNNER", "CARGO_TARGET_RUNNER_X", false),
            ("A*B*C", "AxxBxxC", true),
            ("A*B*C", "AxxCxxB", false),
        ] {
            assert_eq!(matches(pattern, name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn shield_names_loader_variables_before_pack_declarations() {
        let pack = [
            declared("ACME_HOOK"),
            declared("LD_PRELOAD"),
            declared("NODE_OPTIONS"),
        ];
        let classify = |name| classify(name, [("acme/tool", pack.as_slice())]);
        for name in [
            "PATH",
            "path",
            "DYLD_INSERT_LIBRARIES",
            "LD_PRELOAD",
            "BASH_ENV",
            "ENV",
            "HOME",
            "XDG_CONFIG_HOME",
            "XDG_CONFIG_DIRS",
            "SSH_ASKPASS",
            "SUDO_ASKPASS",
        ] {
            assert_eq!(classify(name).unwrap().source, "shield", "{name}");
        }
        assert_eq!(classify("ACME_HOOK").unwrap().source, "acme/tool");
        assert_eq!(classify("NODE_OPTIONS").unwrap().source, "acme/tool");
        // Tool variables are code only when a selected pack declares them.
        for name in [
            "GIT_SSH_COMMAND",
            "TMPDIR",
            "HOMEDIR",
            "XDG_DATA_HOME",
            "RUST_LOG",
            "CARGO_TARGET_DIR",
            "ENVIRONMENT",
        ] {
            assert_eq!(classify(name), None, "{name}");
        }
    }

    #[test]
    fn declarations_are_bounded_variable_patterns() {
        for name in [
            "RUSTC_WRAPPER",
            "CARGO_TARGET_*_RUNNER",
            "GIT_CONFIG_*",
            "_X",
        ] {
            validate(&[declared(name)]).unwrap();
        }
        for name in ["", "*", "*_RUNNER", "1X", "A-B", "A**", "A=B", "A B"] {
            assert!(validate(&[declared(name)]).is_err(), "{name}");
        }
        assert!(validate(&[declared("A"), declared("A")]).is_err());
        let mut blank = declared("A");
        blank.reason = Some(" ".into());
        assert!(validate(&[blank]).is_err());
        let many: Vec<_> = (0..=MAX_DECLARATIONS)
            .map(|i| declared(&format!("A{i}")))
            .collect();
        assert!(validate(&many).is_err());
    }
}
