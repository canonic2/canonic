# Connection Kit changelog

## 0.3.0

- Share provider references in team configuration and match them against a binding approved by each host. The optional `schema` feature on the providers crate describes the configuration format.
- Replace `Provider::source()` with `Provider::shared_source()`. Callers receive an `Option<ProviderSource>` and must handle `None` for bindings that cannot be shared.
- Read secrets directly through the AWS Secrets Manager API, Bitwarden Vault Management API, Keeper SDK, KeePass database reader or Pulumi ESC API. CLI readers remain available.
- Browse accounts, vaults, items and fields on supported providers. Search Vault KV v2 folders and Doppler configurations, sync Bitwarden and LastPass, and renew Vault and OpenBao tokens.
- Request current one-time codes from 1Password CLI, Bitwarden, Proton Pass and Vault.
- Authorize a single private sign-in over mutual TLS. A trusted controller can request user approval for Apple Passwords, Google Password Manager or RoboForm and verify the account after sign-in.

## 0.2.0

- Separated `canonic-connection-kit-accounts`, `canonic-connection-kit-providers` and `canonic-connection-kit-credentials` into component crates alongside `canonic-connection-kit-oauth` and `canonic-connection-kit-store`. `canonic-connection-kit` continues to re-export account types at the root, `oauth` and `store`, and forwards `native`, `providers` and `test-support`.
- Added the optional `providers` feature with typed secret provider references (`providers::Provider`, `providers::ADAPTERS`, `providers::Host`, `providers::Profile`) for OS Keychain, 1Password (Connect and CLI), Bitwarden (CLI and Secrets Manager), LastPass, Dashlane, NordPass, Proton Pass, KeePassXC, SOPS, Pulumi ESC, Vault, OpenBao, Akeyless, Doppler, AWS Secrets Manager, Azure Key Vault, Google Secret Manager, Keeper Secrets Manager, Infisical and CyberArk Conjur.
- Added `credentials::Broker` for binding named `Credential` values, logins and mediated sign-in requests (`apple-passwords`, `google-password-manager`, `roboform`) to exact `Use::Inject` or `Use::SignIn` scopes and delegating expiring, revocable `Grant` handles. See the [named credentials guide](https://github.com/canonic2/canonic/blob/connection-kit/v0.2.0/packages/connection-kit/docs/credentials.md).
- Included the Keychain operation, numeric `OSStatus` and entry kind (session header or fragment) in macOS `canonic-connection-kit-store` errors without exposing item names or secret contents.

## 0.1.0

- Use `canonic-connection-kit` or depend directly on
  `canonic-connection-kit-oauth` and `canonic-connection-kit-store`.
- Bind named accounts to specific endpoints, HTTP methods and MCP tools.
  Resolve the current credential when an authorized request runs.
- Support OAuth discovery, client registration, authorization code and
  device flows, refresh and revocation.
- Store credentials in memory or through the native adapters for macOS,
  Windows and Linux.
