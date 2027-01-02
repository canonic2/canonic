use super::{Command, Duration, Native, Platform, json};
use canonic_driver_kit::desktop::{
    Access, Button, Capture, Controller, Delivery, Input, Scope, Sound, SurfaceId,
};
use std::num::NonZeroU32;

fn application() -> Scope {
    Scope::Application {
        path: std::env::temp_dir().join("Acme.app"),
        application: "com.example.acme".into(),
        pid: NonZeroU32::new(42).unwrap(),
    }
}

fn access(scope: Scope, input: Delivery, capture: Capture) -> Access {
    Access {
        scope,
        input,
        capture,
        sound: Sound::default(),
    }
}

fn click(at: [f64; 2]) -> Input {
    Input::Click {
        surface: SurfaceId::Window(7),
        at,
        button: Button::Left,
        count: 1,
        modifiers: Vec::new(),
    }
}

fn refused(native: Native, access: Access) -> String {
    Controller::open(native, access).err().unwrap().code
}

#[test]
fn desktop_controller_refuses_unsupported_access_before_launch() {
    let lock = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let native = |platform| {
        Native::new(
            platform,
            Command::new("unreachable"),
            lock.clone(),
            Duration::from_secs(1),
        )
    };
    let isolated = access(Scope::Desktop, Delivery::Isolated, Capture::None);
    assert_eq!(
        refused(native(Platform::Mac), isolated),
        "CAPABILITY_UNAVAILABLE"
    );
    for platform in [Platform::Linux, Platform::Windows] {
        let full = access(Scope::Desktop, Delivery::Shared, Capture::Recording);
        assert_eq!(refused(native(platform), full), "CAPABILITY_UNAVAILABLE");
    }
    let nothing = access(application(), Delivery::None, Capture::None);
    assert_eq!(refused(native(Platform::Mac), nothing), "INVALID_ARGUMENT");
    let mut eavesdrop = access(application(), Delivery::None, Capture::Screenshot);
    eavesdrop.sound.microphone = true;
    assert_eq!(
        refused(native(Platform::Mac), eavesdrop),
        "INVALID_ARGUMENT"
    );
    assert!(!lock.exists());
}

#[test]
fn desktop_input_requests_have_defaults_and_reject_unknown_fields() {
    let input: Input = serde_json::from_value(
        json!({"kind":"click","surface":{"kind":"window","id":7},"at":[0.5,0.5]}),
    )
    .unwrap();
    assert_eq!(input, click([0.5, 0.5]));
    assert!(
        serde_json::from_value::<Input>(json!({"kind":"text","text":"Acme","scope":"desktop"}))
            .is_err()
    );
}

#[cfg(unix)]
mod helper {
    use super::{
        Access, Capture, Command, Controller, Delivery, Duration, Input, Native, Platform, Scope,
        SurfaceId, access, application, click, json, refused,
    };
    use canonic_driver_kit::{
        desktop::{Cursor, Motion, Packet, Pointer, Reach, SoundSource},
        video::Frame,
    };
    use serde_json::Value;
    use std::path::PathBuf;

    struct Helper(PathBuf);

    impl Helper {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir(&dir).unwrap();
            Self(dir)
        }

