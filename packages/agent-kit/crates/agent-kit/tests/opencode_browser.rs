#![cfg(all(feature = "opencode", feature = "relay"))]
use canonic_agent_kit::opencode::{
    definitions::{Effect, Resource},
    tools::browser::{
        self, Action, Browser, Call, Error, Host, Opened, Reply, TRANSFER_LIMIT, View,
    },
};
use serde_json::{Value, json};
#[path = "opencode_browser/keys.rs"]
mod keys;
use std::{
    cell::RefCell,
    io::{Cursor, Read},
    rc::Rc,
};

#[derive(Default, PartialEq, Eq)]
enum Fault {
    #[default]
    None,
    Reused,
    Hidden,
    Blurred,
    BlurOnCapture,
    Lost,
}

#[derive(Default)]
struct State {
    opened: usize,
    calls: Vec<Action>,
    inspected: usize,
    uploads: Vec<usize>,
    captured: Vec<(Action, usize)>,
    file_size: usize,
    document: usize,
    fault: Fault,
}

#[derive(Clone, Default)]
struct Attached(Rc<RefCell<State>>);

impl Host for Attached {
    fn permitted(&mut self, _: Action, input: &Value) -> bool {
        input["url"] != "file:///private"
    }
    fn open(&mut self, _: &str) -> Result<Opened, Error> {
        let mut state = self.0.borrow_mut();
        state.opened += 1;
        Ok(Opened {
            native: state.opened.to_string(),
            instance: "one".into(),
        })
    }
    fn inspect(&mut self, native: &str) -> Result<View, Error> {
        assert_eq!(native, "1");
        let mut state = self.0.borrow_mut();
        state.inspected += 1;
        Ok(View {
            instance: if state.fault == Fault::Reused {
                "two".into()
            } else {
                "one".into()
            },
            document: state.document.to_string(),
            focused: state.fault != Fault::Blurred,
            visible: state.fault != Fault::Hidden,
        })
    }
    fn perform(&mut self, call: Call<'_>) -> Result<Reply, Error> {
        let mut state = self.0.borrow_mut();
        state.calls.push(call.action);
        if state.fault == Fault::Lost {
            return Err(Error::Uncertain);
        }
        if let Some(data) = call.upload {
            state.uploads.push(data.len());
        }
        Ok(match call.action {
            Action::Close => Reply::Closed,
            Action::Screenshot | Action::Download | Action::TraceStop | Action::Heap => {
                if state.fault == Fault::BlurOnCapture {
                    state.fault = Fault::Blurred;
                }
                Reply::Capture(Box::new(Cursor::new(vec![1; state.file_size])))
            }
            _ => Reply::Data(json!({"source":"untrusted","action":call.action.path()})),
        })
    }
    fn upload(&mut self, path: &str) -> Result<Box<dyn Read>, Error> {
        assert_eq!(path, "/incoming");
        Ok(Box::new(Cursor::new(vec![2; self.0.borrow().file_size])))
    }
    fn save(&mut self, kind: Action, data: &[u8]) -> Result<String, Error> {
        self.0.borrow_mut().captured.push((kind, data.len()));
        Ok("/storage/capture".into())
    }
}

const ALLOW: Effect = Effect::Allow;

fn open(app: &Attached) -> (Browser<Attached>, Value) {
    let mut browser = Browser::new(app.clone(), Action::ALL);
    let tab = browser
        .run(ALLOW, "browser.open", &json!({"url":"https://example.com"}))
        .expect("local attachment");
    (browser, tab)
}

#[test]
fn a_catalog_denial_removes_every_tool_and_session_handles_do_not_cross() {
    let host = Attached::default();
    let mut unavailable = Browser::new(host.clone(), Action::ALL);
    assert!(matches!(browser::check().resource, Resource::Literal("*")));
    assert_eq!(unavailable.catalog(Effect::Deny).count(), 0);
    assert_eq!(unavailable.catalog(Effect::Ask).count(), 0);
    assert_eq!(
        unavailable.run(
            Effect::Deny,
            "browser.open",
            &json!({"url":"https://example.com"})
        ),
        Err(Error::Denied)
    );
    assert_eq!(
        unavailable.run(ALLOW, "browser.open", &json!({"url":"file:///private"})),
        Err(Error::Denied)
    );
    assert_eq!(host.0.borrow().opened, 0);
    let (mut browser, tab) = open(&host);
    let (mut other, own) = open(&Attached::default());
    assert_ne!(tab, own);
    assert_eq!(
        browser.run(ALLOW, "browser.list", &json!({})).unwrap()["tabs"],
        json!([tab])
    );
    assert_eq!(
        other.run(ALLOW, "browser.snapshot", &tab),
        Err(Error::Target)
    );
    assert_eq!(
        browser.run(Effect::Deny, "browser_snapshot", &tab),
        Err(Error::Denied)
    );
    assert_eq!(
        browser.run(ALLOW, "browser.snapshot", &json!({})),
        Err(Error::Input)
    );
    assert_eq!(host.0.borrow().inspected, 0);
    browser.run(ALLOW, "browser.close", &tab).unwrap();
    assert_eq!(
        browser.run(ALLOW, "browser.snapshot", &tab),
        Err(Error::Target)
    );
}

