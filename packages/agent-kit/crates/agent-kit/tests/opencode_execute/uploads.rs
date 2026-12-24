use super::*;
use canonic_agent_kit::opencode::tools::execute::{
    files::{Backend, Context, Hop, Transport},
    local::{Api, Request, Response},
};
use std::{collections::BTreeMap, io::Read, path::Path};

type Sent = (String, Vec<u8>, BTreeMap<String, String>);

#[derive(Default)]
struct Server {
    fs: storage::Memory,
    reviewed: Vec<String>,
    requests: Vec<Sent>,
    local: Vec<String>,
}

impl Host for Server {
    fn local_api(&mut self) -> Option<&mut dyn Api> {
        Some(self)
    }
    fn files(&mut self) -> Option<&mut dyn Backend> {
        Some(&mut self.fs)
    }
    fn uploads(&mut self) -> Option<&mut dyn Transport> {
        Some(self)
    }
    fn approve(&mut self, review: Review<'_>) -> bool {
        match review {
            Review::Execute { .. } => true,
            Review::Nested(Call::Fetch { url, init }) => {
                assert_eq!(init["redirect"], "manual");
                self.reviewed.push(url.to_owned());
                !url.ends_with("/deny")
            }
            Review::Nested(Call::Tool { .. }) => false,
        }
    }
    fn dispatch(&mut self, _: &[Call<'_>], _: Instant, _: &Cancel) -> Result<Vec<Reply>, Error> {
        panic!("file bodies must stay on the reviewed upload route")
    }
}

impl Transport for Server {
    fn media_type(&self, _: &str) -> String {
        "text/plain".into()
    }

    fn send(&mut self, hop: Hop<'_>, context: Context<'_>) -> Result<Response, Error> {
        let mut bytes = Vec::new();
        if let Some((handle, body)) = hop.source {
            assert_eq!(handle.path(), "src");
            assert_eq!(hop.headers["content-length"], body.remaining().to_string());
            body.read_to_end(&mut bytes).map_err(|_| Error::Backend)?;
        }
        self.requests
            .push((hop.method.to_owned(), bytes, hop.headers.clone()));
        let (status, to) = match hop.url {
            "https://a.example/first" => (307, "https://b.example/next"),
            "https://b.example/next" => (308, "/again"),
            "https://b.example/again" => (303, "/done"),
            "https://a.example/refuse" => (307, "/deny"),
            "https://a.example/stop" => {
                context.cancel.stop();
                (307, "/later")
            }
            _ => (200, ""),
        };
        Ok(Response {
            status,
            headers: BTreeMap::from([("Location".into(), to.into())]),
            body: "done".into(),
        })
    }
}

impl Api for Server {
    fn directory(&mut self, _: &Path) -> bool {
        false
    }
    fn approve(&mut self, request: &Request) -> bool {
        request.method() == "POST" && request.target() == "/api/session"
    }
    fn dispatch(&mut self, request: &Request, _: Instant, _: &Cancel) -> Result<Response, Error> {
        self.local
            .push(request.body().ok_or(Error::Input)?.to_owned());
        Ok(Response {
            status: 200,
            headers: BTreeMap::new(),
            body: "local".to_owned(),
        })
    }
}

#[test]
fn redirects_reopen_the_selection_clear_private_headers_and_drop_the_body_on_get() {
    let mut host = Server::default();
    host.fs.data.insert("src".into(), b"0123456789".to_vec());
    let script = r"
        const result = await fetch('https://a.example/first#fragment', {
          method: 'POST', headers: { 'x-test': 'local' }, body: file('src').slice(3, -2)
        })
        return [result.url, result.redirected, await result.text()]
    ";
    let result = catalog(true)
        .run(script, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(result, json!(["https://b.example/done", true, "done"]));
    assert_eq!(
        host.reviewed,
        [
            "https://a.example/first",
            "https://b.example/next",
            "https://b.example/again",
            "https://b.example/done"
        ]
    );
    assert_eq!(host.fs.checks.len(), 3);
    assert_eq!(host.requests.len(), 4);
    for (i, (method, bytes, headers)) in host.requests.iter().enumerate() {
        assert_eq!(headers.contains_key("x-test"), i == 0);
        if i == 3 {
            assert_eq!(method, "GET");
            assert_eq!(bytes, &Vec::<u8>::new());
            assert_eq!(headers, &BTreeMap::new());
        } else {
            assert_eq!(method, "POST");
            assert_eq!(bytes, b"34567");
            assert_eq!(headers["content-type"], "text/plain");
        }
    }
}

#[test]
fn refusal_and_manual_redirects_end_the_transfer_and_cancellation_is_final() {
    let mut host = Server::default();
    host.fs.data.insert("src".into(), b"sample".to_vec());
    let engine = catalog(true);
    let script = r"
        const send = (redirect, name = 'src') => fetch('https://a.example/refuse',
            { method:'PUT', redirect, body: file(name) }).then(x=>x.status,()=>0)
        return [await send('manual'), await send('error'), await send('follow'),await send('follow','denied')]
    ";
    assert_eq!(
        engine
            .run(script, &limits(), &Cancel::default(), &mut host)
            .unwrap(),
        json!([307, 0, 0, 0])
    );
    assert_eq!(host.requests.len(), 3);
    assert!(host.reviewed.iter().any(|url| url.ends_with("/deny")));
    let cancel = "return fetch('https://a.example/stop',{method:'PATCH',body:file('src')})";
    assert!(matches!(
        engine.run(cancel, &limits(), &Cancel::default(), &mut host),
        Err(Error::Limit)
    ));
    assert_eq!(host.requests.len(), 4);
}

#[test]
fn local_upload_inspects_the_actual_json_and_never_enables_http() {
    let mut host = Server::default();
    host.fs
        .data
        .insert("allowed".into(), br#"{"title":"work"}"#.to_vec());
    host.fs
        .data
        .insert("forbidden".into(), br#"{"permissions":[]}"#.to_vec());
    let script = r"
        const send = (path, url = 'opencode:///api/session') =>
          fetch(url, { method:'POST',body:file(path) }).then(r=>r.text(),()=>'denied')
        return [await send('allowed'),await send('forbidden'),await send('allowed','https://a.example/first')]
    ";
    let result = catalog(false)
        .run(script, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(result, json!(["local", "denied", "denied"]));
    assert_eq!(host.local, [r#"{"title":"work"}"#]);
    assert_eq!(host.fs.checks.len(), 2);
    assert_eq!(host.requests, Vec::<Sent>::new());
}
