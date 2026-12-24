use super::*;
use canonic_agent_kit::opencode::tools::execute::files::{Backend, Download};
use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

struct Reader {
    bytes: Cursor<Vec<u8>>,
    interrupt: bool,
    closed: Arc<AtomicUsize>,
}

impl Read for Reader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.interrupt && self.bytes.position() > 0 {
            return Err(io::ErrorKind::ConnectionReset.into());
        }
        let count = buf.len().min(3000);
        self.bytes.read(&mut buf[..count])
    }
}
impl Drop for Reader {
    fn drop(&mut self) {
        self.closed.fetch_add(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Client {
    fs: storage::Memory,
    closed: Arc<AtomicUsize>,
    incoming: Option<Download>,
}

impl Host for Client {
    fn files(&mut self) -> Option<&mut dyn Backend> {
        Some(&mut self.fs)
    }

    fn approve(&mut self, review: Review<'_>) -> bool {
        match review {
            Review::Execute { .. } => true,
            Review::Nested(Call::Fetch { url, .. }) => url.starts_with("https://example.com/"),
            Review::Nested(_) => false,
        }
    }

    fn dispatch(
        &mut self,
        calls: &[Call<'_>],
        _: Instant,
        _: &Cancel,
    ) -> Result<Vec<Reply>, Error> {
        let mut replies = Vec::new();
        for call in calls {
            let Call::Fetch { url, .. } = call else {
                return Err(Error::Input);
            };
            if let Some(download) = self.incoming.take() {
                assert_eq!(&download.url, url);
                replies.push(Reply::Download(download));
                continue;
            }
            let data = if url.ends_with("/json") {
                br#"{"a":42}"#.to_vec()
            } else {
                vec![255; 100_000]
            };
            let reader = Reader {
                bytes: Cursor::new(data),
                interrupt: url.ends_with("/interrupt"),
                closed: self.closed.clone(),
            };
            replies.push(Reply::Download(Download {
                url: url.clone(),
                redirected: false,
                status: 200,
                headers: BTreeMap::from([(
                    "Content-Type".to_owned(),
                    "application/octet-stream".to_owned(),
                )]),
                reader: Box::new(reader),
                limit: if url.ends_with("/excess") {
                    99_999
                } else {
                    100_000
                },
            }));
        }
        Ok(replies)
    }
}

#[test]
fn the_promised_length_cannot_exceed_the_original_budget() {
    let response = Download {
        url: "https://example.com/asset".into(),
        redirected: false,
        status: 200,
        headers: BTreeMap::new(),
        reader: Box::new(io::empty()),
        limit: 0,
    };
    assert!(matches!(response.require_length(1), Err(Error::Limit)));
}

#[test]
fn a_short_loopback_body_cannot_replace_a_saved_file_and_a_new_request_can_retry() {
    let mut host = Client::default();
    host.fs.data.insert("saved".into(), b"previous".to_vec());
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let code = r"
        const body = await fetch('https://example.com/asset')
        try { return await file('saved').write(body) } catch { return 'failed' }
    ";
    for bytes in [b"abc".as_slice(), b"abcdefg", b"abcdef"] {
        let reader = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let (mut peer, origin) = listener.accept().unwrap();
        assert_eq!(origin, reader.local_addr().unwrap());
        peer.write_all(bytes).unwrap();
        peer.shutdown(Shutdown::Write).unwrap();
        let response = Download {
            url: "https://example.com/asset".into(),
            redirected: false,
            status: 200,
            headers: BTreeMap::new(),
            reader: Box::new(reader),
            limit: 10,
        };
        host.incoming = Some(response.require_length(6).unwrap());
        let result = catalog(true)
            .run(code, &limits(), &Cancel::default(), &mut host)
            .unwrap();
        if bytes.len() == 6 {
            assert_eq!(result, json!(6));
            assert_eq!(host.fs.data["saved"], b"abcdef");
        } else {
            assert_eq!(result, json!("failed"));
            assert_eq!(host.fs.data["saved"], b"previous");
        }
    }
}

#[test]
fn direct_response_transfer_consumes_once_without_materializing_the_payload() {
    let mut host = Client::default();
    let code = r"
        const response = await fetch('https://example.com/large')
        const out = file('out')
        await out.write('start')
        const size = await out.append(response)
        const repeated = await response.bytes().then(() => false, () => true)
        return [size, response.bodyUsed, repeated, response.headers.get('content-type'),
                [...await out.slice(-2).bytes()]]
    ";
    let result = catalog(true)
        .run(code, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(
        result,
        json!([100_000, true, true, "application/octet-stream", [255, 255]])
    );
    assert_eq!(host.fs.data["out"].len(), 100_005);
    assert!(host.fs.data["out"].starts_with(b"start"));
    assert_eq!(host.closed.load(Ordering::SeqCst), 1);
}

#[test]
fn an_interrupted_or_oversized_transfer_never_replaces_the_destination() {
    let mut host = Client::default();
    host.fs.data.insert("saved".into(), b"previous".to_vec());
    let code = r"
        const failures = []
        for (const name of ['interrupt','excess']) {
          const body = await fetch('https://example.com/' + name)
          try { await file('saved').write(body) } catch { failures.push(body.bodyUsed) }
        }
        const denied = await fetch('https://example.com/large')
        try { await file('denied').write(denied) } catch { failures.push(denied.bodyUsed) }
        return failures
    ";
    let result = catalog(true)
        .run(code, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(result, json!([true, true, true]));
    assert_eq!(host.fs.data["saved"], b"previous");
    assert_eq!(host.closed.load(Ordering::SeqCst), 3);
}

#[test]
fn file_limit_rejects_a_whole_read_but_allows_a_slice_or_a_streaming_copy() {
    let mut host = Client::default();
    host.fs.limit = Some(3);
    host.fs.data.insert("source".into(), b"sample".to_vec());
    let code = r"
        const f = file('source')
        const rejected = await f.text().then(() => false, () => true)
        return [rejected, await f.slice(-3).text(), await file('copy').write(f)]
    ";
    let result = catalog(false)
        .run(code, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(result, json!([true, "ple", 6]));
    assert_eq!(host.fs.data["copy"], b"sample");
}

#[test]
fn reader_lock_cancellation_and_invocation_exit_release_each_body() {
    let mut host = Client::default();
    let code = r"
        const streamed = await fetch('https://example.com/large')
        const reader = streamed.body.getReader()
        const locked = await streamed.text().then(() => false, () => true)
        const {value} = await reader.read()
        reader.releaseLock()
        await streamed.body.cancel()
        const small = await fetch('https://example.com/json')
        await fetch('https://example.com/unused')
        return [locked, value.length, value[0], streamed.bodyUsed, await small.json()]
    ";
    let result = catalog(true)
        .run(code, &limits(), &Cancel::default(), &mut host)
        .unwrap();
    assert_eq!(result, json!([true,3000,255,true,{"a":42}]));
    assert_eq!(host.closed.load(Ordering::SeqCst), 3);
}
