//! Metadata-only reads scoped to one controller-selected Vault KV v2 folder
//! or Doppler config. Never fall back to downloading the values.
use super::{Entry, Kind, Query, entry, invalid, rows, unsupported};
use crate::{Host, Result, agent, bearer, get, id, keychain, origin, path_segments};
use serde_json::Value;
use std::time::Instant;

fn check_scope(query: Query<'_>, scope: &str) -> Result<()> {
    id(scope)?;
    match query {
        Query::Accounts => Err(unsupported()),
        Query::Items { vault, .. } | Query::Fields { vault, .. } if vault != scope => {
            Err(invalid())
        }
        _ => Ok(()),
    }
}

pub(super) fn doppler(
    host: &dyn Host,
    project: &str,
    config: &str,
    token_entry: &str,
    query: Query<'_>,
    deadline: Instant,
) -> Result<Vec<Entry>> {
    check_scope(query, config)?;
    let mut url = origin(crate::doppler::ORIGIN, "doppler")?;
    url.set_path("/v3/configs/config/secrets/names");
    url.query_pairs_mut()
        .append_pair("project", id(project)?)
        .append_pair("config", config)
        .append_pair("include_dynamic_secrets", "false")
        .append_pair("include_managed_secrets", "false");
    let token = keychain::token(host, token_entry)?;
    let data = bearer(&agent(deadline)?, &url, &token)?;
    doppler_entries(config, query, &data)
}
fn doppler_entries(config: &str, query: Query<'_>, data: &Value) -> Result<Vec<Entry>> {
    let items = names(&data["names"], false)?;
    match query {
        Query::Vaults => Ok(vec![entry(config, config, Kind::Vault)?]),
        Query::Items { .. } => Ok(items),
        Query::Fields { item, .. } if items.iter().any(|e| e.id == item) => {
            Ok(vec![entry("computed", "computed", Kind::Field)?])
        }
        _ => Err(invalid()),
    }
}

pub(super) struct Kv<'a> {
    pub endpoint: &'a str,
    pub token_entry: &'a str,
    pub namespace: Option<&'a str>,
    pub mount: &'a str,
    pub prefix: &'a str,
}
impl Kv<'_> {
    pub(super) fn list(
        &self,
        host: &dyn Host,
        query: Query<'_>,
        deadline: Instant,
    ) -> Result<Vec<Entry>> {
        check_scope(query, self.mount)?;
        let url = self.url(query)?;
        if query == Query::Vaults {
            return Ok(vec![entry(self.mount, self.mount, Kind::Vault)?]);
        }
        let token = keychain::token(host, self.token_entry)?;
        let data = get(
            &agent(deadline)?,
            &url,
            "X-Vault-Token",
            &token,
            self.namespace,
        )?;
        if matches!(query, Query::Fields { .. }) {
            fields(&data)
        } else {
            names(&data["data"]["keys"], true)
        }
    }

    fn url(&self, query: Query<'_>) -> Result<url::Url> {
        let fields = matches!(query, Query::Fields { .. });
        let mut parts = vec![
            "v1",
            id(self.mount)?,
            if fields { "subkeys" } else { "metadata" },
        ];
        if !self.prefix.is_empty() {
            parts.extend(path_segments(self.prefix)?);
        }
        if let Query::Fields { item, .. } = query {
            parts.push(id(item)?);
        }
        let mut url = crate::vault::vault_url(self.endpoint, self.namespace, &parts)?;
        if !fields {
            url.query_pairs_mut().append_pair("list", "true");
        }
        Ok(url)
    }
}

fn names(data: &Value, folders: bool) -> Result<Vec<Entry>> {
    let mut result = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for name in rows(data)? {
        let name = name.as_str().ok_or_else(invalid)?;
        if folders && let Some(folder) = name.strip_suffix('/') {
            id(folder)?;
            continue;
        }
        if !seen.insert(name) {
            return Err(invalid());
        }
        result.push(entry(name, name, Kind::Item)?);
    }
    Ok(result)
}

fn fields(data: &Value) -> Result<Vec<Entry>> {
    let map = data["data"]["subkeys"]
        .as_object()
        .filter(|m| m.len() <= 4096)
        .ok_or_else(invalid)?;
    let mut result = Vec::new();
    for (field, value) in map {
        if value.is_null() {
            result.push(entry(field, field, Kind::Field)?);
        } else if !value.is_object() {
            return Err(invalid());
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn doppler_status_requires_a_real_session_and_rejects_foreign_configs() {
        use crate::directory::{Directory, Limit, Status};
        struct Empty;
        impl Host for Empty {}
        let duplicate = json!({"names":["TOKEN","TOKEN"]});
        for query in [
            Query::Items {
                vault: "dev",
                search: "",
            },
            Query::Fields {
                vault: "dev",
                item: "TOKEN",
            },
        ] {
            assert!(doppler_entries("dev", query, &duplicate).is_err());
            assert_eq!(
                doppler_entries("dev", query, &json!({"names":["TOKEN"]}))
                    .expect("projection")
                    .len(),
                1
            );
        }
        let directory = Directory::Doppler {
            project: "shop",
            config: "dev",
            token_entry: "test",
        };
        let until = Instant::now() + std::time::Duration::from_secs(5);
        assert_eq!(
            directory.status(&Empty, until).expect("missing"),
            Status::SignedOut
        );
        assert!(
            matches!(directory.list(&Empty,Query::Items{vault:"prod",search:""},Limit::default(),None,until),Err(err) if err.code=="secret_reference")
        );
    }
    #[test]
    fn directory_scope_never_routes_to_secret_data() {
        let config = Kv {
            endpoint: "https://vault.example.com",
            token_entry: "controller",
            namespace: None,
            mount: "kv",
            prefix: "apps/qa",
        };
        let url = config
            .url(Query::Items {
                vault: "kv",
                search: "private",
            })
            .expect("metadata");
        assert_eq!(
            url.as_str(),
            "https://vault.example.com/v1/kv/metadata/apps/qa?list=true"
        );
        let url = config
            .url(Query::Fields {
                vault: "kv",
                item: "service",
            })
            .expect("subkeys");
        assert_eq!(
            url.as_str(),
            "https://vault.example.com/v1/kv/subkeys/apps/qa/service"
        );
        assert!(
            check_scope(
                Query::Items {
                    vault: "prod",
                    search: ""
                },
                "qa"
            )
            .is_err()
        );
        assert!(
            config
                .url(Query::Fields {
                    vault: "kv",
                    item: "../escape"
                })
                .is_err()
        );
        let list = names(&json!(["service", "restricted/"]), true).expect("items");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "service");
        let list = fields(&json!({"request_id":"id","data":{"subkeys":{"token":null,"nested":{"other":null}},"metadata":{"version":2}}})).expect("fields");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "token");
        assert!(fields(&json!({"data":{"subkeys":{"token":"not-metadata"}}})).is_err());
        assert!(names(&json!([{"value":"secret"}]), false).is_err());
        assert_eq!(
            names(&json!(["APP_KEY"]), false).expect("names")[0].label,
            "APP_KEY"
        );
    }
}
