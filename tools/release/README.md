# Release tooling

Build a signed candidate once,
install that build on your own machine and test it, then publish exactly
those bytes. Publication reuses those product binaries.
Each package describes itself in a `release.json`, and
command-line options can supply or override any of it.

```sh
node tools/release/cli.mjs candidate hub 1.2.3
node tools/release/cli.mjs install hub --candidate 1.2.3
# test the installed hub
node tools/release/cli.mjs publish hub 1.2.3
```

The first argument after the command is the package: a folder such as
`packages/hub`, or a bare name for a folder under `packages/`. Run the CLI
with Node 24 and an authenticated GitHub CLI (`gh`) that can dispatch
workflows in the product's repository. `node tools/release/cli.mjs --help`
lists the commands and options.

## Describe a product

`PACKAGE/release.json` holds what differs between products. Every field
except `attested` has a command-line option of the same name that overrides it:

| Field | Option | Default | Meaning |
| --- | --- | --- | --- |
| `name` | `--name` | the folder name | Artifact prefix (`NAME-TARGET`) and tag prefix (`NAME/vVERSION`) |
| `title` | `--title` | `Name` | Name in run titles: `TITLE VERSION • candidate` |
| `repository` | `--repository` | required | `OWNER/NAME` that builds and publishes it |
| `workflow` | `--workflow` | `cd-NAME.yml` | Release workflow taking `version`, `commit` and `candidate_run` |
| `ci` | `--ci` | `ci-NAME.yml` | CI workflow that must pass on `main` before a candidate |
| `binary` | `--binary` | `NAME` | Executable inside the archive's top folder |
| `optional` | `--optional A,B` | none | Executables beside `binary` that `install` adds on request |
| `share` | `--share` | none | Resource folder installed under `PREFIX/share` |
| `targets` | `--targets A,B` | the six Rust targets | Targets the candidate holds |
| `mcpServer` | `--mcp-server ARGS` | none | Arguments that start its MCP server, such as `["mcp", "serve"]`, which `install` checks |
| `afterInstall` | `--after-install` | none | Commands the installed executable runs to register itself |
| `attested` | none | `true` | Whether the workflow attests its artifacts; `false` skips the provenance check |

Each `afterInstall` step is `{ "run": [PROGRAM, ARGS...], "platforms": [...] }`,
where `{binary}` stands for the installed executable and `platforms`, when
present, limits the step to those hosts (`darwin`, `linux`). On the command
line the same step is `--after-install 'darwin: {binary} managed-publish'`.

The release workflow names its runs `TITLE VERSION • candidate` and
`TITLE VERSION • publish`, uploads one artifact per target named
`NAME-TARGET`, and holds `NAME-VERSION-TARGET.tar.gz` (`.zip` for Windows)
with its `.sha256` and `candidate.json` in each.

## The flow

1. **Prepare.** Set the package's version and write one `## VERSION` entry
   in its `CHANGELOG.md`, which becomes the release notes, and land the
   release commit on `main`. CI runs on pull requests and before releases,
   not on pushes to `main`.
