//! Plays planned mouse actions and natural swipes. `adb shell input` can't hover,
//! press other mouse buttons or follow a curved path, so a bundled helper does.
use super::{Android, helper::Helper};
use crate::error::{Error, Result};
use canonic_driver_kit_device::pointer::Plan;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::Duration;

const POINTER: Helper = Helper {
    name: "pointer",
    dex: include_bytes!(concat!(env!("OUT_DIR"), "/pointer.dex")),
    finishes: true,
};

impl Android {
    /// Play one complete plan. Apps receive real mouse events, but Android may not
    /// draw its mouse cursor. When `timeout` ends first, the device still finishes
    /// the plan, so that no button or finger stays down.
    pub async fn play(
        &self,
        serial: &str,
        plan: &Plan,
        display: Option<&crate::ui::Display>,
        timeout: Duration,
    ) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        let (width, height) = tokio::time::timeout_at(deadline, self.dimensions(serial))
            .await
            .map_err(|_| {
                Error::new(
                    "TIMEOUT",
                    "Reading the display size took too long; nothing was sent",
                )
            })??;
        if let Some(display) = display {
            display.validate(width, height)?;
        }
        let mut request = json!(plan);
        request["size"] = json!([width, height]);
        let bytes = self
            .helper(
                serial,
                &POINTER,
                "play",
                request.to_string().as_bytes(),
                4096,
                deadline.saturating_duration_since(tokio::time::Instant::now()),
            )
            .await
            .map_err(|error| unknown().details(json!({"cause":error.code})))?;
        reply(&bytes)
    }
}

fn unknown() -> Error {
    Error::new(
        "OUTCOME_UNKNOWN",
        "Android may have received part of the input; observe before acting again",
    )
}

fn reply(bytes: &[u8]) -> Result<Value> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Reply {
        version: u32,
        completed: Option<bool>,
        code: Option<String>,
    }
    let reply: Reply = serde_json::from_slice(bytes).map_err(|_| unknown())?;
    match (reply.version, reply.completed, reply.code.as_deref()) {
        (1, Some(true), None) => Ok(json!({"completed":true,"observed":false})),
        (1, None, Some("CAPABILITY_UNAVAILABLE")) => Err(Error::new(
            "CAPABILITY_UNAVAILABLE",
            "This device doesn't let the pointer helper send input; nothing was sent. Some phones need a developer option that allows input over USB",
        )),
        _ => Err(unknown()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_helper_that_sent_nothing_reports_a_certain_failure() {
        assert!(reply(br#"{"version":1,"completed":true}"#).is_ok());
        let refused = reply(br#"{"version":1,"code":"CAPABILITY_UNAVAILABLE"}"#).unwrap_err();
        assert_eq!(refused.code, "CAPABILITY_UNAVAILABLE");
        for bytes in [
            &br#"{"version":1,"code":"OUTCOME_UNKNOWN"}"#[..],
            br#"{"version":2,"completed":true}"#,
            br#"{"version":1,"completed":false}"#,
            b"",
        ] {
            assert_eq!(reply(bytes).unwrap_err().code, "OUTCOME_UNKNOWN");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_helper_receives_the_plan_with_the_current_display_size() {
        use canonic_driver_kit_device::{pointer::natural_swipe, ui::Point};
        use std::os::unix::fs::PermissionsExt;
        let directory = tempfile::tempdir().unwrap();
        let adb = directory.path().join("adb");
        std::fs::write(
            &adb,
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\ncase \"$4\" in\n\"'dumpsys' 'input'\") echo '  Viewport INTERNAL: displayId=0, logicalFrame=[0, 0, 240, 108]' ;;\n-T) cat > received; printf '{\"version\":1,\"completed\":true}' ;;\n*) exit 1 ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&adb, std::fs::Permissions::from_mode(0o700)).unwrap();
        let adapter = Android { adb };
        let (from, to) = (Point { x: 0.5, y: 0.8 }, Point { x: 0.5, y: 0.2 });
        let plan = natural_swipe(from, to, 300).unwrap();
        let stale = crate::ui::Display {
            display_id: "main".into(),
            geometry_version: "108x240".into(),
        };
        let timeout = Duration::from_secs(5);
        let error = adapter
            .play("owned-fixture", &plan, Some(&stale), timeout)
            .await
            .unwrap_err();
        assert_eq!(error.code, "STALE_GEOMETRY");
        assert!(!directory.path().join("received").exists());

        adapter
            .play("owned-fixture", &plan, None, timeout)
            .await
            .unwrap();
        let received = std::fs::read(directory.path().join("received")).unwrap();
        let request: Value = serde_json::from_slice(&received[POINTER.dex.len()..]).unwrap();
        assert_eq!(request["size"], json!([240, 108]));
        assert_eq!(request["tool"], "touch");
        assert_eq!(request["press"]["button"], "left");
        assert!(request["drag"].as_array().unwrap().len() > 2);
        assert_eq!(request["drag"], json!(plan)["drag"]);
    }
}
