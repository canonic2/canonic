//! Provider cursors only affect query values on the approved origin.
use super::super::{Authentication, Status, name};
use serde_json::Value;
use std::collections::BTreeSet;
use url::Url;

#[derive(Default)]
pub(in super::super) struct Pages {
    rows: usize,
    count: u8,
    ids: BTreeSet<String>,
    tokens: BTreeSet<String>,
}

impl Pages {
    pub(in super::super) fn advance(
        &mut self,
        kind: Authentication,
        url: &mut Url,
        page: &Value,
        items: &mut Vec<Value>,
    ) -> Result<bool, Status> {
        self.count += 1;
        self.rows += items.len();
        if self.rows > 32_768 {
            return Err(Status::Invalid);
        }
        let before = self.ids.len();
        items.retain(|row| listed(kind, row));
        match kind {
            Authentication::Kong => return Ok(false),
            Authentication::Portkey => {
                let total = &page["total"];
                if total.is_null() {
                    return Ok(false);
                }
                let total = total.as_u64().ok_or(Status::Invalid)?;
                for item in items {
                    self.ids
                        .insert(name(&item["id"]).map_err(|_| Status::Invalid)?.to_owned());
                }
                if self.ids.len() as u64 >= total || self.ids.len() == before {
                    return Ok(false);
                }
                if self.count >= 50 {
                    return Err(Status::Invalid);
                }
                url.query_pairs_mut()
                    .clear()
                    .append_pair("offset", &self.rows.to_string());
            }
            Authentication::Bifrost => {
                let token = &page["next_page_token"];
                if token.is_null() || token == "" {
                    return Ok(false);
                }
                let token = token.as_str().ok_or(Status::Invalid)?;
                if self.count >= 20 || token.len() > 4096 || !self.tokens.insert(token.to_owned()) {
                    return Err(Status::Invalid);
                }
                url.query_pairs_mut()
                    .clear()
                    .append_pair("page_token", token);
            }
            Authentication::Bearer => return Err(Status::Invalid),
        }
        Ok(true)
    }
}

fn listed(kind: Authentication, row: &Value) -> bool {
    if name(&row["id"]).is_err() {
        return false;
    }
    let strings = |item: &Value, keys: &[&str]| {
        keys.iter()
            .all(|key| item[*key].is_null() || item[*key].is_string())
    };
    match kind {
        Authentication::Portkey => strings(row, &["slug", "canonical_slug"]),
        Authentication::Bifrost => {
            let architecture = &row["architecture"];
            let pricing = &row["pricing"];
            ["context_length", "max_input_tokens", "max_output_tokens"]
                .iter()
                .all(|key| row[*key].is_null() || row[*key].is_number())
                && (architecture.is_null()
                    || architecture.is_object()
                        && ["input_modalities", "output_modalities"].iter().all(|key| {
                            let value = &architecture[*key];
                            value.is_null()
                                || value
                                    .as_array()
                                    .is_some_and(|a| a.iter().all(Value::is_string))
                        }))
                && (pricing.is_null()
                    || pricing.is_object()
                        && strings(
                            pricing,
                            &[
                                "prompt",
                                "completion",
                                "input_cache_read",
                                "input_cache_write",
                            ],
                        ))
        }
        Authentication::Kong => true,
        Authentication::Bearer => false,
    }
}
