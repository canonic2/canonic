//! Provider scope and clock contracts, without provider execution.
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Scope {
    pub account: String,
    pub project: String,
    pub environment: String,
    pub region: String,
    pub resource: String,
    pub release: String,
}
impl Scope {
    pub fn validate(&self) -> Result<()> {
        for s in [
            &self.account,
            &self.project,
            &self.environment,
            &self.region,
            &self.resource,
            &self.release,
        ] {
            super::model::label(s, 256)?;
        }
        Ok(())
    }
    pub fn fields(&self) -> [(&str, &str); 6] {
        [
            ("account", &self.account),
            ("project", &self.project),
            ("environment", &self.environment),
            ("region", &self.region),
            ("resource", &self.resource),
            ("release", &self.release),
        ]
    }
}
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Window {
    pub from: String,
    pub to: String,
}
pub fn utc(text: &str) -> Result<f64> {
    let t = time::OffsetDateTime::parse(text, &time::format_description::well_known::Rfc3339)
        .map_err(|_| invalid())?;
    Ok(t.unix_timestamp_nanos() as f64 / 1e9)
}
impl Window {
    pub fn validate(&self, max_seconds: u32) -> Result<(f64, f64)> {
        if !self.from.ends_with('Z') || !self.to.ends_with('Z') {
            return Err(invalid());
        }
        let a = utc(&self.from)?;
        let b = utc(&self.to)?;
        if !a.is_finite() || !b.is_finite() || b <= a || b - a > max_seconds as f64 {
            return Err(invalid());
        }
        Ok((a, b))
    }
}
pub fn invalid() -> Error {
    Error::invalid(
        "Select exact provider scope and explicit UTC Z window with a private configured read preset and bounded limits",
    )
}
