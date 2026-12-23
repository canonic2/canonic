//! Explicit coding-agent integrations. Registration alone grants no CLI capabilities.
use super::{Launch, TerminalScreen, folder_trust::FolderTrust};
use serde::Serialize;
use std::collections::BTreeMap;

pub(crate) enum Observation {
    None,
    Screen(&'static dyn TerminalScreen),
    Codex,
}

pub(crate) struct Integration {
    pub(crate) clients: &'static [&'static str],
    pub(crate) launch: Launch,
    pub(crate) trust: Option<FolderTrust>,
    pub(crate) automatic_mode: Option<&'static [&'static str]>,
    pub(crate) resume_prefix: Option<[&'static str; 2]>,
    pub(crate) supports_resume: bool,
    pub(crate) observation: Observation,
    pub(crate) capabilities: fn(bool) -> Capabilities,
    #[cfg(feature = "relay")]
    pub(crate) protocol: crate::relay::AdapterConfig,
}

// The variant, host and protocol are bound together. Keep the public iteration
// order independent of the order in which setup presents configuration files.
macro_rules! providers {
    ($($variant:ident => $adapter:ident),+ $(,)?) => {
        /// CLI integrations with reviewed native foreground protocols.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub enum Provider { $($variant),+ }

        impl Provider {
            /// All coding-agent providers in selection order.
            pub const ALL: [Self; [$(Self::$variant),+].len()] = [$(Self::$variant),+];

            /// The registration files, native encodings and evidence for this CLI.
            #[must_use]
            pub const fn host(self) -> &'static crate::hosts::Surface {
                match self { $(Self::$variant => &crate::agents::$adapter::HOST),+ }
            }

            pub(crate) const fn integration(self) -> &'static Integration {
                match self { $(Self::$variant => &crate::agents::$adapter::PROVIDER),+ }
            }
        }
    };
}

providers! {
    Codex => codex,
    Claude => claude,
    Gemini => gemini,
    Agy => agy,
    CopilotCli => copilot_cli,
    Opencode => opencode,
}

impl Provider {
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }
    #[must_use]
    pub fn from_client(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|p| p.client_names().contains(&name))
    }

    #[must_use]
    pub const fn id(self) -> &'static str {
        self.host().registration.id
    }
    #[must_use]
    pub const fn program(self) -> &'static str {
        self.integration().launch.program
    }
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        self.host().registration.name
    }
    #[must_use]
    pub const fn client_names(self) -> &'static [&'static str] {
        self.integration().clients
    }
    /// Whether a foreground relay can continue an earlier session.
    #[must_use]
    pub const fn supports_resume(self) -> bool {
        self.integration().supports_resume
    }
    #[must_use]
    pub const fn observable(self) -> bool {
        !matches!(self.integration().observation, Observation::None)
    }
    #[must_use]
    pub fn screen(self) -> Option<&'static dyn TerminalScreen> {
        match self.integration().observation {
            Observation::Screen(screen) => Some(screen),
            _ => None,
        }
    }
    /// The key that ends a running turn and keeps the session, or `None` when
    /// the caller could not observe what the key did.
    #[must_use]
    pub const fn interrupt_key(self) -> Option<&'static [u8]> {
        match self.integration().observation {
            // Claude Code and Codex both interrupt on Escape.
            Observation::Screen(_) | Observation::Codex => Some(b"\x1b"),
            Observation::None => None,
        }
    }
    /// Only apply after the caller verifies that its external policy is active.
    #[must_use]
    pub const fn automatic_mode(self) -> Option<&'static [&'static str]> {
        self.integration().automatic_mode
    }
    #[must_use]
    pub const fn folder_trust(self) -> Option<FolderTrust> {
        self.integration().trust
    }
    #[must_use]
    pub fn capabilities(self, connected: bool) -> Capabilities {
        (self.integration().capabilities)(connected)
    }
    /// Positional resume syntax before the checkout and verified thread ID.
    #[must_use]
    pub const fn resume_prefix(self) -> Option<[&'static str; 2]> {
        self.integration().resume_prefix
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Capability {
    pub status: &'static str,
    pub reason: &'static str,
}
pub type Capabilities = BTreeMap<&'static str, Capability>;
/// Every capability an adapter can advertise, in the order the specs list them.
pub const NAMES: [&str; 9] = [
    "terminal_launch",
    "terminal_resume",
    "terminal_message",
    "start",
    "inspect",
    "reconcile",
    "turn_start",
    "turn_message",
    "archive",
];

#[must_use]
pub fn unsupported() -> Capabilities {
    NAMES
        .into_iter()
        .map(|name| {
            (
                name,
                Capability {
                    status: "unsupported",
                    reason: "This adapter does not provide this host capability.",
                },
            )
        })
        .collect()
}

pub(crate) fn launch_capabilities(_connected: bool) -> Capabilities {
    let mut capabilities = unsupported();
    capabilities.insert(
        "terminal_launch",
        Capability {
            status: "available",
            reason: "Verified fresh-session terminal launch syntax.",
        },
    );
    capabilities
}
