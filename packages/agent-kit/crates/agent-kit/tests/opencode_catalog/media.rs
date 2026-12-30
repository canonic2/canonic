use super::{
    Api, Arc, BTreeMap, BoxFuture, Error, HttpRequest, HttpResponse, Language, Mutex, OpenAi,
    Settings, TransportError, Value, choice, client, json, location, schema, sdk,
};
use crate::{envelope, row};
use canonic_agent_kit::opencode::{
    ai::{
        Connection, Route,
        media::{Action, Output, Stage, Ticket},
    },
    api::catalog::Catalog,
    models::Binding,
};
use std::{
    collections::VecDeque,
    sync::atomic::{AtomicUsize, Ordering},
};

type Reply = (u16, &'static str, Vec<u8>);
#[derive(serde::Deserialize)]
struct Preset<'a> {
    provider: &'a str,
    model: &'a str,
    api: &'a str,
    kind: &'a str,
    base: &'a str,
    header: &'a str,
    value: &'a str,
}

fn preset(name: &str) -> Preset<'static> {
    let mut entries: BTreeMap<&str, Preset<'_>> =
        serde_json::from_str(include_str!("../fixtures/opencode-media-presets.json"))
            .expect("media presets");
    entries.remove(name).expect("selected preset")
}

struct Peer {
    base: &'static str,
    auth: (&'static str, &'static str),
    replies: Mutex<VecDeque<Reply>>,
    calls: AtomicUsize,
}

impl Peer {
    fn json(items: impl IntoIterator<Item = (u16, Value)>) -> Arc<Self> {
        Self::at(None, items)
    }

    fn at(
        preset: Option<&Preset<'static>>,
        items: impl IntoIterator<Item = (u16, Value)>,
    ) -> Arc<Self> {
        let (base, auth) = preset.map_or(
            (
                "https://api.openai.com/v1/",
                ("authorization", "Bearer fixture"),
            ),
            |spec| (spec.base, (spec.header, spec.value)),
        );
        Arc::new(Self {
            base,
            auth,
            calls: AtomicUsize::new(0),
            replies: Mutex::new(
                items
                    .into_iter()
                    .map(|(status, data)| {
                        (status, "application/json", data.to_string().into_bytes())
                    })
                    .collect(),
            ),
        })
    }

    fn count(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }
}

impl sdk::Transport for Peer {
    fn send(&self, request: HttpRequest) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        assert!(
            request.url.starts_with(self.base),
            "unexpected media endpoint"
        );
        assert!(
            request.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case(self.auth.0) && value == self.auth.1
            }),
            "missing media authorization"
        );
        let bytes = request.body.as_deref().unwrap_or_default();
        assert!(!String::from_utf8_lossy(bytes).contains("unapproved"));
        self.calls.fetch_add(1, Ordering::Relaxed);
        let (status, kind, bytes) = self
            .replies
            .lock()
            .expect("queue")
            .pop_front()
            .expect("expected request");
        // An accepted write with no reply. Drop the future to simulate
        // a caller abandoning its wait without undoing the remote effect.
        if status == 0 {
            return Box::pin(std::future::pending());
        }
        let fragments = bytes
            .chunks(11)
            .map(|chunk| Ok(chunk.to_vec().into()))
            .collect::<Vec<_>>();
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: BTreeMap::from([("content-type".into(), kind.into())]),
                body: Box::pin(futures_util::stream::iter(fragments)),
            })
        })
    }
}

fn catalog<'a>(location: &crate::Location<'a>, kind: &str, id: &str) -> Catalog<'a> {
    location
        .catalog(&[kind], &["remote"], |r| {
            let mut data = row(&r.path);
            if r.path == "/model" {
                data[0]["type"] = json!(kind);
                data[0]["modelID"] = json!(id);
            }
            Ok(envelope(&data))
        })
        .expect("media catalog")
}

fn route<'a>(catalog: &'a Catalog<'a>, settings: &'a Settings, provider: &'a str) -> Route<'a> {
    Language {
        catalog,
        choice: choice(),
        policies: settings.policies(),
        native_provider: provider,
    }
}

fn run(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime")
        .block_on(test);
}

