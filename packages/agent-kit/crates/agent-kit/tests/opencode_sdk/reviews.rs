use super::{eviction, *};
use canonic_agent_kit::{
    opencode::sdk::directory::{Change, Directory},
    plugin::reviews::{Method, Service},
    sessions::Error,
};
use serde_json::Value;

struct Peer<'a> {
    host: &'a mut Host,
    session: &'a str,
    location: &'a Value,
}

impl Service for Peer<'_> {
    fn allowed(&mut self, _: Method, input: &Value, owner: Option<&Value>) -> bool {
        input["sessionID"] == self.session && owner.is_none_or(|v| v["location"] == *self.location)
    }

    async fn loaded(&mut self, owner: &Value) -> Result<bool, Error> {
        Ok(eviction::loaded(self.host)
            .await
            .iter()
            .any(|path| owner["location"]["directory"] == path.as_str()))
    }

    fn approve(
        &mut self,
        method: Method,
        _: &Value,
        _: &Value,
        detail: Option<&Value>,
    ) -> impl std::future::Future<Output = bool> + Send {
        std::future::ready(match method {
            Method::CreateForm => detail.is_none(),
            Method::Answer => detail.is_some_and(|v| v["title"] == "Review"),
            _ => false,
        })
    }

    async fn call(
        &mut self,
        owner: Option<&Value>,
        operation: &'static str,
        input: &Value,
    ) -> Result<Option<Value>, Error> {
        if operation != "session.get" {
            assert_eq!(owner.expect("owner")["location"], *self.location);
        }
        match offline_call(self.host, operation, input).await {
            Output::Undefined => Ok(None),
            Output::Json(v) => Ok(Some(v)),
            Output::Bytes(_) => Err(Error::Response),
        }
    }
}

pub(super) async fn compare(client: &mut Host, location: &Value, session: &str) {
    let mut peer = Peer {
        host: client,
        session,
        location,
    };
    let events = peer
        .host
        .start(
            Target::Events(&["form.created"]),
            Input::Omitted,
            &Headers::new(),
        )
        .await
        .unwrap();
    recovery::receive(peer.host, &events, "server.connected").await;
    let create =
        json!({"sessionID":session,"title":"Review","fields":[{"key":"region","type":"string"}]});
    let form = Method::CreateForm
        .invoke(&[create], &mut peer)
        .await
        .unwrap()
        .unwrap();
    let event = recovery::receive(peer.host, &events, "form.created").await;
    assert_eq!(event.raw()["location"], *location);
    assert_eq!(event.raw()["data"]["form"]["id"], form["id"]);
    peer.host.cancel(&events).await.unwrap();
    let list = [json!({"sessionID":session})];
    let items = Method::ListForms
        .invoke(&list, &mut peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(items[0]["id"], form["id"]);
    let input = [json!({"sessionID":session,"formID":form["id"],"answer":{"region":"west"}})];
    assert_eq!(
        Method::Answer.invoke(&input, &mut peer).await.unwrap(),
        None
    );
    let key = [json!({"sessionID":session,"formID":form["id"]})];
    let settled = Method::GetForm
        .invoke(&key, &mut peer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(settled["state"]["answer"]["region"], "west");

    let path = location["directory"].as_str().unwrap();
    let info = eviction::resolve(peer.host, path).await;
    let directory = Directory::bind(peer.host, path, info).unwrap();
    let ticket = directory
        .change(peer.host, Change::Evict, &Headers::new())
        .await
        .unwrap();
    assert!(matches!(
        result(peer.host, &ticket).await,
        Poll::Complete(Output::Undefined)
    ));
    for method in [Method::ListPermissions, Method::ListForms] {
        assert!(!eviction::loaded(peer.host).await.iter().any(|p| p == path));
        assert_eq!(
            method.invoke(&list, &mut peer).await.unwrap(),
            Some(json!([]))
        );
    }
    assert!(!eviction::loaded(peer.host).await.iter().any(|p| p == path));
}
