# Plugins

Hub has plugins for external workflows and secret providers. Each plugin
publishes the capabilities its adapter supports.

Use a workflow plugin to connect an existing tool to a workspace.
Use a secret provider to resolve a declared input when a target runs.
Start with the guide for the tool or provider your project uses.

| Plugin | Guide |
| --- | --- |
| `speckit` | [Spec Kit](speckit.md): bind a feature, read its artifacts, launch native tools, run/resume workflows and record Hub check evidence |
| 1Password Connect, Doppler, Vault and Keychain | [Secret provider grants](../process-secrets.md#set-up-a-provider-grant) for selected targets, files and shells |
| AWS Secrets Manager, Azure Key Vault and Google Cloud Secret Manager | [Cloud secret providers](../process-secrets.md#set-up-a-provider-grant) |
| Bitwarden Secrets Manager, Infisical, Keeper Secrets Manager and CyberArk Conjur | [Secret provider grants](../process-secrets.md#set-up-a-provider-grant) |

`hub plugin list` lists compiled adapters and inspects workflow project markers.
The [additional readers](../process-secrets.md#set-up-a-provider-grant)
include password manager CLIs, OpenBao, Akeyless, Pulumi ESC and SOPS.

`hub plugin show 1password` shows the provider's capabilities. A provider marked
`available` is included in this build. Inspection makes no credential lookups or
provider requests. Select a provider in a private host grant under
`~/.hub/process-secrets.yml`.

In JSON, secret provider entries carry `kind: secret_provider` and
`selection: host_grant`. Workflow entries carry the workflow's selection
object, including its enablement and configured roots.

Enable workflow plugins explicitly. Shared workflow selections live in
`.hub/plugins/<id>.yml`; complete developer overrides live in
`.hub/local/plugins/<id>.yml`. Each adapter validates its own options.

Plugins are compiled into Hub. External tools retain their artifacts and native
workflow state; Hub retains workspace identity, execution ownership, operation
receipts and evidence. The selected plugin's guide describes its prerequisites,
supported interfaces and recovery commands.

See [all Hub guides](../README.md) for workspace setup and runtime commands.
