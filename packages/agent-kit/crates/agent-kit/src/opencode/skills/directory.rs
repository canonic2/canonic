#[cfg(feature = "relay")]
use super::mcp::Skill;
use super::{Context, Effect, Index, Invalid, Summary, catalog::Cache, decision};
use std::{collections::BTreeMap, ops::Range};

/// Select the exact registered source, then use its own authorized read
/// API. Discovery and mentions never disclose or insert the body.
#[derive(Clone, Copy)]
pub enum Source<'a> {
    Local(&'a Index),
    Catalog(&'a Cache),
    #[cfg(feature = "relay")]
    Mcp(&'a Skill),
}

struct Listing<'a> {
    summary: &'a Summary,
    advertised: bool,
    source: Source<'a>,
}

impl Listing<'_> {
    fn visible(&self, context: &Context<'_>, agent: &str) -> Result<bool, Invalid> {
        let effect = match self.source {
            #[cfg(feature = "relay")]
            Source::Mcp(skill) => skill.effect(context, agent)?,
            Source::Local(_) | Source::Catalog(_) => decision(context, agent, &self.summary.id)?,
        };
        Ok(effect != Effect::Deny)
    }
}

/// Rebuild this borrowed view after refreshing its sources. Register
/// local indexes and HTTP catalogs in increasing priority order.
#[derive(Default)]
pub struct Directory<'a> {
    listings: BTreeMap<&'a str, Listing<'a>>,
}

/// UTF-8 byte offsets include the leading `@`. Preserve the caller's text.
pub struct Mention<'a> {
    pub range: Range<usize>,
    pub summary: &'a Summary,
    pub source: Source<'a>,
}

impl<'a> Directory<'a> {
    pub fn local(&mut self, index: &'a Index) {
        for entry in index.entries.values() {
            self.listings.insert(
                &entry.summary.id,
                Listing {
                    summary: &entry.summary,
                    advertised: entry.advertised,
                    source: Source::Local(index),
                },
            );
        }
    }

    pub fn catalog(&mut self, cache: &'a Cache) {
        for (summary, advertised) in cache.listings() {
            self.listings.insert(
                &summary.id,
                Listing {
                    summary,
                    advertised,
                    source: Source::Catalog(cache),
                },
            );
        }
    }

    /// # Errors
    /// Rejects ambiguous names, preserving the original registration.
    #[cfg(feature = "relay")]
    pub fn mcp(&mut self, skill: &'a Skill) -> Result<(), Invalid> {
        let (summary, advertised) = skill.listing();
        let source = Source::Mcp(skill);
        if self.listings.contains_key(summary.id.as_str()) {
            return Err(Invalid);
        }
        self.listings.insert(
            &summary.id,
            Listing {
                summary,
                advertised,
                source,
            },
        );
        Ok(())
    }

    /// # Errors
    /// Propagates invalid agent and policy inputs.
    pub fn advertised(
        &self,
        context: &Context<'_>,
        agent: &str,
    ) -> Result<Vec<&'a Summary>, Invalid> {
        let mut result = Vec::new();
        for listing in self.listings.values() {
            if listing.advertised
                && !listing.summary.description.trim().is_empty()
                && listing.visible(context, agent)?
            {
                result.push(listing.summary);
            }
        }
        Ok(result)
    }

    /// Resolve an explicit ID, including a manual-only skill.
    ///
    /// # Errors
    /// Propagates invalid agent and policy inputs.
    pub fn select(
        &self,
        id: &str,
        context: &Context<'_>,
        agent: &str,
    ) -> Result<Option<Source<'a>>, Invalid> {
        let Some(entry) = self.listings.get(id) else {
            return Ok(None);
        };
        Ok(entry.visible(context, agent)?.then_some(entry.source))
    }

    /// Scan host-selected prose for standalone IDs. Preserve order and
    /// repeats, skip email addresses, escaped and unknown mentions. The
    /// host chooses which regions are prose and whether to load any match.
    ///
    /// # Errors
    /// Propagates invalid agent and policy inputs.
    pub fn mentions(
        &self,
        text: &str,
        context: &Context<'_>,
        agent: &str,
    ) -> Result<Vec<Mention<'a>>, Invalid> {
        let mut result = Vec::new();
        for (start, _) in text.match_indices('@') {
            if text[..start]
                .chars()
                .next_back()
                .is_some_and(|ch| !ch.is_whitespace() && !"([{\"'".contains(ch))
            {
                continue;
            }
            let raw = text[start + 1..]
                .split(|ch: char| ch.is_whitespace() || ",;!?()[]{}\"'".contains(ch))
                .next()
                .unwrap_or_default();
            let id = if self.listings.contains_key(raw) {
                raw
            } else {
                raw.trim_end_matches(['.', ':'])
            };
            if let Some(entry) = self.listings.get(id)
                && entry.visible(context, agent)?
            {
                result.push(Mention {
                    range: start..start + 1 + id.len(),
                    summary: entry.summary,
                    source: entry.source,
                });
            }
        }
        Ok(result)
    }
}