#[test]
fn embedding_checks_provider_api_model_and_account_before_any_request() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let id = "text-embedding-3-small";
    let models = catalog(&scope, "embedding", id);
    let settings = Settings::resolve([]).unwrap();
    let binding = route(&models, &settings, "openai");
    let peer = Peer::json([(
        200,
        json!({"object":"list","model":id,"data":[
        {"index":0,"object":"embedding","embedding":[0.25,0.5]},
        {"index":1,"object":"embedding","embedding":[0.75,0.25]}
    ],"usage":{"prompt_tokens":3,"total_tokens":3}}),
    )]);
    let provider = OpenAi::from_env().api_key("fixture");
    let request = |name: &str| {
        Some(sdk::EmbeddingRequest::new(
            provider.embedding(name),
            ["first", "second"],
        ))
    };
    run(async {
        let wrong = Connection::for_api(client(peer.clone()).unwrap(), &binding, "responses");
        assert!(matches!(
            wrong.embed(&binding, |_| request(id)).await,
            Err(Error::Route)
        ));
        wrong.close().await;
        let conn =
            Connection::for_api(client(peer.clone()).unwrap(), &binding, "openai-embeddings");
        assert!(matches!(
            conn.embed(&binding, |_| request("wrong")).await,
            Err(Error::Route)
        ));
        assert!(matches!(
            conn.decide(&binding, |_| panic!()).await,
            Err(Error::Unavailable)
        ));
        assert!(matches!(
            conn.embed(&binding, |_| None).await,
            Err(Error::Declined)
        ));
        let mut other = route(&models, &settings, "openai");
        other.choice.binding = Binding::Credential("other");
        assert!(matches!(
            conn.embed(&other, |_| panic!()).await,
            Err(Error::Route)
        ));
        assert_eq!(peer.count(), 0);
        let output = conn.embed(&binding, |_| request(id)).await.unwrap();
        assert_eq!(json!(output.embeddings), json!([[0.25, 0.5], [0.75, 0.25]]));
        let revoke = conn.revocation();
        assert!(matches!(
            conn.embed(&binding, |_| {
                revoke.revoke();
                request(id)
            })
            .await,
            Err(Error::Unavailable)
        ));
        assert_eq!(peer.count(), 1);
        conn.close().await;
    });
}

#[test]
fn speech_stream_suppresses_buffered_audio_after_retirement() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let id = "gpt-4o-mini-tts";
    let models = catalog(&scope, "speech", id);
    let settings = Settings::resolve([]).unwrap();
    let binding = route(&models, &settings, "openai");
    let peer = Peer::json([]);
    let events = [
        json!({"type":"speech.audio.delta","audio":"AQID"}),
        json!({"type":"speech.audio.delta","audio":"BAUG"}),
        json!({"type":"speech.audio.done"}),
    ];
    let stream = events.map(|event| format!("data: {event}\n\n")).concat();
    peer.replies
        .lock()
        .unwrap()
        .push_back((200, "text/event-stream", stream.into_bytes()));
    let model = OpenAi::from_env().api_key("fixture").speech(id);
    run(async {
        let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
        let mut stream = conn
            .stream_speech(&binding, |_| {
                Some(sdk::SpeechRequest::new(model, "fixture").voice("coral"))
            })
            .await
            .unwrap();
        let Some(sdk::SpeechEvent::AudioDelta { chunk }) = stream.next().await.unwrap() else {
            panic!("expected the first speech chunk")
        };
        assert_eq!(chunk.as_ref(), &[1, 2, 3]);
        conn.revocation().revoke();
        assert!(matches!(stream.next().await, Err(Error::Unavailable)));
        assert!(stream.next().await.unwrap().is_none());
        assert_eq!(peer.count(), 1);
        conn.close().await;
    });
}

