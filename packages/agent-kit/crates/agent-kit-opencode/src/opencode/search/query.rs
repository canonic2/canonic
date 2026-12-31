use super::{Error, Index, Value, dates, display, json, size, terms};
use rusqlite::{params_from_iter, types::Value as Sql};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    All,
    Project,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Sort {
    #[default]
    Relevance,
    Recent,
}

/// Optional native list and full-text parameters. The application supplies
/// the actual current project independently of the model's scope selector.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Query {
    pub query: Option<String>,
    pub scope: Scope,
    #[serde(rename = "sessionID")]
    pub session: Option<String>,
    pub directory: Option<String>,
    pub subagents: Option<bool>,
    pub sort: Sort,
    pub since: Option<String>,
    pub until: Option<String>,
    pub limit: Option<i64>,
    pub offset: usize,
}

struct Filter {
    sql: String,
    values: Vec<Sql>,
}

impl Filter {
    fn add(&mut self, condition: &str, value: impl Into<Sql>) {
        self.sql.push_str(" AND ");
        self.sql.push_str(condition);
        self.values.push(value.into());
    }

    fn build(input: &Query, project: Option<&str>, search: bool) -> Result<Self, Error> {
        let mut f = Self {
            sql: String::new(),
            values: Vec::new(),
        };
        if let Some(id) = &input.session {
            if id.is_empty() {
                return Err(Error::Input);
            }
            f.add("s.id=?", id.clone());
        } else {
            if input.directory.is_none() && input.scope == Scope::Project {
                f.add(
                    "s.project=?",
                    project
                        .filter(|id| !id.is_empty())
                        .ok_or(Error::Input)?
                        .to_owned(),
                );
            }
            if !input.subagents.unwrap_or(search) {
                f.sql.push_str(" AND s.child=0");
            }
        }
        if let Some(dir) = &input.directory {
            if dir.trim().is_empty() {
                return Err(Error::Input);
            }
            let path = dir.trim().replace('\\', "/");
            let base = path.trim_end_matches('/');
            f.add(
                "(s.dir=? OR (s.dir>=? AND s.dir<?))",
                if base.is_empty() {
                    "/".to_owned()
                } else {
                    base.to_owned()
                },
            );
            f.values.push(format!("{base}/").into());
            f.values.push(format!("{base}0").into());
        }
        let since = input
            .since
            .as_deref()
            .map(|v| dates::bound(v, false))
            .transpose()?;
        let until = input
            .until
            .as_deref()
            .map(|v| dates::bound(v, true))
            .transpose()?;
        if matches!((since,until),(Some(a),Some(b)) if a>b) {
            return Err(Error::Input);
        }
        if let Some(start) = since {
            f.add(if search { "m.stamp>=?" } else { "s.updated>=?" }, start);
        }
        if let Some(end) = until {
            f.add(if search { "m.stamp<=?" } else { "s.updated<=?" }, end);
        }
        Ok(f)
    }
}

