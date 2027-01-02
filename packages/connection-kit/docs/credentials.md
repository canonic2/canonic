# Named credentials

Enable the `providers` feature on `canonic-connection-kit`. Use a trusted
host to configure connections. Keep provider references, commands, login
journeys and authority outside untrusted inputs. Give the caller a local
alias such as `staff`.

## Bind a login

This example uses an approved installation of the 1Password CLI with its
desktop app integration. Supply a trusted home directory and the account,
vault, item and field IDs for the intended login. An optional OTP reference
returns a current code. It must never point at a seed.

```rust
use canonic_connection_kit::{credentials::{Broker, Credential, Use}, providers::Profile};
use std::{path::PathBuf, sync::Arc, time::{Duration, Instant}};

let host = Profile {
    home: PathBuf::from("/home/acme"),
    service: "acme-test-logins".into(), // with the native feature
};
let credential: Credential = serde_json::from_value(serde_json::json!({
    "type": "login",
    "password": {
        "kind": "1password-cli", "executable": "/usr/local/bin/op",
        "account": "acme", "reference": "op://vault/item/password"
    }
}))?;
let mut broker = Broker::new(Arc::new(host));
let purpose = Use::SignIn { origin: "https://app.example.com".into() };
broker.bind("staff", credential, purpose.clone())?;
let grant = broker.delegate("staff", "qa", Instant::now() + Duration::from_secs(600))?;
grant.check("qa", &purpose)?;
```

Keep the broker alive. On a blocking worker call
`grant.dispatch("qa", &purpose, deadline, deliver)`. The host authenticates
the principal and selects the exact destination and trusted callback.
The callback receives a borrowed `Delivery::Login` with a password and any
configured username and OTP. Each field has its own source. Dispatch
reads them in order and delivers only a complete result. Providers can
prompt, and separate reads can straddle a rotation. Use a dedicated
account for tests and an isolated browser for entry.

For one value use `{"type":"value","source":{"kind":"keychain","entry":"api"}}`
with `Use::Inject` naming the exact consumer and input. Only a trusted
recipient may handle `Delivery::Value`. Placing a secret in a file or
process environment gives readers of that file or process access to it.

Use `grant.revoke()` to withdraw a delegation including its clones.
`broker.revoke("staff")` removes the binding and revokes every delegation
for it. Dropping the broker ends all delegations. Expiry and revocation
stop subsequent deliveries. They do not revoke remote sessions or remove
copies already handed off. The host owns audit, consent, browser isolation
and sign-out. Separate the controller from agents with shell or debugger
access. Rust types alone cannot isolate processes under one user.

## Share a resource with a team

Share the item in the manager and grant access to each user or service
identity. Commit a `providers::shared::ProviderSource` for the selected
field. The link contains resource names that everyone with repository
access can read. Use stable IDs and avoid sensitive names.

| Resource | Example project link |
| --- | --- |
| 1Password | `{kind: 1password, reference: 'op://team/service/password'}` |
| Vault KV v2 or OpenBao | `{kind: vault, mount: kv, path: apps/dev, field: token}` or use `kind: openbao` |
| Doppler | `{kind: doppler, project: shop, config: dev, key: API_KEY}` |
| Bitwarden | `{kind: bitwarden, item: site, field: password}` |
| Keeper | `{kind: keeper, record_uid: ABCDEFGHIJKLMNOPQRSTUV, field: password}` |
| Proton Pass | `{kind: proton-pass, share: team, item: site, field: username}` |
| Pulumi ESC | `{kind: pulumi-esc, environment: team/app/dev, property: db.password}` |
| AWS Secrets Manager | `{kind: aws-secrets-manager, region: us-east-1, secret_arn: 'arn:aws:secretsmanager:us-east-1:123456789012:secret:shop-abc123', json_key: token}` |
| Infisical | `{kind: infisical, project_id: shop, environment: dev, secret_path: /qa, secret: TOKEN}` |
| Akeyless | `{kind: akeyless, name: /team/token}` |
| Bitwarden Secrets Manager | `{kind: bitwarden-secrets-manager, secret_id: secret-id}` |
| LastPass, Dashlane or NordPass | `{kind: lastpass, item: item-id, field: password}` or use `dashlane` or `nordpass` |
| Google Secret Manager | `{kind: google-secret-manager, project_number: '123456789012', secret: token, version: '3'}` |
| Azure Key Vault | `{kind: azure-key-vault, secret: api-key}` |
| CyberArk Conjur | `{kind: cyberark-conjur, variable: app/token}` |

Parse the host's full `Provider` separately and require
`source.matches(&provider)` before access. Pin project, destination,
profile, account and use independently. A 1Password Connect binding
and a CLI binding can both serve the same reference. The host decides
which transport to use. Keep endpoints, login state, binaries and all
authentication material in private host configuration. Use
`provider.shared_source()` for safe previews. It returns `None` for
local-only or unsupported bindings.

## Select a provider

