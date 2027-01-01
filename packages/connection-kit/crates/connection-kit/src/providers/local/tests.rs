use super::*;
use crate::providers::Provider;
use serde_json::json;
use std::{fs, os::unix::fs::PermissionsExt, time::Duration};

struct Profile(PathBuf);
impl Host for Profile {
    fn home(&self, _: &str) -> Option<PathBuf> {
        Some(self.0.clone())
    }
    fn keychain(&self, name: &str) -> Result<zeroize::Zeroizing<String>> {
        assert_eq!(name, "session");
        Ok(zeroize::Zeroizing::new("synthetic-session".to_owned()))
    }
}

#[test]
fn vendor_tools_receive_only_the_selected_arguments_and_return_the_expected_field() {
    let root = tempfile::tempdir().expect("private fixture");
    let profile = Profile(root.path().canonicalize().expect("absolute"));
    let binary = profile.0.join("vendor");
    fs::write(&binary, r#"#!/bin/sh
if test "$1" = show && test "$2" = --quiet; then
    test "$PWD" = "$HOME" || exit 1
else
    test "$PWD" != "$HOME" || exit 1
fi
test -z "${CARGO_MANIFEST_DIR-}" || exit 2
case "$*" in
'read --no-newline --account acme op://vault/item/password') printf 'fixture  ' ;;
'read --no-newline --account acme op://vault/item/otp?attribute=otp') printf '123456' ;;
'get item selected --nointeraction') test "$BW_SESSION" = synthetic-session || exit 3
    printf '{"id":"selected","login":{"username":"fixture","password":"other"}}' ;;
'show --json --color=never selected') printf '[{"id":"selected","password":"fixture"}]' ;;
'password id=selected -o json') printf '[{"id":"selected","login":"fixture"}]' ;;
'item view --share-id team --item-id selected --field password --output human') echo fixture ;;
'item get selected --field password') echo fixture ;;
'show --quiet --no-password --key-file /keys/file --show-protected --attributes Password /vault.kdbx Group/Name') echo fixture ;;
'decrypt --extract ["app"]["key"] /app.yaml') printf fixture ;;
'env open org/proj/dev db.key --format json') printf '"fixture"' ;;
*) exit 4 ;;
esac
"#).expect("write tool");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).expect("executable");
    for (mut fields, expected) in [
        (
            json!({"kind":"1password-cli","account":"acme","reference":"op://vault/item/password"}),
            "fixture  ",
        ),
        (
            json!({"kind":"1password-cli","account":"acme","reference":"op://vault/item/otp?attribute=otp"}),
            "123456",
        ),
        (
            json!({"kind":"bitwarden","session_entry":"session","item":"selected","field":"username"}),
            "fixture",
        ),
        (
            json!({"kind":"lastpass","item":"selected","field":"password"}),
            "fixture",
        ),
        (
            json!({"kind":"dashlane","item":"selected","field":"username"}),
            "fixture",
        ),
        (
            json!({"kind":"proton-pass","item":"selected","field":"password","share":"team"}),
            "fixture",
        ),
        (
            json!({"kind":"nordpass","item":"selected","field":"password"}),
            "fixture",
        ),
        (
            json!({"kind":"keepass","database":"/vault.kdbx","key_file":"/keys/file","entry":"Group/Name","field":"password"}),
            "fixture",
        ),
        (
            json!({"kind":"sops","file":"/app.yaml","keys":["app","key"]}),
            "fixture",
        ),
        (
            json!({"kind":"pulumi-esc","environment":"org/proj/dev","property":"db.key"}),
            "fixture",
        ),
    ] {
        fields["executable"] = json!(binary);
        let source: Provider = serde_json::from_value(fields).expect("typed settings");
        let secret = source
            .resolve(&profile, Instant::now() + Duration::from_secs(5))
            .expect("value");
        assert_eq!(secret.as_str(), expected, "{}", source.name());
    }
}

#[test]
fn ambiguous_or_mismatched_items_are_not_credentials() {
    let entry = json!({"id":"other","password":"private"});
    assert!(exact(&entry, "requested").is_err());
    assert!(exact(&json!([entry, entry]), "other").is_err());
    assert!(serde_json::from_value::<Provider>(json!({"kind":"sops","file":"/data","keys":["key"],"executable":"/sops","args":["--help"]})).is_err());
}
