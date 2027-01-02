//! Shared resource names for team configuration. A link describes an item,
//! never how to authenticate or where to send it. Match a separately approved
//! provider before use. Sharing this object grants no access.
use crate::{Provider, identifier, one_password, path_segments};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Only stable selectors may enter a project, schema or approval preview.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ProviderSource {
    #[serde(rename = "1password")]
    OnePassword {
        reference: String,
    },
    Vault {
        mount: String,
        path: String,
        field: String,
    },
    Openbao {
        mount: String,
        path: String,
        field: String,
    },
    VaultTotp {
        mount: String,
        name: String,
    },
    Doppler {
        project: String,
        config: String,
        key: String,
    },
    AwsSecretsManager {
        region: String,
        secret_arn: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        json_key: Option<String>,
    },
    Infisical {
        project_id: String,
        environment: String,
        secret_path: String,
        secret: String,
    },
    Akeyless {
        name: String,
    },
    GoogleSecretManager {
        project_number: String,
        secret: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    AzureKeyVault {
        secret: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
    },
    CyberarkConjur {
        variable: String,
    },
    BitwardenSecretsManager {
        secret_id: String,
    },
    #[serde(rename = "lastpass")]
    LastPass {
        item: String,
        field: String,
    },
    Dashlane {
        item: String,
        field: String,
    },
    #[serde(rename = "nordpass")]
    NordPass {
        item: String,
        field: String,
    },
    Bitwarden {
        item: String,
        field: String,
    },
    BitwardenOtp {
        item: String,
    },
    Keeper {
        record_uid: String,
        field: String,
    },
    ProtonPass {
        share: String,
        item: String,
        field: String,
    },
    ProtonPassOtp {
        share: String,
        item: String,
        field: String,
    },
    PulumiEsc {
        environment: String,
        property: String,
    },
}

impl ProviderSource {
    /// Validate a project suggestion without loading a host account.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        let login =
            |item: &str, field: &str| identifier(item) && matches!(field, "username" | "password");
        match self {
            Self::OnePassword { reference } => one_password::reference(
                reference
                    .strip_suffix("?attribute=otp")
                    .unwrap_or(reference),
            )
            .is_ok(),
            Self::Vault { mount, path, field } | Self::Openbao { mount, path, field } => {
                identifier(mount) && path_segments(path).is_ok() && identifier(field)
            }
            Self::VaultTotp { mount, name } => identifier(mount) && identifier(name),
            Self::Doppler {
                project,
                config,
                key,
            } => identifier(project) && identifier(config) && identifier(key),
            Self::AwsSecretsManager {
                region,
                secret_arn,
                json_key,
            } => {
                identifier(region)
                    && crate::aws::arn(secret_arn, region).is_ok()
                    && json_key.as_deref().is_none_or(identifier)
            }
            Self::Infisical {
                project_id,
                environment,
                secret_path,
                secret,
            } => {
                identifier(project_id)
                    && identifier(environment)
                    && identifier(secret)
                    && secret_path
                        .strip_prefix('/')
                        .is_some_and(|folder| folder.is_empty() || path_segments(folder).is_ok())
            }
            Self::Akeyless { name } => name
                .strip_prefix('/')
                .is_some_and(|key| path_segments(key).is_ok()),
            Self::GoogleSecretManager {
                project_number,
                secret,
                version,
            } => {
                identifier(project_number)
                    && project_number.bytes().all(|n| n.is_ascii_digit())
                    && identifier(secret)
                    && version.as_deref().is_none_or(identifier)
            }
            Self::AzureKeyVault { secret, version } => {
                identifier(secret) && version.as_deref().is_none_or(identifier)
            }
            Self::CyberarkConjur { variable } => path_segments(variable).is_ok(),
            Self::BitwardenSecretsManager { secret_id } => identifier(secret_id),
            Self::LastPass { item, field }
            | Self::Dashlane { item, field }
            | Self::NordPass { item, field }
            | Self::Bitwarden { item, field } => login(item, field),
            Self::BitwardenOtp { item } => identifier(item),
            Self::Keeper { record_uid, field } => {
                crate::keeper::validate(record_uid, field).is_ok()
            }
            Self::ProtonPass { share, item, field } => identifier(share) && login(item, field),
            Self::ProtonPassOtp { share, item, field } => {
                identifier(share) && identifier(item) && identifier(field)
            }
            Self::PulumiEsc {
                environment,
                property,
            } => {
                path_segments(environment).is_ok_and(|v| v.len() == 3)
                    && property.len() <= 512
                    && property.split('.').all(identifier)
            }
        }
    }

    /// Match the entire resource. Hosts must independently authorize the
    /// profile, endpoint, namespace, recipient and use of this provider.
    #[must_use]
    pub fn matches(&self, provider: &Provider) -> bool {
        provider.shared_source().as_ref() == Some(self)
    }
}