#[test]
fn input_needs_a_current_document_and_native_id_reuse_retires_the_handle() {
    let host = Attached::default();
    let (mut browser, tab) = open(&host);
    let fill =
        json!({"tabID":tab["tabID"],"element":{"role":"field","name":"Email"},"value":"example"});
    assert_eq!(browser.run(ALLOW, "browser.fill", &fill), Err(Error::Input));
    browser.run(ALLOW, "browser.snapshot", &tab).unwrap();
    browser.run(ALLOW, "browser.fill", &fill).unwrap();
    let (operation, args) = Action::Fill.driver(&fill).unwrap();
    assert_eq!(operation, "fill");
    assert_eq!(
        args,
        json!({"element":{"role":"field","name":"Email"},"value":"example"})
    );
    host.0.borrow_mut().document += 1;
    assert_eq!(browser.run(ALLOW, "browser.fill", &fill), Err(Error::Input));
    browser
        .run(
            ALLOW,
            "browser.search",
            &json!({"tabID":tab["tabID"],"query":"Email"}),
        )
        .unwrap();
    browser.run(ALLOW, "browser.fill", &fill).unwrap();
    browser.run(ALLOW, "browser.reload", &tab).unwrap();
    assert_eq!(browser.run(ALLOW, "browser.fill", &fill), Err(Error::Input));
    host.0.borrow_mut().fault = Fault::Reused;
    assert_eq!(
        browser.run(ALLOW, "browser.snapshot", &tab),
        Err(Error::Stale)
    );
    host.0.borrow_mut().fault = Fault::None;
    assert_eq!(
        browser.run(ALLOW, "browser.snapshot", &tab),
        Err(Error::Target)
    );
}

#[test]
fn screenshot_requires_focus_and_visibility_through_capture() {
    let host = Attached::default();
    let (mut browser, tab) = open(&host);
    host.0.borrow_mut().fault = Fault::Hidden;
    assert_eq!(
        browser.run(ALLOW, "browser.screenshot", &tab),
        Err(Error::Denied)
    );
    host.0.borrow_mut().fault = Fault::Blurred;
    assert_eq!(
        browser.run(ALLOW, "browser.screenshot", &tab),
        Err(Error::Denied)
    );
    assert_eq!(host.0.borrow().calls.len(), 0);
    host.0.borrow_mut().fault = Fault::BlurOnCapture;
    assert_eq!(
        browser.run(ALLOW, "browser.screenshot", &tab),
        Err(Error::Denied)
    );
    assert_eq!(host.0.borrow().captured.len(), 0);
}

#[test]
fn transfers_check_actual_bytes_before_dispatch_or_publication() {
    let host = Attached::default();
    let (mut browser, tab) = open(&host);
    let args =
        json!({"tabID":tab["tabID"],"element":{"role":"button","name":"Add"},"path":"/incoming"});
    browser.run(ALLOW, "browser.snapshot", &tab).unwrap();
    host.0.borrow_mut().file_size = TRANSFER_LIMIT + 1;
    assert_eq!(
        browser.run(ALLOW, "browser.upload", &args),
        Err(Error::Limit)
    );
    assert_eq!(
        browser.run(ALLOW, "browser.screenshot", &tab),
        Err(Error::Limit)
    );
    assert_eq!(host.0.borrow().captured.len(), 0);
    assert_eq!(host.0.borrow().uploads.len(), 0);
    host.0.borrow_mut().file_size = TRANSFER_LIMIT;
    browser.run(ALLOW, "browser.upload", &args).unwrap();
    let receipt = browser.run(ALLOW, "browser.screenshot", &tab).unwrap();
    assert_eq!(
        receipt,
        json!({"path":"/storage/capture","bytes":TRANSFER_LIMIT})
    );
    assert_eq!(host.0.borrow().uploads, [TRANSFER_LIMIT]);
    assert_eq!(
        host.0.borrow().captured,
        [(Action::Screenshot, TRANSFER_LIMIT)]
    );
}

#[test]
fn diagnostics_follow_the_same_handle_and_lost_dispatches_never_retry() {
    let host = Attached::default();
    let (mut browser, tab) = open(&host);
    assert_eq!(
        browser.run(ALLOW, "browser.trace_stop", &tab),
        Err(Error::Input)
    );
    browser.run(ALLOW, "browser.trace_start", &tab).unwrap();
    assert_eq!(
        browser.run(ALLOW, "browser.trace_start", &tab),
        Err(Error::Input)
    );
    for action in [Action::Network, Action::Console, Action::Lighthouse] {
        let result = browser.run(ALLOW, action.path(), &tab).unwrap();
        assert_eq!(result["source"], "untrusted");
    }
    browser.run(ALLOW, "browser.trace_stop", &tab).unwrap();
    browser.run(ALLOW, "browser.heap", &tab).unwrap();
    host.0.borrow_mut().fault = Fault::Lost;
    assert_eq!(
        browser.run(ALLOW, "browser.reload", &tab),
        Err(Error::Uncertain)
    );
    assert_eq!(
        browser.run(ALLOW, "browser.reload", &tab),
        Err(Error::Target)
    );
    assert_eq!(
        host.0
            .borrow()
            .calls
            .iter()
            .filter(|&&a| a == Action::Reload)
            .count(),
        1
    );
}
