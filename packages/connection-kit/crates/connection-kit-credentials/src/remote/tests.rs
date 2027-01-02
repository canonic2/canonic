use super::*;
use crate::{Credential, Delivery, Mediator};
use canonic_connection_kit_providers::Host;
use std::{net::TcpListener, thread, time::Duration};

#[cfg(target_os = "macos")]
mod isolation;

#[test]
fn outcome_rejects_extra_data_and_truncation() {
    assert_eq!(
        read_outcome(&mut &[2][..]).expect("outcome"),
        Outcome::SignedIn
    );
    assert!(read_outcome(&mut &[2, 1][..]).is_err());
    assert!(read_outcome(&mut &[][..]).is_err());
}

struct Empty;
impl Host for Empty {}

fn identity() -> Identity {
    let pair =
        rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).expect("test certificate");
    Identity {
        chain: vec![pair.cert.der().clone()],
        key: rustls::pki_types::PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der()).into(),
    }
}

fn fixture() -> Broker {
    let mut broker = Broker::new(Arc::new(Empty));
    broker
        .bind(
            "staff",
            Credential::Mediated {
                provider: Mediator::Roboform,
            },
            Use::SignIn {
                origin: "https://example.com".into(),
            },
        )
        .expect("bind");
    broker
}

fn exchange(
    approval: Approval,
    client: Identity,
    driver: impl FnOnce(Grant, &str, Instant) -> Outcome + Send + 'static,
) -> (Result<Outcome, Unavailable>, Result<Outcome, Unavailable>) {
    let server = identity();
    let root = server.chain[0].clone();
    let deadline = approval.grant.expires;
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let addr = listener.local_addr().expect("address");
    let worker = thread::spawn(move || {
        let (socket, _) = listener.accept().expect("connection");
        approval.serve(socket, server, deadline, driver)
    });
    let result = request(
        TcpStream::connect(addr).expect("socket"),
        ServerName::try_from("localhost").expect("name"),
        root,
        client,
        deadline,
    );
    (result, worker.join().expect("worker"))
}

fn peer(identity: &Identity) -> Client {
    let leaf = identity.chain[0].clone();
    Client {
        root: leaf.clone(),
        leaf,
    }
}

fn approve(broker: &Broker, client: Client) -> Approval {
    broker
        .approve_sign_in(
            "staff",
            "qa",
            "https://example.com",
            Instant::now() + Duration::from_secs(30),
            client,
        )
        .expect("approval")
}

#[test]
fn revoked_approval_never_reads_or_delivers_a_credential() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Store(AtomicUsize);
    impl Host for Store {
        fn home(&self, _: &str) -> Option<std::path::PathBuf> {
            self.0.fetch_add(1, Ordering::SeqCst);
            None
        }
    }
    let host = Arc::new(Store(AtomicUsize::new(0)));
    let mut broker = Broker::new(host.clone());
    let login: Credential = serde_json::from_value(serde_json::json!({
        "type":"login", "password":{ "kind":"1password-cli", "account":"test",
            "reference":"op://work/app/field", "executable":"/synthetic/op" }
    }))
    .expect("login");
    broker
        .bind(
            "staff",
            login,
            Use::SignIn {
                origin: "https://example.com".to_owned(),
            },
        )
        .expect("bind");
    let client = identity();
    let approval = approve(&broker, peer(&client));
    broker.revoke("staff");
    let (result, served) = exchange(approval, client, |_, _, _| panic!("revoked driver"));
    assert_eq!(result.expect("reply"), Outcome::Denied);
    assert_eq!(served.expect("reply"), Outcome::Denied);
    assert_eq!(host.0.load(Ordering::SeqCst), 0);
}

#[test]
fn revocation_in_driver_withholds_success() {
    let broker = fixture();
    let client = identity();
    let (result, served) = exchange(approve(&broker, peer(&client)), client, |grant, _, _| {
        grant.revoke();
        Outcome::SignedIn
    });
    assert_eq!(result.expect("reply"), Outcome::Denied);
    assert_eq!(served.expect("reply"), Outcome::Denied);
}

#[test]
fn remote_approval_pins_client_and_destination_before_driver_access() {
    let broker = fixture();
    let client = identity();
    assert!(
        broker
            .approve_sign_in(
                "staff",
                "qa",
                "https://other.example.com",
                Instant::now() + Duration::from_secs(30),
                peer(&client)
            )
            .is_err()
    );
    let mut wrong = peer(&client);
    wrong.leaf = identity().chain[0].clone();
    let (result, served) = exchange(approve(&broker, wrong), client, |_, _, _| {
        panic!("wrong peer")
    });
    assert!(served.is_err());
    assert!(result.is_err());
}

#[test]
fn approved_peer_receives_only_status_and_driver_clones_are_revoked() {
    let broker = fixture();
    let client = identity();
    let approval = approve(&broker, peer(&client));
    let copy = approval.grant.clone();
    let (result, served) = exchange(approval, client, |grant, actor, expires| {
        assert_eq!(actor, "qa");
        grant
            .dispatch(actor, grant.purpose(), expires, |operation| {
                assert!(matches!(operation, Delivery::Mediated(Mediator::Roboform)));
                Outcome::AwaitingUser
            })
            .expect("trusted driver")
    });
    assert!(copy.check("qa", copy.purpose()).is_err());
    assert_eq!(served.expect("server"), Outcome::AwaitingUser);
    assert_eq!(result.expect("client"), Outcome::AwaitingUser);
}
