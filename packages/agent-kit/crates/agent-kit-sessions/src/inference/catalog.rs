//! Inspect host-supplied models.dev v1 data. No registry I/O, endpoint
//! selection, credential inspection or implicit model substitution.
use crate::Error;
use serde_json::Value;

pub struct Model<'a> {
    pub definition: &'a Value,
    pub context: u64,
    pub input: Option<u64>,
    pub output: u64,
}

fn limit(value: &Value) -> Result<u64, Error> {
    value
        .as_u64()
        .filter(|v| *v > 0)
        .ok_or(Error::Configuration)
}

impl<'a> Model<'a> {
    /// # Errors
    /// Requires an exact provider/model and valid positive token limits.
    pub fn resolve(document: &'a Value, provider: &str, id: &str) -> Result<Self, Error> {
        let definition = &document[provider]["models"][id];
        let limits = &definition["limit"];
        Ok(Self {
            definition,
            context: limit(&limits["context"])?,
            input: limits.get("input").map(limit).transpose()?,
            output: limit(&limits["output"])?,
        })
    }

    /// Reserve generation space before selecting portable history. Supply
    /// tool schemas, attachments and other input costs to the host tokenizer.
    ///
    /// # Errors
    /// Refuses zero output, excess generation or unadvertised capabilities.
    pub fn input_budget(
        &self,
        output: u64,
        tools: bool,
        modalities: &[&str],
    ) -> Result<u64, Error> {
        if output == 0
            || output > self.output
            || (tools && self.definition["tool_call"] != true)
            || modalities.iter().any(|m| {
                !self.definition["modalities"]["input"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == *m))
            })
        {
            return Err(Error::Request);
        }
        Ok(self
            .context
            .checked_sub(output)
            .ok_or(Error::Limit)?
            .min(self.input.unwrap_or(u64::MAX)))
    }

    /// Estimate base-rate USD for disjoint token buckets such as input,
    /// output, `cache_read` and `cache_write`. Exclude cached tokens from regular
    /// input. The host selects applicable rates, including any tiers.
    ///
    /// # Errors
    /// Unknown prices and invalid rates are never treated as free.
    pub fn estimate(&self, buckets: &[(&str, u32)]) -> Result<f64, Error> {
        let mut total = 0.0;
        for &(kind, count) in buckets {
            if count == 0 {
                continue;
            }
            let price = self.definition["cost"][kind]
                .as_f64()
                .filter(|n| *n >= 0.0)
                .ok_or(Error::Configuration)?;
            total += price * f64::from(count) / 1_000_000.0;
        }
        if total.is_finite() {
            Ok(total)
        } else {
            Err(Error::Limit)
        }
    }
}
