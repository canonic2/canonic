//! Explicit token estimates and context budgets. Rates are in USD per
//! million tokens. This module performs no billing or account management.
use super::Invalid;
use serde_json::Value;
use std::collections::BTreeMap;

mod caps;
pub use caps::{configured_limits, opencode_limits};

/// The `OpenCode` 2.7 model picker's input-price classification.
/// A free input rate says nothing about output charges or account policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputPrice {
    Unpriced,
    Free,
    Paid,
}

impl InputPrice {
    /// Inspect all normalized context tiers, including the base price.
    /// An empty cost array means no per-token text price was supplied.
    ///
    /// # Errors
    /// Rejects malformed rates and incomplete or ambiguous tiers.
    pub fn classify(cost: &Value) -> Result<Self, Invalid> {
        if cost.as_array().is_some_and(Vec::is_empty) {
            return Ok(Self::Unpriced);
        }
        let prices = Prices::parse(cost, MissingCache::Unknown)?;
        if prices.base.input > 0.0 || prices.tiers.values().any(|rates| rates.input > 0.0) {
            Ok(Self::Paid)
        } else {
            Ok(Self::Free)
        }
    }
}

#[derive(Clone, Copy)]
pub enum MissingCache {
    /// A charge cannot be estimated for a bucket with no reported rate.
    Unknown,
    /// Use the ordinary input rate for unreported cache rates.
    Input,
}

#[derive(Clone, Copy)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub read: Option<f64>,
    pub write: Option<f64>,
}

/// Disjoint token counts for a single generation. Exclude cache reads
/// and writes from input, and reasoning tokens from output.
#[derive(Clone, Copy, Default)]
pub struct Usage {
    pub input: u32,
    pub output: u32,
    pub reasoning: u32,
    pub read: u32,
    pub write: u32,
}

fn count(value: &Value) -> Result<u32, Invalid> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or(Invalid)
}

impl Usage {
    /// Decode one normalized token usage record. No missing counter
    /// implicitly becomes a zero-cost bucket.
    ///
    /// # Errors
    /// Rejects incomplete, negative, fractional and oversized counts.
    pub fn parse(value: &Value) -> Result<Self, Invalid> {
        Ok(Self {
            input: count(&value["input"])?,
            output: count(&value["output"])?,
            reasoning: count(&value["reasoning"])?,
            read: count(&value["cache"]["read"])?,
            write: count(&value["cache"]["write"])?,
        })
    }

    #[must_use]
    pub fn context(self) -> u64 {
        u64::from(self.input) + u64::from(self.read) + u64::from(self.write)
    }
}

fn rate(value: &Value) -> Result<f64, Invalid> {
    value
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .ok_or(Invalid)
}

impl Rates {
    fn read(value: &Value, missing: MissingCache) -> Result<Self, Invalid> {
        let input = rate(&value["input"])?;
        let fallback = match missing {
            MissingCache::Unknown => None,
            MissingCache::Input => Some(input),
        };
        if value.get("cache").is_some_and(|v| !v.is_object()) {
            return Err(Invalid);
        }
        let cached = |key: &str| {
            value["cache"]
                .get(key)
                .map(rate)
                .transpose()
                .map(|v| v.or(fallback))
        };
        Ok(Self {
            input,
            output: rate(&value["output"])?,
            read: cached("read")?,
            write: cached("write")?,
        })
    }

    fn higher(self, previous: Self) -> bool {
        self.input > previous.input
            || self.output > previous.output
            || self.read.zip(previous.read).is_some_and(|(a, b)| a > b)
            || self.write.zip(previous.write).is_some_and(|(a, b)| a > b)
    }
}

/// Rates above each context threshold. At the threshold itself the lower
/// tier still applies.
pub struct Prices {
    base: Rates,
    tiers: BTreeMap<u64, Rates>,
}

impl Prices {
    /// Parse a configured price, an array of configured prices or a server
    /// model's cost array. Require a base rate and unique tier sizes.
    ///
    /// # Errors
    /// Rejects malformed declarations, missing prices and ambiguous tiers.
    pub fn parse(cost: &Value, missing: MissingCache) -> Result<Self, Invalid> {
        let list = cost
            .as_array()
            .map_or(std::slice::from_ref(cost), Vec::as_slice);
        let mut base = None;
        let mut tiers = BTreeMap::new();
        for price in list {
            let rates = Rates::read(price, missing)?;
            if let Some(tier) = price.get("tier") {
                let threshold = positive(&tier["size"])?;
                if tier["type"] != "context" || tiers.insert(threshold, rates).is_some() {
                    return Err(Invalid);
                }
            } else if base.replace(rates).is_some() {
                return Err(Invalid);
            }
        }
        Ok(Self {
            base: base.ok_or(Invalid)?,
            tiers,
        })
    }

    #[must_use]
    pub fn at(&self, context: u64) -> Rates {
        self.tiers
            .range(..context)
            .next_back()
            .map_or(self.base, |(_, rates)| *rates)
    }

    #[must_use]
    pub fn first_increase(&self) -> Option<u64> {
        let mut prior = self.base;
        for (&threshold, &rates) in &self.tiers {
            if rates.higher(prior) {
                return Some(threshold);
            }
            prior = rates;
        }
        None
    }

    /// Estimate one request in USD with its actual cache accounting.
    ///
    /// # Errors
    /// Refuses unpriced usage and non-finite results.
    pub fn estimate(&self, usage: Usage) -> Result<f64, Invalid> {
        let rates = self.at(usage.context());
        let mut total = 0.0;
        for (amount, price) in [
            (usage.input, Some(rates.input)),
            (usage.output, Some(rates.output)),
            (usage.reasoning, Some(rates.output)),
            (usage.read, rates.read),
            (usage.write, rates.write),
        ] {
            if amount != 0 {
                total += f64::from(amount) / 1_000_000.0 * price.ok_or(Invalid)?;
            }
        }
        if !total.is_finite() {
            return Err(Invalid);
        }
        Ok(total)
    }
}

fn positive(value: &Value) -> Result<u64, Invalid> {
    value
        .as_u64()
        .filter(|n| (1..=9_007_199_254_740_991).contains(n))
        .ok_or(Invalid)
}

/// Choose a window per route, independently of the model's name or account.
#[derive(Clone, Copy)]
pub enum Window<'a> {
    Catalog,
    Cap(u64),
    BeforeIncrease(&'a Prices),
}

impl Window<'_> {
    pub const STANDARD: Self = Self::Cap(caps::LEGACY);
    pub const EXTENDED: Self = Self::Cap(caps::EXTENDED);

    /// Reserve requested generation space inside the model context and
    /// honor any narrower declared or chosen input limit.
    ///
    /// # Errors
    /// Refuses malformed limits, excess output and exhausted input capacity.
    pub fn budget(self, limits: &Value, output: u64) -> Result<u64, Invalid> {
        let context = positive(&limits["context"])?;
        if output == 0 || output > positive(&limits["output"])? {
            return Err(Invalid);
        }
        let input = limits
            .get("input")
            .map(positive)
            .transpose()?
            .unwrap_or(context);
        let cap = match self {
            Self::Catalog => context,
            Self::Cap(n) => n,
            Self::BeforeIncrease(prices) => prices.first_increase().unwrap_or(context),
        };
        context
            .checked_sub(output)
            .map(|n| n.min(input).min(cap))
            .filter(|&n| n > 0)
            .ok_or(Invalid)
    }
}
