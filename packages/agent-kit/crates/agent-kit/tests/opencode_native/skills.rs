//! Pass the pinned client's frames directly through MCP Kit. Only the
//! HTTP and attached transports are replaced. The child has no network.
use super::{Value, oauth, prompt};
use canonic_agent_kit::{
    mcp::Transport,
    opencode::skills::mcp::{Server, Skill},
    relay,
    sessions::InputMode,
};
use canonic_mcp_kit::{
    Catalog, DynamicSkill, Inbound, ModernOptions, ReadResourceResult, ResourceCatalog,
    ResourceContents, ServerInfo, Session, SessionOptions, SkillCatalog, SkillDefinition,
    SkillFile,
};
use std::sync::Arc;

const GENERATED: &str = "skill://acme/report/SKILL.md";
const REPORT: &str = "---\nname: report\ndescription: Latest report\n---\nGenerated on demand.\n";

fn server(note: &str) -> Session {
    let check = SkillDefinition::new(
        "skill://acme/check",
        vec![
            SkillFile::text(
                "SKILL.md",
                "---\nname: check\ndescription: Review\n---\nInspect files.\n",
            ),
            SkillFile::text("notes/Q&A.md", note),
        ],
    );
    let report = DynamicSkill::new("skill://acme/report", REPORT);
    let other = SkillDefinition::new(
        "skill://other/check",
        vec![SkillFile::text(
            "SKILL.md",
            "---\nname: check\ndescription: Second\n---\nReview.\n",
        )],
    );
    let skills = SkillCatalog::with_dynamic(vec![check, other], &[report]).unwrap();
    let options = SessionOptions {
        modern: Some(ModernOptions::new(ServerInfo::new("example", "1"))),
        resources: Some(Arc::new(ResourceCatalog::new(vec![], vec![]).unwrap())),
        skills: Some(Arc::new(skills)),
        ..SessionOptions::default()
    };
    Session::try_new(Arc::new(Catalog::new(vec![]).unwrap()), options).unwrap()
}

fn reply(session: &mut Session, request: Value) -> Vec<u8> {
    let (id, content) = match session.receive_value(request) {
        Inbound::Reply(value) => return serde_json::to_vec(&value).unwrap(),
        Inbound::BundledResource { id, read, .. } => (id, read.result().clone()),
        Inbound::Method { id, method, params }
            if method == "resources/read" && params["uri"] == GENERATED =>
        {
            let file = ResourceContents::text(GENERATED, None, REPORT).unwrap();
            (id, ReadResourceResult::new(vec![file]).unwrap())
        }
        _ => panic!("unexpected MCP operation"),
    };
    let bytes = session
        .request_context(&id)
        .unwrap()
        .encode_success(&id, &content, 32768, &|| Ok(()))
        .unwrap();
    assert!(session.finish(&id));
    bytes
}

// Replay only the listing response through Agent Kit, without using
// any names, versions or hashes computed by the installed plugin.
struct Listing(Value);

impl Transport for Listing {
    fn request(&mut self, method: &str, _: Value) -> relay::Result<Value> {
        assert_eq!(method, "skills/list");
        Ok(self.0.take())
    }
}

fn versions(bytes: &[u8]) -> Vec<String> {
    let mut reply: Value = serde_json::from_slice(bytes).unwrap();
    let caps =
        serde_json::json!({"resources":{}, "extensions":{"io.modelcontextprotocol/skills":{}}});
    let mut origin = Server::new("docs/📚", &caps, Listing(reply["result"].take())).unwrap();
    let raw = origin.list().unwrap();
    let registered = Skill::opencode(&raw, []).unwrap();
    assert_eq!(registered.len(), 2);
    let mut names: Vec<_> = registered
        .iter()
        .map(|s| s.versioned().unwrap().to_owned())
        .collect();
    names.sort_unstable();
    names
}

#[test]
#[ignore = "requires a disposable host with AGENT_KIT_LIVE_MCP_SKILLS and pinned runtime"]
fn isolated_skill_client_reads_bundled_and_generated_files() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (_temp, client) = oauth::launch("AGENT_KIT_LIVE_MCP_SKILLS");
            let mut io = client
                .exchange(vec![], InputMode::Interactive, prompt::limits())
                .unwrap();
            let mut session = server("42");
            let mut reads = Vec::new();
            let mut methods = Vec::new();
            let mut expected = Vec::new();
            loop {
                assert!(methods.len() <= 24);
                let mut message = io.next_record().await.expect("client record");
                if message["complete"] == true {
                    assert_eq!(message["versions"], serde_json::json!(expected));
                    break;
                }
                if let Some(stage) = message["stage"].as_str() {
                    match stage {
                        "connect" | "list" | "register" | "get" | "manifest" | "link"
                        | "generated" | "activation" => {
                            panic!("skill client failed at {stage}")
                        }
                        _ => panic!("unexpected skill client stage"),
                    }
                }
                let request = message["request"].take();
                let method = request["method"].as_str().unwrap();
                if method == "server/discover" && !methods.is_empty() {
                    assert!(matches!(methods.len(), 8 | 16));
                    session = server(if methods.len() == 8 { "42" } else { "43" });
                }
                assert!(matches!(
                    method,
                    "server/discover" | "skills/list" | "skills/get" | "resources/read"
                ));
                methods.push(method.to_owned());
                if method == "resources/read" {
                    reads.push(request["params"]["uri"].as_str().unwrap().to_owned());
                }
                let listing = method == "skills/list";
                let mut bytes = reply(&mut session, request);
                if listing {
                    expected.push(versions(&bytes));
                }
                bytes.push(b'\n');
                io.send(&bytes).await.unwrap();
            }
            let child = io.finish().await.unwrap().unwrap();
            let (status, tail) = child.capture(vec![], prompt::limits()).await.unwrap();
            assert!(status.success() && tail.is_empty());
            assert_eq!(
                methods,
                [
                    "server/discover",
                    "skills/list",
                    "resources/read",
                    "resources/read",
                    "skills/get",
                    "resources/read",
                    "resources/read",
                    "resources/read",
                ]
                .repeat(3)
            );
            assert_eq!(
                reads,
                [
                    "skill://acme/check/SKILL.md",
                    "skill://acme/check/notes/Q%26A.md",
                    "skill://acme/check/SKILL.md",
                    "skill://acme/check/notes/Q%26A.md",
                    GENERATED,
                ]
                .repeat(3)
            );
        });
}
