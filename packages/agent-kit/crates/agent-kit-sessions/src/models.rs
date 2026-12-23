//! Model suggestions, catalog bounds and stable aliases.
use crate::Connection;
use std::collections::{BTreeMap, BTreeSet};

impl Connection {
    /// Starting points for manual configuration. These imply no account entitlement.
    #[must_use]
    pub const fn suggested_models(self) -> &'static [&'static str] {
        match self {
            Self::Claude | Self::Anthropic | Self::Foundry | Self::Vertex => &[
                "claude-sonnet-5-6",
                "claude-opus-5-6",
                "claude-haiku-5-5",
                "claude-fable-5-2",
            ],
            Self::Bedrock => &[
                "global.anthropic.claude-sonnet-5-6",
                "global.anthropic.claude-opus-5-6",
                "anthropic.claude-haiku-5-5",
                "global.anthropic.claude-fable-5-2",
            ],
            Self::KimiCodeAi | Self::KimiCodeCom => &[
                "k3.1-pro",
                "k3.1-pro-highspeed",
                "k3",
                "k3-256k",
                "kimi-for-coding",
                "kimi-for-coding-highspeed",
            ],
            Self::KimiPlatformAi | Self::KimiPlatformCom => {
                &["kimi-k3.1-pro", "kimi-k3.1-pro-highspeed", "kimi-k3"]
            }
        }
    }

    /// Build unique portable aliases for compatible IDs in provider order.
    /// Aliases contain ASCII letters, numbers, dots, underscores and hyphens.
    #[must_use]
    pub fn model_aliases<'a>(
        self,
        ids: impl IntoIterator<Item = &'a str>,
        limit: usize,
    ) -> BTreeMap<String, String> {
        let mut models = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for id in ids {
            if models.len() == limit {
                break;
            }
            if !self.accepts_model(id) || !seen.insert(id) {
                continue;
            }
            let base = id.replace(['@', ':'], "-");
            let mut alias = base.clone();
            let mut suffix = 2;
            while models.contains_key(&alias) {
                let tail = format!("-{suffix}");
                alias = format!("{base:.length$}{tail}", length = 128 - tail.len());
                suffix += 1;
            }
            models.insert(alias, id.to_owned());
        }
        models
    }
}

/// The first bounded page of a provider's model catalog.
pub struct ModelList {
    pub ids: Vec<String>,
    pub has_more: bool,
}

impl ModelList {
    pub const MAX_BYTES: usize = 1 << 20;
    pub(crate) const MAX_IDS: usize = 256;

    pub(crate) fn valid_id(id: &str) -> bool {
        !id.is_empty() && id.len() <= 200 && !id.chars().any(char::is_control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_preserve_order_at_collisions_and_skip_duplicates() {
        let a = Connection::Vertex
            .model_aliases(["claude-a@1", "claude-a-1", "claude-a@1", "claude-b"], 2);
        assert_eq!(a["claude-a-1"], "claude-a@1");
        assert_eq!(a["claude-a-1-2"], "claude-a-1");
        for kind in Connection::ALL {
            assert_eq!(kind.endpoint().is_some(), kind.models_path().is_some());
            assert!(
                kind.suggested_models()
                    .iter()
                    .all(|id| kind.accepts_model(id))
            );
        }
    }
}
