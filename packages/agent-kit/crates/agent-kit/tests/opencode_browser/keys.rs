use super::{Action, Call, Error, View, json};
use canonic_agent_kit::opencode::tools::browser::keys::{Platform, events};

#[test]
fn select_all_is_specific_to_the_browser_platform_and_exact_chord() {
    for key in ["Command+A", "cmd+a", "Meta+A", "Super+a"] {
        let [down, up] = events(key, Platform::Mac).unwrap();
        assert_eq!(down["commands"], json!(["selectAll"]));
        assert_eq!(down["modifiers"], 4);
        assert_eq!(down["code"], "KeyA");
        assert!(up.get("commands").is_none());
        assert!(down.get("text").is_none());
        assert!(
            events(key, Platform::Other).unwrap()[0]
                .get("commands")
                .is_none()
        );
    }
    for key in ["Ctrl+A", "Shift+Meta+A", "Meta+Z", "a"] {
        assert!(
            events(key, Platform::Mac).unwrap()[0]
                .get("commands")
                .is_none()
        );
    }
}

#[test]
fn preflight_refuses_a_forbidden_step_before_dispatch() {
    let view = View {
        instance: "one".into(),
        document: "two".into(),
        focused: true,
        visible: true,
    };
    for key in [
        "Ctrl+c",
        "cmd+V",
        "Meta+Shift+x",
        "Shift+Insert",
        "control+insert",
        "Shift+Delete",
        "Shift+F10",
        "ContextMenu",
    ] {
        let args = json!({"tabID":"tab","keys":["Space",key]});
        let call = Call {
            native: "session",
            expected: &view,
            action: Action::Press,
            input: &args,
            upload: None,
        };
        assert_eq!(call.key_events(Platform::Other), Err(Error::Denied));
    }
    for key in ["command+", "Ctrl+KeyV", "Control+paste", "OS+A", "F25"] {
        assert_eq!(events(key, Platform::Mac), Err(Error::Input));
    }
    for (key, code, vk) in [
        ("Option+ArrowLeft", "ArrowLeft", 37),
        ("7", "Digit7", 55),
        ("F12", "F12", 123),
    ] {
        let [down, up] = events(key, Platform::Other).unwrap();
        assert_eq!(down["code"], code);
        assert_eq!(up["windowsVirtualKeyCode"], vk);
        assert!(up.get("text").is_none());
    }
    assert_eq!(events("🌿", Platform::Other).unwrap()[0]["text"], "🌿");
    assert_eq!(events("Return", Platform::Other).unwrap()[0]["text"], "\r");
}
