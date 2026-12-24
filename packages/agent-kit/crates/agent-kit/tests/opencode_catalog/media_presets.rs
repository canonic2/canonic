use super::{
    Api, Connection, Output, Peer, Settings, Stage, catalog, client, json, location, preset, route,
    run, schema, sdk,
};
use sdk::providers;

#[test]
fn audio_adapters_preserve_transcripts_and_their_distinct_auth_schemes() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    run(async {
        for name in ["deepgram", "elevenlabs"] {
            let spec = preset(name);
            let models = catalog(&scope, spec.kind, spec.model);
            let binding = route(&models, &settings, spec.provider);
            let (model, reply) = if name == "deepgram" {
                (
                    providers::Deepgram::from_env()
                        .api_key("fixture")
                        .transcription(spec.model),
                    json!({"results":{"channels":[{"alternatives":[{"transcript":"sample text","confidence":1,"words":[]}]}]}}),
                )
            } else {
                (
                    providers::ElevenLabs::from_env()
                        .api_key("fixture")
                        .transcription(spec.model),
                    json!({"language_code":"eng","language_probability":1,"text":"sample text","words":[]}),
                )
            };
            let peer = Peer::at(Some(&spec), [(200, reply)]);
            let conn = Connection::for_api(client(peer.clone()).unwrap(), &binding, spec.api);
            let audio = sdk::MediaAsset::from_bytes(vec![0xff, 0xfb, 0x90, 0x00], "audio/mpeg");
            let result = conn
                .transcription(&binding, |_| {
                    Some(sdk::TranscriptionRequest::new(model, audio))
                })
                .await
                .unwrap();
            assert_eq!(result.text, "sample text");
            assert_eq!(peer.count(), 1);
            conn.close().await;
        }
    });
}

#[test]
fn assemblyai_reconciles_a_remote_audio_job_without_uploading_or_fetching_it() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    let spec = preset("assemblyai");
    let models = catalog(&scope, spec.kind, spec.model);
    let binding = route(&models, &settings, spec.provider);
    let model = providers::AssemblyAi::from_env()
        .api_key("fixture")
        .transcription(spec.model);
    let audio = sdk::MediaAsset::from_url("https://media.invalid/fixture.wav");
    let done = json!({"id":"job-1","status":"completed","text":"sample text"});
    let peer = Peer::at(
        Some(&spec),
        [
            (200, json!({"id":"job-1","status":"queued"})),
            (200, json!({"id":"job-1","status":"processing"})),
            (200, done.clone()),
            (200, done),
        ],
    );
    run(async {
        let conn = Connection::for_api(client(peer.clone()).unwrap(), &binding, spec.api);
        let mut job = conn
            .start_transcription("principal", &binding, |_| {
                Some(sdk::TranscriptionRequest::new(model, audio))
            })
            .await
            .unwrap();
        assert_eq!(job.ticket().id(), "job-1");
        job.status(&binding, |_, _, _| true).await.unwrap();
        assert_eq!(job.stage(), Stage::Running);
        assert!(job.cancel(&binding, |_, _, _| true).await.is_err());
        assert_eq!(peer.count(), 2);
        job.status(&binding, |_, _, _| true).await.unwrap();
        let Output::Transcription(result) = job.result(&binding, |_, _, _| true).await.unwrap()
        else {
            panic!("transcript expected")
        };
        assert_eq!(result.text, "sample text");
        assert_eq!(peer.count(), 4);
        conn.close().await;
    });
}

#[test]
fn cartesia_voice_and_typesafe_predicate_return_typed_results() {
    let doc = schema();
    let api = Api::discover(&doc).unwrap();
    let scope = location(&api);
    let settings = Settings::resolve([]).unwrap();
    run(async {
        let spec = preset("cartesia");
        let models = catalog(&scope, spec.kind, spec.model);
        let binding = route(&models, &settings, spec.provider);
        let model = providers::Cartesia::from_env()
            .api_key("fixture")
            .speech(spec.model);
        let peer = Peer::at(Some(&spec), []);
        peer.replies
            .lock()
            .unwrap()
            .push_back((200, "audio/mpeg", vec![1, 3, 2]));
        let conn = Connection::for_api(client(peer.clone()).unwrap(), &binding, spec.api);
        let response = conn
            .speech(&binding, |_| {
                Some(sdk::SpeechRequest::new(model, "sample").voice("sample"))
            })
            .await
            .unwrap();
        assert!(
            matches!(response.audio.source,sdk::MediaSource::Bytes{data} if data.as_ref()==[1,3,2])
        );
        assert_eq!(peer.count(), 1);
        conn.close().await;

        let spec = preset("typesafeAI");
        let models = catalog(&scope, spec.kind, spec.model);
        let binding = route(&models, &settings, spec.provider);
        let model = providers::TypeSafeAi::from_env()
            .api_key("fixture")
            .decision(spec.model);
        let peer = Peer::at(
            Some(&spec),
            [(
                200,
                json!({"model":spec.model,"answers":{"ready":{"type":"noul","noul":0.8}}}),
            )],
        );
        let conn = Connection::for_api(client(peer.clone()).unwrap(), &binding, spec.api);
        let response = conn
            .decide(&binding, |_| {
                Some(sdk::DecisionRequest::new(
                    model,
                    [sdk::DecisionPart::text("example")],
                    [sdk::DecisionQuestion::predicate("ready", "Is this ready?")],
                ))
            })
            .await
            .unwrap();
        let [
            sdk::DecisionAnswer::Predicate {
                name, probability, ..
            },
        ] = &response.answers[..]
        else {
            panic!("expected one predicate answer")
        };
        assert_eq!(name, "ready");
        assert!((probability - 0.8).abs() < 1e-6);
        assert_eq!(peer.count(), 1);
        conn.close().await;
    });
}
