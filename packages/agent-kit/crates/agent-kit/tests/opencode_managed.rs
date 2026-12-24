//! Admission of configured administrator sources and host-pinned schemas.
#![cfg(feature = "opencode")]

use canonic_agent_kit::opencode::{
    config::{Layer, Settings, managed},
    definitions::Invalid,
    policy::Source,
};

#[test]
fn user_profile_replaces_machine_settings_and_blocks_lower_priority_fields() -> Result<(), Invalid>
{
    let dir = tempfile::tempdir().expect("preferences");
    let user = dir.path().join("acme").join(managed::DOMAIN);
    let profile = managed::preferences(dir.path(), Some("acme"), |path| {
        assert_eq!(path, user);
        Ok(Some(r#"{"share":"disabled"}"#.into()))
    })?
    .expect("user settings");
    let system = Layer::parse(Source::System, r#"{"share":"manual","username":"system"}"#)?;
    let snapshot = Settings::resolve([profile, system])?;
    assert_eq!(snapshot.values()["share"], "disabled");
    assert_eq!(snapshot.values()["username"], "system");
    let mut paths = Vec::new();
    let machine = managed::preferences(dir.path(), Some("acme"), |path| {
        paths.push(path.to_path_buf());
        Ok((path != user).then(|| r#"{"share":"auto"}"#.into()))
    })?
    .expect("machine settings");
    assert_eq!(paths, [user, dir.path().join(managed::DOMAIN)]);
    assert_eq!(machine.document()["share"], "auto");
    Ok(())
}

#[test]
fn ambiguous_profiles_and_traversals_fail_closed() {
    let dir = tempfile::tempdir().expect("preferences");
    for name in ["", "..", "../a", "a/b", "a\\b", "a:b", "a\0b"] {
        assert!(managed::preferences(dir.path(), Some(name), |_| panic!("invalid path")).is_err());
    }
    for result in [None, Some("[]"), Some(r#"{"x":1,"x":2}"#)] {
        assert!(
            managed::preferences(dir.path(), Some("acme"), |path| {
                assert!(path.ends_with(std::path::Path::new("acme").join(managed::DOMAIN)));
                result.map(|s| Some(s.to_owned())).ok_or(Invalid)
            })
            .is_err()
        );
    }
}

#[test]
fn registry_is_one_strict_utf16_machine_document() -> Result<(), Invalid> {
    let dir = tempfile::tempdir().expect("program data");
    let system = managed::windows_system(dir.path())?;
    assert_eq!(
        system.files()[0],
        dir.path().join("opencode").join("opencode.json")
    );
    assert!(managed::windows_system(&dir.path().join("..")).is_err());
    assert!(managed::registry(|_, _| Ok(None))?.is_none());
    assert!(managed::registry(|_, _| Err(Invalid)).is_err());
    for tail in ["", "\0"] {
        let layer = managed::registry(|key, value| {
            assert_eq!(key, r"HKLM\SOFTWARE\Policies\opencode");
            assert_eq!(value, "Config");
            Ok(Some(
                format!(r#"{{"username":"🪴"}}{tail}"#)
                    .encode_utf16()
                    .collect(),
            ))
        })?
        .expect("registry layer");
        let local = Layer::parse(system.source, r#"{"username":"system"}"#)?;
        assert_eq!(
            Settings::resolve([layer, local])?.values()["username"],
            "🪴"
        );
    }
    for data in [
        vec![0xd800],
        vec![],
        "{}\0{}".encode_utf16().collect(),
        "{}\0\0".encode_utf16().collect(),
    ] {
        assert!(managed::registry(|_, _| Ok(Some(data))).is_err());
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[test]
fn system_converter_reads_only_selected_regular_files() -> Result<(), Invalid> {
    let root = tempfile::tempdir().expect("preferences root");
    let directory = root
        .path()
        .canonicalize()
        .expect("canonical preferences root");
    let path = directory.join(managed::DOMAIN);
    assert!(managed::plist(&path)?.is_none());
    std::fs::write(
        &path,
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict><key>lsp</key><false/></dict></plist>"#,
    )
    .expect("fixture");
    let profile =
        managed::preferences(&directory, None, managed::plist)?.expect("managed preferences");
    assert_eq!(profile.document()["lsp"], false);
    let link = directory.join("alias");
    std::os::unix::fs::symlink(&path, &link).expect("link");
    assert!(managed::plist(&link).is_err());
    std::fs::write(&path, "not a plist {").expect("malformed plist");
    assert!(managed::preferences(&directory, None, managed::plist).is_err());
    Ok(())
}

#[cfg(feature = "relay")]
mod checks {
    use super::{Invalid, Layer, Source};
    use canonic_agent_kit::opencode::config::schema::{CONFIG, MODELS, Schema};
    use serde_json::{Value, json};

    fn schema() -> Value {
        json!({
            "$id":CONFIG, "$schema":"https://json-schema.org/draft/2020-12/schema",
            "allowComments":true,"allowTrailingCommas":true,"type":"object",
            "additionalProperties":false,
            "$defs":{"Config.ProviderEncoded":{"type":"object","properties":{
                "discovery":{"type":"object","properties":{"path":{"type":"string","pattern":r"^\/(?![/\\])[^\\\s]*$"}}}
            }}},
            "properties":{
                "current":{"type":"string"},
                "legacy":{"$ref":format!("{MODELS}#/$defs/Model")},
                "names":{"type":"object","propertyNames":{"$ref":format!("{MODELS}#/$defs/Model")}},
                "provider":{"$ref":"#/$defs/Config.ProviderEncoded"}
            }
        })
    }

    fn catalog(entries: &[String]) -> Value {
        json!({"$schema":"https://json-schema.org/draft/2020-12/schema","$id":MODELS,
            "$defs":{"Model":{"type":"string","enum":entries}}})
    }

    #[test]
    fn large_catalog_preserves_exact_names_across_independent_layers() -> Result<(), Invalid> {
        let entries: Vec<_> = (0..12_000)
            .map(|i| format!("acme/review-long-name-{i}"))
            .collect();
        let list = catalog(&entries).to_string();
        assert!(list.len() > 256 * 1024);
        let check = Schema::parse(&schema().to_string(), &list)?;
        let validate = |text: &str| check.validate(&Layer::parse(Source::Global, text)?);
        validate(
            r#"{"legacy":"acme/review-long-name-11999","names":{"acme/review-long-name-1":1}}"#,
        )?;
        validate(r#"{"current":"custom/new",}"#)?;
        assert!(validate(r#"{"legacy":"acme/review-long-name-12000"}"#).is_err());
        assert!(validate(r#"{"names":{"unknown":1},"legacy":"acme/review-long-name-5"}"#).is_err());
        assert!(validate(r#"{"unexpected":"private-value"}"#).is_err());
        for (path, valid) in [
            ("/", true),
            ("/api/models", true),
            ("/a//b", true),
            ("//acme", false),
            ("/a b", false),
            ("/a\\b", false),
            ("relative", false),
        ] {
            let doc = json!({"provider":{"discovery":{"path":path}}});
            assert_eq!(validate(&doc.to_string()).is_ok(), valid, "{path}");
        }
        Ok(())
    }

    #[test]
    fn broken_schema_pairs_never_fall_back_to_string_checks_or_external_lookup() {
        let config = schema().to_string();
        let mut models = catalog(&["acme/x".into()]);
        let valid = models.to_string();
        models["$defs"]["Model"]["pattern"] = json!("^x");
        assert!(Schema::parse(&config, &models.to_string()).is_err());
        assert!(
            Schema::parse(
                &config,
                &catalog(&["acme/x".into(), "acme/x".into()]).to_string()
            )
            .is_err()
        );
        assert!(Schema::parse(&config, &valid.replace(MODELS, CONFIG)).is_err());
        assert!(
            Schema::parse(
                &config.replace(MODELS, "https://example.com/untrusted"),
                &valid
            )
            .is_err()
        );
        assert!(Schema::parse(&config.replace("allowComments", "misspelled"), &valid).is_err());
    }
}
