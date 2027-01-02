use super::{
    Action, Command, Duration, Mode, Native, NonZeroU32, Platform, Session, Strategy, json, plan,
    selector,
};
use canonic_driver_kit::desktop::{
    Access, Button, Capture, Controller, Cursor, Delivery, Input, Motion, Packet, Pointer, Reach,
    Scope, Sound, SurfaceId,
    native::{MACOS_AGENT, MACOS_CONTROLLER, MACOS_OWNER},
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Stdio,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn build(&self, name: &str, source: &str, file: &Path) {
        let script = self.0.join(format!("{name}.swift"));
        fs::write(&script, source).unwrap();
        let output = Command::new("swiftc")
            .args(["-swift-version", "5", "-module-cache-path"])
            .arg(self.0.join("cache"))
            .arg(&script)
            .arg("-o")
            .arg(file)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn bundle(&self, name: &str, source: &str, properties: &str) -> PathBuf {
        let bundle = self.0.join(format!("{name}.app"));
        let bin = bundle.join("Contents/MacOS");
        fs::create_dir_all(&bin).unwrap();
        let plist = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>{name}</string>
<key>CFBundleIdentifier</key><string>com.example.{name}</string>
<key>CFBundlePackageType</key><string>APPL</string>
{properties}
</dict></plist>"#
        );
        fs::write(bundle.join("Contents/Info.plist"), plist).unwrap();
        self.build(name, source, &bin.join(name));
        bundle
    }

    fn agent(&self, target: &Path) -> PathBuf {
        self.bundle(
            "Agent",
            MACOS_AGENT,
            &format!(
                "<key>LSUIElement</key><true/><key>DriverKitJavaBackground</key><true/>
             <key>DriverKitTargetPath</key><string>{}</string>
             <key>DriverKitTargetID</key><string>com.example.Acme</string>",
                target.display()
            ),
        )
    }

    fn native(&self, executable: &Path) -> Native {
        Native::new(
            Platform::Mac,
            Command::new(executable),
            self.0.join("lease"),
            Duration::from_secs(20),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn desktop_agent_replaces_itself_with_the_pinned_executable() {
    let fixture = Fixture::new();
    let target = fixture.bundle(
        "Acme",
        r#"import Foundation
print(ProcessInfo.processInfo.processIdentifier)
print(ProcessInfo.processInfo.environment["JAVA_TOOL_OPTIONS"] ?? "missing")
print(ProcessInfo.processInfo.environment["ACME_UNRELATED"] ?? "absent")
print(CommandLine.arguments.count)"#,
        "",
    );
    let agent = fixture.agent(&target);
    let executable = agent.join("Contents/MacOS/Agent");
    let child = Command::new(&executable)
        .env("ACME_UNRELATED", "private")
        .arg("ignored")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "{:?}", output.status);
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("{pid}\n-Dapple.awt.BackgroundOnly=true\nabsent\n1\n")
    );
    let binary = target.join("Contents/MacOS/Acme");
    let outside = fixture.0.join("redirected");
    fs::rename(&binary, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &binary).unwrap();
    assert_eq!(Command::new(&executable).status().unwrap().code(), Some(30));
    fs::rename(&target, fixture.0.join("Moved.app")).unwrap();
    assert_eq!(Command::new(&executable).status().unwrap().code(), Some(30));
}

#[test]
fn desktop_native_owner_rejects_a_missing_bundle_before_accessibility() {
    use std::io::Write;
    let fixture = Fixture::new();
    let owner = fixture.0.join("owner");
    let probe = r#"
if CommandLine.arguments.last == "--test-pending" {
    let pending = Owner()
    pending.launching = true
    guard !pending.close() else { exit(1) }
    pending.budget = 1
    DispatchQueue.main.async { pending.launching = false }
    exit(pending.close() ? 0 : 1)
}
"#;
    fixture.build("Owner", &format!("{probe}\n{MACOS_OWNER}"), &owner);
    assert!(
        Command::new(&owner)
            .arg("--test-pending")
            .status()
            .unwrap()
            .success()
    );
    let mut request = plan();
    request.path = fixture.0.join("Missing.app");
    assert_eq!(
        super::refused(fixture.native(&owner), request),
        "INVALID_ARGUMENT"
    );
    let mut child = Command::new(&owner)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"{\"op\":\"open\"}\n")
        .unwrap();
    assert!(child.wait().unwrap().success());
}

fn running(path: PathBuf, pid: u32, input: Delivery, capture: Capture) -> Access {
    Access {
        scope: Scope::Application {
            path,
            application: "com.example.Acme".into(),
            pid: NonZeroU32::new(pid).unwrap(),
        },
        input,
        capture,
        sound: Sound::default(),
    }
}

