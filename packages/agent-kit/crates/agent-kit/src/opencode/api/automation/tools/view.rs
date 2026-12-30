use super::{Call, Error, Filter, Tool, Value, id, json};
use std::collections::BTreeSet;

/// Supply a positive acknowledgement only after the deletion is confirmed.
pub enum Receipt {
    Saved(Value),
    Listed { now: String, rows: Vec<Value> },
    Removed,
}

fn view(
    project: &Value,
    info: Value,
    local: &mut impl FnMut(&str, i64) -> Result<String, Error>,
) -> Result<Value, Error> {
    if info["projectID"] != *project || !id(&info)?.starts_with("aut_") {
        return Err(Error::Response);
    }
    let expected = id(&info)?.to_owned();
    let snapshot = Filter::default().snapshot(&expected, info)?;
    let row = snapshot.info();
    let zone = row["tz"].as_str().ok_or(Error::Response)?;
    if !row["name"].is_string() || !row["runCount"].is_u64() {
        return Err(Error::Response);
    }
    let mut out = json!({});
    for key in [
        "id",
        "name",
        "sessionID",
        "trigger",
        "tz",
        "status",
        "timeout",
        "runCount",
        "lastOutcome",
        "action",
        "lastOutput",
        "state",
    ] {
        if let Some(value) = row.get(key) {
            out[key].clone_from(value);
        }
    }
    for key in ["nextDueAt", "expires", "lastRunAt"] {
        if let Some(value) = row.get(key) {
            out[key] = local(zone, value.as_i64().ok_or(Error::Response)?)?.into();
        }
    }
    Ok(out)
}

impl Call<'_> {
    /// Produce the private tool output. Return only reviewed records
    /// from the calling project. Format Unix milliseconds in the supplied
    /// zone, falling back to UTC for an unknown zone. Use UTC for list time.
    /// The host decides whether and how to render a text summary.
    ///
    /// # Errors
    /// Rejects missing, duplicate, unrelated or changed identities.
    pub fn output(
        self,
        receipt: Receipt,
        mut local: impl FnMut(&str, i64) -> Result<String, Error>,
    ) -> Result<Value, Error> {
        let project = &self.session["projectID"];
        match (self.tool, receipt) {
            (Tool::List, Receipt::Listed { now, rows }) => {
                let mut seen = BTreeSet::new();
                let mut items = Vec::with_capacity(rows.len());
                for row in rows {
                    if !seen.insert(id(&row)?.to_owned()) {
                        return Err(Error::Response);
                    }
                    items.push(view(project, row, &mut local)?);
                }
                Ok(json!({"now":now,"automations":items}))
            }
            (Tool::Delete, Receipt::Removed) => Ok(json!({"id":id(&self.input)?,"removed":true})),
            (Tool::Create, Receipt::Saved(row))
                if row["sessionID"] == self.session["id"]
                    && row["directory"] == self.session["location"]["directory"] =>
            {
                view(project, row, &mut local)
            }
            (Tool::Update | Tool::Pause | Tool::Resume, Receipt::Saved(row)) => {
                let previous = self.previous().ok_or(Error::Response)?;
                if ["id", "sessionID", "directory"]
                    .iter()
                    .any(|key| previous[*key] != row[*key])
                {
                    return Err(Error::Response);
                }
                view(project, row, &mut local)
            }
            _ => Err(Error::Response),
        }
    }
}