`providers::ADAPTERS` describes compiled readers. Inspecting the catalog
opens no vault. A trusted host can deserialize `providers::Provider` and
use its low-level `resolve` after applying its own grant checks. Never expose
that API or its output directly to an agent. Use `Host` to select the account
home, read named bootstrap credentials and validate owner-private files.
`Profile` supplies desktop paths and, with `native`, the system service.
File-based workload assertions require a host implementation of `private_file`.

Use absolute, trusted executable paths for every CLI. Configure sign-in
before launching unattended jobs. CLI profiles belong to the host.
Provision dedicated profiles and stable item IDs. Reject changes to the
selected account or profile until the host has reviewed them. Do not place
tokens, passwords or a vault unlock key in the settings.

| Provider kind | Required settings and scope |
|---|---|
| `keychain` | `entry` in the selected OS service namespace |
| `1password` | Connect `endpoint`, `token_entry`, `reference` as `op://VAULT/ITEM/FIELD` using IDs |
| `1password-cli` | `executable`, `account`, same reference with optional `?attribute=otp` |
| `bitwarden-otp` | `executable`, `session_entry` and exact login `item` ID. Requests the current code with `bw get totp` |
| `vault-totp` | Vault or compatible OpenBao `endpoint`, optional `namespace`, TOTP `mount`, key `name` and `token_entry`. Reads the code endpoint |
| `bitwarden-vault-api` | HTTPS `endpoint`, gateway `token_entry`, `item` ID and `field` (`username` or `password`). See deployment requirements below |
| `pulumi-esc-api` | `environment` as org/project/name, dotted `property` and `token_entry`. Opens a five-minute Pulumi Cloud session to fetch a single known string |
| `bitwarden` | `executable` for bw, `session_entry`, `item`, `field` |
| `lastpass`, `dashlane`, `nordpass` | `executable` for lpass, dcli or np, `item`, `field` |
| `proton-pass` | `executable` for pass-cli, `share`, `item`, `field` |
| `keepass` | KeePassXC CLI `executable`, absolute `database` and `key_file`, `entry` path and `field`. Key-file-only databases |
| `sops` | `executable`, absolute encrypted `file` and ordered `keys` such as `["app","token"]`. Provision decryption keys in the host profile |
| `pulumi-esc` | Pulumi CLI `executable`, `environment` as org/project/name and dotted `property` selecting a JSON string |
| `vault`, `openbao` | KV v2 `endpoint`, `mount`, `path`, `field`, optional `namespace` and `auth` with kind `keychain` and `entry`, or `workload_identity` with `mount`, `role`, `assertion_file` |
| `akeyless` | API origin `endpoint`, absolute secret `name` and `token_entry` for static secrets |
| `doppler` | `project`, `config`, `key`, `auth` with kind `keychain` and `entry`, `cli_login` and `executable` (optional `scope`), or `workload_identity` with `identity` and `assertion_file` |
| `aws-secrets-manager` | AWS CLI v2 `executable`, `profile`, `region`, `secret_arn`, optional `json_key` for SecretString |
| `azure-key-vault` | `endpoint`, `secret`, optional `version`, `tenant_id`, `client_id`, `client_secret_entry` |
| `google-secret-manager` | `project_number` string, `secret`, optional `version`, `auth` with kind `keychain` and `entry` or `access_token_file` and `path` |
| `bitwarden-secrets-manager` | bws `executable`, `endpoint`, `secret_id`, `token_entry` |
| `keeper-secrets-manager` | ksm `executable`, `record_uid`, `field`, `config_entry` |
| `infisical` | `endpoint`, `project_id`, `environment`, `secret_path`, `secret`, `client_id`, `client_secret_entry` |
| `cyberark-conjur` | `endpoint`, optional `api_prefix`, `account`, `login`, `variable`, `api_key_entry` |

For password-manager CLI login fields choose `username` or `password`.
Proton Pass, NordPass and KeePassXC require single-line output. Vendor
tools and sign-in configuration are separate prerequisites. A registered
reader does not guarantee an installed CLI, a compatible version or a
signed-in account. Vault leases and remote rotation are outside this API.

## Direct readers

