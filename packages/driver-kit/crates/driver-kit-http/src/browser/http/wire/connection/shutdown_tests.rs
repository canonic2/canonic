//! Testrun's sockets close when their transport drops, not through agent shutdown.
use super::*;
use std::{
    net::TcpListener,
    sync::{
        Weak,
        atomic::{AtomicUsize, Ordering},
    },
};
use ureq::unversioned::transport::{ShutdownHandle, time};

fn no_nested_connection(_: &ConnectionDetails<'_>) -> Result<Box<dyn Transport>, Error> {
    Err(Error::ConnectionFailed)
}

#[test]
fn plain_connection_registers_no_shutdown_handle_and_closes_on_drop() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let uri: ureq::http::Uri = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    // ureq's default configuration reads proxies from the environment; this
    // fixture must reach its own listener directly on every host.
    let config = ureq::Agent::config_builder().proxy(None).build();
    let resolver = DefaultResolver::default();
    let timeout = NextTimeout {
        after: time::Duration::Exact(Duration::from_secs(5)),
        ..NextTimeout::default()
    };
    let registered = Arc::new(AtomicUsize::new(0));
    let count = registered.clone();
    let details = ConnectionDetails {
        uri: &uri,
        addrs: resolver.resolve(&uri, &config, timeout).unwrap(),
        config: &config,
        request_level: false,
        resolver: &resolver,
        now: time::Instant::now(),
        timeout,
        current_time: Arc::new(time::Instant::now),
        run_connector: Arc::new(no_nested_connection),
        register_shutdown: Arc::new(move |_: Weak<dyn ShutdownHandle>| {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }),
    };

    let transport = ConnectionConnector::new(Trace::default())
        .connect(&details, None)
        .unwrap()
        .expect("a plain connection");
    let (mut peer, _) = listener.accept().unwrap();
    assert_eq!(registered.load(Ordering::SeqCst), 0);

    drop(transport);
    peer.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert_eq!(
        peer.read(&mut [0; 1]).unwrap(),
        0,
        "dropping closes the socket"
    );
}
