//! Goal session orchestration contracts exercised without a simulator or browser installation.
use super::browser_session::{
    self as browser, Browsers, Dialog, Outcome, Page, Reading, Refusal, Reply, Request, Response,
    page::Condition,
};
use super::device_session::{self, Devices};
use super::workflow::command::{Command, Surface};
use canonic_driver_kit::{
    device,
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
    replacement: Option<device::Replacement>,
    partial: bool,
    truncated: bool,
    replace_at: Option<usize>,
    fail: Option<&'static str>,
    scenario: Option<&'static str>,
}

impl Transport {
    fn reply(&self, connection: Uuid, receipt: &Request) -> Outcome<Option<Response<Self>>> {
        if let Some(test) = self.scenario {
            use browser::{Download, DownloadState};
            return match receipt {
                Request::PageWait { .. } if test == "lost" => {
                    Err(Refusal::uncertain("CONDITION_TIMEOUT"))
                }
                Request::PageWait { .. } if matches!(test, "absent" | "unconfirmed") => {
                    Err(Refusal::new("ELEMENT_NOT_FOUND"))
                }
                Request::FrameEnter { .. } if test == "late" => {
                    Err(Refusal::new("CONDITION_TIMEOUT"))
                }
                Request::PageRead { .. } => Ok(Some(Reply::Reading(Reading {
                    count: Some(0),
                    truncated: test == "unconfirmed",
                    ..Reading::default()
                }))),
                Request::PageAction { .. } => {
                    self.note("clicked").unwrap();
                    Ok(Some(Reply::Done))
                }
                Request::FixtureRegister { .. } => Ok(Some(Reply::Fixture(page(connection, 4)))),
                Request::DownloadList {} => {
                    self.note("list").unwrap();
                    if self.count("clicked") == 0 {
                        return Ok(Some(Reply::Downloads(Vec::new())));
                    }
                    if test == "retry" && self.count("list") == 2 {
                        return Err(Refusal::new("INVALID_LIST"));
                    }
                    let state = if test == "failed" {
                        DownloadState::Failed("IO_ERROR".into())
                    } else {
                        DownloadState::Complete("report".into())
                    };
                    let mut files = vec![Download {
                        reference: page(connection, 5),
                        state,
                    }];
                    if test == "multiple" {
                        files.push(Download {
                            reference: page(connection, 6),
                            state: DownloadState::Pending,
                        });
                    }
                    Ok(Some(Reply::Downloads(files)))
                }
                _ => Ok(Some(Reply::Done)),
            };
        }
        match receipt {
            Request::PageClose { .. } => Ok(Some(Reply::Done)),
            Request::PageList {} => Ok(Some(Reply::Pages(vec![
                page(connection, 1),
                page(connection, 2),
            ]))),
            Request::DownloadList {} => Err(Refusal::new("LIST_FAILED")),
            _ if self.replace_at == Some(self.count("submit")) => {
                Err(Refusal::new("DOCUMENT_CHANGED"))
            }
            _ if self.replace_at.is_some() => Ok(Some(Reply::Reading(Reading {
                observation: Some(page(connection, 3)),
                ..Reading::default()
            }))),
            _ => Err(Refusal::uncertain("STALE_REFERENCE")),
        }
    }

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

fn page(connection_id: Uuid, id: u128) -> Page {
    Page {
        connection_id,
        id: Uuid::from_u128(id),
        generation: Uuid::from_u128(1),
    }
}

impl browser::Backend for Transport {
    type Platform = canonic_driver_kit_core::browser::Portable;
    type Receipt = (Uuid, Request);
    type Output = ();
    type Artifact = String;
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
    fn ready(
        &self,
        _: &str,
        connection: Uuid,
        _: Duration,
    ) -> impl Future<Output = Result<Option<Page>>> + Send {
        ready(self.note("ready").map(|()| Some(page(connection, 1))))
    }
    fn submit(
        &self,
        _: &str,
        connection: Uuid,
        request: Request,
        _: Duration,
    ) -> impl Future<Output = Outcome<Self::Receipt>> + Send {
        ready(
            self.note("submit")
                .map(|()| (connection, request))
                .map_err(|e| Refusal::new(e.code)),
        )
    }
    fn poll(
        &self,
        _: &str,
        receipt: &Self::Receipt,
        _: Duration,
    ) -> impl Future<Output = Outcome<Option<Response<Self>>>> + Send {
        ready(self.reply(receipt.0, &receipt.1))
    }
    fn dialogs(&self, _: &str, owner: Page) -> impl Future<Output = Outcome<Vec<Dialog>>> + Send {
        let dialogs = if self.scenario == Some("dialog") {
            vec![Dialog {
                reference: page(owner.connection_id, 7),
                message: "Continue?".into(),
            }]
        } else {
            Vec::new()
        };
        ready(Ok(dialogs))
    }
    fn dialog_response(accept: bool, _: Option<String>) -> Value {
        Value::Bool(accept)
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

type DeviceResult<T> = std::result::Result<T, device::Refusal>;

impl Transport {
    fn record(&self, action: &str) -> DeviceResult<()> {
        self.note(action)
            .map_err(|e| device::Refusal::new(&e.code, e.message))
    }
}
impl device_session::Backend for Transport {
    fn connect(
        &self,
        target: &str,
        _: &str,
    ) -> impl Future<Output = DeviceResult<device::Connection>> + Send {
        ready(self.record("connect").map(|()| device::Connection {
            target: if target == "scope-missing" {
                String::new()
            } else {
                target.to_owned()
            },
            borrowed: self.borrowed,
        }))
    }
    fn disconnect(&self, _: &str) -> impl Future<Output = DeviceResult<()>> + Send {
        ready(self.record("disconnect"))
    }
    fn install(&self, _: &str, _: &str, _: &Path) -> impl Future<Output = DeviceResult<()>> + Send {
        ready(self.record("app_install"))
    }
}

impl device::Backend for Transport {
    fn screenshot(&self, _: &str) -> impl Future<Output = DeviceResult<Vec<u8>>> + Send {
        std::future::poll_fn(|_| unreachable!("unexpected screenshot"))
    }
    async fn observe(&self, _: &str, _: &str) -> DeviceResult<device::Screen> {
        self.record("observe")?;
        let mut screen = device::Screen {
            complete: !self.partial,
            truncated: self.truncated,
            display: json!({"width":100,"height":100}),
            root: json!({"role":"text_field","identifier":"acme.email","states":{"enabled":true},"frame":{"x":0,"y":0,"width":40,"height":20}}),
        };
        match self.scenario {
            Some("disabled") => screen.root["states"]["enabled"] = json!(false),
            Some("noneditable") => screen.root["role"] = json!("button"),
            Some("cut") => {
                screen.root["value"] = json!("hel");
                screen.root["valueTruncated"] = json!(true);
            }
            Some("secure") => screen.root["secure"] = json!(true),
            Some("transient") => screen.truncated = self.count("observe") == 1,
            Some("duplicate") => {
                let other = screen.root.clone();
                screen.root["children"] = json!([other]);
            }
            Some("slow") if self.count("observe") > 1 => tokio::time::sleep(WAIT).await,
            _ => {}
        }
        Ok(screen)
    }
    fn replacement(&self, _: &str) -> device::Replacement {
        self.replacement.unwrap_or(device::Replacement::FreshQuery)
    }
    fn validate(&self, _: &str, action: &device::Action) -> DeviceResult<()> {
        if let device::Action::Text { query, replace, .. } = action {
            assert!(*replace);
            assert_eq!(
                query.as_ref().unwrap().identifier.as_deref(),
                Some("acme.email")
            );
            self.record("validate_edit")?;
        }
        Ok(())
    }
    fn perform(
        &self,
        _: &str,
        action: device::Action,
    ) -> impl Future<Output = DeviceResult<()>> + Send {
        ready(self.record(match action {
            device::Action::Tap(_) => "tap",
            device::Action::Text { .. } => "edit",
            _ => "act",
        }))
    }
}

#[tokio::test]
async fn device_goals_require_evidence_and_validate_the_edit_before_focus() {
    use canonic_driver_kit::element::State;
    use std::time::Instant;
    let selector = |id| {
        let Command::Click { element } = Surface::Device
            .decode("tap", json!({"element":{"role":"testid","name":id}}))
            .unwrap()
        else {
            panic!()
        };
        element.element().unwrap().mobile().unwrap()
    };
    let field = selector("acme.email");
    for host in [
        Transport {
            replacement: Some(device::Replacement::Unsupported),
            ..Default::default()
        },
        Transport {
            fail: Some("validate_edit"),
            ..Default::default()
        },
        Transport {
            truncated: true,
            ..Default::default()
        },
        Transport {
            partial: true,
            ..Default::default()
        },
        Transport {
            borrowed: true,
            ..Default::default()
        },
        Transport::default(),
    ] {
        let mut devices = Devices::new(host.clone());
        devices
            .open("main", "portable", "acme", None, WAIT)
            .await
            .unwrap();
        let deadline = || Instant::now() + Duration::from_millis(600);
        let gone = devices
            .expect(&selector("missing"), &State::Gone, deadline())
            .await;
        assert_eq!(
            gone.is_ok_and(|(_, met)| met),
            !host.partial && !host.truncated
        );
        let filled = devices.fill(&field, "Acme".into(), deadline()).await;
        let supported = host.replacement != Some(device::Replacement::Unsupported)
            && !host.truncated
            && host.fail.is_none();
        assert_eq!(filled.is_ok(), supported);
        assert_eq!(host.count("tap"), usize::from(supported));
        assert_eq!(host.count("edit"), usize::from(supported));
        devices
            .open("second", "portable", "another", None, WAIT)
            .await
            .unwrap();
        devices.close_app("main").await.unwrap();
        assert_eq!(host.count("disconnect"), 0);
        devices.close().await.unwrap();
        assert_eq!(host.count("disconnect"), usize::from(!host.borrowed));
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
        .request(
            home.connection_id,
            Request::PageInput {
                page: home,
                observation: Some(home),
                actions: vec![browser::input::Action::KeyPress {
                    key: "Enter".into(),
                    delay_ms: 0,
                }],
            },
            WAIT,
        )
        .await
        .unwrap_err();
    assert!(rejected.uncertain);
    assert!(!rejected.replaced());
    assert_eq!(host.count("submit"), 1);
    assert!(browsers.attach("other", page(Uuid::new_v4(), 1)).is_err());
    assert!(browsers.attach("duplicate", home).is_err());
    let popup = browsers
        .popup(std::time::Instant::now() + WAIT)
        .await
        .unwrap();
    assert_eq!(popup, page(home.connection_id, 2));
    browsers.attach("popup", popup).unwrap();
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
                    .wait(&button, Condition::Visible {}, deadline)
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
        assert_eq!(host.count("submit"), expected_sends);
    }
}

#[tokio::test]
async fn startup_failures_release_only_owned_connections() {
    let browser = Transport {
        fail: Some("ready"),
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
                "scope-install",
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
        .open("first", "scope-exclusive", "com.example.acme", None, WAIT)
        .await
        .unwrap();
    let rejected = other
        .open(
            "second",
            "scope-exclusive",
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
        .open("second", "scope-exclusive", "com.example.other", None, WAIT)
        .await
        .unwrap();
    assert_eq!(host.count("disconnect"), 1);
    other.close().await.unwrap();
    assert_eq!(host.count("disconnect"), 2);
}

#[tokio::test]
async fn unknown_device_ownership_never_disconnects_and_release_errors_are_visible() {
    let missing = Transport::default();
    let mut phones = Devices::new(missing.clone());
    let err = phones
        .open("app", "scope-missing", "com.example.acme", None, WAIT)
        .await
        .unwrap_err();
    assert!(err.uncertain);
    phones.close().await.unwrap();
    assert_eq!(missing.count("disconnect"), 0);
    let host = Transport {
        fail: Some("disconnect"),
        ..Transport::default()
    };
    let mut phones = Devices::new(host.clone());
    for (name, target) in [("one", "scope-one"), ("two", "scope-two")] {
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
        complete: true,
        truncated: false,
        root: json!({"children":[button(0,true),button(10,false),button(60,false),button(110,false)]}),
        display: json!({"width":100,"height":100}),
    };
    let matches = device::find(&tree, &selector).unwrap();
    assert_eq!(matches.len(), 2);
    assert_eq!(matches[0]["center"], json!({"x":0.2,"y":0.2}));
    assert!(matches[0].get("children").is_none());
    selector.nth = Some(2);
    assert_eq!(device::find(&tree, &selector).unwrap(), matches[1..]);
    selector.nth = Some(0);
    assert_eq!(device::find(&tree, &selector).unwrap(), Vec::<Value>::new());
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
            .decode("open", json!({"url":"about:blank","target":"scope-other"}))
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

#[tokio::test]
async fn failed_download_baseline_never_clicks() {
    let host = Transport::default();
    let mut browsers = Browsers::new(host.clone());
    browsers
        .open("home", (), Path::new("."), WAIT)
        .await
        .unwrap();
    let Command::Click { element } = Surface::Browser
        .decode(
            "click",
            json!({"element":{"role":"button","name":"Export"}}),
        )
        .unwrap()
    else {
        panic!()
    };
    let err = browsers
        .download(
            &element.element().unwrap(),
            std::time::Instant::now() + WAIT,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "LIST_FAILED");
    assert_eq!(host.count("submit"), 1);
    browsers.close().await.unwrap();
}

#[test]
fn portable_requests_accept_advanced_capabilities_and_reject_unknown_fields() {
    let page = page(Uuid::new_v4(), 1);
    let request: Request = serde_json::from_value(json!({"operation":"batch","requests":[
        {"operation":"page_screenshot","page":page,"capture":{"fullPage":true}},
        {"operation":"page_navigate","page":page,"navigation":{"kind":"reload"}},
        {"operation":"page_input","page":page,"actions":[{"kind":"insert_text","text":"Hello"}]}
    ]}))
    .unwrap();
    let Request::Batch { requests } = request else {
        panic!()
    };
    assert_eq!(requests.len(), 3);
    assert!(matches!(&requests[0],Request::PageScreenshot{capture,..} if capture.full_page));
    assert!(
        serde_json::from_value::<Request>(json!({"operation":"page_list","unexpected":true}))
            .is_err()
    );
}

#[tokio::test]
async fn invalid_later_gesture_prevents_every_input() {
    let host = Transport::default();
    let mut devices = Devices::new(host.clone());
    devices
        .open("app", "batch", "acme", None, WAIT)
        .await
        .unwrap();
    let point = canonic_driver_kit::ui::Point { x: 0.2, y: 0.3 };
    let actions = vec![
        device::Action::Tap(point),
        device::Action::LongPress {
            point,
            duration_ms: 10_001,
        },
    ];
    assert!(devices.sequence(actions).await.is_err());
    assert_eq!(host.count("tap"), 0);
    devices.close().await.unwrap();
}

#[test]
fn advanced_device_requests_are_validated_without_a_platform() {
    use canonic_driver_kit::capability::{Adjustment, Destination, Request};
    let invalid: [Request; 4] = [
        Request::Wait {
            conditions: Vec::new(),
            timeout_ms: 500,
            allow_partial: false,
        },
        Request::VolumeSet {
            destination: Destination::MusicStream,
            value: Some(1),
            adjust: Some(Adjustment::Up),
            observe_for_ms: None,
        },
        Request::PreviewStop {
            preview_id: String::new(),
        },
        Request::RecordingStart {
            max_duration_ms: Some(600_001),
        },
    ];
    for request in invalid {
        assert!(request.validate().is_err());
    }
    assert!(
        Request::RecordingStart {
            max_duration_ms: Some(1500)
        }
        .validate()
        .is_ok()
    );
}

impl browser::Management for Transport {
    fn inspect(&self, _: Option<()>, _: bool) -> impl Future<Output = Outcome<()>> + Send {
        ready(self.note("inspect").map_err(|e| Refusal::new(e.code)))
    }
    fn manage(
        &self,
        _: &str,
        _: Uuid,
        _: browser::Session,
    ) -> impl Future<Output = Outcome<()>> + Send {
        ready(self.note("manage").map_err(|e| Refusal::new(e.code)))
    }
}

impl device_session::Capabilities for Transport {
    type Output = String;
    fn execute(
        &self,
        target: &str,
        _: canonic_driver_kit::capability::Request,
    ) -> impl Future<Output = DeviceResult<String>> + Send {
        ready(self.record("execute").map(|()| target.into()))
    }
}

#[tokio::test]
async fn optional_requests_are_bound_to_the_open_session_and_checked_before_dispatch() {
    use canonic_driver_kit::capability;
    let host = Transport::default();
    let mut devices = Devices::new(host.clone());
    let status = || capability::Request::RecordingStatus {
        recording_id: "recording".into(),
    };
    assert!(devices.request(status()).await.is_err());
    devices
        .open("app", "optional", "acme", None, WAIT)
        .await
        .unwrap();
    assert!(
        devices
            .request(capability::Request::RecordingStop {
                recording_id: String::new()
            })
            .await
            .is_err()
    );
    assert_eq!(devices.request(status()).await.unwrap(), "optional");
    assert_eq!(host.count("execute"), 1);
    devices.close().await.unwrap();

    let host = Transport::default();
    let mut pages = Browsers::new(host.clone());
    pages.inspect(None, false).await.unwrap();
    assert_eq!(host.count("connect"), 0);
    pages.open("home", (), Path::new("."), WAIT).await.unwrap();
    let connection = pages.page().unwrap().connection_id;
    let foreign = Uuid::new_v4();
    assert!(
        pages
            .manage(foreign, browser::Session::ControlStatus)
            .await
            .is_err()
    );
    let acquire = browser::Session::Acquire {
        version: 1,
        viewer: Some(("viewer".into(), page(foreign, 1))),
    };
    assert!(pages.manage(connection, acquire).await.is_err());
    pages
        .manage(connection, browser::Session::ControlStatus)
        .await
        .unwrap();
    assert_eq!(host.count("manage"), 1);
    pages.close_page("home").await.unwrap();
}

#[tokio::test]
async fn a_bad_later_browser_request_prevents_the_whole_batch() {
    let host = Transport::default();
    let mut pages = Browsers::new(host.clone());
    pages.open("home", (), Path::new("."), WAIT).await.unwrap();
    let page = pages.page().unwrap();
    let batch = Request::Batch {
        requests: vec![
            Request::PageClose { page },
            Request::PageInput {
                page,
                observation: Some(page),
                actions: Vec::new(),
            },
        ],
    };
    let refusal = pages
        .request(page.connection_id, batch, WAIT)
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "INPUT_BOUNDS");
    assert_eq!(host.count("submit"), 0);
    pages.close_page("home").await.unwrap();
}

fn export_button() -> canonic_driver_kit::element::Element {
    let Command::Click { element } = Surface::Browser
        .decode(
            "click",
            json!({"element":{"role":"button","name":"Export"}}),
        )
        .unwrap()
    else {
        panic!()
    };
    element.element().unwrap()
}

#[tokio::test]
async fn only_a_confirmed_absent_frame_proves_gone() {
    use canonic_driver_kit::element::State;
    let mut element = export_button();
    element.frame = Some("Details".into());
    for scenario in ["lost", "late", "wrong_reply", "unconfirmed", "absent"] {
        let host = Transport {
            scenario: Some(scenario),
            ..Transport::default()
        };
        let mut pages = Browsers::new(host);
        pages.open("home", (), Path::new("."), WAIT).await.unwrap();
        let result = pages
            .expect(&element, State::Gone, std::time::Instant::now() + WAIT)
            .await;
        assert_eq!(result.is_ok(), scenario == "absent", "{scenario}");
        if scenario == "lost" {
            assert!(result.unwrap_err().uncertain);
        }
        pages.close().await.unwrap();
    }
}

#[tokio::test]
async fn transfers_and_dialogs_do_not_repeat_input() {
    use std::time::Instant;
    let button = export_button();
    for scenario in ["dialog", "success", "retry", "failed", "multiple"] {
        let host = Transport {
            scenario: Some(scenario),
            ..Transport::default()
        };
        let mut pages = Browsers::new(host.clone());
        pages.open("home", (), Path::new("."), WAIT).await.unwrap();
        if scenario == "dialog" {
            let dialog = pages.dialog(Instant::now() + WAIT).await.unwrap();
            assert_eq!(dialog.message, "Continue?");
            pages.answer(dialog, true, None, WAIT).await.unwrap();
            let file = pages.register(json!({}), WAIT).await.unwrap();
            pages
                .upload(&button, vec![file], Instant::now() + WAIT)
                .await
                .unwrap();
            assert_eq!(host.count("submit"), 4);
        } else {
            let result = pages.download(&button, Instant::now() + WAIT).await;
            if matches!(scenario, "success" | "retry") {
                assert_eq!(result.unwrap(), "report");
            } else {
                let e = result.unwrap_err();
                assert!(e.uncertain);
                assert_eq!(
                    e.code,
                    if scenario == "multiple" {
                        "AMBIGUOUS_DOWNLOAD"
                    } else {
                        "IO_ERROR"
                    }
                );
            }
            assert_eq!(host.count("clicked"), 1);
        }
        pages.close().await.unwrap();
    }
}

#[tokio::test]
async fn device_edit_read_and_wait_refusals_preserve_the_last_evidence() {
    use canonic_driver_kit::element::{Direction, State};
    use std::time::Instant;
    let selector = |id| {
        let Command::Click { element } = Surface::Device
            .decode("tap", json!({"element":{"role":"testid","name":id}}))
            .unwrap()
        else {
            panic!()
        };
        element.element().unwrap().mobile().unwrap()
    };
    let field = selector("acme.email");
    for scenario in [
        "disabled",
        "noneditable",
        "duplicate",
        "edit",
        "cut",
        "secure",
        "slow",
        "transient",
    ] {
        let host = Transport {
            scenario: Some(scenario),
            fail: Some(scenario),
            ..Transport::default()
        };
        let mut devices = Devices::new(host.clone());
        devices
            .open("app", "edit-cases", "acme", None, WAIT)
            .await
            .unwrap();
        let until = Instant::now() + Duration::from_millis(450);
        match scenario {
            "cut" | "secure" => {
                let error = devices.read(&field, until).await.unwrap_err();
                assert_eq!(
                    error.code,
                    if scenario == "cut" {
                        "INCONCLUSIVE"
                    } else {
                        "PROTECTED_VALUE"
                    }
                );
            }
            "slow" => {
                let (found, met) = devices
                    .expect(&selector("missing"), &State::Visible, until)
                    .await
                    .unwrap();
                assert!(found.is_empty() && !met);
            }
            "transient" => devices
                .scroll_to(&field, Direction::Down, 3, until)
                .await
                .unwrap(),
            _ => {
                let failure = devices.fill(&field, "Ada".into(), until).await.unwrap_err();
                assert_eq!(failure.uncertain, scenario == "edit");
            }
        }
        assert_eq!(host.count("tap"), usize::from(scenario == "edit"));
        assert_eq!(host.count("edit"), usize::from(scenario == "edit"));
        devices.close().await.unwrap();
    }
}
