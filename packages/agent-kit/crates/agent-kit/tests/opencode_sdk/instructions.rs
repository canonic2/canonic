use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{
    api::session::Action,
    instructions::history::{History, Reading},
};
use serde_json::Value;

const KEY: &str = "api/guide";

pub(super) struct Session {
    id: String,
    log: History,
    notices: Vec<String>,
}

impl Session {
    pub(super) async fn watch(&self, host: &mut Host, project: &Path) {
        use canonic_agent_kit::opencode::instructions::{Document, Source, history};
        use std::time::Instant;

        let key = json!({"sessionID":self.id});
        let messages = "session.message.list";
        let before = read(host, messages, &key).await;
        let generate = "session.generate";
        let arm = json!({"sessionID":self.id,"prompt":"watch-guide-arm fixture question"});
        let file = project.join("AGENTS.md");
        let writes = async {
            while !project.join("guide-armed").is_file() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            std::fs::write(&file, "guide-version-intermediate").unwrap();
            std::fs::write(&file, "guide-version-final").unwrap();
            Instant::now()
        };
        let (reply, changed) = futures_util::future::join(
            read(host, generate, &arm),
            tokio::time::timeout(Duration::from_secs(8), writes),
        )
        .await;
        assert_eq!(reply["text"], "baseline");
        let changed = changed.unwrap();
        let probe = json!({"sessionID":self.id,"prompt":"watch-guide-preview fixture question"});
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let reply = read(host, generate, &probe).await;
                if reply["text"] == "final" {
                    break;
                }
                assert_eq!(reply["text"], "baseline");
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .unwrap_or_else(|_| super::watch_failure(project));
        println!(
            "instruction preview after {} ms",
            changed.elapsed().as_millis()
        );
        assert!(read(host, messages, &key).await == before);
        let prompt = json!({"sessionID":self.id,"text":"watch-guide-commit fixture question"});
        offline_call(host, "session.prompt", &prompt).await;
        apply(host, &self.id, Action::Wait).await;
        let after = read(host, messages, &key).await;
        let changes: Vec<_> = after["data"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|message| message["metadata"]["instructionDelta"].get("core/instructions"))
            .collect();
        let documents = history::files(&[Document {
            source: Source::File(file),
            body: "guide-version-final".into(),
        }])
        .unwrap()
        .unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(
            changes[0],
            &json!(history::fingerprint(&documents).unwrap())
        );
        assert!(!after.to_string().contains("guide-version-intermediate"));
    }

    pub(super) async fn create(host: &mut Host, location: &Value) -> Self {
        let info = read(
            host,
            "session.create",
            &json!({"location":location,"title":"instructions"}),
        )
        .await;
        Self {
            id: info["id"].as_str().unwrap().into(),
            log: History::default(),
            notices: vec![],
        }
    }

    pub(super) async fn compact(&mut self, host: &mut Host) {
        use canonic_agent_kit::opencode::api::session::Input as Kind;
        lifecycle::admit(
            host,
            &self.id,
            Kind::Compaction,
            json!({"id":"msg_guidance","delivery":"steer"}),
        )
        .await;
        apply(host, &self.id, Action::Wait).await;
        let key = json!({"sessionID":self.id});
        let context = read(host, "session.context", &key).await;
        assert!(context[0]["type"] == "compaction", "missing new baseline");
        let start = self.log.through().expect("prior notice") + 1;
        self.log = self
            .log
            .compact(start)
            .expect("promote visible instructions");
        assert_eq!(self.log.values().len(), 1);
        assert!(
            self.log
                .get(KEY)
                .is_some_and(|value| value["phase"] == "beta-instruction")
        );
    }

    pub(super) async fn run(&mut self, host: &mut Host, steps: std::ops::RangeInclusive<u64>) {
        for step in steps {
            let value = match step {
                1 | 6 => None,
                2 => Some(json!({"phase":"alpha-instruction","number":1.0})),
                3 => Some(json!({"number":1,"phase":"alpha-instruction"})),
                4 | 5 => Some(
                    json!({"phase":"beta-instruction","number":1e-7,"😀":true,"\u{e000}":null}),
                ),
                _ => unreachable!(),
            };
            if let Some(value) = &value {
                apply(
                    host,
                    &self.id,
                    Action::PutInstruction("guide", value.clone()),
                )
                .await;
            } else if step == 6 {
                apply(host, &self.id, Action::RemoveInstruction("guide")).await;
            }
            let input =
                json!({"sessionID":self.id,"text":format!("guide-step-{step} fixture question")});
            offline_call(host, "session.prompt", &input).await;
            apply(host, &self.id, Action::Wait).await;
            let key = json!({"sessionID":self.id});
            let info = read(host, "session.get", &key).await;
            assert_eq!(info["outcome"], "succeeded", "guidance step {step}");
            let page = read(host, "session.message.list", &key).await;
            let rows = page["data"].as_array().unwrap();
            let proposal = self
                .log
                .prepare(
                    // Leave a sequence between the turns for compaction.
                    step * 2,
                    [(KEY, value.as_ref().map_or(Reading::Removed, Reading::Value))],
                )
                .unwrap();
            if let Some(hash) = proposal.delta().get(KEY) {
                self.notices.push(hash.as_str().unwrap().into());
            }
            let notices: Vec<_> = rows
                .iter()
                .filter(|row| {
                    row["type"] == "system"
                        && row["metadata"]["notice"] == "instructions"
                        && row["metadata"]["instructionDelta"].get(KEY).is_some()
                })
                .collect();
            assert_eq!(
                notices.len(),
                self.notices.len(),
                "notice count at step {step}"
            );
            for hash in &self.notices {
                assert!(
                    notices
                        .iter()
                        .any(|row| row["metadata"]["instructionDelta"][KEY] == *hash
                            && row["text"].as_str().unwrap().contains("guide")),
                    "instruction change at step {step}"
                );
            }
            proposal.commit();
        }
    }
}
