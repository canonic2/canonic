#![cfg(feature = "opencode-web")]
use canonic_agent_kit::opencode::{
    definitions::Resource,
    tools::{
        Error,
        web::{Document, Fetch, Format, Limits, Reply},
    },
};
use serde_json::json;
use std::time::Duration;

fn limits() -> Limits {
    Limits {
        redirects: 2,
        bytes: 4096,
        converted: 8000,
        preview: 4096,
    }
}

fn body<'a>(mime: &str, bytes: &'a [u8]) -> Reply<&'a [u8]> {
    Reply::Content {
        status: 200,
        content_type: mime.into(),
        body: bytes,
    }
}

fn document(mime: &str, bytes: &[u8], format: Format) -> Result<Document, Error> {
    Fetch::new("https://example.com/docs", format, Duration::from_secs(30))?.run(
        &limits(),
        |_| true,
        |_| Ok(body(mime, bytes)),
        |_, _| panic!(),
    )
}

#[test]
fn webfetch_controls_protocol_fields_and_budget_before_contact() {
    for invalid in [
        json!({"url":"file:///private"}),
        json!({"url":"https://user:secret@example.com/"}),
        json!({"url":"https://example.com/","timeout":121}),
        json!({"url":"https://example.com/","format":"png"}),
        json!({"url":"https://example.com/","headers":{"authorization":"private"}}),
        json!({"url":"https://example.com/","timeout":0}),
    ] {
        assert!(Fetch::opencode(&invalid, 15).is_err());
    }
    let request = Fetch::opencode(&json!({"url":"https://EXAMPLE.com/a#section"}), 15).unwrap();
    assert_eq!(request.check().action, "webfetch");
    assert_eq!(request.check().remember, Some("https://example.com/*"));
    assert!(matches!(
        request.check().resource,
        Resource::Literal("https://example.com/a")
    ));
}

#[test]
fn redirects_need_fresh_approval_and_never_reuse_a_previous_decision() {
    let input = json!({"url":"https://example.com/docs/start"});
    let mut decisions = Vec::new();
    let mut sent = Vec::new();
    let result = Fetch::opencode(&input, 15).unwrap().run(
        &limits(),
        |check| {
            let Resource::Literal(url) = check.resource else {
                panic!();
            };
            decisions.push(url.to_owned());
            !url.contains("other.example.com")
        },
        |hop| {
            sent.push(hop.url.to_owned());
            Ok(Reply::<&[u8]>::Redirect {
                status: 302,
                location: if sent.len() == 1 {
                    "../target".into()
                } else {
                    "//other.example.com/".into()
                },
            })
        },
        |_, _| panic!(),
    );
    assert!(matches!(result, Err(Error::Target)));
    assert_eq!(
        sent,
        [
            "https://example.com/docs/start",
            "https://example.com/target"
        ]
    );
    assert_eq!(decisions[2], "https://other.example.com/");
    let cycle = Fetch::opencode(&input, 15).unwrap().run(
        &limits(),
        |_| true,
        |_| {
            Ok(Reply::<&[u8]>::Redirect {
                status: 307,
                location: "start#loop".into(),
            })
        },
        |_, _| panic!(),
    );
    assert!(matches!(cycle, Err(Error::Limit)));
}

#[test]
fn formats_separate_html_text_links_and_non_html_bytes() {
    let page = br#"<html><head><title>Hidden</title></head><body><h2>Read &amp; write</h2>
        <script>private()</script><p>See <a href="/guide">Guide</a>.</p>
        <pre><code>if (n &lt; 3) {
  run();
}</code></pre></body></html>"#;
    let markdown = document("text/html; charset=UTF-8", page, Format::Markdown).unwrap();
    assert_eq!(
        markdown.text,
        "## Read & write\nSee [Guide](<https://example.com/guide>).\n```\nif (n < 3) {\n  run();\n}\n```"
    );
    let plain = document("text/html", page, Format::Text).unwrap();
    assert_eq!(
        plain.text,
        "Read & write\nSee Guide.\nif (n < 3) {\n  run();\n}"
    );
    assert_eq!(
        document("text/html", page, Format::Html)
            .unwrap()
            .text
            .as_bytes(),
        page
    );
    let raw = b"{\"a\":\"<p>data</p>\"}";
    assert_eq!(
        document("application/problem+json", raw, Format::Markdown)
            .unwrap()
            .text
            .as_bytes(),
        raw
    );
}

#[test]
fn binary_oversized_and_unsupported_encodings_do_not_reach_storage() {
    for (mime, content) in [
        ("image/png", b"png".as_slice()),
        ("text/plain", b"x\0y"),
        ("text/plain", b"\xff"),
        ("application/octet-stream", b"text"),
        ("text/html;charset=utf-16", b"html"),
    ] {
        assert!(matches!(
            document(mime, content, Format::Text),
            Err(Error::Binary)
        ));
    }
    assert!(matches!(
        document("text/plain", &vec![b'a'; 4097], Format::Text),
        Err(Error::Limit)
    ));
    let mut budget = limits();
    budget.converted = 5;
    let request = Fetch::opencode(&json!({"url":"https://example.com/"}), 10).unwrap();
    let result = request.run(
        &budget,
        |_| true,
        |_| Ok(body("text/html", b"<a href='/'>a</a>")),
        |_, _| panic!(),
    );
    assert!(matches!(result, Err(Error::Limit)));
}

#[test]
fn shortening_preserves_utf8_and_requires_retaining_the_complete_document() {
    let budget = Limits {
        preview: 4,
        ..limits()
    };
    let input = json!({"url":"https://example.com/a"});
    let send = |_: canonic_agent_kit::opencode::tools::web::Hop<'_>| {
        Ok(body("text/plain", "abcédef".as_bytes()))
    };
    let request = Fetch::opencode(&input, 15).unwrap();
    let doc = request
        .run(
            &budget,
            |_| true,
            send,
            |url, full| {
                assert_eq!(url, "https://example.com/a");
                assert_eq!(full, "abcédef");
                Ok("managed-reference".into())
            },
        )
        .unwrap();
    assert_eq!(doc.text, "abc");
    assert_eq!(doc.retained.as_deref(), Some("managed-reference"));
    let request = Fetch::opencode(&input, 15).unwrap();
    assert!(matches!(
        request.run(&budget, |_| true, send, |_, _| Err(Error::Backend)),
        Err(Error::Backend)
    ));
}
