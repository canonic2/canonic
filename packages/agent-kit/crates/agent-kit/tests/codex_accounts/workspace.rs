use super::{Client, Event, Reply, Value, json, reply, response};
use canonic_agent_kit::{
    codex::workspace::{Access, Approval, Controls, Reviewer, Sandbox, Skills},
    dispatch::workspace::menu::{Collision, Item, Skill, items},
    relay::{Launch, LaunchOptions},
    terminal::Provider,
};

#[test]
fn config_scopes_and_replacements_do_not_leak_project_overrides() {
    let mut client = Client::attached().unwrap();
    let shared = client.config(None, false).unwrap();
    assert_eq!(shared["method"], "config/read");
    assert_eq!(shared["params"], json!({"includeLayers":false}));
    let old = client.config(Some("/a"), false).unwrap();
    let project = client.config(Some("/a"), true).unwrap();
    assert_eq!(project["params"], json!({"includeLayers":true,"cwd":"/a"}));
    let private =
        json!({"config":{"model_provider":"other"},"layers":[{"source":"local"}],"origins":{}});
    let Reply::Config(settings) = reply(&mut client, &project, private.clone()) else {
        panic!("missing settings")
    };
    assert_eq!(settings.cwd(), Some("/a"));
    assert_eq!(settings.raw(), &private);
    assert!(matches!(reply(&mut client, &old, private), Reply::Stale));
    let Reply::Config(settings) = reply(&mut client, &shared, json!({"config":{"model":"acme"}}))
    else {
        panic!("missing settings")
    };
    assert_eq!(settings.cwd(), None);
    assert!(settings.config().get("model_provider").is_none());
    assert!(client.config(Some(""), true).is_err());
}

fn access(sandbox: Sandbox) -> Access {
    Access {
        sandbox: Some(sandbox),
        ..Access::default()
    }
}

#[test]
fn managed_sandbox_approval_and_provider_constraints_are_independent() {
    let mut client = Client::attached().unwrap();
    let probe = client.requirements().unwrap();
    assert_eq!(probe["method"], "configRequirements/read");
    assert!(probe.get("params").is_none());
    let data = json!({"requirements":{
        "allowedSandboxModes":["workspace-write"],
        "allowedApprovalPolicies":["on-request"],
        "modelProvider":"enterprise", "allowedModelProviders":["enterprise","other"],
        "allowedLoginMethods":[], "allowLocal":false,
        "featureRequirements":{"custom":true}
    }});
    let Reply::Requirements(policy) = reply(&mut client, &probe, data.clone()) else {
        panic!("missing requirements")
    };
    assert_eq!(policy.raw(), &data);
    assert!(!policy.allows_local());
    assert!(policy.matches_provider("enterprise"));
    assert!(!policy.matches_provider("other"));
    assert!(!policy.matches_login("api"));
    assert!(!policy.matches_access(access(Sandbox::ReadOnly)));
    assert!(!policy.matches_access(access(Sandbox::DangerFullAccess)));
    for reviewer in [Reviewer::User, Reviewer::AutoReview] {
        assert!(policy.matches_access(Access {
            approval_policy: Some(Approval::OnRequest),
            approvals_reviewer: Some(reviewer),
            ..access(Sandbox::WorkspaceWrite)
        }));
    }
    assert!(!policy.matches_access(Access {
        approval_policy: Some(Approval::Never),
        ..access(Sandbox::WorkspaceWrite)
    }));
    assert_eq!(Access::default().thread_params(), json!({}));
}

#[test]
fn absence_empty_lists_failure_and_granular_filters_remain_distinct() {
    let mut client = Client::attached().unwrap();
    for unrestricted in [json!(null), json!({}), json!({"allowedSandboxModes":null})] {
        let probe = client.requirements().unwrap();
        let Reply::Requirements(policy) =
            reply(&mut client, &probe, json!({"requirements":unrestricted}))
        else {
            panic!("missing requirements")
        };
        assert!(policy.allows_local());
        assert_eq!(policy.policy().is_none(), unrestricted.is_null());
        assert!(policy.matches_access(access(Sandbox::ReadOnly)));
    }
    let probe = client.requirements().unwrap();
    let granular = json!({"granular":{"sandbox_approval":true,"rules":false,"skill_approval":true,"request_permissions":false,"mcp_elicitations":true}});
    let Reply::Requirements(policy) = reply(
        &mut client,
        &probe,
        json!({"requirements":{
            "allowedSandboxModes":[],"allowedApprovalPolicies":[granular],"allowedModelProviders":[]
        }}),
    ) else {
        panic!("missing requirements")
    };
    assert!(!policy.matches_access(access(Sandbox::ReadOnly)));
    assert!(!policy.matches_provider("enterprise"));
    let selection = Access {
        approval_policy: Some(Approval::Granular {
            sandbox_approval: true,
            rules: false,
            skill_approval: true,
            request_permissions: false,
            mcp_elicitations: true,
        }),
        ..Access::default()
    };
    assert!(policy.matches_access(selection));
    assert_eq!(selection.thread_params()["approvalPolicy"], granular);
    let request = client.requirements().unwrap();
    let error = json!({"id":request["id"],"error":{"code":-32601,"message":"private"}});
    assert!(matches!(
        client.receive(error).unwrap(),
        Event::Reply {
            result: Reply::Failed { code: Some(-32601) },
            ..
        }
    ));
}

