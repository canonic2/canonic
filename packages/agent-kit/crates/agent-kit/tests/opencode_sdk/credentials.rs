use super::*;
use canonic_agent_kit::opencode::{
    api::auth::{Change, Credential},
    config::Settings,
};

async fn list(client: &mut Host) -> Vec<Credential> {
    let ticket = client
        .start(
            Target::Operation("credential.list"),
            Input::Omitted,
            &Headers::new(),
        )
        .await
        .expect("list credentials");
    let Poll::Complete(Output::Json(entries)) = result(client, &ticket).await else {
        panic!("credential list")
    };
    Credential::from_entries(&entries).expect("credential metadata")
}

async fn create(client: &mut Host, label: &str, id: Option<&str>) -> Option<Credential> {
    let settings = Settings::resolve([]).unwrap();
    let mut input = json!({
        "integrationID":"offline", "label":label, "activate":false,
        "value":{"type":"key","key":format!("synthetic-{label}")}
    });
    if let Some(id) = id {
        input["id"] = id.into();
    }
    let checked = Credential::create_input(settings.policies(), input).unwrap();
    let ticket = client
        .start(
            Target::Operation("credential.create"),
            Input::Json(&checked),
            &Headers::new(),
        )
        .await
        .expect("submit credential");
    match result(client, &ticket).await {
        Poll::Complete(Output::Json(entry)) => {
            Some(Credential::created(&entry, "offline", id).unwrap())
        }
        Poll::Failed => None,
        _ => panic!("unexpected creation result"),
    }
}

async fn apply(client: &mut Host, change: Change<'_>) {
    let (name, input) = change.operation().unwrap();
    assert!(matches!(
        offline_call(client, name, &input).await,
        Output::Undefined
    ));
}

pub(super) async fn compare(command: impl Fn() -> Command, module: &Path, mode: Mode<'_>) {
    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    assert!(list(&mut client).await.is_empty());
    let first = create(&mut client, "first", None)
        .await
        .expect("first account");
    let second = create(&mut client, "second", None)
        .await
        .expect("second account");
    assert!(first.active && !second.active && first.id != second.id);
    assert!(
        create(&mut client, "conflict", Some(&first.id))
            .await
            .is_none()
    );
    let initial = list(&mut client).await;
    assert_eq!(initial.len(), 2);
    assert!(
        initial
            .iter()
            .any(|c| c.id == first.id && c.active && c.label == "first")
    );
    apply(&mut client, Change::Rename(&second.id, "selected")).await;
    apply(&mut client, Change::Activate(&second.id)).await;
    client.close().await.unwrap();

    let mut client = Host::open(command(), module, mode, 2, limits())
        .await
        .unwrap();
    let reopened = list(&mut client).await;
    assert_eq!(reopened.len(), 2);
    assert!(
        reopened
            .iter()
            .any(|c| c.id == second.id && c.active && c.label == "selected")
    );
    assert!(reopened.iter().any(|c| c.id == first.id && !c.active));
    apply(&mut client, Change::Remove(&second.id)).await;
    let remaining = list(&mut client).await;
    assert_eq!(remaining.len(), 1);
    assert!(remaining[0].id == first.id && remaining[0].active);
    apply(&mut client, Change::Remove(&first.id)).await;
    assert!(list(&mut client).await.is_empty());
    client.close().await.unwrap();
}
