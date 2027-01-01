//! Product-owned Android boot/recovery policy over Driver Kit's Android driver.
pub use canonic_driver_kit_android::android::*;
pub(crate) mod lifecycle;

use serde_json::{Value, json};

pub(crate) async fn doctor(adb: &Android, target: &str) -> crate::error::Result<Value> {
    let mut report = adb.doctor(target).await?;
    if report["usbInstallVerification"]["enabled"] == true {
        report["usbInstallVerification"]["warning"] = json!(
            "Google Play Protect may ask whether to send an installed app for a security check, and the install waits for the answer; pass playProtect to app_install or answer it on the device"
        );
    }
    if let Some(checks) = report["checks"].as_object_mut() {
        for check in checks
            .values_mut()
            .filter(|check| check["state"] != "ready")
        {
            check["nextAction"] = if check["observedState"] == "absent" {
                json!("target_list")
            } else {
                json!("doctor")
            };
        }
    }
    Ok(report)
}
