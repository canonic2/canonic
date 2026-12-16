# Configure hosted macOS release signing

Use the `macos-release` GitHub Actions environment in the repository that runs
the release workflow. Restrict deployments to `main`. Where supported, you
can also require deployment reviewers and enable prevention of self-review.
The release dispatch must use the reviewed `main` commit and pass the product's
release preflight. Build-only dispatches also use this environment to qualify
signing. The product release procedure describes which candidate artifacts
publication can reuse.

In the `macos-release` environment's **Secrets** section, add the same
password-protected Developer ID Application PKCS#12 used for native installs.
Use a separate App Store Connect Team API key with the least role that can
submit for notarization. Only the signing step receives these environment secrets.

| Secret | Value |
| --- | --- |
| `CANONIC_MACOS_SIGNING_P12_BASE64` | The password-protected `.p12` export encoded as standard base64. |
| `CANONIC_MACOS_SIGNING_P12_PASSWORD` | The raw export password as single-line ASCII. |
| `CANONIC_APPLE_NOTARY_PRIVATE_KEY` | The raw multiline `.p8` contents, including the `BEGIN PRIVATE KEY` and `END PRIVATE KEY` lines. |

Set `CANONIC_APPLE_NOTARY_KEY_ID` and `CANONIC_APPLE_NOTARY_ISSUER_ID` as
environment variables under the same environment's **Variables** tab. Set
`CANONIC_MACOS_SIGNING_FINGERPRINT` as a **repository Actions variable**, so
both the signer and publisher can read it. Keep the existing configured value
for the current certificate. Obtain a replacement from an independently
trusted copy of the Developer ID Application certificate, for example with
`openssl x509 -in developer-id.pem -noout -fingerprint -sha1`. Record its 40
hexadecimal digits without the separators. Coordinate rotation of the PKCS#12,
this fingerprint, and candidate runs before changing the release identity.

Builds run on separate, uncredentialed runners. A single protected
`nomac` signing job on a fresh NoMac CI VM fetches both same-run staging inputs
from the verified build jobs. Intel execution requires Rosetta; jobs install
it with noninteractive sudo when absent. These transfers expire after one day.
The signer removes secrets
from its child process environment, imports the identity into a disposable
Keychain, adds Apple's Developer ID intermediates from `certificates/` to the
System keychain with noninteractive sudo after checking their pinned SHA-256
digests, and signs both architectures with hardened runtime and Apple's secure
timestamp. It removes the temporary input files after import and notarization
submission. It signs every executable the archive's `BUILD.json` records: the
product's own in `binary_sha256`, and any shipped beside it, by file name, in
`additional_binaries`. Apple receives a ZIP of the signed code without blocking
the macOS runner, and a separate step runs both architectures' startup checks
(including `x86_64` under Rosetta 2) after the signing step has exited. A protected
`ubuntu-24.04` job then polls Apple's Notary API v2 until Apple accepts both
submissions, verifies the signed archive digests, and writes the final
notarization receipts (`macos-signing.json`) with the accepted submission ID,
artifact digest, and signing fingerprint. Installed standalone tools and their
tarballs do not support stapling. Apple publishes their tickets for online
assessment. Stapleable app bundles carry the ticket in the shipped artifact.
[Apple notarization workflow](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow)

CI qualifies NoMac's macOS image. It does not exercise the oldest supported
macOS version or native Intel hardware.

Every release starts as a candidate run, built with
`node tools/release/cli.mjs candidate PRODUCT VERSION` (see the
[release tooling](../../tools/release/README.md)), which runs the protected
jobs without publishing. Inspect both macOS signing receipts for the expected
fingerprint, submission ID and final artifact digest. If Apple rejects a
submission, inspect the submission ID in the separately authorized Apple
operator session. Build a new signed candidate if the retained candidate
predates signing or its certificate fingerprint differs from the release pin.
Publication promotes the candidate's own artifacts, so a failed publish job
can be retried without signing again. A fresh signature carries a new
timestamp and can change the archive digest.
