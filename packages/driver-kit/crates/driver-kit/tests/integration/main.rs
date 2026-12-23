//! Driver contracts exercised without a simulator or browser installation.
#![allow(clippy::unwrap_used)]
use canonic_driver_kit::{
    browser::{self, Browsers, Page},
    command::{Command, Surface},
    device::{self, Devices},
    error::{Error, Result},
};
use serde_json::{Value, json};
use std::{
    future::ready,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};
use uuid::Uuid;

#[derive(Clone, Default)]
struct Transport {
    calls: Arc<Mutex<Vec<String>>>,
    borrowed: bool,
    replace_at: Option<usize>,
    fail: Option<&'static str>,
}

impl Transport {
    fn note(&self, action: &str) -> Result<()> {
        self.calls.lock().unwrap().push(action.into());
        if self.fail == Some(action) {
            return Err(Error::new("UNAVAILABLE", "fixture refused"));
        }
        Ok(())
    }
    fn count(&self, action: &str) -> usize {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|n| n.as_str() == action)
            .count()
    }
}

impl browser::Backend for Transport {
    type Engine = ();
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: Uuid,
        (): (),
    ) -> impl Future<Output = Result<()>> + Send {
        ready(self.note("connect"))
    }
    fn call(
        &self,
        _: &str,
        op: &str,
        args: Value,
        _: Uuid,
    ) -> impl Future<Output = Result<Value>> + Send {
        ready(self.note(op).map(|()| match op {
            "browser_status" if args["operationId"] == "input" && self.replace_at.is_some() => {
                if self.replace_at == Some(self.count("browser_send")) {
                    json!({"operation":{"settled":true,"outcome":"refused","code":"DOCUMENT_CHANGED"}})
                } else {
                    json!({"operation":{"settled":true,"outcome":"succeeded","result":{"inputObservation":"ready"}}})
                }
            }
            "browser_status" if args["operationId"] == "input" => json!({"operation":{
                "settled":true,"outcome":"unknown","code":"STALE_REFERENCE",
            }}),
            "browser_status" if args["operationId"] == "close" => json!({"operation":{
                "settled":true,"outcome":"succeeded","result":{}
            }}),
            "browser_status" => json!({"browser":{"phase":"ready","selectedPage":{"id":"one"}}}),
            "browser_send" if args["request"]["operation"] == "page_close" => {
                json!({"operation":{"id":"close"}})
            }
            "browser_send" => json!({"operation":{"id":"input"}}),
            _ => panic!("unexpected operation {op}"),
        }))
    }
    fn active(&self, _: &str) -> bool {
        self.count("connect") > self.count("release") + self.count("close")
    }
    fn close_connection(&self, _: &str, _: Uuid) -> impl Future<Output = Result<()>> + Send {
        ready(self.note("release"))
    }
    fn close(&self, _: &str) -> impl Future<Output = Result<()>> + Send {
        ready(self.note("close"))
    }
}

impl device::Backend for Transport {
    fn call(&self, op: &str, args: Value) -> impl Future<Output = Result<Value>> + Send {
        ready(self.note(op).map(|()| match op {
            "connect" => json!({"targetId":args["targetId"],"reused":self.borrowed}),
            "act" => json!({"status":"completed"}),
            "app_uninstall" | "app_install" | "disconnect" => json!({}),
            _ => panic!("unexpected operation {op}"),
        }))
    }
}

const WAIT: Duration = Duration::from_secs(2);

#[tokio::test]
async fn popups_share_one_session_and_uncertain_input_is_never_replayed() {
    let host = Transport::default();
    let mut browsers = Browsers::new(host.clone());
    browsers
        .open("home", (), Path::new("."), WAIT)
        .await
        .unwrap();
    let home = browsers.page().unwrap();
    let rejected = browsers
        .send(&home, json!({"operation":"page_input"}), WAIT)
        .await
        .unwrap_err();
    assert!(rejected.uncertain);
    assert!(!rejected.replaced());
    assert_eq!(host.count("browser_send"), 1);
    assert!(
        browsers
            .attach(
                "other",
                Page {
                    connection: Uuid::new_v4(),
                    reference: json!({})
                }
            )
            .is_err()
    );
    assert!(browsers.attach("duplicate", home.clone()).is_err());
    browsers
        .attach(
            "popup",
            Page {
                connection: home.connection,
                reference: json!({"id":"two"}),
            },
        )
        .unwrap();
    browsers.close_page("popup").await.unwrap();
    assert_eq!(host.count("release"), 0);
    assert!(browsers.select("home"));
    browsers.close_page("home").await.unwrap();
    browsers.close().await.unwrap();
    assert_eq!(host.count("release"), 1);
}

