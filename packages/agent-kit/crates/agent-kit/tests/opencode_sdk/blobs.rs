use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::blob::Record;
use serde_json::Value;

const DATA: &[u8] = &[0, 251, 2, 0];

async fn upload(client: &mut Host, session: &str) -> Record {
    let args = json!({"sessionID":session,"name":"sample.bin"});
    let ticket = client
        .start(
            Target::Operation("experimental.blob.create"),
            Input::Bytes {
                object: &args,
                field: "payload",
                data: DATA,
            },
            &Headers::new(),
        )
        .await
        .unwrap();
    let Poll::Complete(Output::Json(metadata)) = result(client, &ticket).await else {
        panic!("missing upload receipt")
    };
    Record::uploaded(metadata, DATA.len(), Some(session)).expect("upload receipt")
}

async fn verify(client: &mut Host, record: &Record) {
    let key = record.key();
    let metadata = read(client, "experimental.blob.get", &key).await;
    assert!(record.info() == &metadata, "metadata read");
    assert!(
        offline_call(client, "experimental.blob.content", &key).await
            == Output::Bytes(DATA.to_vec()),
        "content read"
    );
}

async fn remove(client: &mut Host, record: Record) {
    assert!(
        offline_call(client, "experimental.blob.remove", &record.key()).await == Output::Undefined,
        "removal"
    );
}

pub(super) async fn compare(client: &mut Host, location: &Value) {
    let session = read(client, "session.create", &json!({"location":location})).await;
    let id = session["id"].as_str().unwrap();
    let mut first = upload(client, id).await;
    let second = upload(client, id).await;
    assert!(first.key() != second.key(), "distinct records");
    let args = first
        .edit(json!({"name":"edited.bin","metadata":{"label":"example"}}))
        .unwrap();
    first
        .refresh(read(client, "experimental.blob.update", &args).await)
        .unwrap();
    assert!(first.info()["name"] == "edited.bin" && first.info()["metadata"]["label"] == "example");
    let mut input = json!({"sessionID":id,"limit":1});
    let mut records = vec![first.info(), second.info()];
    for _ in 0..2 {
        let page = read(client, "experimental.blob.list", &input).await;
        let data = page["data"].as_array().unwrap();
        assert_eq!(data.len(), 1);
        let at = records
            .iter()
            .position(|entry| *entry == &data[0])
            .expect("each record once");
        records.remove(at);
        input = json!({"cursor":page["cursor"]["next"].as_str().unwrap(),"limit":1});
    }
    let page = read(client, "experimental.blob.list", &input).await;
    assert!(page["data"].as_array().unwrap().is_empty());
    verify(client, &first).await;
    remove(client, first).await;
    verify(client, &second).await;
    remove(client, second).await;
    let page = read(client, "experimental.blob.list", &json!({"sessionID":id})).await;
    assert!(page["data"].as_array().unwrap().is_empty());
}