impl Index {
    /// Search titles and individual messages or list sessions. Supply a
    /// trusted project ID for project scope. An explicit session or directory
    /// replaces that scope. Limit the whole index to approved content.
    ///
    /// # Errors
    /// Rejects malformed dates, missing project context and exhausted limits.
    pub fn search(&self, input: &Query, project: Option<&str>) -> Result<Value, Error> {
        if size(input)? > self.limits.query_bytes {
            return Err(Error::Limit);
        }
        let text = input.query.as_deref().unwrap_or_default().trim();
        let filter = Filter::build(input, project, !text.is_empty())?;
        if text.is_empty() {
            return self.list(input, filter);
        }
        let expression = terms::expression(text);
        if expression.is_empty() {
            return self.bounded(json!({"items":[]}));
        }
        let limit =
            usize::try_from(input.limit.unwrap_or(5).clamp(1, 20)).map_err(|_| Error::Limit)?;
        let rows = self.matches(input.sort, filter, expression, limit)?;
        let mut items = Vec::new();
        let mut positions = BTreeMap::<String, usize>::new();
        let snippets = terms::Snippets::new(text);
        for row in rows {
            let Some(snapshot) = self.snapshots.get(&row.id) else {
                return Err(Error::Index);
            };
            let index = if let Some(&index) = positions.get(&row.id) {
                index
            } else {
                if items.len() >= limit {
                    continue;
                }
                let index = items.len();
                positions.insert(row.id, index);
                let mut entry = snapshot.summary.clone();
                entry["matches"] = json!([]);
                items.push(entry);
                index
            };
            let matches = items[index]["matches"].as_array_mut().ok_or(Error::Index)?;
            if matches.len() == 3 {
                continue;
            }
            let mut hit = json!({"time":display(row.time)?});
            let text = if let Some(pos) = row.seq {
                let pos = usize::try_from(pos).map_err(|_| Error::Index)?;
                let message = snapshot.messages.get(pos).ok_or(Error::Index)?;
                hit["messageID"] = message["id"].clone();
                hit["type"] = message["type"].clone();
                super::read::indexed(message)?.ok_or(Error::Index)?.1
            } else {
                hit["type"] = "title".into();
                super::string(&snapshot.summary["title"])?.to_owned()
            };
            hit["snippet"] = snippets.extract(&text).into();
            matches.push(hit);
        }
        let mut output = json!({"items":items});
        if self.partial {
            output["partial"] = true.into();
        }
        self.bounded(output)
    }

    fn list(&self, input: &Query, mut filter: Filter) -> Result<Value, Error> {
        let limit = input.limit.unwrap_or(20).clamp(1, 100);
        filter.values.push((limit + 1).into());
        filter.values.push(
            i64::try_from(input.offset)
                .map_err(|_| Error::Input)?
                .into(),
        );
        let sql = format!(
            "SELECT s.id FROM sessions s WHERE 1 {} ORDER BY s.updated DESC,s.id DESC LIMIT ? OFFSET ?",
            filter.sql
        );
        let mut stmt = self.database.prepare(&sql)?;
        let mut result = stmt.query(params_from_iter(filter.values))?;
        let mut items = Vec::new();
        let mut next = None;
        let limit = usize::try_from(limit).map_err(|_| Error::Input)?;
        while let Some(row) = result.next()? {
            if items.len() == limit {
                next = Some(input.offset.checked_add(limit).ok_or(Error::Limit)?);
                break;
            }
            let id: String = row.get(0)?;
            items.push(self.snapshots.get(&id).ok_or(Error::Index)?.summary.clone());
        }
        self.bounded(json!({"next":next,"items":items}))
    }

    fn matches(
        &self,
        sort: Sort,
        mut filter: Filter,
        expression: String,
        limit: usize,
    ) -> Result<Vec<Hit>, Error> {
        let order = match sort {
            Sort::Recent => "m.stamp DESC,rank_score",
            Sort::Relevance => "rank_score",
        };
        let sql = format!(
            "SELECT m.sid,m.seq,m.stamp,bm25(terms,3.0,2.0,1.5,1.0) AS rank_score
            FROM terms JOIN sources m ON m.num=terms.rowid JOIN sessions s ON s.id=m.sid
            WHERE terms MATCH ? {} ORDER BY {order},m.num LIMIT ?",
            filter.sql
        );
        filter.values.insert(0, expression.into());
        filter.values.push(
            i64::try_from((limit * 20).clamp(100, 400))
                .map_err(|_| Error::Limit)?
                .into(),
        );
        let mut stmt = self.database.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(filter.values), |row| {
            Ok(Hit {
                id: row.get(0)?,
                seq: row.get(1)?,
                time: row.get(2)?,
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }
}

struct Hit {
    id: String,
    seq: Option<i64>,
    time: i64,
}