#[tokio::test]
async fn only_stale_pre_dispatch_observations_are_retried() {
    use std::time::Instant;
    let Command::Click { element } = Surface::Browser
        .decode("click", json!({"element":{"role":"button","name":"Save"}}))
        .unwrap()
    else {
        panic!()
    };
    let button = element.element().unwrap();
    for (replace_at, expected_sends) in [(Some(1), 2), (Some(2), 4), (None, 1)] {
        let host = Transport {
            replace_at,
            ..Transport::default()
        };
        let button = button.clone();
        let runtime = host.clone();
        tokio::spawn(async move {
            let mut browsers = Browsers::new(runtime);
            browsers
                .open("home", (), Path::new("."), WAIT)
                .await
                .unwrap();
            let deadline = Instant::now() + WAIT;
            match replace_at {
                Some(1) => browsers
                    .wait(&button, json!({"kind":"visible"}), deadline)
                    .await
                    .unwrap(),
                Some(2) => browsers.press("Enter", deadline).await.unwrap(),
                _ => assert!(
                    browsers
                        .press("Enter", deadline)
                        .await
                        .unwrap_err()
                        .uncertain
                ),
            }
            browsers.close().await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(host.count("browser_send"), expected_sends);
    }
}

#[tokio::test]
async fn startup_failures_release_only_owned_connections() {
    let browser = Transport {
        fail: Some("browser_status"),
        ..Transport::default()
    };
    let mut pages = Browsers::new(browser.clone());
    assert!(pages.open("a", (), Path::new("."), WAIT).await.is_err());
    assert_eq!(browser.count("release"), 1);
    for borrowed in [false, true] {
        let host = Transport {
            borrowed,
            fail: Some("app_install"),
            ..Transport::default()
        };
        let mut phones = Devices::new(host.clone());
        let error = phones
            .open(
                "app",
                "simulator:install",
                "com.example.acme",
                Some(Path::new("Example.app")),
                WAIT,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "UNAVAILABLE");
        assert!(!phones.has("app"));
        phones.close().await.unwrap();
        assert_eq!(host.count("disconnect"), usize::from(!borrowed));
        assert_eq!(host.count("act"), 0);
    }
}

#[tokio::test]
async fn devices_serialize_owners_and_release_on_cancellation() {
    let host = Transport::default();
    let mut phones = Devices::new(host.clone());
    let mut other = Devices::new(host.clone());
    phones
        .open("first", "android:exclusive", "com.example.acme", None, WAIT)
        .await
        .unwrap();
    let rejected = other
        .open(
            "second",
            "android:exclusive",
            "com.example.other",
            None,
            Duration::from_millis(1),
        )
        .await
        .unwrap_err();
    assert_eq!(rejected.code, "DEVICE_BUSY");
    assert_eq!(host.count("connect"), 1);
    drop(phones);
    other
        .open(
            "second",
            "android:exclusive",
            "com.example.other",
            None,
            WAIT,
        )
        .await
        .unwrap();
    assert_eq!(host.count("disconnect"), 1);
    other.close().await.unwrap();
    assert_eq!(host.count("disconnect"), 2);
}

#[tokio::test]
async fn unknown_device_ownership_never_disconnects_and_release_errors_are_visible() {
    struct Incomplete;
    impl device::Backend for Incomplete {
        fn call(&self, op: &str, _: Value) -> impl Future<Output = Result<Value>> + Send {
            assert_eq!(op, "connect");
            ready(Ok(json!({"targetId":"android:missing"})))
        }
    }
    let mut phones = Devices::new(Incomplete);
    let err = phones
        .open("app", "android:missing", "com.example.acme", None, WAIT)
        .await
        .unwrap_err();
    assert!(err.uncertain);
    phones.close().await.unwrap();
    let host = Transport {
        fail: Some("disconnect"),
        ..Transport::default()
    };
    let mut phones = Devices::new(host.clone());
    for (name, target) in [("one", "android:one"), ("two", "android:two")] {
        phones
            .open(name, target, "com.example.acme", None, WAIT)
            .await
            .unwrap();
    }
    assert_eq!(phones.close().await.unwrap_err().code, "UNAVAILABLE");
    assert_eq!(host.count("disconnect"), 2);
    phones.close().await.unwrap();
    assert_eq!(host.count("disconnect"), 2);
}

#[test]
fn device_positions_count_only_visible_matches() {
    let Command::Click { element } = Surface::Device
        .decode("tap", json!({"element":{"role":"button","name":"Buy"}}))
        .unwrap()
    else {
        panic!()
    };
    let mut selector = element.element().unwrap().mobile().unwrap();
    let button = |x, hidden| {
        json!({"role":"button","label":"Buy","states":{"hidden":hidden},
        "frame":{"x":x,"y":10,"width":20,"height":20},"children":[]})
    };
    let tree = device::Screen {
        root: json!({"children":[button(0,true),button(10,false),button(60,false),button(110,false)]}),
        display: json!({"width":100,"height":100}),
    };
    let matches = device::find(&tree, &selector);
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["center"], json!({"x":0.2,"y":0.2}));
    assert!(matches[0].get("children").is_none());
    selector.nth = Some(2);
    assert_eq!(device::find(&tree, &selector), matches[1..]);
    selector.nth = Some(0);
    assert_eq!(device::find(&tree, &selector), Vec::<Value>::new());
}

#[test]
fn structured_arguments_are_surface_specific_and_literal() {
    let args = json!({"element":{"role":"button","name":"/Save/","nth":1}});
    let Command::Click { element } = Surface::Device.decode("tap", args.clone()).unwrap() else {
        panic!()
    };
    let element = element.element().unwrap();
    assert!(element.mobile().is_ok());
    assert_eq!(element.nth(), Some(1));
    assert!(Surface::Browser.decode("tap", args).is_err());
    assert!(Surface::Device.decode("click", json!({})).is_err());
    assert!(
        Surface::Browser
            .decode(
                "open",
                json!({"url":"about:blank","target":"simulator:other"})
            )
            .is_err()
    );
    assert!(
        Surface::Device
            .decode("open", json!({"url":"about:blank"}))
            .is_err()
    );
    assert!(
        Surface::Browser
            .decode("reload", json!({"extra":true}))
            .is_err()
    );
}