2. **Candidate.** `candidate PACKAGE VERSION` first makes sure the product's
   CI (`ci-NAME.yml`, or `ci` in `release.json`) passed on `main`: when the
   `main` tip has no passing push or dispatched run, it dispatches one on
   `main`, waits for it and builds the commit that run tested, or reuses a
   run already in progress. It then dispatches the product's release
   workflow from `main` to build that commit, with no `candidate_run`.
   `--commit SHA` builds an older `main` commit instead, so commits that land
   after it never hold up a release; SHA must already have passing CI on
   `main`, because a dispatch tests only the tip. That run checks that SHA is on
   `main` with successful CI. The candidate workflow builds each target
   from that commit or verifies the archives against its CI qualification
   manifest before signing. macOS uses fresh
   NoMac CI VMs on Apple Silicon with the target's pinned Rust host toolchain:
   ARM64 runs natively; the Intel compiler, build task and smoke checks run
   under Rosetta. This does not qualify native Intel hardware or the oldest
   supported macOS. Separate clean NoMac CI VMs sign and notarize the macOS
   executables. The run signs the
   [Windows executables](../../release/windows/README.md), signs the Linux
   archives with Cosign and attests every artifact. The command waits for the run, then
   downloads and checks every target's artifact. Besides the checksums and
   records, it uses `gh attestation verify` to confirm that the saved run of
   the product's release workflow on `main` produced every file. Pass `--run ID` to adopt a
   candidate run that was dispatched another way, with `--commit` when it
   built a commit older than the `main` tip it ran from.
   CI/CD signs every candidate archive with the ML-DSA-65 release key and
   attaches the signatures to the candidate artifacts. Do not sign remote
   candidate archives locally.
