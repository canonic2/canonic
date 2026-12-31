//! Exercise the library directly without a command catalog or workflow host.
use canonic_driver_kit::{
    DeviceSession, Selector,
    device::{Action, Backend, Refusal, Replacement, Screen},
    element::State,
};
use serde_json::json;
use std::{
    future::ready,
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Device(Mutex<Vec<Action>>);

impl Backend for Device {
    fn observe(
        &self,
        target: &str,
        app: &str,
    ) -> impl Future<Output = Result<Screen, Refusal>> + Send {
        assert_eq!((target, app), ("phone", "example"));
        ready(Ok(Screen {
            complete: true,
            truncated: false,
            root: json!({"children":[{"role":"button","label":"Save","states":{"enabled":true},
                "frame":{"x":10,"y":10,"width":20,"height":20},"children":[]}]}),
            display: json!({"width":100,"height":100}),
        }))
    }
    fn screenshot(&self, _: &str) -> impl Future<Output = Result<Vec<u8>, Refusal>> + Send {
        ready(Ok(vec![1, 2, 3]))
    }
    fn replacement(&self, _: &str) -> Replacement {
        Replacement::Unsupported
    }
    fn validate(&self, _: &str, _: &Action) -> Result<(), Refusal> {
        Ok(())
    }
    fn perform(
        &self,
        target: &str,
        action: Action,
    ) -> impl Future<Output = Result<(), Refusal>> + Send {
        assert_eq!(target, "phone");
        self.0.lock().unwrap().push(action);
        ready(Ok(()))
    }
}

#[tokio::test]
async fn direct_session_observes_and_sends_only_preflighted_input() {
    let backend = Device::default();
    let session = DeviceSession::new(&backend, "phone", "example");
    let save = Selector::new("button")
        .named("Save")
        .element()
        .unwrap()
        .mobile()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let (matches, visible) = session
        .wait_for(&save, &State::Visible, deadline)
        .await
        .unwrap();
    assert!(visible);
    assert_eq!(matches[0]["center"], json!({"x":0.2,"y":0.2}));
    let error = session
        .fill(&save, "text".into(), deadline)
        .await
        .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_UNAVAILABLE");
    session.tap(&save, deadline).await.unwrap();
    assert_eq!(session.screenshot().await.unwrap(), [1, 2, 3]);
    assert!(matches!(
        backend.0.lock().unwrap().as_slice(),
        [Action::Tap(_)]
    ));
}
