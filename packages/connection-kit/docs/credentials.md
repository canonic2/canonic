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

## Platform sign-in

A `mediated` binding with `provider` set to `apple-passwords`,
`google-password-manager` or `roboform` sends a `Delivery::Mediated`
request to a host implementing that integration. The host must provide the
actual platform or browser interaction, secure the target and obtain consent.
If unavailable, refuse the request. There is no built-in reader or automatic
sign-in for these three products. Keychain generic passwords and Google
Cloud Secret Manager use separate APIs.
