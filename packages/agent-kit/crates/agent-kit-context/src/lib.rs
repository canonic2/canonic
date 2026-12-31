//! Portable conversation records, bounded message selection and turn interruption.
use canonic_agent_kit_protocol as relay;
pub mod interrupt;
pub mod selection;

/// Caller-approved portable history. Only complete entries are transferred.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Entry {
    pub role: Role,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Activity,
    Summary,
}

/// One turn including any follow-ups and partial assistant output the host kept.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Record {
    pub id: u64,
    pub messages: Vec<Entry>,
    /// A reference to a host-owned snapshot. No filesystem access is implied.
    pub checkpoint: Option<String>,
}

/// An approved record without host-only checkpoint metadata.
#[derive(serde::Serialize)]
pub struct Portable<'a> {
    pub id: u64,
    pub messages: &'a [Entry],
}

impl Record {
    #[must_use]
    pub fn portable(&self) -> Portable<'_> {
        Portable {
            id: self.id,
            messages: &self.messages,
        }
    }
}

#[must_use]
pub fn stale() -> crate::relay::Error {
    relay::error("agent_turn", "Unknown or stale turn")
}
