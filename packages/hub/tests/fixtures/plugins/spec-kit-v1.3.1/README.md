# Spec Kit context resolver fixture

`common.sh` is the unmodified Bash context resolver from GitHub Spec Kit v1.3.1:
[upstream source](https://github.com/github/spec-kit/blob/v1.3.1/scripts/bash/common.sh).
Its SHA-256 is `53cb1c23e349db4586c272436ce35c6e2f36a9c0b5351a85e0b216d9887a26b7`.
The upstream MIT license is retained in `LICENSE`.

Plugin tests use these bytes to verify released-script admission, explicit
feature selection and suppression of feature-pointer writes in disposable
projects. They do not install Spec Kit, invoke an agent, or establish whole-tool
workflow compatibility.

The separate Spec Kit acceptance campaign (see the development guide) uses
an installed Spec Kit 1.3.1 in a disposable project to exercise native shell/gate
workflows and Codex asset upgrade. It calls no agent/model. The adapter also
admits the exact released formatter rendering used by Codex's `$` invocation
prefix; the remaining script bytes retain the same fingerprint.
