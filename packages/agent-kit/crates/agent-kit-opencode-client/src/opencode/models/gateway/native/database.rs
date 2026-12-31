//! Match an approved model database without importing its request settings.
use super::super::{Authentication, Invalid, name};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const MAKERS: &[&str] = &[
    "openai",
    "anthropic",
    "google",
    "xai",
    "mistral",
    "deepseek",
];
const KONG: &[&str] = &[
    "openai",
    "anthropic",
    "google",
    "mistral",
    "deepseek",
    "xai",
    "cohere",
    "cerebras",
    "alibaba",
    "amazon-bedrock",
    "azure",
    "huggingface",
];

/// One metadata lookup. The provider prefix is a search hint only.
/// Never derive credentials, a URL or a module name from this input.
#[derive(Clone, Copy)]
pub struct Query<'a> {
    pub id: &'a str,
    pub prefix: Option<&'a str>,
    pub gateway: Option<Authentication>,
}

impl<'a> Query<'a> {
    pub(in super::super) fn any(id: &'a str) -> Self {
        Self {
            id,
            prefix: None,
            gateway: None,
        }
    }
}

/// Metadata borrowed from trusted `model.list` records, indexed both by
/// provider alias and by upstream model ID. Exclude any unapproved sources.
#[derive(Default)]
pub struct Database<'a> {
    providers: BTreeMap<&'a str, BTreeMap<&'a str, &'a Value>>,
    upstream: BTreeMap<&'a str, (usize, &'a Value)>,
}

impl<'a> Database<'a> {
    /// Rebuild when the host's reference catalog changes.
    ///
    /// # Errors
    /// Rejects missing or duplicate provider and model pairs.
    pub fn new(models: &'a [Value]) -> Result<Self, Invalid> {
        let mut database = Self::default();
        for row in models {
            database.add(row)?;
        }
        Ok(database)
    }

    /// Index an approved `models.dev` view, keeping each provider's aliases
    /// separate. The index borrows metadata without activating any route.
    ///
    /// # Errors
    /// Rejects duplicate providers, inconsistent model ownership or malformed rows.
    pub fn from_snapshots(snapshots: &'a [Value]) -> Result<Self, Invalid> {
        let mut ids = BTreeSet::new();
        let mut database = Self::default();
        for snapshot in snapshots {
            let provider = name(&snapshot["info"]["id"])?;
            if !ids.insert(provider) {
                return Err(Invalid);
            }
            for row in snapshot["models"].as_array().ok_or(Invalid)? {
                if row["providerID"] != provider {
                    return Err(Invalid);
                }
                database.add(row)?;
            }
        }
        Ok(database)
    }

    fn add(&mut self, row: &'a Value) -> Result<(), Invalid> {
        let provider = name(&row["providerID"])?;
        let id = name(&row["id"])?;
        let target = row.get("modelID").map(name).transpose()?.unwrap_or(id);
        if self
            .providers
            .entry(provider)
            .or_default()
            .insert(id, row)
            .is_some()
        {
            return Err(Invalid);
        }
        if provider != "portkey" {
            let rank = MAKERS
                .iter()
                .position(|p| *p == provider)
                .unwrap_or(MAKERS.len());
            let entry = self.upstream.entry(target).or_insert((rank, row));
            if rank <= entry.0 {
                *entry = (rank, row);
            }
        }
        Ok(())
    }

    /// Portkey searches by upstream ID across providers. Kong and
    /// Bifrost and `LiteLLM` prefer the indicated provider's enabled alias.
    #[must_use]
    pub fn lookup(&self, query: Query<'_>) -> Option<&'a Value> {
        let (preferred, others) = match query.gateway {
            Some(Authentication::Bifrost | Authentication::Bearer) => {
                (query.prefix.map(canonical), MAKERS)
            }
            Some(Authentication::Kong) => (query.prefix.filter(|p| KONG.contains(p)), KONG),
            _ => return self.upstream.get(query.id).map(|entry| entry.1),
        };
        preferred
            .into_iter()
            .chain(others.iter().copied())
            .find_map(|provider| {
                self.providers
                    .get(provider)?
                    .get(query.id)
                    .copied()
                    .filter(|model| model["enabled"] == true)
            })
    }
}

fn canonical(prefix: &str) -> &str {
    match prefix {
        "bedrock" => "amazon-bedrock",
        "fireworks" => "fireworks-ai",
        "gemini" => "google",
        "opencode-zen" => "opencode",
        "vertex" => "google-vertex",
        _ => prefix,
    }
}
