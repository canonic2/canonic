//! Frozen native process inputs shared by planning, launch and observations.
use canonic_hub_configuration::model::SandboxMode;
use canonic_hub_foundation::filesystem::Binding;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Native {
    pub pid: u32,
    pub birth_seconds: u64,
    pub birth_micros: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Executable {
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub executable: Executable,
    pub arguments: Vec<String>,
    pub cwd: Binding,
    pub environment: BTreeMap<String, String>,
    /// The program name as the recipe wrote it, passed as `argv[0]` while the
    /// verified executable path runs. Multicall tools such as rustup proxies
    /// select their behavior from it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The operating-system restriction applied before the program runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<Sandbox>,
}

/// A frozen sandbox: resolved, canonical writable roots.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Sandbox {
    pub mode: SandboxMode,
    pub writable: Vec<Writable>,
}

/// One writable root, or every path starting with `path` when `prefix` is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct Writable {
    pub path: PathBuf,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prefix: bool,
}

impl Command {
    /// The `argv[0]` to launch with: the recipe's name, or the executable path.
    #[must_use]
    pub fn program(&self) -> std::ffi::OsString {
        self.program.as_ref().map_or_else(
            || self.executable.path.clone().into_os_string(),
            std::ffi::OsString::from,
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Probe {
    Exec { command: Command },
    Http { port: u16, path: String },
    Tcp { port: u16 },
    Compose,
}
