//! Host-supplied USD rates per million tokens. An estimate is separate
//! from an account balance, quota decision or subscription charge.
use super::Normalized;
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Speed {
    #[default]
    Standard,
    Fast,
    Ultrafast,
}

/// One provider record. Output already includes reasoning. When a provider
/// combines multiple requests, `calls` selects the average prompt size.
#[derive(Clone, Copy, Default)]
pub struct Sample {
    pub tokens: Normalized,
    pub calls: u32,
    pub one_hour_writes: u64,
    pub speed: Speed,
    pub reported_usd: Option<f64>,
}

#[derive(Clone, Copy)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    /// Missing reads use the input rate but give no savings evidence.
    pub read: Option<f64>,
    pub write: Option<f64>,
    pub write_hour: Option<f64>,
}

pub struct Tier {
    pub standard: Rates,
    pub fast: Option<Rates>,
    pub ultrafast: Option<Rates>,
}

pub struct Card {
    pub base: Tier,
    /// Each threshold is exclusive. Use the highest threshold exceeded.
    pub above: BTreeMap<u64, Tier>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Categories {
    pub input: f64,
    pub output: f64,
    pub read: f64,
    pub write: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Reported,
    Estimated,
    Unpriced,
}

pub struct Quote {
    pub source: Source,
    pub usd: Option<f64>,
    pub categories: Option<Categories>,
    /// Portion of the total attributable to the selected speed.
    pub premium_usd: f64,
    pub savings_usd: Option<f64>,
}

/// Invalid counters, rates or arithmetic. Never includes a provider payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Invalid usage counts, prices or arithmetic")]
pub struct Invalid;

fn amount(value: f64) -> Result<f64, Invalid> {
    if value.is_finite() && value >= 0.0 {
        Ok(value)
    } else {
        Err(Invalid)
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Prices are estimates. Token counts remain integral."
)]
fn price(tokens: u64, per_million: f64) -> f64 {
    (tokens as f64 / 1_000_000.0) * per_million
}

impl Categories {
    fn sum(self) -> f64 {
        self.input + self.output + self.read + self.write
    }

    fn scale(self, factor: f64) -> Result<Self, Invalid> {
        Ok(Self {
            input: amount(self.input * factor)?,
            output: amount(self.output * factor)?,
            read: amount(self.read * factor)?,
            write: amount(self.write * factor)?,
        })
    }
}

impl Rates {
    fn breakdown(self, sample: Sample) -> Result<Categories, Invalid> {
        let input = amount(self.input)?;
        let write = amount(self.write.unwrap_or(input))?;
        let hour = amount(self.write_hour.unwrap_or(write))?;
        let tokens = sample.tokens;
        let extended = sample.one_hour_writes.min(tokens.cache_write_input);
        let cost = Categories {
            input: price(tokens.uncached_input, input),
            output: price(tokens.output, amount(self.output)?),
            read: price(tokens.cache_read_input, amount(self.read.unwrap_or(input))?),
            write: price(tokens.cache_write_input - extended, write) + price(extended, hour),
        };
        amount(cost.sum())?;
        Ok(cost)
    }
}

impl Tier {
    fn speed(&self, speed: Speed) -> Option<Rates> {
        match speed {
            Speed::Standard => Some(self.standard),
            Speed::Fast => self.fast,
            Speed::Ultrafast => self.ultrafast,
        }
    }
}

impl Card {
    #[must_use]
    pub fn flat(rates: Rates) -> Self {
        Self {
            base: Tier {
                standard: rates,
                fast: None,
                ultrafast: None,
            },
            above: BTreeMap::new(),
        }
    }

    fn rates(&self, sample: Sample) -> (Rates, Rates) {
        let calls = u64::from(sample.calls.max(1));
        let selected = sample
            .tokens
            .total_input
            .checked_sub(1)
            .and_then(|n| self.above.range(..=n / calls).next_back())
            .map_or(&self.base, |(_, tier)| tier);
        let active = selected
            .speed(sample.speed)
            .or_else(|| self.base.speed(sample.speed))
            .unwrap_or(selected.standard);
        (selected.standard, active)
    }
}

impl Sample {
    fn check(&self) -> Result<(), Invalid> {
        let counts = self.tokens;
        let input = counts
            .uncached_input
            .checked_add(counts.cache_read_input)
            .and_then(|n| n.checked_add(counts.cache_write_input));
        if input != Some(counts.total_input)
            || counts.total_input.checked_add(counts.output) != Some(counts.total)
            || counts.reasoning_output > counts.output
        {
            return Err(Invalid);
        }
        Ok(())
    }

    /// Price this record. A custom card replaces both the ordinary rates
    /// and the reported amount. Otherwise a reported total takes precedence.
    ///
    /// # Errors
    /// Refuses inconsistent counts, non-finite or negative amounts and overflow.
    pub fn quote(&self, ordinary: Option<&Card>, custom: Option<&Card>) -> Result<Quote, Invalid> {
        self.check()?;
        let reported = if custom.is_some() {
            None
        } else {
            self.reported_usd.map(amount).transpose()?
        };
        let mut result = Quote {
            source: if reported.is_some() {
                Source::Reported
            } else {
                Source::Unpriced
            },
            usd: reported,
            categories: None,
            premium_usd: 0.0,
            savings_usd: None,
        };
        let Some(card) = custom.or(ordinary) else {
            return Ok(result);
        };
        let (standard, selected) = card.rates(*self);
        let cost = selected.breakdown(*self)?;
        let list = cost.sum();
        if let Some(read) = selected.read {
            let savings = price(self.tokens.cache_read_input, selected.input - read);
            if !savings.is_finite() {
                return Err(Invalid);
            }
            result.savings_usd = Some(savings);
        }
        let factor = match reported {
            Some(_) if list == 0.0 => return Ok(result),
            Some(total) => total / list,
            None => {
                result.source = Source::Estimated;
                result.usd = Some(list);
                1.0
            }
        };
        result.categories = Some(cost.scale(factor)?);
        if self.speed != Speed::Standard {
            result.premium_usd = (list - standard.breakdown(*self)?.sum()) * factor;
            if !result.premium_usd.is_finite() {
                return Err(Invalid);
            }
        }
        Ok(result)
    }
}
