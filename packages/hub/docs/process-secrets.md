# Process secrets

Hub resolves declared secret inputs during `hub process run`. It supplies each
value to the named native process or Compose service. The same declarations
apply when an agent uses `process_run` through MCP.

Choose the input based on where you keep the value and how the application
expects to receive it.

| What you need | Use |
| --- | --- |
| One development value shared across worktrees | [`dotenv`](#read-an-ignored-env) reads the named key from the owning project's ignored `.env`. |
| A different development value in each worktree | [`workspace-dotenv`](#read-an-ignored-env) reads the named key from the selected checkout's ignored `.env`. |
| A provider-backed value | [`grant:NAME`](#set-up-a-provider-grant) resolves an input through a host grant scoped to its destination. |
| A file for a Hub-launched program | [`secrets.<target>.files`](#deliver-a-file-to-an-application) renders a file for that run. |
| A persistent file for an IDE or a command outside Hub | [`hub config secrets-sync`](#sync-a-file-for-tools-outside-hub) writes or refreshes the file in the checkout. |

For ordinary settings, see [environment configuration](configuration.md#choose-where-environment-values-come-from).
A service's `env_file` reads all assignments from the selected checkout.
Declaring `secrets.<target>.env` selects individual inputs.

- [Grant access to a provider](#set-up-a-provider-grant) or
  [review a project-suggested grant](#review-a-project-suggested-grant).
- [Inspect a declared input](#inspect-and-refresh-an-input) when a run refuses.

## Read an ignored `.env`

In `hub.yml`, declare the destination variable under the name of the service or
command that uses it.

```yaml
version: 2
commands:
  billing-check:
    command: [node, scripts/billing-check.mjs]
secrets:
  billing-check:
    env:
      STRIPE_SECRET_KEY: dotenv
```

Add `.env` to the registered project's `.gitignore`. Create the ignored `.env`
at that project root with a `STRIPE_SECRET_KEY` assignment. Run
`hub process run billing-check` from the workspace. The application reads
`STRIPE_SECRET_KEY` through its ordinary environment.

Hub reads that one project file across worktrees. To use a separate value in
one workspace, put an ignored `.env` in that checkout and add the following
to its ignored `hub.local.yml`, beside the selected `hub.yml`.

```yaml
version: 2
secrets:
  billing-check:
    env:
      STRIPE_SECRET_KEY: workspace-dotenv
```

To use a different project file, set a source such as
`STRIPE_SECRET_KEY: "dotenv:.hub/local/stack.env"`. The path is relative to the
registered project root and works from each of its worktrees.

Dotenv sources use the destination variable as the lookup key. Hub reads
regular, ignored and untracked files and refuses symlink paths. It accepts single-line assignments,
quoted values and comments. Dollar signs remain literal. A missing key, duplicate
assignment or unreadable selected file refuses the run.

## Deliver a file to an application

Use `files` on a native target when it reads a dotenv file or a credential file.
The map key names the environment variable that receives the rendered file's path.

```yaml
secrets:
  billing-check:
    files:
      APP_ENV_FILE:
        dotenv:
          STRIPE_SECRET_KEY: grant:acme-stripe-file
```

Hub writes the file to private storage before launch and removes it after the
generation's processes have stopped. Use `raw: {STRIPE_SECRET_KEY: grant:acme-stripe-file}`
in place of `dotenv` to output the value by itself. The provider grant includes
`file: APP_ENV_FILE` alongside `target` and `variable`.

The dotenv format follows Hub's reader. Use `raw` for provider-managed text
that already follows a tool-specific format. In development, `hub.local.yml`
can replace the source of any declared file entry. Keep the format and
destination in `hub.yml`.

For an application that opens a fixed path, add `path: apps/billing/.env` to the
file declaration. The path is relative to the checkout. Its parent must exist,
Git must ignore the path, and the checkout and Hub's private state must share a
filesystem for atomic publication. Hub refuses an existing file at launch. Cleanup
removes a generated file while its identity and contents still match. A process
that can read the checkout may read the file while it exists.

### Sync a file for tools outside Hub

For an IDE or a script launched directly, run the following from the selected
workspace. The declaration needs an explicit `path`, and the target must use
the development environment.

```sh
hub config secrets-sync billing-check APP_ENV_FILE
```

The file stays in the checkout. Repeat the command to refresh the same
unmodified output. An existing developer-owned or edited file causes the
command to refuse. A later `hub process run billing-check` would also try to
create this declaration's file for the run and refuse while the synced file
occupies the path. Give sync and run-scoped delivery separate paths if you
need both. A Hub-launched application can also use the private run-scoped
file by reading the path in `APP_ENV_FILE`.

### Sync a file when a workspace is created

To fill an ignored `.env.local` automatically, declare a development file with
an explicit path and refer to it from an `after_checkout` hook in the project's
`hub.yml`. This example assumes a native target named `billing-check` and a
[host grant](#set-up-a-provider-grant) named `acme-stripe-dev`. The grant can point to
1Password Connect or any supported provider.

```yaml
secrets:
  billing-check:
    files:
      APP_ENV_FILE:
        path: .env.local
        dotenv:
          STRIPE_SECRET_KEY: grant:acme-stripe-dev
hooks:
  after_checkout:
    - id: billing-env
      action: secrets_sync
      target: billing-check
      file: APP_ENV_FILE
```

Commit the ignore rule so Git ignores `.env.local` in the new checkout.
Hub syncs the file before `hub workspace create` reports the workspace
ready. The same [fixed-path launch rule](#sync-a-file-for-tools-outside-hub)
applies to the synced file. See [Lifecycle hooks](hooks.md) for local opt-out
and retrying a blocked sync.

## Open a shell with named inputs

Declare the inputs under `secret_shells` in `hub.yml`.

```yaml
secret_shells:
  billing-debug:
    STRIPE_SECRET_KEY: grant:acme-stripe-shell
```

Run `hub shell --secrets billing-debug`. The new shell and programs it starts
receive these variables. The host grant uses `target: shell:billing-debug`,
`variable: STRIPE_SECRET_KEY`, and `environment: development`. Existing
variables with the same name cause admission to refuse.

## Compose services

Use `members` under the Hub Compose target, keyed by the exact service name in
the Compose project. For a Compose target called `billing`, this delivers
`STRIPE_SECRET_KEY` to `controller`.

```yaml
secrets:
  billing:
    members:
      controller:
        STRIPE_SECRET_KEY: dotenv
```

Keep that key out of the controller's Compose `environment` and `env_file`.
Hub refuses duplicate destinations. It supplies the value at container creation,
after Compose interpolation and image preparation. Other members and dependents
resolve only their own declarations. Native targets also reject destinations
already supplied by configured or inherited environment values.

Use `.dockerignore` for any source or fixed-path `.env` inside a Docker build
context. Hub stages its private inputs outside the project and checkout.

For a file inside a container, use `member_files` and name the service and file.

```yaml
secrets:
  billing:
    member_files:
      controller:
        stripe_key:
          raw:
            STRIPE_SECRET_KEY: grant:acme-stripe-mount
```

The controller reads `/run/secrets/stripe_key`. Set `path` on the file if the
application expects a different absolute path inside its container. In the host
grant use `target: billing`, `member: controller`, `file: stripe_key`, and
`variable: STRIPE_SECRET_KEY`. Hub keeps the read-only mount source until the
owned containers are cleaned up.

## Review a project-suggested grant

For development, a project can suggest a provider source and list the destinations
that may receive it. Use the same `grant:NAME` in each target that needs the value.

```yaml
version: 2
commands:
  api: {command: [./scripts/start-api]}
  worker: {command: [./scripts/start-worker]}
secrets:
  api:
    env: {OPENAI_API_KEY: 'grant:app-openai'}
  worker:
    env: {OPENAI_API_KEY: 'grant:app-openai'}
secret_grants:
  app-openai:
    provider: {kind: doppler, project: app, config: dev, key: OPENAI_API_KEY}
    destinations:
      - {target: api, variable: OPENAI_API_KEY}
      - {target: worker, variable: OPENAI_API_KEY}
```

Share the item or config with the team in the provider. Each developer or CI
identity needs its own access. To select a different manager, replace just
the `provider` line. For example, these lines identify one 1Password field
and one Vault KV v2 field respectively.

```yaml
provider: {kind: 1password, reference: 'op://team/service/api_key'}
```

```yaml
provider: {kind: vault, mount: kv, path: services/app, field: api_key}
```

Run `hub secret approve app-openai --dry-run --json` in the registered checkout.
Review the project, source and every destination. This command previews the
request. To approve it, a trusted host administrator provisions the exact
`approval_file` from that output. For the Doppler example, replace the
placeholder with the preview's `project_id` and use a host credential entry
to which only the approved user has access.

```json
{
  "project_id": "<registration id>",
  "provider": {
    "kind": "doppler", "project": "app", "config": "dev", "key": "OPENAI_API_KEY",
    "auth": {"kind": "keychain", "entry": "app-dev"}
  },
  "destinations": [
    {"target": "api", "variable": "OPENAI_API_KEY"},
    {"target": "worker", "variable": "OPENAI_API_KEY"}
  ]
}
```

Keep the host directories and file owner-private (0700 and 0600 on Unix).
For 1Password, the host can pin a Connect endpoint and token entry or an
approved CLI binary and account. For Vault, the host supplies the endpoint,
namespace and authentication. Keep all of this outside the repository.
Run the preview again to confirm `approved`. A source change or expanded
destination list requires another review. A new registration at the same
path needs its own approval. Moving the same registration preserves it.
Remove the approval file to revoke future use.

Use `member` for a Compose destination, `file` and `variable` for a managed file
entry, or `target: 'shell:PROFILE'` for a named shell. The file's `variable` is the
input key inside the file. Keep authentication and credentials out of `hub.yml`.
Only a matching host record authorizes delivery. Protected runs use the manual
grant and revision checks below, and unattended runs require host provisioning.

## Set up a provider grant

Set a source to `grant:NAME` in `hub.yml`. A grant maps that source to an exact
provider plugin and consumer on the host. Use `hub plugin list` or
`hub plugin show ID` to see which providers this build supports. For manual grants,
provision `~/.hub/process-secrets.yml` on each host, including CI. Keep it out of the checkout
and private to the account running Hub. On macOS it must be owned by that account
with mode `0600`, in a private `~/.hub` directory.

Run `hub config check --secrets` on the execution host to validate the manual
grants file. It exits with an error when the file is missing or invalid. `hub doctor`
includes the same diagnostics and treats a missing file as optional. Hub reports
whether the file is missing, whether a filesystem check failed, or where the
YAML or grant schema needs correction. The check reads only the host grants
file and reports diagnostics without opening credential stores or contacting
providers.

For example, use `STRIPE_SECRET_KEY: grant:acme-stripe-dev` in the preceding
native target. The matching host file below uses the OS credential store.
`project` is the absolute resolved path of the registered project root. For a
Compose target, add `member: controller` and set `target` to the Hub Compose target.

```yaml
version: 1
grants:
  acme-stripe-dev:
    project: /path/to/acme
    target: billing-check
    variable: STRIPE_SECRET_KEY
    environment: development
    provider:
      kind: keychain
      entry: acme-stripe-dev
```

On macOS, create a generic password in Keychain Access in the login keychain.
Use item name `canonic-hub-process-secrets`, account name `acme-stripe-dev` and
the secret as the password. Use the same service name and the configured entry
as the account name for provider tokens. Unlock the keychain and grant Hub
access to the item in Keychain Access before running a target. Hub's provider
lookup skips entries that require an interactive prompt. [Keychain Access](https://support.apple.com/guide/keychain-access/welcome/mac)

To deliver the same provider value to several consumers, replace the grant's
`target`, `variable` and any `member` or `file` fields with `destinations`.
List each exact destination and use the same `grant:NAME` in each consumer's
declaration. All destinations share the grant's project, environment and provider.
List each destination once.

```yaml
destinations:
  - target: billing-check
    variable: STRIPE_SECRET_KEY
  - target: billing
    member: controller
    variable: PAYMENT_API_KEY
```

| Provider | Fields |
| --- | --- |
| Doppler | `kind: doppler`, `project`, `config`, and `key`. For an existing developer login use `auth: {kind: cli_login, executable: /path/to/doppler}`. For a scoped service token use `auth: {kind: keychain, entry: ENTRY}`. In CI use `auth: {kind: workload_identity, identity: ID, assertion_file: /path/to/assertion}`. [CLI login](https://docs.doppler.com/docs/cli), [service tokens](https://docs.doppler.com/docs/service-tokens) and [OIDC identities](https://docs.doppler.com/docs/service-account-identities) |
| 1Password Connect | `kind: '1password'`, `endpoint`, `reference: op://VAULT_ID/ITEM_ID/FIELD_ID` and `token_entry`. Store a Connect access token scoped to the intended vault. Use IDs from the Connect item, vault and field. [1Password Connect](https://www.1password.dev/connect) |
| Vault KV v2 | `kind: vault`, `endpoint`, `mount`, `path`, `field`, optional `namespace` and `auth: {kind: keychain, entry: ENTRY}`. Store a token with read access to the selected KV path. In CI use `auth: {kind: workload_identity, mount: jwt, role: ROLE, assertion_file: /path/to/assertion}`. The auth mount is separate from the KV mount. [KV v2](https://developer.hashicorp.com/vault/api-docs/secret/kv/kv-v2) and [JWT/OIDC authentication](https://developer.hashicorp.com/vault/docs/auth/jwt) |
| AWS Secrets Manager | `kind: aws-secrets-manager`, absolute AWS CLI v2 `executable`, `profile`, `region`, and full `secret_arn`. Reads `SecretString`. Add `json_key` to select a string from a JSON secret. The named host profile supplies AWS authentication. [GetSecretValue CLI](https://docs.aws.amazon.com/cli/latest/reference/secretsmanager/get-secret-value.html) |
| Azure Key Vault | `kind: azure-key-vault`, public-cloud vault `endpoint`, `secret`, optional `version`, `tenant_id`, `client_id`, and `client_secret_entry`. Store the Entra application's client secret in the OS credential store. [Get Secret](https://learn.microsoft.com/en-us/rest/api/keyvault/secrets/get-secret/get-secret?view=rest-keyvault-secrets-2025-07-01) · [Entra client credentials](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow) |
| Google Cloud Secret Manager | `kind: google-secret-manager`, quoted numeric `project_number`, `secret`, optional `version` (default `latest`), and `auth: {kind: keychain, entry: ENTRY}` or `auth: {kind: access_token_file, path: /path/to/token}`. Provision a current OAuth access token. The file must be absolute and owner-private. [AccessSecretVersion](https://docs.cloud.google.com/secret-manager/docs/reference/rest/v1/projects.secrets.versions/access) |
| Bitwarden Secrets Manager | `kind: bitwarden-secrets-manager`, absolute `bws` `executable`, `endpoint`, `secret_id`, and `token_entry`. Store a machine-account access token. [Secrets Manager CLI](https://bitwarden.com/help/secrets-manager-cli/) |
| Infisical | `kind: infisical`, `endpoint`, `project_id`, `environment`, absolute logical `secret_path` such as `/billing`, `secret`, `client_id`, and `client_secret_entry`. Use a Universal Auth machine identity with read access to the shared secret. [Universal Auth login](https://infisical.com/docs/api-reference/endpoints/universal-auth/login) · [Retrieve a secret](https://infisical.com/docs/api-reference/endpoints/secrets/read) |
| Keeper Secrets Manager | `kind: keeper-secrets-manager`, absolute `ksm` `executable`, `record_uid`, `field`, and `config_entry`. Store the initialized client configuration as base64. The field type or label must select one string. [Keeper CLI setup](https://docs.keeper.io/keeperpam/secrets-manager/secrets-manager-command-line-interface) · [Get a record](https://docs.keeper.io/keeperpam/secrets-manager/secrets-manager-command-line-interface/secret-command#get) |
| CyberArk Conjur | `kind: cyberark-conjur`, `endpoint`, optional `api_prefix` such as `api`, `account`, `login`, `variable`, and `api_key_entry`. Use an API key scoped to the configured variable. [Conjur API example](https://github.com/cyberark/conjur-quickstart) |

For other readers, use the following provider fields. Each executable must
be an absolute path to a trusted installation. Use a dedicated signed-in
profile. CLI login fields are `username` or `password`.

| Kind | Settings |
| --- | --- |
| `1password-cli` | `executable` for op, `account`, `reference` using vault, item and field IDs as above. An OTP field can end in `?attribute=otp` |
| `bitwarden` | `executable` for bw, `session_entry` in the host credential store, `item` ID and `field` |
| `lastpass`, `dashlane`, `nordpass` | `executable` for lpass, dcli or np, `item` ID and `field` |
| `proton-pass` | `executable` for pass-cli, `share` ID, `item` ID and `field` |
| `keepass` | KeePassXC CLI `executable`, absolute `database` and `key_file`, `entry` path and `field` for a key-file-only database |
| `sops` | `executable`, absolute encrypted `file` and ordered `keys`, for example `[app, token]` |
| `pulumi-esc` | Pulumi CLI `executable`, `environment` as org/project/name and dotted `property` selecting a string |
| `openbao` | Same settings as Vault KV v2 |
| `akeyless` | API `endpoint`, absolute `name` of a static secret and `token_entry` |

Use an HTTPS origin such as `https://vault.example.com` as the endpoint. A CI
job provisions its provider's signed assertion into the configured absolute,
owner-private file. Hub uses it during authentication and supplies the selected
application value to the consumer. The application receives no provider token
or CI assertion from Hub.

Install the AWS, Bitwarden, Doppler or Keeper CLI on the machine running Hub
when using its CLI authentication. Hub runs the configured executable from a
temporary directory with a clean environment. Doppler reads the existing CLI
login from the host account's default config. For a directory-scoped login,
set `auth.scope` to the absolute directory path. Hub uses the resulting token
to retrieve only the grant's selected project, config and key. Listing a
provider in `hub plugin list` reports compiled support.

## Protect a target environment

Add `environment: billing-sandbox` under the target's `secrets` entry. The whole
selected execution uses that environment. Each secret input needs a matching
host grant with `environment: billing-sandbox`. For a protected grant, add
`checkout` with the absolute path of the trusted ordinary Git checkout and
`revision` with its approved full commit ID. Use committed default-location
project configuration. Hub checks that the checkout is clean and at the
approved revision during admission and again before delivering secrets,
after dependencies and any before-launch hook have run. If the check fails,
restore the approved checkout and start a new execution. `hub.local.yml`,
`--config` and `--set-env` are unavailable on these runs.

Protected runs use the OS account's home directory and a standard macOS tool
search path. Commit any environment settings the target needs to the approved
configuration.

Grant access only to trusted checkouts and their runtime dependencies. The
approved revision checks committed code. Access under the same OS account or
to the Docker engine can expose a running consumer's environment. Place a
controller in a separately trusted execution environment when the agent must
have no such access.

## Inspect and refresh an input

Use `hub workspace show` or the run result to see which sources supplied an
admitted instance. JSON output includes the `secret_sources` field. Admission
failures identify the input and a safe reason.
For a missing or expired provider login, unlock the store or provision a current
token or workload assertion, then retry.

New launches read the current value. A live service keeps the value it received
at startup. A changed value or grant prevents reuse of that service until its
owners stop it and start a fresh run. To replace a Compose service's environment,
stop its owning execution and run the target again so Hub creates a new container.
