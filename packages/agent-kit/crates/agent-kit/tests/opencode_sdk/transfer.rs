use super::*;
use canonic_agent_kit::opencode::api::session::transcript::{Disclosure, Kind, Transcript};
use serde_json::Value;

async fn export(host: &mut Host, session: &str, sanitize: bool) -> Transcript {
    let input = json!({"sessionID":session,"sanitize":sanitize});
    let Output::Json(data) = offline_call(host, "experimental.session.export", &input).await else {
        panic!("missing exported data")
    };
    let transcript = Transcript::new(data).expect("projected transfer");
    assert!(transcript.data()["info"]["id"] == session);
    transcript
}

fn text(transcript: &Transcript) -> String {
    transcript
        .markdown(16384, |part| match part.kind {
            Kind::Assistant | Kind::User => Disclosure::Include,
            _ => Disclosure::Omit,
        })
        .expect("private Markdown projection")
}

pub(super) async fn compare(
    original: &mut Host,
    session: &str,
    destination: &mut Host,
    directory: &Path,
) {
    let clean = export(original, session, true).await;
    let hidden = text(&clean);
    assert!(!hidden.contains("fixture question") && !hidden.contains("offline answer"));
    assert!(clean.data()["info"]["location"]["directory"] != json!(directory));
    let full = export(original, session, false).await;
    let visible = text(&full);
    assert!(visible.contains("fixture question") && visible.contains("offline answer"));
    assert!(!visible.contains(directory.to_str().unwrap()));
    let ids = |t: &Transcript| -> Vec<Value> {
        t.data()["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["id"].clone())
            .collect()
    };
    assert!(ids(&full) == ids(&clean));
    let mut input = full.data().clone();
    input["location"] = json!({"directory":directory});
    let Output::Json(saved) =
        offline_call(destination, "experimental.session.import", &input).await
    else {
        panic!("missing imported session")
    };
    assert!(saved["id"] == session && saved["location"] == input["location"]);
    let duplicate = destination
        .start(
            Target::Operation("experimental.session.import"),
            Input::Json(&input),
            &Headers::new(),
        )
        .await
        .unwrap();
    assert!(result(destination, &duplicate).await == Poll::Failed);
    let recovered = export(destination, session, false).await;
    assert!(text(&recovered) == visible && ids(&recovered) == ids(&full));
}
