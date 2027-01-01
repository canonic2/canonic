//! Host policy and storage for shared secret providers.

use crate::integrations::mcp_auth::{self, Home, Overrides};
use canonic_connection_kit::providers::{Host, Result};
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

pub(crate) use canonic_connection_kit::providers::{ADAPTERS, Adapter, adapter};
pub(super) use canonic_connection_kit::providers::{BIND_ERROR_PREFIX, Provider, VALUE_LIMIT};

pub(super) struct Resources;

impl Host for Resources {
    fn keychain(&self, entry: &str) -> Result<Zeroizing<String>> {
        canonic_connection_kit::providers::system_password("canonic-hub-process-secrets", entry)
    }

    fn home(&self, provider: &str) -> Option<PathBuf> {
        if provider == "aws-secrets-manager" {
            Home::locate(&Overrides::from_environment())
                .ok()?
                .dir()
                .parent()
                .map(Path::to_owned)
        } else {
            mcp_auth::account_home().ok()
        }
    }

    fn private_file(&self, path: &Path, limit: usize) -> Option<Zeroizing<Vec<u8>>> {
        super::private_bytes(path, limit).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::Provider;

    #[test]
    fn registered_providers_keep_existing_host_binding_encoding() {
        for (yaml, expected) in [
            (
                "entry: fixture\nkind: keychain",
                r#"{"kind":"keychain","entry":"fixture"}"#,
            ),
            (
                "reference: op://vault/item/field\nkind: '1password'\ntoken_entry: fixture\nendpoint: https://connect.example.com",
                r#"{"kind":"1password","endpoint":"https://connect.example.com","reference":"op://vault/item/field","token_entry":"fixture"}"#,
            ),
            (
                "auth: {assertion_file: /path/to/assertion, identity: ci, kind: workload_identity}\nkey: STRIPE\nconfig: dev\nproject: acme\nkind: doppler",
                r#"{"kind":"doppler","project":"acme","config":"dev","key":"STRIPE","auth":{"kind":"workload_identity","identity":"ci","assertion_file":"/path/to/assertion"}}"#,
            ),
            (
                "auth: {kind: cli_login, executable: /path/to/doppler}\nkey: STRIPE\nconfig: dev\nproject: acme\nkind: doppler",
                r#"{"kind":"doppler","project":"acme","config":"dev","key":"STRIPE","auth":{"kind":"cli_login","executable":"/path/to/doppler"}}"#,
            ),
            (
                "field: token\npath: billing/token\nmount: kv\nauth: {entry: fixture, kind: keychain}\nkind: vault\nendpoint: https://vault.example.com",
                r#"{"kind":"vault","endpoint":"https://vault.example.com","namespace":null,"mount":"kv","path":"billing/token","field":"token","auth":{"kind":"keychain","entry":"fixture"}}"#,
            ),
        ] {
            let binding: Provider = serde_saphyr::from_str(yaml).unwrap();
            assert_eq!(serde_json::to_string(&binding).unwrap(), expected);
        }
    }

    #[test]
    fn unknown_plugins_and_provider_settings_refuse() {
        for yaml in [
            "kind: unknown\nentry: fixture",
            "kind: keychain\nentry: fixture\nendpoint: https://example.com",
            "kind: keychain\nentry: fixture\nentry: duplicate",
            "kind: doppler\nproject: acme\nconfig: dev\nkey: TOKEN\nauth: {kind: keychain}",
        ] {
            assert!(serde_saphyr::from_str::<Provider>(yaml).is_err(), "{yaml}");
        }
    }
}
