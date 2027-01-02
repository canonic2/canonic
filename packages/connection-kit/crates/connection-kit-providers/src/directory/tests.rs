use super::*;
use serde_json::json;
use std::time::Duration;

struct Empty;
impl Host for Empty {}

#[test]
fn metadata_requires_the_selected_vault_and_item_and_ignores_values() {
    let mut data = json!({"vault":{"id":"work"},"id":"acme","fields":[
        {"id":"pwd","purpose":"PASSWORD","label":"Password","value":"sensitive"},
        {"id":"otp","type":"OTP","value":"sensitive-seed"},
    ]});
    let fields = Query::Fields {
        vault: "work",
        item: "acme",
    };
    let result = one_password::project(fields, &data).expect("fields");
    assert_eq!(result.len(), 2);
    assert_eq!(result[0].kind, Kind::Password);
    assert_eq!(result[0].label, "Password");
    assert_eq!(result[1].kind, Kind::Otp);
    assert_eq!(result[1].label, "otp");
    data["id"] = json!("other");
    assert!(one_password::project(fields, &data).is_err());
    data["id"] = json!("acme");
    data["vault"]["id"] = json!("other");
    assert!(one_password::project(fields, &data).is_err());
}

#[test]
fn discovery_rejects_unsupported_and_stale_requests_before_provider_access() {
    let directory = Directory::Connect {
        endpoint: "https://example.com",
        token_entry: "missing",
    };
    let later = Instant::now() + Duration::from_secs(5);
    assert_eq!(
        directory.status(&Empty, later).expect("missing"),
        Status::SignedOut
    );
    assert_eq!(
        directory
            .refresh(&Empty, later)
            .expect_err("unsupported")
            .code,
        "secret_unsupported"
    );
    assert!(
        matches!(directory.list(&Empty,Query::Accounts,Limit::default(),None,later),Err(e) if e.code == "secret_unsupported")
    );
    assert!(
        matches!(directory.list(&Empty,Query::Items{vault:"../",search:""},Limit::default(),None,later), Err(e) if e.code == "secret_provider_config")
    );
    assert!(
        matches!(directory.list(&Empty,Query::Vaults, Limit::default(),None,Instant::now()),Err(e) if e.code=="secret_provider_timeout")
    );
    for code in [
        "",
        "12345",
        "123456789",
        "otpauth://totp/example",
        "123 456",
    ] {
        assert!(crate::otp(code).is_err());
    }
    assert_eq!(crate::otp("000012").expect("current code"), "000012");
}

#[cfg(unix)]
#[test]
fn bitwarden_queries_are_scoped_and_refresh_is_explicit() {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf};
    use zeroize::Zeroizing;
    struct Fixture(PathBuf);
    impl Host for Fixture {
        fn home(&self, _: &str) -> Option<PathBuf> {
            Some(self.0.clone())
        }
        fn keychain(&self, _: &str) -> Result<Zeroizing<String>> {
            Ok(Zeroizing::new("test-session".into()))
        }
    }
    let temp = tempfile::tempdir().expect("profile");
    let host = Fixture(temp.path().canonicalize().expect("path"));
    let tool = host.0.join("fixture");
    fs::write(&tool, r#"#!/bin/sh
test "$BW_SESSION" = test-session || exit 1
case "$*" in
'status --nointeraction') echo '{"status":"unlocked","userId":"account","userEmail":"dev@example.com"}' ;;
'list folders --nointeraction') echo '[{"id":"work","name":"Work"}]' ;;
'list items --folderid work --nointeraction') echo '[{"id":"site","name":"Acme","folderId":"work","login":{"password":"hidden"}},{"id":"other","name":"Example","folderId":"work","login":{}}]' ;;
'get item site --nointeraction') echo '{"id":"site","folderId":"work","login":{"password":"hidden","totp":"private"}}' ;;
'get totp site --nointeraction') echo 002233 ;;
'sync --nointeraction') touch "$HOME/synced" ;;
*) exit 1 ;;
esac
"#).expect("write");
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).expect("mode");
    let d = Directory::Bitwarden {
        executable: &tool,
        session_entry: "session",
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    assert_eq!(
        d.status(&host, deadline).expect("status"),
        Status::Authenticated
    );
    let list = |query| {
        d.list(&host, query, Limit::default(), None, deadline)
            .expect("list")
            .items
    };
    let other = Fixture(host.0.join("other"));
    check_pages(&d, &host, &other, deadline);
    assert_eq!(list(Query::Accounts)[0].id, "account");
    assert_eq!(list(Query::Vaults)[0].id, "work");
    assert_eq!(
        list(Query::Items {
            vault: "work",
            search: ""
        })
        .len(),
        2
    );
    let found = list(Query::Items {
        vault: "work",
        search: "ACM",
    });
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].id, "site");
    let fields = list(Query::Fields {
        vault: "work",
        item: "site",
    });
    assert_eq!(fields[0].label, "password");
    assert_eq!(fields.len(), 2);
    assert_eq!(fields[1].kind, Kind::Otp);
    assert!(
        d.list(
            &host,
            Query::Fields {
                vault: "wrong",
                item: "site"
            },
            Limit::default(),
            None,
            deadline
        )
        .is_err()
    );
    let provider: crate::Provider = serde_json::from_value(
        json!({"kind":"bitwarden-otp","executable":tool,"item":"site","session_entry":"session"}),
    )
    .expect("binding");
    assert_eq!(
        provider.resolve(&host, deadline).expect("code").as_str(),
        "002233"
    );
    assert!(!host.0.join("synced").exists());
    d.refresh(&host, deadline).expect("sync");
    assert!(host.0.join("synced").exists());
}

#[cfg(unix)]
fn check_pages(d: &Directory<'_>, host: &dyn Host, other: &dyn Host, deadline: Instant) {
    let all = Query::Items {
        vault: "work",
        search: "",
    };
    assert!(Limit::try_from(0).is_err());
    assert!(Limit::try_from(101).is_err());
    let first = d
        .list(
            host,
            all,
            Limit::try_from(1).expect("limit"),
            None,
            deadline,
        )
        .expect("first");
    assert_eq!(first.items.len(), 1);
    assert_eq!(first.items[0].id, "other");
    let next = first.next.as_ref().expect("position");
    assert!(
        matches!(d.list(other,all,Limit::default(),Some(next),deadline),Err(e) if e.code=="invalid_cursor")
    );
    let second = d
        .list(host, all, Limit::default(), Some(next), deadline)
        .expect("next");
    assert_eq!(second.items.len(), 1);
    assert_eq!(second.items[0].id, "site");
    assert!(second.next.is_none());
    assert!(
        matches!(d.list(host,Query::Items{vault:"work",search:"acme"},Limit::default(),Some(next),deadline),Err(e) if e.code=="invalid_cursor")
    );
}
