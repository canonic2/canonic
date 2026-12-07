//! Recognition of reviewed Baseline rules by identity, release and content.

use super::*;
use crate::policy::Pack;
use serde_json::{Value, json};

/// Baseline's published `stdin-wc` rule, unchanged since 0.1.1.
fn stdin_wc() -> Value {
    json!({"id":"stdin-wc","conditions":{"domain":"argv",
        "executable":{"one_of":["wc","/bin/wc","/usr/bin/wc"]},
        "arguments":{"kind":"options","prefix":[],"flags":["-c","-l","-m","-w"],
            "values":[],"operands":false}},
        "decision":{"loose":"allow","recommended":"allow","strict":"allow"}})
}

fn catch_all() -> Value {
    json!({"id":"unclassified-argv","conditions":{"domain":"argv",
        "executable":{"not":{"one_of":["rm","/bin/rm"]}},"arguments":{"kind":"any"}},
        "decision":"deny","fallback":true,
        "reason":"No installed baseline rule established the effects of this command form.",
        "guidance":{"message":"Use a supported form."}})
}

/// A pack source declaring exactly the capabilities its rules use.
pub(crate) fn source(id: &str, version: &str, rules: &[Value]) -> String {
    let mut capabilities = std::collections::BTreeSet::from(["structured-rules-v1".to_owned()]);
    for rule in rules {
        let rule: Rule = serde_json::from_value(rule.clone()).unwrap();
        rule.capabilities(&mut capabilities);
        if rule.fallback == Some(true) {
            capabilities.insert("fallback-rules-v1".into());
        }
    }
    json!({"schema_version":1,"kind":"pack","id":id,"version":version,
        "description":"Acme","license":"MIT","maintainers":["Acme"],
        "engines":{"shield":env!("CARGO_PKG_VERSION")},
        "capabilities":capabilities,"rules":rules})
    .to_string()
}

fn pack(id: &str, version: &str, rules: &[Value]) -> Pack {
    Pack::from_retained_yaml(&source(id, version, rules)).unwrap()
}

/// Baseline's selection identity when acquired from the built-in registry.
const MAIN: &str = "main/canonic/baseline";

/// Behaviors of `rule` once the pack is selected as `source`.
fn behaviors(mut pack: Pack, source: &str, rule: &str) -> Behaviors {
    pack.bind_identity(source);
    pack.baseline(rule)
}

#[test]
fn reviewed_rules_keep_their_behaviors_in_later_releases() {
    let release = |version| pack(PACK, version, &[stdin_wc(), catch_all()]);
    for version in ["0.20.0", "0.21.4", "0.21.5", "0.22.0", "1.0.0-rc.1"] {
        assert_eq!(
            behaviors(release(version), MAIN, "stdin-wc"),
            Behaviors::FIND_EXEC,
            "{version}"
        );
    }
    assert_eq!(
        behaviors(release("0.21.5"), MAIN, "unclassified-argv"),
        Behaviors::UNMATCHED_DENY | Behaviors::FIND_EXEC
    );
    // A release from before a behavior was reviewed keeps its earlier outcome.
    assert_eq!(
        behaviors(release("0.19.0"), MAIN, "stdin-wc"),
        Behaviors::default()
    );
    assert_eq!(
        behaviors(release("0.21.2"), MAIN, "unclassified-argv"),
        Behaviors::FIND_EXEC
    );
}

/// The selection's registry is project-declared text, so recognition follows
/// the pack and its rules, as the artifact digests did, not the registry name.
#[test]
fn recognition_follows_the_declared_baseline_not_its_registry() {
    let rules = [stdin_wc(), catch_all()];
    for source in [MAIN, "canonic/baseline", "example/canonic/baseline"] {
        let baseline = pack(PACK, "0.21.5", &rules);
        assert_eq!(
            behaviors(baseline, source, "stdin-wc"),
            Behaviors::FIND_EXEC,
            "{source}"
        );
    }
    // A lookalike pack recognizes nothing, whatever it is later selected as.
    for id in ["acme/tools", "acme/baseline"] {
        let lookalike = pack(id, "0.21.5", &rules);
        assert_eq!(
            behaviors(lookalike, MAIN, "unclassified-argv"),
            Behaviors::default()
        );
    }
}

#[test]
fn changed_rules_lose_recognition_but_reworded_text_keeps_it() {
    let recognized = |rule: Value| {
        let id = rule["id"].as_str().unwrap().to_owned();
        !behaviors(pack(PACK, "0.21.5", &[rule]), MAIN, &id).is_empty()
    };
    let mut reworded = stdin_wc();
    reworded["reason"] = json!("Count lines read from standard input.");
    reworded["guidance"] = json!({"message":"Pipe the input to wc."});
    assert!(recognized(reworded));
    let mut widened = stdin_wc();
    widened["conditions"]["arguments"]["operands"] = json!(true);
    assert!(!recognized(widened));

    // The catch-all keeps recognition as Baseline classifies more tools.
    let mut longer = catch_all();
    longer["conditions"]["executable"]["not"]["one_of"] = json!(["cd", "rm", "/bin/rm"]);
    assert!(recognized(longer));
    // A targeted refusal or a conditional one is not the catch-all.
    for (pointer, value) in [
        ("/conditions/executable", json!({"one_of":["git"]})),
        (
            "/conditions/arguments",
            json!({"kind":"exact","values":["status"]}),
        ),
        ("/decision", json!("ask")),
    ] {
        let mut lookalike = catch_all();
        *lookalike.pointer_mut(pointer).unwrap() = value;
        assert!(!recognized(lookalike), "{pointer}");
    }
    let mut regular = catch_all();
    regular.as_object_mut().unwrap().remove("fallback");
    assert!(!recognized(regular));
    let mut conditional = catch_all();
    conditional["conditions"]["cwd"] = json!({"within":{"root":"project"}});
    assert!(!recognized(conditional));
}

