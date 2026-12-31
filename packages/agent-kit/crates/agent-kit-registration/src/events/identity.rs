//! Registered identities and common event metadata.
use serde::{Deserialize, Serialize};

/// Canonical agent identifier backed by `crate::SURFACES`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Agent(&'static str);

impl Agent {
    pub const CODEX: Self = Self(crate::HostIdentity::CODEX.id);
    pub const CLAUDE: Self = Self(crate::HostIdentity::CLAUDE.id);
    pub const GEMINI: Self = Self(crate::HostIdentity::GEMINI.id);
    pub const AGY: Self = Self(crate::HostIdentity::AGY.id);
    pub const COPILOT_CLI: Self = Self(crate::HostIdentity::COPILOT_CLI.id);
    pub const OPENCODE: Self = Self(crate::HostIdentity::OPENCODE.id);

    #[must_use]
    pub fn from_id(value: &str) -> Option<Self> {
        crate::surface(value).map(|surface| Self(surface.id))
    }

    pub fn ids() -> impl Iterator<Item = &'static str> {
        crate::SURFACES.iter().map(|surface| surface.id)
    }
}

#[cfg(feature = "terminal")]
impl From<crate::terminal::Provider> for Agent {
    fn from(provider: crate::terminal::Provider) -> Self {
        Self(provider.id())
    }
}

impl std::fmt::Display for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::str::FromStr for Agent {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Self::from_id(value).ok_or_else(|| {
            format!(
                "unknown agent '{value}'; expected one of {}",
                crate::SURFACES
                    .iter()
                    .map(|surface| surface.id)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })
    }
}

impl Serialize for Agent {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.0)
    }
}

impl<'de> Deserialize<'de> for Agent {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_id(&raw)
            .ok_or_else(|| serde::de::Error::custom(format!("unknown reporting agent '{raw}'")))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Incomplete,
    Completed,
    Failed,
    Interrupted,
    Cancelled,
}

impl Outcome {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Interrupted => "interrupted",
            Self::Cancelled => "cancelled",
        }
    }
}

#[must_use]
pub fn model_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains("..")
        && value.as_bytes()[0].is_ascii_alphanumeric()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}
