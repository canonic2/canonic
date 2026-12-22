//! Data shared by registration, native skill rendering and static analysis.
//! Identifying a host conveys no capabilities or authority.
use serde::{Deserialize, Serialize};

/// Host configuration destination; project is always the default.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Project,
    User,
}

/// A canonical registration ID and display name used by multiple integrations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostIdentity {
    pub id: &'static str,
    pub name: &'static str,
}

impl HostIdentity {
    pub const AGY: Self = Self {
        id: "agy",
        name: "Antigravity CLI",
    };
    pub const CLAUDE: Self = Self {
        id: "claude",
        name: "Claude Code",
    };
    pub const CODEX: Self = Self {
        id: "codex",
        name: "Codex",
    };
    pub const COPILOT_CLI: Self = Self {
        id: "copilot-cli",
        name: "GitHub Copilot CLI",
    };
    pub const CURSOR: Self = Self {
        id: "cursor",
        name: "Cursor",
    };
    pub const GEMINI: Self = Self {
        id: "gemini",
        name: "Gemini CLI",
    };
    pub const OPENCODE: Self = Self {
        id: "opencode",
        name: "OpenCode",
    };
}