fn listing(cwd: &str) -> Value {
    json!({"data":[
        {"cwd":"/foreign","skills":[]},
        {"cwd":cwd, "skills":[
            {"name":"acme","path":"local","enabled":false,"shortDescription":"short","interface":{"shortDescription":"fallback"}},
            {"name":"acme","path":"plugin","enabled":true,"pluginId":"acme@remote","scope":"repo",
                "interface":{"displayName":"Review","shortDescription":"fallback"},"dependencies":{"tools":[]}}
        ],"errors":[{"path":"file","message":"private"}]}
    ]})
}

fn scan(client: &mut Client, request: &Value, cwd: &str) -> Skills {
    let Reply::Skills(skills) = reply(client, request, listing(cwd)) else {
        panic!("missing skills")
    };
    skills
}

#[test]
fn concurrent_directories_and_duplicate_names_stay_separate() {
    let mut client = Client::attached().unwrap();
    let a = client.skills("/a", true).unwrap();
    let b = client.skills("/b", false).unwrap();
    assert_eq!(a["method"], "skills/list");
    assert_eq!(a["params"], json!({"cwds":["/a"],"forceReload":true}));
    assert_eq!(b["params"], json!({"cwds":["/b"]}));
    let second = scan(&mut client, &b, "/b");
    let first = scan(&mut client, &a, "/a");
    assert_eq!(first.cwd(), "/a");
    assert_eq!(first.errors().len(), 1);
    assert_eq!(first.entries()[0].short_description(), Some("short"));
    let menu = items(
        [],
        first.entries().iter().map(Skill::from),
        true,
        Collision::Mirror,
    );
    assert_eq!(menu, [Item::Skill(1)]);
    let selected = &first.entries()[1];
    assert_eq!(selected.short_description(), Some("fallback"));
    assert_eq!(selected.display_name(), Some("Review"));
    assert_eq!(selected.raw()["pluginId"], "acme@remote");
    assert!(Controls::default().with_skill(&first, 0).is_err());
    let Item::Skill(index) = menu[0] else {
        panic!("expected a skill")
    };
    let controls = Controls::default().with_skill(&first, index).unwrap();
    assert_eq!(
        controls.inputs(),
        &[json!({"type":"skill","name":"acme","path":"plugin"})]
    );
    assert!(controls.clone().with_skill(&first, 1).is_err());
    assert!(controls.clone().with_skill(&second, 1).is_err());
    assert!(
        Launch::new(Provider::Claude, "review", LaunchOptions::default())
            .unwrap()
            .codex_workspace(controls)
            .is_err()
    );
}

#[test]
fn skill_and_account_changes_retire_only_the_affected_reads() {
    let mut client = Client::attached().unwrap();
    let scan_request = client.skills("/a", false).unwrap();
    let installed = client.installed_plugins().unwrap();
    let config = client.config(None, false).unwrap();
    assert!(matches!(
        client
            .receive(json!({"method":"skills/changed","params":{}}))
            .unwrap(),
        Event::SkillsChanged
    ));
    assert!(client.skills_announced());
    assert!(matches!(
        reply(&mut client, &scan_request, listing("/a")),
        Reply::Stale
    ));
    let plugins = json!({"marketplaces":[{"plugins":[
        {"source":{"type":"remote"},"installed":true,"enabled":false},
        {"source":{"type":"local"},"installed":true,"enabled":true}
    ]}]});
    let Reply::Plugins(status) = reply(&mut client, &installed, plugins.clone()) else {
        panic!("missing plugins")
    };
    assert!(!status.remote_enabled());
    assert_eq!(status.raw(), &plugins);
    let probe = client.requirements().unwrap();
    let new = client.skills("/a", false).unwrap();
    client
        .receive(json!({"method":"account/updated","params":{"authMode":null}}))
        .unwrap();
    assert!(!client.skills_announced());
    for pending in [config, probe, new] {
        assert!(matches!(
            reply(&mut client, &pending, json!({})),
            Reply::Stale
        ));
    }
}

#[test]
fn malformed_policy_and_unrelated_skill_folders_never_become_defaults() {
    for malformed in [
        json!({}),
        json!({"requirements":{"allowedSandboxModes":false}}),
        json!({"requirements":{"allowedApprovalPolicies":[null]}}),
        json!({"requirements":{"allowLocal":null}}),
    ] {
        let mut client = Client::attached().unwrap();
        let request = client.requirements().unwrap();
        assert!(client.receive(response(&request, malformed)).is_err());
    }
    for malformed in [
        listing("/other"),
        listing("/foreign"),
        json!({"data":[{"cwd":"/foreign","skills":[{"name":"private"}]}]}),
    ] {
        let mut client = Client::attached().unwrap();
        let request = client.skills("/foreign", false).unwrap();
        let mut bad = malformed;
        if bad["data"][1]["cwd"] == "/other" {
            bad["data"][0]["cwd"] = json!("/unrelated");
        }
        assert!(client.receive(response(&request, bad)).is_err());
    }
}