3. **Install.** `install PACKAGE --candidate VERSION` installs this host's
   archive from the downloaded candidate into `~/.local/bin`, or into
   `--prefix DIR`'s `bin`. It verifies the checksum, candidate record,
   ML-DSA-65 signature (see [Additional release signatures](#additional-release-signatures)),
   and platform signature against your trusted keys. It uses `codesign` against the
   Developer ID fingerprint on macOS, `cosign verify-blob` against the public
   key on Linux, Authenticode against `CANONIC_WINDOWS_SIGNING_PUBLISHER_ID`
   on Windows. It checks that the binary reports the version. When the product
   has an `mcpServer`, it starts that server with its own temporary home folder,
   requires it to answer `initialize` with the version and stop within
   30 seconds, stops whatever is left of it, and prints the reply's name and
   version. It then installs the `share` folder when there is one and runs the
   `afterInstall` steps. A
   failed check leaves the installed binary untouched. `--with NAME` also
   installs one of the product's `optional` executables. One that is already
   in that `bin` is updated with the product, so the two keep one version.
4. **Publish.** `publish PACKAGE VERSION` dispatches the same workflow with
   the saved candidate run as `candidate_run`. The workflow compiles its publisher and reuses the product binaries.
   `admit` confirms the run is a successful candidate of this version, built
   from a commit on `main`, with every artifact still retained. The publish
   job then downloads those artifacts, verifies them again, creates the
   `NAME/vVERSION` draft at the candidate's commit with the changelog entry,
   uploads the assets, compares their digests and publishes. The command
   waits and checks the published release.
5. **Verify.** Check the published release with
   `gh release view NAME/vVERSION -R REPOSITORY`.

If a candidate run fails, inspect it with
`gh run view RUN_ID -R REPOSITORY --log-failed`. How to continue depends on
the cause:

- **A transient failure:** rerun the failed jobs with
  `gh run rerun RUN_ID -R REPOSITORY --failed`, then rerun `candidate`, which
  resumes the saved run.
- **A fix to the source or the release tooling:** land it on `main` and run
  `candidate PACKAGE VERSION --new`, with `--commit SHA` to build a commit
  other than the `main` tip. A rerun can't pick up the fix, because it repeats
  the run's own commit and workflow. Once the new run is dispatched, the old
  folder is kept as `PACKAGE/dist/release/VERSION-run-RUN_ID/`.

Candidate artifacts stay available for the repository's Actions retention
period. A candidate whose artifacts have expired cannot be published; build
a new one with `--new`. If the unsigned qualification artifacts have also
expired, dispatch fresh product CI on `main` first and build the commit it
qualifies.

## Local state

Each candidate lives in the package's ignored `PACKAGE/dist/release/VERSION/`
folder:

- `run.json`: the candidate's commit and run ID, saved as soon as the run is
  dispatched. It pins the folder to that run until `--new` sets the folder
  aside.
- `artifacts/NAME-TARGET/`: one folder per target, as the workflow uploads
  it. Each holds the archive, its `.sha256` file and `candidate.json`
  (`version`, `target`, `commit`, `archive`, `sha256`). macOS folders also hold
  `macos-signing.json`, Windows folders `windows-signing.json`, and Linux
  folders the `.sigstore.json` signature bundle.

## Publishing access

GitHub refuses a workflow's own `github.token` a release on a commit whose
workflow files differ from those on `main`, which can move on while a
candidate is tested. Publish jobs therefore use a short-lived token from a
GitHub App. Set it up once for each repository that publishes releases:

1. Install the App on the repository with **Contents** and **Workflows**
   read and write access.
2. Create a `github-release` environment and restrict it to the `main` branch.
   Only workflows running from `main` can then use the key; releases can still
   target older commits on `main`.
3. In that environment, add the App's client ID as the variable
   `RELEASE_APP_CLIENT_ID` and its private key, the whole PEM file, as the
   secret `RELEASE_APP_PRIVATE_KEY`.

A workflow that calls a shared release workflow passes the key on with
`secrets: inherit`.

## Trusted keys

### Additional release signatures

Use Node 24.6 or newer with ML-DSA-65. Candidate installation verifies the
ML-DSA-65 signature against the committed
`tools/release/software-release-ml-dsa-65.pub.pem` by default. For an optional
stricter check against a separately held key, set
`CANONIC_RELEASE_ML_DSA_PUBLIC_KEY` in the environment or `.env` to the path
of an independently reviewed public SPKI PEM; `install` requires that key to
be readable and match the committed key, refusing the install otherwise. The
signing workflow reads `CANONIC_RELEASE_ML_DSA_PRIVATE_KEY_PEM` from the
protected `github-release` environment. That secret must match the committed
public key; candidate signing fails closed when it is absent or does not match.
Keep release signing separate from registry signing.

`manifest.mjs sign-candidate PRODUCT VERSION TARGET FOLDER` is used by CI/CD
after platform signing and notarization. It checks the candidate record and
checksum, signs the exact archive, then verifies the new signature. The
candidate artifact contains the archive and its `.ml-dsa-65.sig` sidecar.
Candidate installation and publication verify that signature. The signed
manifest has LF-terminated lines for `canonic-release-v1`, product, version,
target, file basename and lowercase SHA-256.

`manifest.mjs sign PRODUCT VERSION TARGET FILE REVIEWED_SHA256` remains
available for locally built archives used in local testing. Do not use it on
archives downloaded from a CI/CD candidate.

Hub, Shield, Testrun and Workbench public installers retrieve detached
signatures from the matching GitHub release assets (Workbench falls back to
the Canonic website for older releases published before CI-signed assets).
All installers embed the reviewed public key and verify downloads with
OpenSSL 3.5+ or Node.js 24.6+. An independently supplied
`CANONIC_RELEASE_ML_DSA_PUBLIC_KEY` must also match. Enforce freshness
separately from the signature on a specific version.

`install` reads the optional release key check and these platform settings
from the environment or the repository's `.env` file.

- `CANONIC_MACOS_SIGNING_FINGERPRINT`: the SHA-1 fingerprint (40 hex digits)
  of the Developer ID Application certificate.
- `CANONIC_LINUX_SIGNING_PUBLIC_KEY`: the absolute path of the Linux release
  public key PEM. Linux installs need `cosign` on `PATH`.

Install supports macOS, Linux and Windows on x64 and ARM64.

## Files

Both repositories keep identical copies of this folder.

- `cli.mjs`: the command-line entry point.
- `product.mjs`: reading `release.json` and the options, target names.
- `candidate.mjs`: candidate runs, local state, artifact checks and admission.
- `provenance.mjs`: the attestation check that ties a download to its run.
- `install.mjs`: signature verification and installation.
- `mcp.mjs`: the MCP startup check.
- `github.mjs`: the `gh` calls.

The tests run with `node --test tools/release/*.test.mjs`.
