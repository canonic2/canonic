//! Incremental aggregation for one host-selected set of observations.
//! Filter original model names before resolving aliases and choosing rates.
use super::{
    Coverage, Normalized,
    pricing::{Card, Categories, Invalid, Quote, Sample, Source, Speed},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    pub provider: Option<String>,
    pub model: String,
}

#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelFilter {
    /// An empty set selects nothing. None includes every original model.
    pub include: Option<BTreeSet<Selector>>,
    pub exclude: BTreeSet<Selector>,
}

impl ModelFilter {
    #[must_use]
    pub fn accepts(&self, provider: &str, model: &str) -> bool {
        if self.include.is_none() && self.exclude.is_empty() {
            return true;
        }
        let all = Selector {
            provider: None,
            model: model.trim().into(),
        };
        let scoped = Selector {
            provider: Some(provider.into()),
            model: all.model.clone(),
        };
        let matches = |set: &BTreeSet<Selector>| set.contains(&all) || set.contains(&scoped);
        self.include.as_ref().is_none_or(matches) && !matches(&self.exclude)
    }
}

/// Totals for one provider, resolved model and period. The speed amounts
/// and premium are included in `usd`. Never add them to the total again.
#[derive(Default, Clone, Copy)]
pub struct Bucket {
    pub tokens: Normalized,
    pub records: u64,
    pub reported_records: u64,
    pub unpriced_records: u64,
    pub unpriced_tokens: u64,
    pub usd: f64,
    pub categories: Categories,
    pub unsplit_usd: f64,
    pub fast_usd: f64,
    pub ultrafast_usd: f64,
    pub premium_usd: f64,
    priced_reads: u64,
    saved: f64,
}

fn accumulate(sum: &mut f64, amount: f64) -> Result<(), Invalid> {
    *sum += amount;
    if sum.is_finite() {
        Ok(())
    } else {
        Err(Invalid)
    }
}

impl Bucket {
    /// Savings across reads with known rates. Unknown means no known
    /// savings for a nonempty set of cache reads.
    #[must_use]
    pub fn savings(&self) -> (Coverage, Option<f64>) {
        if self.priced_reads == self.tokens.cache_read_input {
            (Coverage::Complete, Some(self.saved))
        } else if self.priced_reads == 0 {
            (Coverage::Unknown, None)
        } else {
            (Coverage::Partial, Some(self.saved))
        }
    }

    fn push(&mut self, sample: Sample, quote: &Quote) -> Result<(), Invalid> {
        self.records = self.records.checked_add(1).ok_or(Invalid)?;
        self.tokens
            .total
            .checked_add(sample.tokens.total)
            .ok_or(Invalid)?;
        self.tokens.add(&sample.tokens);
        if let Some(savings) = quote.savings_usd {
            self.priced_reads += sample.tokens.cache_read_input;
            accumulate(&mut self.saved, savings)?;
        }
        let Some(total) = quote.usd else {
            self.unpriced_records += 1;
            self.unpriced_tokens += sample.tokens.total;
            return Ok(());
        };
        self.reported_records += u64::from(quote.source == Source::Reported);
        accumulate(&mut self.usd, total)?;
        accumulate(&mut self.premium_usd, quote.premium_usd)?;
        match sample.speed {
            Speed::Standard => {}
            Speed::Fast => accumulate(&mut self.fast_usd, total)?,
            Speed::Ultrafast => accumulate(&mut self.ultrafast_usd, total)?,
        }
        if let Some(parts) = quote.categories {
            accumulate(&mut self.categories.input, parts.input)?;
            accumulate(&mut self.categories.output, parts.output)?;
            accumulate(&mut self.categories.read, parts.read)?;
            accumulate(&mut self.categories.write, parts.write)?;
        } else {
            accumulate(&mut self.unsplit_usd, total)?;
        }
        Ok(())
    }
}

type Key = (String, String, String);

/// A report owns its model selection for the whole aggregation. Start a
/// new report when access, filters, aliases or rate sources change.
#[derive(Default)]
pub struct Report {
    filter: ModelFilter,
    aliases: BTreeMap<String, String>,
    buckets: BTreeMap<Key, Bucket>,
}

impl Report {
    /// Resolve alias chains once. Models leading into a cycle retain
    /// their own identity.
    #[must_use]
    pub fn new(filter: ModelFilter, aliases: &BTreeMap<String, String>) -> Self {
        let mut resolved: BTreeMap<&String, &String> = BTreeMap::new();
        let mut visited = BTreeSet::new();
        for start in aliases.keys() {
            let mut path = Vec::new();
            let mut current = start;
            let terminal = loop {
                let Some(next) = aliases.get(current) else {
                    break Some(current);
                };
                if !visited.insert(current) {
                    break resolved.get(current).copied();
                }
                path.push(current);
                current = next;
            };
            if let Some(target) = terminal {
                for alias in path {
                    resolved.insert(alias, target);
                }
            }
        }
        Self {
            filter,
            aliases: resolved
                .into_iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            buckets: BTreeMap::new(),
        }
    }

    /// Submit a single permitted, deduplicated sample. The host chooses
    /// calendar boundaries and returns (ordinary, custom) rates for the
    /// resolved model. Excluded samples do not consult the rate source.
    ///
    /// # Errors
    /// Rejects empty labels, invalid samples and overflow without publishing
    /// any partial update.
    pub fn record<'a>(
        &mut self,
        period: &str,
        provider: &str,
        model: &str,
        sample: Sample,
        rates: impl FnOnce(&str, &str) -> (Option<&'a Card>, Option<&'a Card>),
    ) -> Result<Option<Quote>, Invalid> {
        let original = model.trim();
        if period.trim().is_empty() || provider.trim().is_empty() || original.is_empty() {
            return Err(Invalid);
        }
        if !self.filter.accepts(provider, original) {
            return Ok(None);
        }
        let target = self.aliases.get(original).map_or(original, String::as_str);
        if target.trim().is_empty() {
            return Err(Invalid);
        }
        let (ordinary, custom) = rates(provider, target);
        let quote = sample.quote(ordinary, custom)?;
        let key = (period.into(), provider.into(), target.into());
        let mut bucket = self.buckets.get(&key).copied().unwrap_or_default();
        bucket.push(sample, &quote)?;
        self.buckets.insert(key, bucket);
        Ok(Some(quote))
    }

    /// Stable order by period, provider and resolved model.
    pub fn buckets(&self) -> impl Iterator<Item = (&str, &str, &str, &Bucket)> {
        self.buckets
            .iter()
            .map(|((period, provider, model), bucket)| {
                (period.as_str(), provider.as_str(), model.as_str(), bucket)
            })
    }
}