The HTTP readers run in process. The [Bitwarden Vault Management API](https://bitwarden.com/help/vault-management-api/)
requires a separate `bw serve` service behind a trusted HTTPS gateway that
checks the bearer token. Keep the service private to the controller. Do
not expose its unauthenticated listener. This is distinct from Bitwarden
Secrets Manager. The [Pulumi ESC API](https://www.pulumi.com/docs/reference/cloud-rest-api/environments/)
uses a Pulumi access token. Opening an environment can run dynamic providers.

These optional Cargo features each enable `providers` on the main crate.
Select the corresponding reader explicitly. A failed lookup never switches
to a CLI, another identity or an ambient cloud profile.

| Feature and provider kind | Host configuration |
| --- | --- |
| `aws-api`, `aws-secrets-manager-api` | `region`, full `secret_arn`, optional `json_key`, and `credentials_entry` containing one JSON credential set with `AccessKeyId`, `SecretAccessKey` and optional `SessionToken`. The host rotates the set. The reader signs [GetSecretValue](https://docs.aws.amazon.com/secretsmanager/latest/apireference/API_GetSecretValue.html) for the ARN's region. |
| `keeper-sdk`, `keeper-secrets-manager-sdk` | `record_uid`, `field` and `config_entry` containing an already bound, base64-encoded [Keeper Secrets Manager](https://docs.keeper.io/en/keeperpam/secrets-manager/developer-sdk-library/rust-sdk) application configuration. The SDK uses in-memory storage. Provision and rotate it separately. |
| `keepass-db`, `keepass-db` | Absolute `database`, canonical `entry_uuid`, `field` (`username` or `password`) and at least one of `password_entry` or absolute `key_file`. Supply a trusted `Host::private_file` for the database (64 MiB limit) and optional key file (1 MiB). Only open trusted databases. |

Launch the Keeper worker with a clean environment. The reader rejects
`KSM_TOKEN`, `KSM_SKIP_VERIFY`, `KSM_HOSTNAME` and HTTP, HTTPS or ALL proxy
variables. Supply a bound configuration with `hostname`, `clientId`,
`appKey` and `privateKey`. Remove any enrollment `clientKey`. The SDK
uses the kit's HTTPS transport for the configured host and read path.
Keep SDK logging off and restrict outbound access to your Keeper endpoint.
The database reader skips entries in the recycle bin and its subgroups.

Use a bounded worker for SDK calls and database parsing. An elapsed deadline
stops delivery. Synchronous SDK calls or a database unlock can still be running
when the deadline passes.

## Choose a vendor runtime

For LastPass, Dashlane, NordPass and Proton Pass, provision the vendor
client on the trusted host. The supported readers use the vendor's
[LastPass CLI](https://github.com/lastpass/lastpass-cli),
[Dashlane CLI](https://cli.dashlane.com/personal/secrets/read),
[NordPass CLI](https://support.nordpass.com/hc/en-us/articles/51095299365137-How-to-use-NordPass-CLI)
and [Proton Pass CLI](https://developer.proton.me/pass-cli). Check the
profile before delegating a login. Proton Pass OTP requires the exact
share, item and [TOTP field](https://protonpass.github.io/pass-cli/commands/item/#totp).
SOPS offers a [Go decryption library](https://pkg.go.dev/github.com/getsops/sops/v3/decrypt).
This Rust reader invokes the installed SOPS tool to use the host's key
configuration. Keep decrypted file contents on the controller.

## Browse a trusted account

Use `providers::directory::Directory` from a controller-owned account picker.
It has separate authority from an individual credential grant. Keep the
results private. Even titles can disclose information. A CLI or vault may
return whole records internally. Only selected IDs, labels and kinds leave
the picker API. Search runs locally over bounded results.

```rust
use canonic_connection_kit::providers::{Host, Result, directory::{Directory, Query, Limit, Entry}};
use std::time::Instant;

fn find(host: &dyn Host, deadline: Instant) -> Result<Vec<Entry>> {
    let vault = Directory::Connect {
        endpoint: "https://vault.example.com",
        token_entry: "connect",
    };
    let query = Query::Items { vault: "work", search: "acme" };
    let page = vault.list(host, query, Limit::default(), None, deadline)?;
    Ok(page.items)
}
```

Results are ordered by unique provider ID. The first page above returns up to
50 entries. Use `Limit::try_from(n)` for 1 to 100 entries. For another page
pass `page.next.as_ref()` with the same host instance, directory and query.
Keep the selected profile fixed while paging. Stop when
`page.next` is `None`. Every page reads the source again. A source response
over 4,096 rows is refused.

Check `supports(query)` and `can_refresh()` before displaying controls.
Use `status` to probe the current session. Treat errors as inconclusive.

| Directory | Discovery | Explicit refresh |
| --- | --- | --- |
| `OnePassword` | Configured CLI accounts, vaults, items and fields. List accounts first and use the returned account UUID for status and browsing. | Sign in through the vendor |
| `Connect` | Vaults, items and fields | Supply a current token |
| `Bitwarden` | Current CLI account, folders as vaults, login items and fields. Use `null` for unfiled items. | Sync the unlocked vault |
| `KeePass` | Database, entry UUIDs and login fields | Reopens the database per call |
| `Vault` | Token status for Vault or OpenBao | Renew the current renewable token |
| `VaultKv` | One mount, immediate items under a fixed prefix and top-level fields via [KV v2 metadata and subkeys](https://developer.hashicorp.com/vault/api-docs/secret/kv/kv-v2). Use an empty prefix for the root. | Renew the current renewable token |
| `Doppler` | One project and config, [static secret names](https://docs.doppler.com/reference/secrets-names) and the computed field | Supply a current token |
| `LastPass` | CLI session status only | Check the signed-in profile for remote changes with `ls --sync=now` |

Refresh never extends a grant. Bind a current code through the login's
`otp` field, using `bitwarden-otp`, `vault-totp`, `proton-pass-otp` (share, item, field and executable) or an OTP attribute on
`1password-cli`. These readers reject nonnumeric results and preserve
leading zeroes. Never select a seed or recovery key as a code.

## Platform sign-in

[Private sign-in](private-sign-in.md) explains the controller boundary,
user approval and browser handoff for Apple Passwords, Google Password
Manager and RoboForm.