#[test]
fn queued_video_requires_reconciliation_after_restart_and_lost_cancellation() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let spec = preset("byteplus");
    let models = catalog(&scope, spec.kind, spec.model);
    let settings = Settings::resolve([]).unwrap();
    let binding = route(&models, &settings, spec.provider);
    let model = sdk::providers::BytePlus::from_env()
        .api_key("fixture")
        .video(spec.model);
    assert_eq!(model.api().name(), spec.api);
    let done = json!({"id":"job-1","status":"succeeded","content":{"video_url":"https://media.invalid/output.mp4"}});
    let peer = Peer::at(
        Some(&spec),
        [
            (200, json!({"id":"job-1","status":"queued"})),
            (200, json!({"id":"job-1","status":"running"})),
            (0, Value::Null),
            (200, done.clone()),
            (200, done),
        ],
    );
    run(async {
        let connect = || Connection::new(client(peer.clone()).unwrap(), &binding);
        let owner = connect();
        let job = owner
            .start_video("principal/project", &binding, |_| {
                Some(sdk::VideoRequest::new(model.clone(), "demo"))
            })
            .await
            .unwrap();
        let saved = serde_json::to_string(job.ticket()).unwrap();
        assert!(!saved.contains("fixture") && !saved.contains("demo"));
        drop(job);
        owner.close().await;
        let restore = || serde_json::from_str::<Ticket>(&saved).expect("private ticket");
        let conn = connect();
        assert!(matches!(
            conn.resume_job(
                "other",
                &binding,
                restore(),
                model.clone(),
                |_, _, _| panic!()
            ),
            Err(Error::Route)
        ));
        let mut job = conn
            .resume_job(
                "principal/project",
                &binding,
                restore(),
                model,
                |action, ticket, _| action == Action::Resume && ticket.id() == "job-1",
            )
            .unwrap();
        assert!(job.cancel(&binding, |_, _, _| panic!()).await.is_err());
        assert!(job.result(&binding, |_, _, _| panic!()).await.is_err());
        assert_eq!(peer.count(), 1);
        job.status(&binding, |_, _, _| true).await.unwrap();
        assert_eq!(job.stage(), Stage::Running);
        assert_eq!(
            job.cancel(&binding, |_, _, _| false).await,
            Err(Error::Declined)
        );
        assert_eq!(job.stage(), Stage::Running);
        {
            let cancel = std::pin::pin!(job.cancel(&binding, |_, _, _| true));
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            assert!(cancel.poll(&mut context).is_pending());
        }
        assert_eq!(job.stage(), Stage::Unknown);
        assert!(job.cancel(&binding, |_, _, _| panic!()).await.is_err());
        assert_eq!(peer.count(), 3);
        job.status(&binding, |_, _, _| true).await.unwrap();
        let Output::Video(output) = job.result(&binding, |_, _, _| true).await.unwrap() else {
            panic!("video")
        };
        assert_eq!(output.videos.len(), 1);
        assert!(job.cancel(&binding, |_, _, _| panic!()).await.is_err());
        assert_eq!(peer.count(), 5);
        conn.close().await;
    });
}

#[test]
fn svg_accounting_is_independent_of_the_image_token_total() {
    use canonic_agent_kit::opencode::ai::media::images::svg_usage;
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    let provider = OpenAi::from_env().api_key("fixture");
    let mut document: Value =
        serde_json::from_str(include_str!("../support/opencode-svg.json")).unwrap();
    let id = "gpt-image-2";
    let models = catalog(&scope, "image", id);
    let binding = route(&models, &settings, "openai");
    run(async {
        for total in [Some(21), None] {
            let peer = Peer::json([(200, document.clone())]);
            let frame = |kind: &str| {
                json!({"type":kind,"output_format":"svg",
                "b64_json":document["data"][0]["b64_json"]})
            };
            let mut preview = frame("image_generation.partial_image");
            preview["partial_image_index"] = 0.into();
            let body = format!(
                "data: {}\n\ndata: {}\n\n",
                preview,
                frame("image_generation.completed")
            );
            peer.replies
                .lock()
                .unwrap()
                .push_back((200, "text/event-stream", body.into_bytes()));
            let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
            let request = || Some(sdk::ImageRequest::new(provider.image(id), "sample"));
            let mut result = conn.image(&binding, |_| request()).await.unwrap();
            assert_eq!(result.images[0].media_type, "image/svg+xml");
            svg_usage("openai", &document, &mut result.usage).unwrap();
            let usage = result.usage.as_ref().unwrap();
            assert_eq!(usage.total_tokens, total);
            assert_eq!(
                usage.native.as_ref().unwrap()["openai"]["svg_usage"],
                document["svg_usage"]
            );
            assert!(
                svg_usage(
                    "openai",
                    &json!({"svg_usage":{"model":"other"}}),
                    &mut result.usage
                )
                .is_err()
            );
            assert!(
                svg_usage(
                    "openai",
                    &json!({"svg_usage":{"total_tokens":"bad"}}),
                    &mut result.usage
                )
                .is_err()
            );
            let mut stream = conn.stream_image(&binding, |_| request()).await.unwrap();
            let mut count = 0;
            while let Some(event) = stream.next().await.unwrap() {
                if let sdk::ImageEvent::Image { image, .. }
                | sdk::ImageEvent::ImagePartial { image, .. } = event
                {
                    assert_eq!(image.media_type, "image/svg+xml");
                    count += 1;
                }
            }
            assert_eq!(count, 2);
            assert_eq!(peer.count(), 2);
            conn.close().await;
            document.as_object_mut().unwrap().remove("usage");
        }
    });
}

