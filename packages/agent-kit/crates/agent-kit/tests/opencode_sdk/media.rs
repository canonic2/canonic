use super::{
    pricing::{available, generate},
    *,
};
use canonic_agent_kit::opencode::api::generate::{Task, image};
use serde_json::Value;

#[derive(Clone, Copy)]
pub(crate) enum Media {
    Image,
    Decisions,
    Speech,
    Transcription,
}

impl Media {
    fn model(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Image => ("image", "gpt-image-1", "images"),
            Self::Speech => ("speech", "gpt-4o-mini-tts", "speech"),
            Self::Transcription => ("transcription", "whisper-1", "transcriptions"),
            Self::Decisions => ("decision", "judge", "decisions"),
        }
    }
    pub(super) fn configure(self, config: &mut Value) {
        let (kind, id, package) = self.model();
        config["providers"]["offline"]["models"][id] = json!({
            "type":kind,"name":id,"package":format!("@opencode/ai/providers/openai/{package}"),
            "settings":{"baseURL":"https://model.invalid/v1"}
        });
    }

    pub(super) async fn compare(self, host: &mut Host, root: &Path) {
        let (kind, id, _) = self.model();
        let _ = available(host, root, kind, id).await;
        let model = json!({"id":id,"providerID":"offline"});
        let (task, input) = match self {
            Self::Image => (
                Task::Image,
                json!({"model":model,"prompt":"fixture pixel","n":1}),
            ),
            Self::Transcription => (
                Task::Transcription,
                json!({
                    "model":model,"audio":{"data":"AQID","mime":"audio/wav"},"language":"en","timestamps":"word"
                }),
            ),
            Self::Decisions => (
                Task::Decisions,
                json!({
                    "model":model,"input":[{"type":"text","text":"example"}],
                    "questions":[
                        {"name":"match","type":"predicate","instructions":"Compare"},
                        {"name":"pick","type":"choice","instructions":"Choose","choices":[{"value":true},{"value":"true"}]},
                        {"name":"grade","type":"score","instructions":"Rate","levels":[{"label":"low"},{"label":"high"}]},
                        {"name":"extra","type":"predicate","instructions":"Optional"}
                    ]
                }),
            ),
            Self::Speech => {
                let args = json!({"model":model,"text":"fixture sound","format":"pcm","voice":"alloy","speed":1.25});
                let Output::Bytes(bytes) =
                    generate(host, root, "experimental.generate.speech", &args).await
                else {
                    panic!("binary speech")
                };
                assert_eq!(bytes, [1, 2, 3, 4]);
                return;
            }
        };
        let call = task.prepare(input).unwrap();
        let Output::Json(value) = generate(host, root, call.operation(), call.input()).await else {
            panic!("generation result")
        };
        let result = call.confirm(value).unwrap();
        match self {
            Self::Image => {
                let bytes = image(&result, 0, 100).unwrap();
                assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
                assert!(image(&result, 0, bytes.len() - 1).is_err());
            }
            Self::Transcription => {
                assert_eq!(result["text"], "example");
                assert_eq!(
                    result["words"][0],
                    json!({"text":"example","startSeconds":0.25,"endSeconds":1.25})
                );
            }
            Self::Decisions => {
                let answers = &result["answers"];
                assert_eq!(answers[0]["probability"], 0.75);
                assert_eq!(answers[1]["choice"], "true");
                assert_eq!(answers[2]["score"], 0.5);
                assert_eq!(answers[3]["reason"], "refusal");
            }
            Self::Speech => unreachable!(),
        }
    }
}
