//! Why a bound MCP connection does not match its reviewed settings. Hook
//! refusals, setup and doctor share these words.
use std::fmt;

/// Names a configuration file or host scope, never a private setting value or
/// a user's folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Problem {
    /// The project file holds no entry for the alias.
    Missing { path: &'static str },
    /// The project file's entry is not the reviewed connection.
    Differs {
        path: &'static str,
        fields: Vec<&'static str>,
    },
    /// The project file or its entry for the alias does not parse, or uses
    /// settings Shield does not support.
    Unreadable { path: &'static str },
    /// Another scope the host reads defines the same alias.
    Shadowed { scope: &'static str },
}

impl Problem {
    /// The step that resolves the problem. Shield never replaces an entry it
    /// did not write, or one changed since, so those need a person.
    pub(crate) fn recovery(&self) -> &'static str {
        match self {
            Self::Missing { .. } => "Use Shield setup to review restoring it, then retry.",
            Self::Differs { .. } => {
                "Run Shield doctor to see whether setup can update the entry or the user must resolve it, then retry."
            }
            Self::Unreadable { .. } => {
                "Ask the user to fix the file so the entry parses, or restore it, then retry."
            }
            Self::Shadowed { .. } => {
                "Ask the user to rename or remove the definition in that scope, then retry."
            }
        }
    }

    /// Fixed text for callers that cannot carry the names.
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::Missing { .. } => "a bound MCP connection is missing from its project file",
            Self::Differs { .. } => "a bound MCP connection differs from its reviewed settings",
            Self::Unreadable { .. } => "a bound MCP connection's project file cannot be read",
            Self::Shadowed { .. } => "a bound MCP alias is also defined in another host scope",
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing { path } => write!(f, "is missing from {path}"),
            Self::Differs { path, fields } => write!(
                f,
                "in {path} is not the reviewed connection{}",
                differing(fields)
            ),
            Self::Unreadable { path } => write!(
                f,
                "cannot be read from {path}: the file or its entry does not parse, or uses unsupported settings"
            ),
            Self::Shadowed { scope } => write!(
                f,
                "is also defined in {scope}, so the host may use that server instead"
            ),
        }
    }
}

/// The differing setting names, or nothing when the entry cannot be compared.
pub(super) fn differing(fields: &[&str]) -> String {
    if fields.is_empty() {
        String::new()
    } else {
        format!(" (different {})", fields.join(", "))
    }
}

pub(super) fn declared_in(file: Option<&str>) -> String {
    file.map_or_else(String::new, |file| {
        format!("; Shield's connection for this alias is declared in {file}")
    })
}