/// Every published Baseline keeps the behaviors Shield reviewed for it: the
/// releases Shield listed by digest, through 0.21.4, keep exactly those; a
/// later release keeps every behavior still open by its unchanged rules, so
/// a new release that keeps them needs no change here.
#[test]
#[ignore = "requires the registry's public directory in SHIELD_BASELINE_TEST_REGISTRY"]
fn published_baselines_keep_exactly_their_reviewed_behaviors() {
    let public = std::path::PathBuf::from(
        std::env::var_os("SHIELD_BASELINE_TEST_REGISTRY")
            .expect("path to registry public directory"),
    );
    let last_listed = semver::Version::new(0, 21, 4);
    // The digest-listed releases, a rule each behavior needs, and whether
    // later releases keep the behavior.
    let listed: [(Behaviors, &[&str], &str, bool); 5] = [
        (
            Behaviors::CONTAINER_FETCH,
            &["0.16.0", "0.17.0"],
            "shared-review-curl",
            false,
        ),
        (
            Behaviors::CONTAINER_READ,
            &["0.16.0", "0.17.0", "0.21.1", "0.21.2", "0.21.3", "0.21.4"],
            "read-cat",
            true,
        ),
        (
            Behaviors::CONTAINER_GREP,
            &["0.21.1", "0.21.2", "0.21.3", "0.21.4"],
            "read-grep",
            true,
        ),
        (
            Behaviors::UNMATCHED_DENY,
            &["0.21.3", "0.21.4"],
            CATCH_ALL,
            true,
        ),
        (
            Behaviors::FIND_EXEC,
            &["0.20.0", "0.21.0", "0.21.1", "0.21.2", "0.21.3", "0.21.4"],
            "review-find-actions",
            true,
        ),
    ];
    let folder = public.join("packs/canonic/baseline");
    for entry in std::fs::read_dir(&folder).unwrap() {
        let version = entry.unwrap().file_name().into_string().unwrap();
        let source = std::fs::read_to_string(folder.join(&version).join("pack.yml")).unwrap();
        // The earliest releases predate this engine's retained pack format.
        let Ok(mut baseline) = Pack::from_retained_yaml(&source) else {
            let release = semver::Version::parse(&version).unwrap();
            assert!(release < semver::Version::new(0, 16, 0), "{version}");
            continue;
        };
        baseline.bind_identity(MAIN);
        let release = semver::Version::parse(&version).unwrap();
        for (behavior, versions, needed, kept) in &listed {
            let expected = versions.contains(&version.as_str()) || *kept && release > last_listed;
            // Shield relies on these rules for the behavior; each must be recognized.
            let relied: Vec<_> = baseline
                .document
                .rules
                .iter()
                .map(|rule| rule.id.as_str())
                .filter(|id| match *behavior {
                    Behaviors::CONTAINER_FETCH => *id == "shared-review-curl",
                    Behaviors::CONTAINER_READ => id.starts_with("read-") && *id != "read-grep",
                    Behaviors::CONTAINER_GREP => *id == "read-grep",
                    Behaviors::UNMATCHED_DENY => *id == CATCH_ALL,
                    _ => [
                        "review-find-actions",
                        "read-find",
                        CATCH_ALL,
                        "stdin-wc",
                        "read-wc",
                        "read-wc-checked-operands",
                        "block-wc-indirect-effect",
                    ]
                    .contains(id),
                })
                .collect();
            let recognized: Vec<_> = relied
                .iter()
                .filter(|id| baseline.baseline(id).contains(*behavior))
                .collect();
            if expected {
                assert_eq!(
                    recognized.len(),
                    relied.len(),
                    "{version} {behavior:?}: {relied:?}"
                );
                assert!(
                    relied.contains(needed),
                    "{version} {behavior:?} needs {needed}"
                );
            } else {
                assert!(
                    recognized.is_empty(),
                    "{version} {behavior:?}: {recognized:?}"
                );
            }
        }
    }
}

#[test]
fn overridden_rules_lose_recognition() {
    let source = source(PACK, "0.21.5", &[stdin_wc()]);
    let binding = crate::policy::Binding {
        overrides: [(
            "stdin-wc".to_owned(),
            crate::policy::Override::Decision(crate::policy::Decision::Ask),
        )]
        .into(),
        ..Default::default()
    };
    let mut overridden = Pack::from_retained_yaml_reusing(&source, &binding, false, None).unwrap();
    overridden.bind_identity(MAIN);
    assert_eq!(overridden.baseline("stdin-wc"), Behaviors::default());
}
