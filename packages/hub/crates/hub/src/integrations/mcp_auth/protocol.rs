//! Messages between Hub's commands and its manager. They carry session
//! commands and session views, never a token.

use super::{
    key::{Adapter, SessionKey},
    record::{Outcome, State},
};
use serde::{Deserialize, Serialize};

/// The command-manager protocol, versioned separately from Hub's release.
pub(crate) const PROTOCOL: u32 = 2;
/// Require a manager that supports shared and native sessions, even from the same release.
pub(crate) const CAPABILITY: &str = "mcp-auth-shared-sessions-v1";
/// Largest MCP message the passthrough accepts in one request body.
pub(crate) const MESSAGE_LIMIT: usize = 32 * 1024 * 1024;

/// One-shot requests.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Call {
    List {
        page: crate::features::pagination::Arguments,
        projects: Option<Vec<String>>,
        user_only: bool,
    },
    Show {
        key: SessionKey,
    },
    Logout {
        key: SessionKey,
    },
}

/// What `list` and `show` report about a session. It never holds a token.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct View {
    pub(crate) id: String,
    pub(crate) key: SessionKey,
    pub(crate) state: State,
    pub(crate) adapter: Adapter,
    pub(crate) client_id: Option<String>,
    pub(crate) account: Option<String>,
    pub(crate) scopes: Vec<String>,
    pub(crate) expires_at: Option<u64>,
    pub(crate) last_used: u64,
    pub(crate) last_refresh: Option<u64>,
    pub(crate) last_outcome: Option<Outcome>,
    pub(crate) next_refresh: Option<u64>,
    pub(crate) logout_at: u64,
    /// Local grants issued to agents through the passthrough.
    pub(crate) grants: usize,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn calls_have_stable_wire_names() {
        assert_eq!(
            serde_json::to_value(Call::List {
                page: crate::features::pagination::Arguments::default(),
                projects: None,
                user_only: false
            })
            .unwrap(),
            json!({"op":"list","page":{},"projects":null,"user_only":false})
        );
        let key = SessionKey {
            resource: "https://mcp.example.com/mcp".into(),
            adapter: Adapter::Oauth,
            client_id: None,
            project_id: None,
        };
        let logout = serde_json::to_value(Call::Logout { key }).unwrap();
        assert_eq!(logout["op"], "logout");
        assert_eq!(logout["key"]["adapter"], "oauth");
        assert!(serde_json::from_value::<Call>(json!({"op":"load","key":logout["key"]})).is_err());
    }
}