        fn native(&self, scenario: &str) -> Native {
            let mut command = Command::new("python3");
            command
                .arg(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/tests/integration/desktop/controller.py"
                ))
                .arg(&self.0)
                .arg(scenario);
            Native::new(
                Platform::IsolatedHost,
                command,
                self.0.join("lease"),
                Duration::from_secs(5),
            )
        }

        fn open(&self, scenario: &str, access: Access) -> Controller {
            Controller::open(self.native(scenario), access).unwrap()
        }

        fn requests(&self, scenario: &str) -> Vec<Value> {
            std::fs::read_to_string(self.0.join(scenario))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn held(modifiers: Vec<String>) -> Input {
        Input::Click {
            surface: SurfaceId::Window(7),
            at: [0.5, 0.5],
            button: super::Button::Left,
            count: 1,
            modifiers,
        }
    }

    fn press(at: [f64; 2]) -> Input {
        Input::Press {
            surface: SurfaceId::Window(7),
            at,
        }
    }

    #[test]
    fn desktop_controller_keeps_ungranted_and_invalid_requests_from_the_helper() {
        let helper = Helper::new();
        let watch = access(application(), Delivery::None, Capture::Screenshot);
        let mut session = helper.open("watch", watch);
        assert_eq!(
            session.input(&click([0.5, 0.5])).unwrap_err().code,
            "PERMISSION_DENIED"
        );
        assert_eq!(
            session.input(&press([0.5, 0.5])).unwrap_err().code,
            "PERMISSION_DENIED"
        );
        let file = helper.0.join("clip.mp4");
        assert_eq!(
            session
                .record(SurfaceId::Window(7), &file, Duration::from_secs(1))
                .unwrap_err()
                .code,
            "PERMISSION_DENIED"
        );
        assert_eq!(
            session.stream(SurfaceId::Window(7)).unwrap_err().code,
            "PERMISSION_DENIED"
        );
        assert_eq!(session.screenshot(SurfaceId::Window(7)).unwrap(), b"PNG");
        session.close().unwrap();
        assert_eq!(
            helper.requests("watch"),
            ["admit", "open", "screenshot", "close"]
        );

        let type_only = access(application(), Delivery::Isolated, Capture::None);
        let mut session = helper.open("input", type_only);
        assert_eq!(
            session.screenshot(SurfaceId::Window(7)).unwrap_err().code,
            "PERMISSION_DENIED"
        );
        for input in [
            click([1.1, 0.5]),
            click([f64::NAN, 0.5]),
            press([0.5, -0.1]),
            Input::Text {
                text: String::new(),
            },
            Input::Key {
                name: "a".into(),
                modifiers: vec!["meta".into(), "meta".into()],
            },
            held(vec!["shift".into(); 5]),
            // The button's release needs the rest of the five-second timeout.
            Input::Drag {
                surface: SurfaceId::Window(7),
                from: [0.0, 0.0],
                to: [1.0, 1.0],
                button: super::Button::Left,
                duration_ms: 2501,
            },
        ] {
            assert_eq!(session.input(&input).unwrap_err().code, "INVALID_ARGUMENT");
        }
        let focus = Input::Focus {
            surface: SurfaceId::Window(7),
        };
        assert_eq!(session.input(&focus).unwrap_err().code, "PERMISSION_DENIED");
        for (name, modifiers) in [("s", vec!["meta"]), ("+", vec!["meta"]), ("f5", vec![])] {
            session
                .input(&Input::Key {
                    name: name.into(),
                    modifiers: modifiers.into_iter().map(String::from).collect(),
                })
                .unwrap();
        }
        session.input(&held(vec!["shift".into()])).unwrap();
        session.input(&press([0.5, 0.5])).unwrap();
        // Dropping releases the helper as an explicit close does.
        drop(session);
        assert_eq!(
            helper.requests("input"),
            [
                json!("admit"),
                json!("open"),
                json!({"kind":"key","usage":22,"modifiers":8}),
                // Plus is Shift and the equals key.
                json!({"kind":"key","usage":46,"modifiers":9}),
                json!({"kind":"key","usage":62,"modifiers":0}),
                json!({
                    "kind":"click", "surface":{"kind":"window","id":7}, "at":[0.5,0.5],
                    "button":"left", "count":1, "modifiers":1
                }),
                json!({"kind":"press", "surface":{"kind":"window","id":7}, "at":[0.5,0.5]}),
                json!("close"),
            ]
        );
    }

    #[test]
    fn desktop_pointer_travels_and_shows_a_cursor_only_when_asked() {
        let helper = Helper::new();
        let quiet = access(application(), Delivery::None, Capture::Screenshot);
        let mut session = helper.open("no-input", quiet);
        let error = session.set_pointer(Pointer::default()).unwrap_err();
        assert_eq!(error.code, "PERMISSION_DENIED");
        session.close().unwrap();

        let work = access(application(), Delivery::Isolated, Capture::None);
        let mut session = helper.open("pointer", work);
        session.surfaces(1, None).unwrap();
        session.input(&click([0.5, 0.5])).unwrap();
        for label in ["A".repeat(41), "two\nlines".into()] {
            let cursor = Some(Cursor {
                label,
                ..Cursor::default()
            });
            let error = session
                .set_pointer(Pointer {
                    cursor,
                    ..Pointer::default()
                })
                .unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT");
        }
        let natural = |cursor| Pointer {
            motion: Motion::Natural,
            cursor,
        };
        session.set_pointer(natural(None)).unwrap();
        session.input(&click([0.1, 0.1])).unwrap();
        // Nobody would see the way to a press without a cursor.
        session.input(&press([0.5, 0.5])).unwrap();
        session
            .set_pointer(natural(Some(Cursor::default())))
            .unwrap();
        session.input(&press([1.0, 1.0])).unwrap();
        session.input(&Input::Text { text: "A".into() }).unwrap();
        session.set_pointer(Pointer::default()).unwrap();
        session.input(&click([0.5, 0.5])).unwrap();
        session.close().unwrap();

        let requests = helper.requests("pointer");
        let ops: Vec<_> = requests.iter().map(|r| r["op"].as_str().unwrap()).collect();
        // Without natural movement, an action costs one request and no wait.
        assert_eq!(
            ops,
            [
                "admit", "open", "surfaces", "input", "pointer", "locate", "input", "input",
                "pointer", "locate", "input", "input", "pointer", "input", "close"
            ]
        );
        assert_eq!(requests[4]["cursor"], Value::Null);
        assert_eq!(
            requests[8]["cursor"],
            json!({"color":[10, 132, 255], "label":"", "captured":true})
        );
        for direct in [3, 7, 11, 13] {
            assert_eq!(requests[direct]["path"], json!([]));
        }
        // The window is 300 by 200 at 10, 20. Both movements start at its middle,
        // where the action before them ended. The far corner stays inside.
        for (travelled, end) in [(6, [40.0, 40.0]), (10, [309.0, 219.0])] {
            let path: Vec<[f64; 3]> =
                serde_json::from_value(requests[travelled]["path"].clone()).unwrap();
            let [_, x, y] = path[0];
            assert!((x - 160.0).hypot(y - 120.0) < 5.0, "{x}, {y}");
            let last = path.last().unwrap();
            assert!((last[1] - end[0]).hypot(last[2] - end[1]) < 0.001);
        }
    }

    #[test]
    fn desktop_reach_is_opt_in_and_needs_isolated_input() {
        let helper = Helper::new();
        let shared = access(application(), Delivery::Shared, Capture::None);
        let mut session = helper.open("shared-reach", shared);
        let error = session.set_reach(Reach::Window).unwrap_err();
        assert_eq!(error.code, "PERMISSION_DENIED");
        session.close().unwrap();

        let work = access(application(), Delivery::Isolated, Capture::None);
        let mut session = helper.open("reach", work);
        session.surfaces(1, None).unwrap();
        session.input(&click([0.5, 0.5])).unwrap();
        session.set_reach(Reach::Window).unwrap();
        // A system without the private calls leaves the controller usable.
        let error = session.set_reach(Reach::Active).unwrap_err();
        assert_eq!(error.code, "CAPABILITY_UNAVAILABLE");
        session.input(&click([0.5, 0.5])).unwrap();
        session.close().unwrap();

        let requests = helper.requests("reach");
        let levels: Vec<_> = requests[2..7]
            .iter()
            .map(|r| (r["op"].as_str().unwrap(), r["level"].as_str()))
            .collect();
        assert_eq!(
            levels,
            [
                ("surfaces", None),
                ("input", None),
                ("reach", Some("window")),
                ("reach", Some("active")),
                ("input", None),
            ]
        );
    }

    #[test]
    fn desktop_controller_recovers_from_refusals_and_stops_when_uncertain() {
        let helper = Helper::new();
        let full = access(Scope::Desktop, Delivery::Shared, Capture::Recording);
        let mut session = helper.open("obscured", full.clone());
        assert_eq!(session.surfaces(1, None).unwrap().items.len(), 1);
        assert_eq!(
            session.input(&click([0.5, 0.5])).unwrap_err().code,
            "TARGET_OBSCURED"
        );
        assert_eq!(
            session.input(&press([0.5, 0.5])).unwrap_err().code,
            "ELEMENT_NOT_FOUND"
        );
        assert!(session.surfaces(1, None).is_ok());
        session.close().unwrap();

        // An uncertain action ends input but keeps the recorded evidence.
        let mut session = helper.open("uncertain", full.clone());
        let file = helper.0.join("clip.mp4");
        session
            .record(SurfaceId::Display(1), &file, Duration::from_mins(1))
            .unwrap();
        assert_eq!(
            session.input(&click([0.5, 0.5])).unwrap_err().code,
            "INPUT_UNCERTAIN"
        );
        assert_eq!(
            session.input(&click([0.5, 0.5])).unwrap_err().code,
            "SESSION_STOPPED"
        );
        assert_eq!(session.finish_recording().unwrap().duration_ms, 1500);
        session.close().unwrap();
        assert_eq!(helper.requests("uncertain").len(), 6);

        let mut session = helper.open("lost", full);
        assert_eq!(
            session.input(&click([0.5, 0.5])).unwrap_err().code,
            "INPUT_UNCERTAIN"
        );
        assert!(session.close().is_err());
    }

    #[test]
    fn desktop_surfaces_page_through_one_list() {
        let helper = Helper::new();
        let full = access(Scope::Desktop, Delivery::Shared, Capture::None);
        let mut session = helper.open("pages", full);
        for limit in [0, 101] {
            assert_eq!(
                session.surfaces(limit, None).unwrap_err().code,
                "INVALID_ARGUMENT"
            );
        }
        let mut after = None;
        let mut pages = Vec::new();
        loop {
            let page = session.surfaces(2, after).unwrap();
            pages.push(page.items.iter().map(|s| s.id).collect::<Vec<_>>());
            after = page.next;
            if after.is_none() {
                break;
            }
        }
        // The large third row ends its page early instead of failing.
        assert_eq!(
            pages,
            [
                vec![SurfaceId::Window(7), SurfaceId::Window(8)],
                vec![SurfaceId::Window(9)],
                vec![SurfaceId::Window(10)],
            ]
        );
        let unknown = session.surfaces(2, Some(SurfaceId::Window(99)));
        assert_eq!(unknown.unwrap_err().code, "STALE_ELEMENT");
        let display = Input::Focus {
            surface: SurfaceId::Display(1),
        };
        assert_eq!(
            session.input(&display).unwrap_err().code,
            "INVALID_ARGUMENT"
        );
        session.close().unwrap();
        assert_eq!(
            helper.requests("pages"),
            ["admit", "open", "surfaces", "close"]
        );
    }

    #[test]
    fn desktop_controller_refuses_a_host_that_changes_the_access() {
        let helper = Helper::new();
        let isolated = access(Scope::Desktop, Delivery::Isolated, Capture::None);
        assert_eq!(
            refused(helper.native("downgrade"), isolated),
            "CAPABILITY_UNAVAILABLE"
        );
        assert_eq!(helper.requests("downgrade"), ["admit", "close"]);
    }

    #[test]
    fn desktop_recordings_need_a_bounded_length_and_an_absolute_mp4_path() {
        let helper = Helper::new();
        let full = access(Scope::Desktop, Delivery::None, Capture::Recording);
        let mut session = helper.open("record", full);
        let good = helper.0.join("clip.mp4");
        let minute = Duration::from_mins(1);
        for (file, limit) in [
            (PathBuf::from("clip.mp4"), minute),
            (helper.0.join("clip.mov"), minute),
            (good.clone(), Duration::from_millis(99)),
            (good, Duration::from_secs(601)),
        ] {
            assert_eq!(
                session
                    .record(SurfaceId::Display(1), &file, limit)
                    .unwrap_err()
                    .code,
                "INVALID_ARGUMENT"
            );
        }
        session.close().unwrap();
        assert_eq!(helper.requests("record"), ["admit", "open", "close"]);
    }

    fn packets() -> [Packet; 2] {
        [
            Packet::Video(Frame {
                sequence: 1,
                width: 640,
                height: 480,
                time: Duration::from_micros(1500),
                keyframe: true,
                data: b"key".to_vec(),
            }),
            Packet::Sound {
                source: SoundSource::System,
                time: Duration::from_micros(2000),
                samples: vec![1, -1, 2, -2],
            },
        ]
    }

    #[test]
    fn desktop_streams_deliver_their_own_packets_until_stopped() {
        let helper = Helper::new();
        let mut full = access(Scope::Desktop, Delivery::Shared, Capture::Recording);
        full.sound.system = true;
        let mut session = helper.open("stream", full.clone());
        let mut stream = session.stream(SurfaceId::Window(7)).unwrap();
        // The helper also sends the microphone, which this grant leaves out.
        assert_eq!(stream.by_ref().take(2).collect::<Vec<_>>(), packets());
        // A refused second stream leaves the first one running.
        assert_eq!(
            session.stream(SurfaceId::Window(9)).unwrap_err().code,
            "TARGET_BUSY"
        );
        session.stop_stream().unwrap();
        assert_eq!(stream.next(), None);
        session.stop_stream().unwrap();
        let mut stream = session.stream(SurfaceId::Window(7)).unwrap();
        assert_eq!(stream.by_ref().take(2).collect::<Vec<_>>(), packets());
        session.close().unwrap();
        assert_eq!(stream.next(), None);

        let mut session = helper.open("ended", full);
        let stream = session.stream(SurfaceId::Window(7)).unwrap();
        assert_eq!(stream.collect::<Vec<_>>(), packets());
        session.close().unwrap();
    }
}