#[test]
fn desktop_native_controller_checks_the_application_before_permissions() {
    let fixture = Fixture::new();
    let helper = fixture.0.join("controller");
    fixture.build("Controller", MACOS_CONTROLLER, &helper);
    let target = fixture.bundle("Acme", "print(1)", "");
    let open = |path: PathBuf| {
        // This test process is not the requested application.
        let access = running(path, std::process::id(), Delivery::Shared, Capture::None);
        Controller::open(fixture.native(&helper), access)
            .err()
            .unwrap()
            .code
    };
    assert_eq!(open(fixture.0.join("Missing.app")), "INVALID_ARGUMENT");
    assert_eq!(open(target), "STALE_TARGET");
}

/// The average column of the magenta pixels in a screenshot, if it has any.
fn magenta(fixture: &Fixture, png: &[u8]) -> Option<usize> {
    let (picture, bitmap) = (fixture.0.join("shot.png"), fixture.0.join("shot.bmp"));
    fs::write(&picture, png).unwrap();
    let status = Command::new("/usr/bin/sips")
        .args(["-s", "format", "bmp"])
        .arg(&picture)
        .arg("--out")
        .arg(&bitmap)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
    let data = fs::read(bitmap).unwrap();
    let number = |at: usize| u32::from_le_bytes(data[at..at + 4].try_into().unwrap()) as usize;
    let (pixels, width, size) = (number(10), number(18), number(28) >> 3 & 0xF);
    let row = (width * size).next_multiple_of(4);
    let columns: Vec<_> = data[pixels..]
        .chunks(row)
        .flat_map(|row| row.chunks_exact(size).take(width).enumerate())
        // Red and blue are equal, so their order doesn't matter. Displays vary the exact color.
        .filter(|(_, pixel)| pixel[0] > 200 && pixel[1] < 100 && pixel[2] > 200)
        .map(|(column, _)| column)
        .collect();
    (columns.len() > 50).then(|| columns.iter().sum::<usize>() / columns.len())
}

/// The cursor appears in display captures when asked, and follows the pointer.
fn shows_its_cursor(fixture: &Fixture, controller: &mut Controller, window: SurfaceId) {
    let surfaces = controller.surfaces(100, None).unwrap().items;
    let target = surfaces.iter().find(|s| s.id == window).unwrap();
    let display = surfaces
        .iter()
        .find(|s| {
            matches!(s.id, SurfaceId::Display(_))
                && (s.x..s.x + s.width).contains(&target.x)
                && (s.y..s.y + s.height).contains(&target.y)
        })
        .unwrap()
        .id;
    let mut show = |captured| {
        let cursor = Some(Cursor {
            color: [255, 0, 255],
            label: "Acme agent".into(),
            captured,
        });
        let motion = Motion::Natural;
        controller.set_pointer(Pointer { motion, cursor }).unwrap();
        magenta(fixture, &controller.screenshot(display).unwrap())
    };
    assert_eq!(show(false), None);
    let before = show(true).unwrap();
    controller
        .input(&Input::Move {
            surface: window,
            at: [0.05, 0.9],
        })
        .unwrap();
    // The cursor started in the middle of a 180-point window.
    let after = magenta(fixture, &controller.screenshot(display).unwrap()).unwrap();
    assert!(after + 60 < before, "{before} to {after}");
}

