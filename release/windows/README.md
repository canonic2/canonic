# Configure Windows signing

Windows executables are signed with Azure Artifact Signing, for releases and
for company-signed local installs. Microsoft keeps the private key and issues
a new certificate every day, so nothing is exported or stored here. Signatures
are timestamped, which keeps them valid after their certificate expires.

Trust is pinned to the certificate profile's own identifier, not to a
certificate fingerprint, because fingerprints change daily.

## Set up the account

1. In the Azure portal, create an Artifact Signing account and complete its
   identity validation. The person who submits it needs the **Artifact Signing
   Identity Verifier** role.
2. Create a certificate profile of type **Public Trust**.
3. Give each signer the **Artifact Signing Certificate Profile Signer** role on
   that profile: the maintainers who install signed builds, and the identity
   the release workflow uses.

[Artifact Signing quickstart](https://learn.microsoft.com/azure/artifact-signing/quickstart)

## Settings

| Setting | Value |
| --- | --- |
| `CANONIC_WINDOWS_SIGNING_ENDPOINT` | The endpoint of the account's region, such as `https://eus.codesigning.azure.net`. Another region's endpoint is refused with error 403. |
| `CANONIC_WINDOWS_SIGNING_ACCOUNT` | The Artifact Signing account name |
| `CANONIC_WINDOWS_SIGNING_PROFILE` | The certificate profile name |
| `CANONIC_WINDOWS_SIGNING_PUBLISHER_ID` | The profile's identifier: `1.3.6.1.4.1.311.97.` followed by its own numbers |

To read the identifier, sign any file with the profile, for example with
Microsoft's SignTool instructions, then run this on Windows:

```powershell
node release/windows/signing.mjs inspect C:\Acme\signed.exe
```

Use the entry in `usages` that starts with `1.3.6.1.4.1.311.97.` and is not
`1.3.6.1.4.1.311.97.1.0`, which every Public Trust customer shares. Check that
`subject` names the company. The identifier survives certificate renewals.
Deleting and recreating the profile changes it.

## Sign on your own machine

Signing needs Windows, the Windows SDK's SignTool 10.0.22621 or newer, the x64
.NET 10 runtime, and an Azure CLI session (`az login`) with the signer role. With the four settings in the environment, `cargo xtask install`
in a CLI's package signs what it installs.

The signing client is downloaded from NuGet for each signature and checked
against a pinned digest. It runs on x64, and signs x64 and ARM64 executables.

```powershell
node release/windows/signing.mjs check
node release/windows/signing.mjs sign C:\Acme\tool.exe
node release/windows/signing.mjs verify C:\Acme\tool.exe
```

## Sign releases

In the repository that runs the release workflow:

1. Create the `windows-release` GitHub Actions environment and restrict its
   deployments to `main`.
2. Add a federated credential for that environment to the Azure identity with
   the signer role. Set `AZURE_CLIENT_ID` and `AZURE_TENANT_ID` as environment
   secrets.
3. Set the endpoint, account and profile as variables of the environment.
4. Set `CANONIC_WINDOWS_SIGNING_PUBLISHER_ID` as a **repository Actions
   variable**, so the jobs that test and publish the result can read it too.

Builds run without credentials. A separate job signs both architectures,
verifies each signature and records the publisher identifier and the signed
archive's digest beside it in `windows-signing.json`. The archive's checksum
and `BUILD.json` describe the signed executables.

The signed executables then run on x64 and ARM64 Windows. Publishing refuses a
Windows candidate without this evidence or with another publisher identifier,
so build a new candidate after changing the profile.

A valid signature names the publisher. Windows SmartScreen can still warn about
a new download until it has gained reputation.
