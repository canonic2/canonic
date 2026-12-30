use super::{inventory::read, *};
use canonic_agent_kit::opencode::api::{
    events::Event,
    spaces::{self, Change, Follow, Replica, Sync, Transaction},
};

async fn write(host: &mut Host, changes: &[Change<'_>]) -> Vec<spaces::Receipt> {
    let plan = Transaction::prepare(changes).unwrap();
    let receipt = read(host, "experimental.space.write", plan.input()).await;
    plan.confirm(receipt).unwrap()
}

async fn sync(host: &mut Host, replicas: &mut [Replica]) -> usize {
    let mut pending = Some(Sync::begin(replicas, 4).unwrap());
    let mut requests = 0;
    while let Some(page) = pending {
        requests += 1;
        let reply = read(host, "experimental.space.sync", page.input()).await;
        pending = page.accept(reply).unwrap();
    }
    requests
}

fn change<'a>(space: &'a str, key: &'a str, value: Option<&'a str>) -> Change<'a> {
    Change { space, key, value }
}

pub(super) async fn restart(command: impl Fn() -> Command, module: &Path, mode: Mode<'_>) {
    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let mut replicas = ["history", "views"].map(|name| Replica::open(name.into(), None).unwrap());
    let keys: Vec<_> = (0..501).map(|n| format!("key{n}")).collect();
    let mut batch: Vec<_> = keys
        .iter()
        .map(|k| change("history", k, Some("original")))
        .collect();
    batch.push(change("views", "active", Some("open")));
    let receipts = write(&mut host, &batch).await;
    assert_eq!(receipts[0].revision, 501);
    assert_eq!(receipts[1].revision, 1);
    assert_eq!(sync(&mut host, &mut replicas).await, 2);
    let initial = replicas[0].checkpoint().unwrap();
    assert_eq!(initial.entries.len(), 501);
    assert_eq!(initial.cursor, receipts[0].cursor);
    let epoch = initial.epoch.clone();
    let mut stale = replicas.clone();
    let patch = [
        change("views", "active", None),
        change("history", "key0", Some("edited")),
        change("history", "key1", None),
    ];
    write(&mut host, &patch).await;
    host.close().await.unwrap();

    let mut host = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    sync(&mut host, &mut replicas).await;
    let current = replicas[0].checkpoint().unwrap();
    assert_eq!(current.epoch, epoch);
    assert_eq!(current.revision, 503);
    assert_eq!(current.entries.len(), 500);
    assert_eq!(current.entries["key0"], "edited");
    assert!(!current.entries.contains_key("key1"));
    assert!(replicas[1].checkpoint().unwrap().entries.is_empty());

    // Exercise a restore in this disposable database with no subscribers.
    spaces::invalidate(&mut replicas, || Ok(())).unwrap();
    assert!(
        offline_request(&mut host, "experimental.space.reset", Input::Omitted).await
            == Output::Undefined
    );
    sync(&mut host, &mut replicas).await;
    let current = replicas[0].checkpoint().unwrap();
    assert_ne!(current.epoch, epoch);
    sync(&mut host, &mut stale).await;
    for (old, new) in stale.iter().zip(&replicas) {
        let old = old.checkpoint().unwrap();
        let new = new.checkpoint().unwrap();
        assert_eq!(old.cursor, new.cursor);
        assert_eq!(old.entries, new.entries);
    }
    host.close().await.unwrap();
}

async fn receive(host: &mut Host, ticket: &Ticket) -> Event {
    let Poll::Item(Output::Json(event)) = result(host, ticket).await else {
        panic!("missing stream event")
    };
    Event::parse(event).unwrap()
}

async fn follow(host: &mut Host, action: Follow, stream: &str, replicas: &mut [Replica]) {
    let plan = action.begin(replicas, stream).unwrap();
    let (operation, args) = plan.operation();
    assert!(offline_call(host, operation, args).await == Output::Undefined);
    plan.confirm();
}

pub(super) async fn events(host: &mut Host) {
    let types = [
        "experimental.space.updated",
        "experimental.space.deleted",
        "experimental.space.resync",
    ];
    let ticket = host
        .start(Target::Events(&types), Input::Omitted, &Headers::new())
        .await
        .unwrap();
    let first = receive(host, &ticket).await;
    assert_eq!(first.kind(), "server.connected");
    let stream = first.stream().expect("connection stream");
    let mut replicas = ["history", "views"].map(|name| Replica::open(name.into(), None).unwrap());
    sync(host, &mut replicas).await;
    let first = change("history", "one", Some("first"));
    write(host, &[first]).await;
    follow(host, Follow::Subscribe, stream, &mut replicas).await;
    let pending = receive(host, &ticket).await;
    assert_eq!(
        replicas[0].event(stream, &pending).unwrap(),
        spaces::Outcome::Applied
    );
    let next = [
        change("views", "two", Some("second")),
        change("history", "one", None),
    ];
    write(host, &next).await;
    for index in [1, 0] {
        let event = receive(host, &ticket).await;
        assert_eq!(
            replicas[index].event(stream, &event).unwrap(),
            spaces::Outcome::Applied
        );
    }
    follow(host, Follow::Unsubscribe, stream, &mut replicas).await;
    host.cancel(&ticket).await.unwrap();
    assert!(replicas[0].checkpoint().unwrap().entries.is_empty());
    assert_eq!(replicas[1].checkpoint().unwrap().entries["two"], "second");
    sync(host, &mut replicas).await;
    assert_eq!(replicas[0].checkpoint().unwrap().revision, 2);
    assert_eq!(replicas[1].checkpoint().unwrap().revision, 1);
}