#[test]
#[ignore = "requires an explicitly selected live macOS desktop, Accessibility and Screen Recording"]
fn desktop_live_controller_clicks_and_records_one_background_application() {
    struct Running(std::process::Child);
    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let fixture = Fixture::new();
    let helper = fixture.0.join("controller");
    let owner = fixture.0.join("owner");
    fixture.build("Controller", MACOS_CONTROLLER, &helper);
    fixture.build("Owner", MACOS_OWNER, &owner);
    let target = fixture.bundle("Acme", include_str!("Acme.swift"), "");
    let app = Running(
        Command::new(target.join("Contents/MacOS/Acme"))
            .spawn()
            .unwrap(),
    );
    let access = running(
        target.clone(),
        app.0.id(),
        Delivery::Isolated,
        Capture::Recording,
    );
    let until = std::time::Instant::now() + Duration::from_secs(8);
    // A new process takes a moment to register, then to show its window.
    let mut controller = loop {
        match Controller::open(fixture.native(&helper), access.clone()) {
            Ok(controller) => break controller,
            Err(error) if error.code == "STALE_TARGET" && std::time::Instant::now() < until => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => panic!("{error}"),
        }
    };
    let window = loop {
        let surfaces = controller.surfaces(100, None).unwrap();
        if let Some(window) = surfaces.items.iter().find(|s| s.title == "Acme") {
            break window.id;
        }
        assert!(std::time::Instant::now() < until, "window did not appear");
        std::thread::sleep(Duration::from_millis(100));
    };
    shows_its_cursor(&fixture, &mut controller, window);
    let file = fixture.0.join("clip.mp4");
    controller
        .record(window, &file, Duration::from_secs(30))
        .unwrap();
    let stream = controller.stream(window).unwrap();
    controller.set_reach(Reach::Active).unwrap();
    controller
        .input(&Input::Click {
            surface: window,
            at: [0.5, 0.64],
            button: Button::Left,
            count: 1,
            modifiers: Vec::new(),
        })
        .unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(!controller.screenshot(window).unwrap().is_empty());
    controller.stop_stream().unwrap();
    let frames: Vec<_> = stream
        .map(|packet| match packet {
            Packet::Video(frame) => frame,
            Packet::Sound { .. } => panic!("sound was not granted"),
        })
        .collect();
    // The button changes, so at least one frame follows the opening keyframe.
    assert!(frames[0].keyframe && frames.len() > 1);
    assert!(frames.is_sorted_by(|a, b| a.sequence < b.sequence && a.time < b.time));
    let clip = controller.finish_recording().unwrap();
    assert!(clip.duration_ms >= 1000);
    assert_eq!(clip.bytes, fs::metadata(&file).unwrap().len());
    let mut press = |at| {
        controller.input(&Input::Press {
            surface: window,
            at,
        })
    };
    // The title bar has nothing to press. A refusal leaves the controller usable.
    assert_eq!(press([0.5, 0.1]).unwrap_err().code, "ELEMENT_NOT_FOUND");
    press([0.5, 0.64]).unwrap();
    controller.close().unwrap();

    // The system counts this child's sound together with this test's other children.
    let heard = Access {
        sound: Sound {
            system: true,
            microphone: false,
        },
        ..access
    };
    let refused = Controller::open(fixture.native(&helper), heard);
    assert_eq!(refused.err().unwrap().code, "CAPABILITY_UNAVAILABLE");

    let mut request = plan();
    request.path = target;
    request.application = "com.example.Acme".into();
    request.mode = Mode::Background;
    request.strategy = Strategy::Attach {
        pid: NonZeroU32::new(app.0.id()).unwrap(),
    };
    let mut session = Session::open(fixture.native(&owner), request).unwrap();
    // The button got one mouse click, then one accessibility press, and nothing else.
    let both = selector(json!({"role":"button","name":"clicked then pressed"}));
    let after = std::time::Instant::now() + Duration::from_secs(4);
    while session.read(&both).is_err() {
        assert!(std::time::Instant::now() < after, "button did not get both");
        std::thread::sleep(Duration::from_millis(75));
    }
    session.close().unwrap();
}

#[test]
#[ignore = "requires an explicitly selected live macOS test desktop and Accessibility"]
fn desktop_live_acme_handoff() {
    let fixture = Fixture::new();
    let owner = fixture.0.join("owner");
    fixture.build("Owner", MACOS_OWNER, &owner);
    let target = fixture.bundle("Acme", include_str!("Acme.swift"), "");
    let agent = fixture.agent(&target);
    let mut request = plan();
    request.path = target;
    request.application = "com.example.Acme".into();
    request.strategy = Strategy::AgentHandoff { agent };
    let mut session = Session::open(fixture.native(&owner), request.clone()).unwrap();
    assert_eq!(
        super::refused(fixture.native(&owner), request),
        "TARGET_BUSY"
    );
    let button = selector(json!({"role":"button","name":"Test"}));
    let until = std::time::Instant::now() + Duration::from_secs(8);
    loop {
        match session.read(&button) {
            Ok(_) => break,
            Err(error)
                if matches!(error.code.as_str(), "ELEMENT_NOT_FOUND" | "INCONCLUSIVE")
                    && std::time::Instant::now() < until =>
            {
                std::thread::sleep(Duration::from_millis(75))
            }
            Err(error) => panic!("{error}"),
        }
    }
    session.act(&button, &Action::Press {}).unwrap();
    let advanced = selector(json!({"role":"button","name":"Done"}));
    let after = std::time::Instant::now() + Duration::from_secs(4);
    while session.read(&advanced).is_err() {
        assert!(std::time::Instant::now() < after, "button did not advance");
        std::thread::sleep(Duration::from_millis(75));
    }
    session.close().unwrap();
}
