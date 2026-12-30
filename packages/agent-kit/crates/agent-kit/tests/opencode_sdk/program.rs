use super::{
    delegation::chronological,
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{
    api::session::Action,
    tools::{
        Error,
        execute::{
            Call, Cancel, Catalog, Host as ScriptHost, Limits as ScriptLimits, Program, Reply,
            Review, files, local,
        },
    },
};
use serde_json::Value;

#[path = "../fixtures/code_files.rs"]
mod storage;

const SOURCE: &str = r#"// @input: sample <<'END'
literal ${1+1}
END
console.log("probe-log")
const response = await fetch("opencode:///api/agent")
const roles = await response.json()
const input = file("lazy-input.txt")
const selection = input.slice(1, -1).slice(-3)
const output = file("lazy-output.txt")
await input.write("0123456")
const written = await output.write(selection)
const added = await output.append(output)
const saved = await output.text()
await output.delete()
await input.delete()
const missing = !(await output.exists())
return [sessionID,inputs.sample,response.status,roles.data.some(role => role.id === "plan"),written,added,saved,missing]"#;

struct Local(String, storage::Memory);
impl local::Api for Local {
    fn directory(&mut self, _: &std::path::Path) -> bool {
        false
    }
    fn approve(&mut self, request: &local::Request) -> bool {
        request.method() == "GET" && request.target() == "/api/agent"
    }
    fn dispatch(
        &mut self,
        _: &local::Request,
        _: std::time::Instant,
        _: &Cancel,
    ) -> Result<local::Response, Error> {
        Ok(local::Response {
            status: 200,
            headers: std::collections::BTreeMap::new(),
            body: self.0.clone(),
        })
    }
}
impl ScriptHost for Local {
    fn files(&mut self) -> Option<&mut dyn files::Backend> {
        Some(&mut self.1)
    }
    fn local_api(&mut self) -> Option<&mut dyn local::Api> {
        Some(self)
    }
    fn approve(&mut self, review: Review<'_>) -> bool {
        matches!(review, Review::Execute { body: SOURCE, .. })
    }
    fn dispatch(
        &mut self,
        _: &[Call<'_>],
        _: std::time::Instant,
        _: &Cancel,
    ) -> Result<Vec<Reply>, Error> {
        Err(Error::Target)
    }
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let parent=read(host,"session.create",&json!({"location":location,"title":"program input","model":{"providerID":"offline","id":"sample"}})).await;
    let id = parent["id"].as_str().unwrap();
    offline_call(
        host,
        "session.prompt",
        &json!({"sessionID":id,"text":"program-input-fixture"}),
    )
    .await;
    apply(host, id, Action::Wait).await;
    let history = chronological(host, id).await;
    let scripts = history
        .iter()
        .filter(|row| row["type"] == "assistant")
        .flat_map(|row| row["content"].as_array().unwrap())
        .filter(|part| part["type"] == "tool")
        .collect::<Vec<_>>();
    assert_eq!(scripts.len(), 1);
    let state = &scripts[0]["state"];
    assert!(scripts[0]["name"] == "execute" && state["status"] == "completed");
    assert!(state["input"]["code"] == SOURCE, "fixed input source");
    let request = Program::parse(id, &state["input"], 4096).unwrap();
    let limits = ScriptLimits {
        memory_bytes: 16 * 1024 * 1024,
        wire_bytes: 32 * 1024,
        calls: 8,
        parallel: 1,
        timeout: Duration::from_secs(3),
    };
    let roles = read(host, "agent.list", &json!({"location":location})).await;
    let result = request
        .run(
            &Catalog::new(vec![], false).unwrap(),
            &limits,
            &Cancel::default(),
            &mut Local(roles.to_string(), storage::Memory::default()),
            None,
        )
        .unwrap();
    assert_eq!(
        result.value,
        json!([id, "literal ${1+1}", 200, true, 3, 3, "345345", true])
    );
    assert!(result.logs == ["probe-log"]);
    let text = state["content"][0]["text"].as_str().expect("native output");
    assert!(text.contains(&result.value.to_string()), "script result");
    assert!(text.contains(&result.logs[0]), "console log");
}
