use canonic_agent_kit::dispatch::t3::links::thread::{
    Listing, Thread, bare, mentions, read, rewrite,
};
use serde_json::json;

fn key(environment: &str, id: &str) -> Thread {
    Thread {
        environment: environment.into(),
        id: id.into(),
    }
}

#[test]
fn list_rows_distinguish_plain_titles_custom_uris_and_hosted_ids() {
    let item = key("office", "review:a/b.1");
    let title = r"Build [result] | C:\src\ ($4) ~preview~ & <ok>";
    let row = Listing::new(&item, title, None).unwrap();
    assert_eq!(
        serde_json::to_value(&row).unwrap(),
        json!({
            "title":title,"link":"t3-thread://v2/office/review:a/b.1"
        })
    );
    let markdown = row.markdown();
    let found = mentions(&markdown);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].label.as_deref(), Some(title));
    assert_eq!(found[0].bytes, 0..markdown.len());
    assert_eq!(found[0].link.id, item.id);
    let hosted = bare(&item, Some("https://demo.example.com:9443")).unwrap();
    assert_eq!(
        hosted,
        "https://demo.example.com:9443/threads/office/review%3Aa%2Fb%2E1"
    );
    assert!(read(&hosted, &[]).is_err());
    let app = ["https://demo.example.com:9443"];
    let parsed = read(&hosted, &app).unwrap();
    assert!(parsed.hosted);
    assert_eq!(parsed.id, item.id);
    for (environment, id) in [
        ("room/1", "step(9)"),
        ("m.1", "phase%3A2."),
        ("home", "qué? #1"),
    ] {
        let original = key(environment, id);
        let dest = bare(&original, None).unwrap();
        assert!(dest.starts_with("https://app.t3.codes/threads/"));
        let matches = mentions(&format!("Check {dest}."));
        assert_eq!(matches.len(), 1);
        assert!(matches[0].link.candidates("elsewhere").eq([original]));
    }
}

#[test]
fn only_unscoped_references_can_fall_back_to_another_environment() {
    let visible = [key("a", "w%3A1"), key("b", "w:1"), key("a", "w:1")];
    let simple = read("t3-thread://v1/w%3A1", &[]).unwrap();
    assert!(simple.resolve("a", &visible) == Some(&visible[0]));
    assert!(simple.resolve("b", &visible) == Some(&visible[1]));
    assert!(simple.resolve("c", &visible[1..]).is_none());
    assert!(simple.resolve("c", &visible[..1]) == Some(&visible[0]));
    let scoped = read("t3-thread://v2/a/w%3A1", &[]).unwrap();
    assert!(scoped.resolve("b", &visible[1..2]).is_none());
    assert!(scoped.resolve("b", &visible[1..]) == Some(&visible[2]));
    let literal = read("https://app.t3.codes/threads/a/w%253A1", &[]).unwrap();
    assert!(literal.resolve("a", &visible[2..]).is_none());
    assert!(literal.resolve("a", &visible) == Some(&visible[0]));
}

#[test]
fn direct_routes_need_a_known_app_and_cannot_name_reserved_pages_or_prefills() {
    let origin = "http://localhost:8089";
    let local = format!("{origin}/env/run%3A1");
    assert_eq!(read(&local, &[origin]).unwrap().id, "run:1");
    assert!(read(&local, &[]).is_err());
    for path in [
        "settings/about",
        "%61pi/check",
        "threads/a/%ZZ",
        "assets/a",
        "draft/a",
        "a/b?prompt=x",
        "a/b#here",
        "a/b/",
        "a/%2e%2e",
        "a/../a/b",
        "a/%0a",
        "a/malformed.",
    ] {
        assert!(read(&format!("{origin}/{path}"), &[origin]).is_err());
    }
    for raw in [
        "t3-thread://v1/",
        "t3-thread://v2/no-id",
        "t3-thread://v2//b",
        "http://localhost:8090/a/b",
        "http://u@localhost:8089/a/b",
        "https://app.t3.codes/a/b",
    ] {
        assert!(read(raw, &[origin]).is_err());
    }
    assert!(bare(&key("env", ".."), None).is_err());
    assert!(bare(&key("env", "ok"), Some(origin)).is_err());
}

#[test]
fn rewrite_preserves_markdown_boundaries_emphasis_and_punctuation() {
    let url = "t3-thread://v2/team/job:a/one.2";
    let text = format!(
        "\u{feff}続き _{url}_ and {url}_\n\n(t3-thread://v1/unit:1), t3-thread://v2/team/job:_dev_:0!\n\n[**Review** now]({url})"
    );
    let items = mentions(&text);
    assert_eq!(
        items.iter().map(|s| s.link.id.as_str()).collect::<Vec<_>>(),
        [
            "job:a/one.2",
            "job:a/one.2_",
            "unit:1",
            "job:_dev_:0",
            "job:a/one.2"
        ]
    );
    assert_eq!(items.last().unwrap().label.as_deref(), Some("Review now"));
    assert_eq!(&text[items[0].bytes.clone()], url);
    let edited = rewrite(&text, |span| {
        (span.link.environment.is_none()).then(|| "pending".into())
    });
    assert_eq!(edited, text.replace("t3-thread://v1/unit:1", "pending"));
    let table =
        "|Row|\n|---|\n|<t3-thread://v1/start> https://app.t3.codes/threads/env/task%2E2。|";
    assert_eq!(
        mentions(table)
            .iter()
            .map(|s| s.link.id.as_str())
            .collect::<Vec<_>>(),
        ["start", "task.2"]
    );
}

#[test]
fn code_images_other_destinations_and_url_fragments_are_not_click_targets() {
    let uri = "t3-thread://v2/a/report";
    let page = "https://app.t3.codes/threads/a/report";
    let text = format!(
        "``{uri}``\n\n> ~~~\n> {uri}\n> ~~~\n\n    {page}\n\n[{uri}](https://example.com)\n\n![{uri}]({uri})\n\nother-{uri} https://example.com/?redirect=({uri})\n\n{page}?q=x {page}/sub {page}?.x {uri}(v2):last {uri}#more {page};&amp;x\n\nin <a href='/x'>{uri}</a> here"
    );
    assert_eq!(mentions(&text).len(), 0);
    assert_eq!(rewrite(&text, |_| Some("oops".to_owned())), text);
}
