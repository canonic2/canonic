#![cfg(all(feature = "relay", feature = "opencode"))]

use canonic_agent_kit::{
    mcp::{Connection, Protocol, Transport, Wire},
    opencode::{
        approval::Context,
        config::{Layer, Settings},
        definitions::Effect,
        policy::Source,
        skills::{
            Directory,
            mcp::{Server, Skill, Stack},
        },
    },
    relay,
};
use canonic_mcp_kit::{
    Catalog, Inbound, ModernOptions, ResourceCatalog, ServerInfo, Session, SessionOptions,
    SkillCatalog, SkillDefinition, SkillFile,
};
use serde_json::{Value, json};
use std::sync::Arc;
const WIRE_LIMIT: usize = 2 * 1024 * 1024;

const ROOT: &str = "skill://acme/check";
const DOC: &str = "skill://acme/check/SKILL.md";
const BODY: &str = "---\nname: check\ndescription: Inspect\n---\nPrivate\n";

struct Core {
    session: Session,
    reads: usize,
}

impl Wire for Core {
    fn exchange(&mut self, frame: Value) -> relay::Result<Option<Value>> {
        Ok(Some(match self.session.receive_value(frame) {
            Inbound::Reply(value) => value,
            Inbound::BundledResource { id, read, .. } => {
                self.reads += 1;
                let bytes = self
                    .session
                    .request_context(&id)
                    .expect("context")
                    .encode_success(&id, read.result(), WIRE_LIMIT, &|| Ok(()))
                    .expect("reply");
                assert!(self.session.finish(&id));
                serde_json::from_slice(&bytes).expect("json")
            }
            _ => panic!("expected a direct or bundled reply"),
        }))
    }
}

fn connection(listed: bool) -> Server<Connection<Core>> {
    let mut definition = SkillDefinition::new(
        ROOT,
        vec![
            SkillFile::text("SKILL.md", BODY),
            SkillFile::text("notes/abc.md", "abc"),
            SkillFile::text("notes/Q&A.md", "Answers"),
            SkillFile::text("notes/full report.md", "x".repeat(1024 * 1024)),
        ],
    );
    definition.listed = listed;
    let skills = SkillCatalog::new(vec![definition]).expect("catalog");
    let options = SessionOptions {
        modern: Some(ModernOptions::new(ServerInfo::new("example", "1"))),
        resources: Some(Arc::new(
            ResourceCatalog::new(vec![], vec![]).expect("resources"),
        )),
        skills: Some(Arc::new(skills)),
        ..SessionOptions::default()
    };
    let session =
        Session::try_new(Arc::new(Catalog::new(vec![]).expect("tools")), options).expect("session");
    let channel = Connection::open(
        Core { session, reads: 0 },
        Protocol::Discover,
        &json!({"name":"host","version":"1"}),
        &json!({}),
    )
    .expect("discovery");
    let channel = channel.with_read_limit(WIRE_LIMIT);
    let capabilities = channel.server()["capabilities"].clone();
    Server::new("team", &capabilities, channel).expect("skills enabled")
}

fn context(settings: &Settings) -> Context<'_> {
    Context {
        settings,
        home: "/home/acme",
        fallback: Effect::Deny,
    }
}