#[test]
fn native_decision_image_and_transcription_preserve_typed_responses() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    let provider = OpenAi::from_env().api_key("fixture");
    let peer = Peer::json([
        (
            200,
            json!({"id":"d1","model":"gpt-6-luna","object":"decision","created_at":10,
            "answers":[{"type":"predicate","name":"ready","probability":0.8}]}),
        ),
        (200, json!({"created":10,"data":[{"b64_json":"AQID"}]})),
        (200, json!({"text":"sample text"})),
    ]);
    run(async {
        let id = "gpt-6-luna";
        let models = catalog(&scope, "decision", id);
        let binding = route(&models, &settings, "openai");
        let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
        let build = |model| {
            Some(sdk::DecisionRequest::new(
                model,
                [sdk::DecisionPart::text("example")],
                [sdk::DecisionQuestion::predicate("ready", "Is this ready?")],
            ))
        };
        assert!(matches!(
            conn.decide(&binding, |_| build(provider.model(id))).await,
            Err(Error::Route)
        ));
        let response = conn
            .decide(&binding, |_| build(provider.decision(id)))
            .await
            .unwrap();
        assert!(
            matches!(&response.answers[..],[sdk::DecisionAnswer::Predicate{name,..}] if name=="ready")
        );
        conn.close().await;

        let id = "gpt-image-2";
        let models = catalog(&scope, "image", id);
        let binding = route(&models, &settings, "openai");
        let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
        let image = conn
            .image(&binding, |_| {
                Some(sdk::ImageRequest::new(provider.image(id), "sample"))
            })
            .await
            .unwrap();
        assert_eq!(image.images.len(), 1);
        conn.close().await;

        let id = "whisper-1";
        let models = catalog(&scope, "transcription", id);
        let binding = route(&models, &settings, "openai");
        let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
        let audio = sdk::MediaAsset::from_bytes(vec![0xff, 0xfb, 0x90, 0x00], "audio/mpeg");
        let response = conn
            .transcription(&binding, |_| {
                Some(sdk::TranscriptionRequest::new(
                    provider.transcription(id),
                    audio,
                ))
            })
            .await
            .unwrap();
        assert_eq!(response.text, "sample text");
        assert_eq!(peer.count(), 3);
        conn.close().await;
    });
}

#[test]
fn a_retired_connection_cannot_reuse_a_running_job() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    let spec = preset("volcengine");
    let models = catalog(&scope, spec.kind, spec.model);
    let binding = route(&models, &settings, spec.provider);
    let model = sdk::providers::Volcengine::from_env()
        .api_key("fixture")
        .video(spec.model);
    assert_eq!(model.api().name(), spec.api);
    let peer = Peer::at(
        Some(&spec),
        [
            (200, json!({"id":"job-2"})),
            (200, json!({"id":"job-2","status":"running"})),
            (200, json!({"id":"job-2","status":"running"})),
            (204, Value::Null),
        ],
    );
    run(async {
        let conn = Connection::new(client(peer.clone()).unwrap(), &binding);
        let mut job = conn
            .start_video("account", &binding, |_| {
                Some(sdk::VideoRequest::new(model.clone(), "sample"))
            })
            .await
            .unwrap();
        let saved = serde_json::to_value(job.ticket()).unwrap();
        job.status(&binding, |_, _, _| true).await.unwrap();
        conn.revocation().revoke();
        assert_eq!(
            job.cancel(&binding, |_, _, _| panic!()).await,
            Err(Error::Unavailable)
        );
        let replacement = Connection::new(client(peer.clone()).unwrap(), &binding);
        let mut other = route(&models, &settings, spec.provider);
        other.choice.binding = Binding::Environment("TEAM_TOKEN");
        let different = Connection::new(client(peer.clone()).unwrap(), &other);
        let ticket = || serde_json::from_value(saved.clone()).expect("ticket");
        assert!(matches!(
            different.resume_job(
                "account",
                &other,
                ticket(),
                model.clone(),
                |_, _, _| panic!()
            ),
            Err(Error::Route)
        ));
        let mut resumed = replacement
            .resume_job("account", &binding, ticket(), model, |_, _, _| true)
            .unwrap();
        assert!(resumed.cancel(&binding, |_, _, _| panic!()).await.is_err());
        assert_eq!(peer.count(), 2);
        resumed.status(&binding, |_, _, _| true).await.unwrap();
        resumed.cancel(&binding, |_, _, _| true).await.unwrap();
        assert_eq!(resumed.stage(), Stage::Cancelled);
        assert!(resumed.cancel(&binding, |_, _, _| panic!()).await.is_err());
        assert_eq!(peer.count(), 4);
        conn.close().await;
        different.close().await;
        replacement.close().await;
    });
}

#[path = "media_presets.rs"]
mod media_presets;
