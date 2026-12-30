use super::{
    inventory::{apply, read},
    *,
};
use canonic_agent_kit::opencode::{
    api::{
        media::Media as Verified,
        session::{
            Action,
            assets::{AssetList, AssetPage, Assets},
        },
    },
    attachments::Attachment,
};
use serde_json::Value;

const IMAGE: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
const DOCUMENT: &str = "data:application/pdf;base64,JVBERi0xLjQKJSVFT0YK";

async fn next(host: &mut Host, list: &mut AssetList<'_>) -> AssetPage {
    let reply = read(
        host,
        "experimental.session.asset",
        list.input().unwrap().unwrap(),
    )
    .await;
    let result = list.accept(reply).unwrap();
    let totals = result.counts.as_ref().unwrap();
    assert!(totals["image"] == 1 && totals["document"] == 1);
    result
}

pub(super) async fn compare(host: &mut Host, location: &Value) {
    let info = read(host, "session.create", &json!({"location":location})).await;
    let session = info["id"].as_str().unwrap();
    let picture = json!({"uri":IMAGE,"name":"sample.png"});
    let document = json!({"uri":DOCUMENT,"name":"note.pdf"});
    for item in [&picture, &document] {
        let input = Attachment::admit(item, 4096, |_, _| panic!("inline")).unwrap();
        assert_eq!(input.metadata()["name"], item["name"]);
    }
    let input = json!({"sessionID":session,"text":"asset fixture question","files":[picture,document,picture]});
    offline_call(host, "session.prompt", &input).await;
    apply(host, session, Action::Wait).await;
    let fresh = read(host, "session.get", &json!({"sessionID":session})).await;
    assert_eq!(fresh["outcome"], "succeeded");

    let filter = |types| Assets {
        types,
        source: Some("user"),
        order: Some("desc"),
        counts: true,
        limit: Some(1),
        distinct: true,
        ..Assets::default()
    };
    let mut list = filter(&[]).start(session, 2).unwrap();
    let first = next(host, &mut list).await;
    let other = next(host, &mut list).await;
    assert!(list.input().unwrap().is_none());
    let document = &first.assets[0];
    assert_eq!(document["type"], "document");
    assert_eq!(document["name"], "note.pdf");
    assert_eq!(other.assets[0]["type"], "image");
    assert_eq!(document["messageID"], other.assets[0]["messageID"]);

    let mut images = filter(&["image"]).start(session, 1).unwrap();
    let filtered = next(host, &mut images).await;
    assert_eq!(filtered.assets[0]["id"], other.assets[0]["id"]);
    assert!(images.input().unwrap().is_none());

    let digest = Verified::asset_hash(document).unwrap();
    let target = json!({"hash":digest});
    let Output::Bytes(bytes) = offline_call(host, "experimental.media.get", &target).await else {
        panic!("media bytes")
    };
    let media = Verified::verify(digest, bytes).unwrap();
    assert!(media.bytes().starts_with(b"%PDF-1.4\n%%EOF\n"));
    assert!(media.serve(digest, |_| false, &["*"]).is_err());
}