impl Provider {
    /// Only copy allowlisted resource fields. Never serialize the full
    /// binding into a project or preview, even for an unknown adapter.
    #[must_use]
    pub fn shared_source(&self) -> Option<ProviderSource> {
        use ProviderSource as Link;
        let field = |key: &str| {
            self.binding
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let link = match self.name() {
            "1password" | "1password-cli" => Link::OnePassword {
                reference: field("reference")?,
            },
            "vault" => Link::Vault {
                mount: field("mount")?,
                path: field("path")?,
                field: field("field")?,
            },
            "openbao" => Link::Openbao {
                mount: field("mount")?,
                path: field("path")?,
                field: field("field")?,
            },
            "vault-totp" => Link::VaultTotp {
                mount: field("mount")?,
                name: field("name")?,
            },
            "doppler" => Link::Doppler {
                project: field("project")?,
                config: field("config")?,
                key: field("key")?,
            },
            "aws-secrets-manager" | "aws-secrets-manager-api" => Link::AwsSecretsManager {
                region: field("region")?,
                secret_arn: field("secret_arn")?,
                json_key: field("json_key"),
            },
            "infisical" => Link::Infisical {
                project_id: field("project_id")?,
                environment: field("environment")?,
                secret_path: field("secret_path")?,
                secret: field("secret")?,
            },
            "akeyless" => Link::Akeyless {
                name: field("name")?,
            },
            "google-secret-manager" => Link::GoogleSecretManager {
                project_number: field("project_number")?,
                secret: field("secret")?,
                version: field("version"),
            },
            "azure-key-vault" => Link::AzureKeyVault {
                secret: field("secret")?,
                version: field("version"),
            },
            "cyberark-conjur" => Link::CyberarkConjur {
                variable: field("variable")?,
            },
            "bitwarden-secrets-manager" => Link::BitwardenSecretsManager {
                secret_id: field("secret_id")?,
            },
            "lastpass" => Link::LastPass {
                item: field("item")?,
                field: field("field")?,
            },
            "dashlane" => Link::Dashlane {
                item: field("item")?,
                field: field("field")?,
            },
            "nordpass" => Link::NordPass {
                item: field("item")?,
                field: field("field")?,
            },
            "bitwarden" | "bitwarden-vault-api" => Link::Bitwarden {
                item: field("item")?,
                field: field("field")?,
            },
            "bitwarden-otp" => Link::BitwardenOtp {
                item: field("item")?,
            },
            "keeper-secrets-manager" | "keeper-secrets-manager-sdk" => Link::Keeper {
                record_uid: field("record_uid")?,
                field: field("field")?,
            },
            "proton-pass" => Link::ProtonPass {
                share: field("share")?,
                item: field("item")?,
                field: field("field")?,
            },
            "proton-pass-otp" => Link::ProtonPassOtp {
                share: field("share")?,
                item: field("item")?,
                field: field("field")?,
            },
            "pulumi-esc" | "pulumi-esc-api" => Link::PulumiEsc {
                environment: field("environment")?,
                property: field("property")?,
            },
            _ => return None,
        };
        link.is_valid().then_some(link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn multiple_hosts_can_pin_one_link_without_publishing_authentication() {
        let link = json!({"kind":"1password","reference":"op://work/app/api"});
        let source: ProviderSource = serde_json::from_value(link.clone()).expect("link");
        for settings in [
            json!({"kind":"1password-cli","reference":"op://work/app/api","account":"desktop","executable":"/private/op"}),
            json!({"kind":"1password","reference":"op://work/app/api","token_entry":"bootstrap","endpoint":"https://connect.example.com"}),
        ] {
            let provider: Provider = serde_json::from_value(settings).expect("binding");
            assert!(source.matches(&provider));
            assert_eq!(json!(provider.shared_source()), link);
            assert!(
                !ProviderSource::OnePassword {
                    reference: "op://work/app/admin".into()
                }
                .matches(&provider)
            );
        }
        let local: Provider =
            serde_json::from_value(json!({"kind":"keychain","entry":"private"})).expect("local");
        assert!(local.shared_source().is_none());
        assert!(!source.matches(&local));
    }

    #[test]
    fn cloud_links_keep_private_login_settings_out_of_the_project() {
        let arn = "arn:aws:secretsmanager:us-east-1:123456789012:secret:app/token-abc123";
        for (settings, link) in [
            (
                json!({"kind":"aws-secrets-manager","secret_arn":arn,"region":"us-east-1","json_key":"api","profile":"local","executable":"/bin/aws"}),
                json!({"kind":"aws-secrets-manager","region":"us-east-1","secret_arn":arn,"json_key":"api"}),
            ),
            (
                json!({"kind":"infisical","endpoint":"https://api.example.com","project_id":"work","environment":"dev","secret_path":"/qa","secret":"KEY","client_id":"private","client_secret_entry":"hidden"}),
                json!({"kind":"infisical","project_id":"work","environment":"dev","secret_path":"/qa","secret":"KEY"}),
            ),
            (
                json!({"kind":"akeyless","endpoint":"https://api.example.com","name":"/dev/token","token_entry":"hidden"}),
                json!({"kind":"akeyless","name":"/dev/token"}),
            ),
        ] {
            let provider: Provider = serde_json::from_value(settings).expect("host binding");
            let source: ProviderSource = serde_json::from_value(link.clone()).expect("selector");
            assert!(source.matches(&provider));
            assert_eq!(json!(provider.shared_source()), link);
        }
    }

    #[test]
    fn vault_link_pins_every_segment_and_refuses_auth_or_traversal() {
        let binding:Provider=serde_json::from_value(json!({"kind":"vault","endpoint":"https://vault.example.com","namespace":"local","mount":"kv","path":"apps/demo","field":"password","auth":{"kind":"keychain","entry":"private"}})).expect("grant");
        let mut link = json!({"kind":"vault","mount":"kv","path":"apps/demo","field":"password"});
        assert_eq!(json!(binding.shared_source()), link);
        for (key, value) in [
            ("kind", "openbao"),
            ("mount", "new"),
            ("path", "other"),
            ("field", "name"),
        ] {
            let mut changed = link.clone();
            changed[key] = json!(value);
            assert!(
                !serde_json::from_value::<ProviderSource>(changed)
                    .expect("link")
                    .matches(&binding)
            );
        }
        link["path"] = json!("apps/../private");
        assert!(
            !serde_json::from_value::<ProviderSource>(link.clone())
                .expect("parse")
                .is_valid()
        );
        link["auth"] = json!("private");
        assert!(serde_json::from_value::<ProviderSource>(link).is_err());
    }
}