#[test]
fn attached_skills_follow_the_active_origin_and_restore_after_relisting() {
    let mut configured = connection(true);
    let mut first = connection(true);
    let mut hidden = connection(false);
    let mut stack = Stack::new("team").unwrap();
    let configuration = stack.configure(&mut configured).unwrap();
    let original = stack.get(&mut configured, DOC).unwrap();
    let a = stack.attach(&mut first).unwrap();
    assert!(stack.route(DOC).unwrap().matches(&first));
    assert!(stack.attach(&mut first).is_err());
    assert!(stack.reader(&mut configured, &original).is_err());
    assert!(stack.reader(&mut first, &original).is_err());
    let selected = stack.listed().unwrap().next().unwrap();
    assert_eq!(selected.uri(), DOC);
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[{"action":"skill","resource":"*@sha256:*","effect":"ask"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let mut directory = Directory::default();
    directory.mcp(selected).unwrap();
    assert_eq!(
        directory
            .advertised(&context(&settings), "build")
            .unwrap()
            .len(),
        1
    );
    let bytes = stack
        .reader(&mut first, selected)
        .unwrap()
        .read(DOC, &context(&settings), "build", |request| {
            request.versioned == selected.versioned()
        })
        .unwrap();
    assert_eq!(bytes, BODY.as_bytes());
    let b = stack.attach(&mut hidden).unwrap();
    assert!(stack.route(DOC).unwrap().matches(&configured));
    assert!(stack.get(&mut hidden, DOC).is_err());
    assert!(stack.refresh(&mut first).is_err());
    let exposed = stack.remove(&b).unwrap().unwrap();
    assert!(exposed.matches(&first));
    assert!(stack.listed().is_err() && stack.route(DOC).is_err());
    stack.refresh(&mut first).unwrap();
    assert!(stack.route(DOC).unwrap().matches(&first));
    assert!(stack.remove(&a).unwrap().is_none());
    let current = stack.attach(&mut first).unwrap();
    assert!(stack.remove(&a).is_err());
    assert!(stack.route(DOC).unwrap().matches(&first));
    let b = stack.attach(&mut hidden).unwrap();
    stack.remove(&current).unwrap();
    stack.remove(&configuration).unwrap();
    assert!(stack.route(DOC).unwrap().matches(&hidden));
    let confirmed = stack.get(&mut hidden, DOC).unwrap();
    assert_eq!(confirmed.uri(), DOC);
    stack.remove(&b).unwrap();
    assert!(stack.listed().unwrap().next().is_none());
    assert_eq!(first.into_inner().into_inner().reads, 1);
}

#[test]
fn tool_only_clients_hide_older_clients_without_becoming_a_skill_endpoint() {
    let mut active = connection(true);
    let mut stack = Stack::new("team").unwrap();
    let a = stack.attach(&mut active).unwrap();
    let b = stack.attach_without_skills();
    let c = stack.attach_without_skills();
    assert!(stack.remove(&c).unwrap().is_none());
    assert!(stack.listed().unwrap().next().is_none());
    assert!(stack.route(DOC).is_err());
    assert!(stack.remove(&b).unwrap().unwrap().matches(&active));
    stack.refresh(&mut active).unwrap();
    assert!(stack.route(DOC).unwrap().matches(&active));
    stack.remove(&a).unwrap();
}

#[test]
fn real_mcp_kit_discovery_unlisted_lookup_lazy_reads_and_reconnect() {
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[{"action":"skill","resource":"*@sha256:*","effect":"ask"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = context(&settings);
    let mut server = connection(false);
    assert!(server.list().unwrap().is_empty());
    let skill = server.get(DOC).unwrap();
    let mut directory = Directory::default();
    directory.mcp(&skill).unwrap();
    assert_eq!(
        directory.advertised(&ctx, "build").unwrap()[0].id,
        "team:check"
    );
    assert!(directory.mcp(&skill).is_err());
    assert_eq!(
        directory
            .mentions("@team:check", &ctx, "build")
            .unwrap()
            .len(),
        1
    );
    let mut foreign = connection(true);
    let other = foreign.list().unwrap().pop().unwrap();
    assert!(server.reader(&other).is_err());
    let mut reader = server.reader(&skill).unwrap();
    assert!(reader.read(DOC, &ctx, "build", |_| false).is_err());
    assert!(
        reader
            .read("skill://acme/check/missing", &ctx, "build", |_| panic!())
            .is_err()
    );
    let files = reader
        .directory(ROOT, &ctx, "build", |request| {
            request.versioned == skill.versioned()
        })
        .unwrap();
    assert_eq!(files.len(), 2);
    assert!(
        files
            .iter()
            .any(|item| item.directory && item.uri == "skill://acme/check/notes")
    );
    let content = reader
        .read(DOC, &ctx, "build", |request| {
            request.server == "team" && request.versioned == skill.versioned()
        })
        .unwrap();
    assert_eq!(content, BODY.as_bytes());
    let report = reader
        .read(
            "skill://acme/check/notes/full%20report.md",
            &ctx,
            "build",
            |_| true,
        )
        .unwrap();
    assert_eq!(report.len(), 1024 * 1024);
    assert_eq!(server.into_inner().into_inner().reads, 2);
    assert_eq!(foreign.into_inner().into_inner().reads, 0);
}

#[test]
fn links_select_the_listed_spelling_before_review_and_read() {
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[{"action":"skill","resource":"*@sha256:*","effect":"ask"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = context(&settings);
    let mut endpoint = connection(true);
    let skill = endpoint.list_valid().unwrap().pop().unwrap();
    assert_eq!(skill.resolve(None).unwrap(), DOC);
    let target = "skill://acme/check/notes/Q%26A.md";
    let mut reader = endpoint.reader(&skill).unwrap();
    for link in [
        "./notes/Q&A.md#answers",
        "notes/Q%26A.md",
        "skill://acme/check/notes/Q&A.md",
    ] {
        let bytes = reader
            .read_ref(Some(link), &ctx, "build", |grant| {
                grant.uri == target && grant.versioned == skill.versioned()
            })
            .unwrap();
        assert_eq!(bytes, b"Answers");
    }
    assert_eq!(
        skill.resolve(Some("notes/full report.md")).unwrap(),
        "skill://acme/check/notes/full%20report.md"
    );
    assert!(
        reader
            .read_ref(Some("notes/missing"), &ctx, "build", |_| panic!())
            .is_err()
    );
    assert_eq!(endpoint.into_inner().into_inner().reads, 3);
}

struct Remote {
    entry: Value,
    body: String,
    methods: Vec<String>,
}

impl Transport for Remote {
    fn request(&mut self, method: &str, params: Value) -> relay::Result<Value> {
        self.methods.push(method.into());
        let mut reply = match method {
            "skills/list" if params["cursor"].is_null() => json!({
                "skills":[self.entry, {}, {"uri":"skill://acme/check/SKILL.md"}],
                "nextCursor":"two"
            }),
            "skills/list" => json!({"skills":[self.entry, {
                "uri":"skill://acme/other/SKILL.md","resources":"dynamic",
                "frontmatter":{"name":"other","description":"Other"}
            }]}),
            "skills/get" => json!({"skill":self.entry}),
            "resources/read" => json!({"contents":[{"uri":params["uri"],"text":self.body}]}),
            "resources/directory/read" if params["cursor"].is_null() => {
                json!({"nextCursor":"two","resources":[{"uri":DOC}]})
            }
            "resources/directory/read" => {
                json!({"resources":[{"uri":"skill://acme/check/help","mimeType":"inode/directory"}]})
            }
            _ => panic!("unexpected call"),
        };
        reply["resultType"] = json!("complete");
        reply["cacheScope"] = json!("private");
        reply["ttlMs"] = json!(0);
        Ok(reply)
    }
}

fn file_digest(body: &str) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut digest = String::from("sha256:");
    for byte in Sha256::digest(body) {
        write!(digest, "{byte:02x}").expect("string");
    }
    digest
}

fn listed_at(server: &str, uri: &str) -> (Server<Remote>, Skill) {
    let caps = json!({"resources":{},"extensions":{"io.modelcontextprotocol/skills":{}}});
    let digest = file_digest(BODY);
    let mut endpoint = Server::new(
        server,
        &caps,
        Remote {
            entry: json!({
                "uri":uri,"frontmatter":{"name":"check","description":"Inspect"},
                "resources":[{"uri":uri,"digest":digest,"size":BODY.len()}]
            }),
            body: BODY.into(),
            methods: Vec::new(),
        },
    )
    .expect("bound source");
    let skill = endpoint.get(uri).expect("metadata");
    (endpoint, skill)
}

#[test]
fn plugin_uses_the_shortest_distinct_suffix_and_confirms_unlisted_paths() {
    let label = "team/docs\\west";
    let (_, a) = listed_at(label, "skill://org/alpha/dept/check/SKILL.md");
    let (_, b) = listed_at(label, "skill://org/beta/dept/check/SKILL.md");
    let (_, c) = listed_at(label, "skill://org/other/check/SKILL.md");
    let mut generated = server(&json!("dynamic"), BODY, false);
    let dynamic = generated.get(DOC).unwrap();
    let names = Skill::opencode([&a, &b, &dynamic], [&c]).unwrap();
    assert_eq!(
        names
            .iter()
            .map(|s| s.summary().id.as_str())
            .collect::<Vec<_>>(),
        [
            "team%2Fdocs%5Cwest:alpha.dept.check",
            "team%2Fdocs%5Cwest:beta.dept.check",
            "team%2Fdocs%5Cwest:org.other.check"
        ],
    );
    assert_eq!(names[0].uri(), a.uri());
    assert_eq!(names[0].summary().name, names[0].summary().id);
    assert_eq!(
        Skill::opencode([&a], []).unwrap()[0].summary().id,
        "team%2Fdocs%5Cwest:check"
    );
    assert!(Skill::opencode([&a], [&a]).is_err());
    assert!(Skill::opencode(&names, []).is_err());
    assert_eq!(a.summary().id, "team/docs\\west:check");
}

#[test]
fn indistinguishable_paths_have_stable_uri_tags_independent_of_list_order() {
    let (_, a) = listed_at("team", DOC);
    let (_, b) = listed_at("team", "other://acme/check/SKILL.md");
    let forward = Skill::opencode([&a, &b], []).unwrap();
    let reverse = Skill::opencode([&b, &a], []).unwrap();
    let first = &forward[0].summary().id;
    assert_eq!(first.strip_prefix("team:acme.check.").unwrap().len(), 8);
    assert_ne!(first, &forward[1].summary().id);
    assert_eq!(forward[0].versioned(), reverse[1].versioned());
    assert_ne!(forward[0].versioned(), a.versioned());
}

#[test]
fn saved_consent_survives_relisting_only_for_unchanged_authority_and_resources() {
    use canonic_agent_kit::opencode::skills::mcp::ApprovalKey;

    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[{"action":"skill","resource":"*","effect":"ask"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = context(&settings);
    let mut saved: Option<ApprovalKey> = None;
    for (turn, note) in ["42", "42", "43"].into_iter().enumerate() {
        let manifest = json!([
            {"uri": DOC, "digest":file_digest(BODY), "size":BODY.len()},
            {"uri": "skill://acme/check/notes/result.md", "digest":file_digest(note), "size":note.len()}
        ]);
        let mut endpoint = server(&manifest, BODY, false);
        let raw = endpoint.get(DOC).unwrap();
        let projected = Skill::opencode([&raw], []).unwrap();
        let skill = &projected[0];
        let key = skill
            .approval_key("project-user-endpoint", &ctx, "build")
            .unwrap()
            .unwrap();
        assert!(skill.approval_key("other", &ctx, "build").unwrap().as_ref() != Some(&key));
        assert!(
            skill
                .approval_key("project-user-endpoint", &ctx, "plan")
                .unwrap()
                .as_ref()
                != Some(&key)
        );
        assert!(skill.approval_key("", &ctx, "build").is_err());
        assert_ne!(raw.versioned(), skill.versioned());
        let mut reader = endpoint.reader(skill).unwrap();
        let read = reader.read_ref(None, &ctx, "build", |_| saved.as_ref() == Some(&key));
        assert_eq!(read.is_ok(), turn == 1);
        if turn == 0 {
            reader.read_ref(None, &ctx, "build", |_| true).unwrap();
            saved = Some(serde_json::from_value(serde_json::to_value(key).unwrap()).unwrap());
        }
    }
}

#[test]
fn required_or_unsavable_skills_never_offer_a_reusable_key() {
    let (_, raw) = listed_at("team", DOC);
    let projected = Skill::opencode([&raw], []).unwrap();
    for action in [
        "experimental.permission.save",
        "experimental.tool.auto",
        "skill.use",
    ] {
        let policies = json!({"policies":[{"action":action,"resource":"*","effect":"deny"}]});
        let settings =
            Settings::with_builtin_roles([
                Layer::parse(Source::Managed, &policies.to_string()).unwrap()
            ])
            .unwrap();
        assert!(
            projected[0]
                .approval_key("scope", &context(&settings), "build")
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn projected_read_requires_both_identities_and_the_bound_source() {
    let (mut origin, raw) = listed_at("team", DOC);
    let (mut other, second) = listed_at("team", "skill://other/check/SKILL.md");
    let registered = Skill::opencode([&raw, &second], []).unwrap();
    let skill = &registered[0];
    assert!(other.reader(skill).is_err());
    let mut directory = Directory::default();
    for entry in &registered {
        directory.mcp(entry).unwrap();
    }
    let mut reader = origin.reader(skill).unwrap();
    for resource in [
        raw.summary().id.as_str(),
        raw.versioned().unwrap(),
        "team:acme.check",
        skill.versioned().unwrap(),
    ] {
        let permissions =
            json!({"permissions":[{"action":"skill","resource":resource,"effect":"deny"}]});
        let settings =
            Settings::with_builtin_roles([
                Layer::parse(Source::Global, &permissions.to_string()).unwrap()
            ])
            .unwrap();
        let ctx = context(&settings);
        assert!(
            directory
                .select("team:acme.check", &ctx, "build")
                .unwrap()
                .is_none()
        );
        assert!(reader.read_ref(None, &ctx, "build", |_| panic!()).is_err());
    }
    let settings = Settings::with_builtin_roles([Layer::parse(
        Source::Global,
        r#"{"permissions":[{"action":"skill","resource":"team:acme.check","effect":"ask"}]}"#,
    )
    .unwrap()])
    .unwrap();
    let ctx = context(&settings);
    assert_eq!(
        directory
            .mentions("@team:acme.check @team:other.check", &ctx, "build")
            .unwrap()
            .len(),
        2
    );
    assert!(reader.read_ref(None, &ctx, "build", |_| false).is_err());
    let body = reader
        .read_ref(None, &ctx, "build", |grant| {
            grant.id == "team:acme.check"
                && grant.versioned == skill.versioned()
                && grant.server == "team"
        })
        .unwrap();
    assert_eq!(body, BODY.as_bytes());
    assert_eq!(
        origin.into_inner().methods,
        ["skills/get", "skills/get", "resources/read"]
    );
}

fn server(resources: &Value, body: &str, directory: bool) -> Server<Remote> {
    let caps = json!({"resources":{},"extensions":{"io.modelcontextprotocol/skills":{"directoryRead":directory}}});
    let entry = json!({"uri":DOC,"frontmatter":{"name":"check","description":"Inspect"},"resources":resources});
    Server::new(
        "team",
        &caps,
        Remote {
            entry,
            body: body.into(),
            methods: Vec::new(),
        },
    )
    .expect("server")
}

#[test]
fn filtered_listing_omits_malformed_and_repeated_entries_across_pages() {
    let mut endpoint = server(&json!("dynamic"), BODY, false);
    assert!(endpoint.list().is_err());
    let entries = endpoint.list_valid().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].uri(), "skill://acme/other/SKILL.md");
    assert_eq!(endpoint.into_inner().methods, ["skills/list"; 4]);
}

#[test]
fn file_aliases_cannot_shadow_a_static_manifest_entry() {
    let record =
        |uri: &str| json!({"uri":uri,"size":1,"digest":format!("sha256:{}", "0".repeat(64))});
    let path = "skill://acme/check/Q&A.md";
    let alias = "skill://acme/check/Q%26A.md";
    let mut endpoint = server(&json!([record(DOC), record(path)]), BODY, false);
    assert_eq!(
        endpoint.get(DOC).unwrap().resolve(Some(alias)).unwrap(),
        path
    );
    let mut endpoint = server(
        &json!([record(DOC), record(path), record(alias)]),
        BODY,
        false,
    );
    assert!(endpoint.get(DOC).is_err());
}

#[test]
fn generated_links_are_scoped_and_approved_after_resolution() {
    let settings = Settings::with_builtin_roles([]).unwrap();
    let ctx = context(&settings);
    let mut endpoint = server(&json!("dynamic"), "output", false);
    let skill = endpoint.get(DOC).unwrap();
    let mut reader = endpoint.reader(&skill).unwrap();
    for link in [
        "../report",
        "./../report",
        "notes/%2e%2e/report",
        "a%252fb",
        "a%2fb",
        "a%5Cb",
        "a%00b",
        "bad%ZZ",
        "//foreign",
        "/absolute",
        "file:other",
        "other?key=value",
        "skill://acme/check-other/path",
        "skill://foreign/check/SKILL.md",
    ] {
        assert!(
            reader
                .read_ref(Some(link), &ctx, "build", |_| panic!())
                .is_err()
        );
    }
    let link = Some("notes/résumé.md#examples");
    let result = reader
        .read_ref(link, &ctx, "build", |grant| {
            grant.uri == "skill://acme/check/notes/r%C3%A9sum%C3%A9.md" && grant.versioned.is_none()
        })
        .unwrap();
    assert_eq!(result, b"output");
    assert!(reader.read_ref(link, &ctx, "build", |_| false).is_err());
    assert_eq!(
        endpoint.into_inner().methods,
        ["skills/get", "skills/get", "resources/read"]
    );
}

#[test]
fn generated_files_need_fresh_consent_and_directory_support_is_negotiated() {
    let settings = Settings::with_builtin_roles([]).unwrap();
    let ctx = context(&settings);
    for directory in [false, true] {
        let mut endpoint = server(&json!("dynamic"), BODY, directory);
        let skill = endpoint.get(DOC).unwrap();
        assert!(skill.versioned().is_none());
        assert!(
            skill
                .approval_key("scope", &ctx, "build")
                .unwrap()
                .is_none()
        );
        let mut reader = endpoint.reader(&skill).unwrap();
        assert!(
            reader
                .read("skill://acme/check/../other", &ctx, "build", |_| panic!())
                .is_err()
        );
        assert!(reader.read(DOC, &ctx, "build", |_| false).is_err());
        assert_eq!(
            reader
                .read(DOC, &ctx, "build", |grant| grant.versioned.is_none()
                    && grant.uri == DOC)
                .unwrap(),
            BODY.as_bytes()
        );
        assert!(reader.read(DOC, &ctx, "build", |_| false).is_err());
        let listing = reader.directory(ROOT, &ctx, "build", |_| true);
        if directory {
            assert_eq!(listing.unwrap().len(), 2);
        } else {
            assert!(listing.is_err());
        }
        let methods = endpoint.into_inner().methods;
        assert_eq!(methods.iter().filter(|s| *s == "resources/read").count(), 1);
        assert_eq!(
            methods
                .iter()
                .filter(|s| *s == "resources/directory/read")
                .count(),
            if directory { 2 } else { 0 }
        );
    }
}

#[test]
fn changed_frontmatter_is_rejected_even_with_a_matching_digest_or_dynamic_content() {
    let settings = Settings::with_builtin_roles([]).unwrap();
    let ctx = context(&settings);
    let body = BODY.replace("Inspect", "Changed");
    let digest = file_digest(&body);
    for resources in [
        json!("dynamic"),
        json!([{"uri":DOC,"digest":digest,"size":body.len()}]),
    ] {
        let mut endpoint = server(&resources, &body, false);
        let skill = endpoint.get(DOC).unwrap();
        assert!(
            endpoint
                .reader(&skill)
                .unwrap()
                .read(DOC, &ctx, "build", |_| true)
                .is_err()
        );
        assert_eq!(
            endpoint.into_inner().methods.last().unwrap(),
            "resources/read"
        );
    }
}
