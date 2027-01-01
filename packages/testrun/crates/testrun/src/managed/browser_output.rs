//! Adapt browser status and refusal data to Testrun's client contract.
use crate::error::Error;
use serde_json::{Value, json};

pub(super) fn refusal(mut error: Error) -> Error {
    if error.code == "NOT_CONNECTED" {
        error.details.get_or_insert_with(|| json!({}))["nextAction"] = json!("browser_connect");
        return error;
    }
    if error.message != crate::browser::runtime::LIFECYCLE_REFUSAL {
        return error;
    }
    let message = match error.code.as_str() {
        "invalid_cursor" => "invalid_cursor: restart without a cursor",
        "CAPABILITY_UNAVAILABLE" => {
            "Read browser_doctor for this engine's operation scope and use a supported request"
        }
        "PRIVATE_STATE_REQUIRED" => {
            "Use an absolute private regular state JSON file in a private directory owned by this user"
        }
        "STORAGE_BOUNDS" => "Use a storage-state file of at most 1 MiB",
        "STORAGE_CAPACITY" => "Forget an owned storage snapshot before registering another",
        "STORAGE_MERGE_UNSUPPORTED" => {
            "Firefox and WebKit only replace storage; use mode replace, or merge on Chrome"
        }
        "STORAGE_FORMAT_UNSUPPORTED" => {
            "Register a testrun-chrome-storage-v1 or Playwright storage-state file"
        }
        "STORAGE_BACKEND_MISMATCH" => {
            "Register a snapshot that Chrome exported, or a Playwright storage-state file"
        }
        "STORAGE_TYPE_NOT_INCLUDED" => {
            "Declare every storage type the snapshot's origins carry in its included section"
        }
        "CACHE_STORAGE_UNSUPPORTED" => "Cache Storage is available on Chrome only",
        "BODY_RETENTION_UNSUPPORTED" => {
            "This browser can't retain response bodies across navigation; start without retainResponseBodies and read each body before navigating"
        }
        "CACHE_STORAGE_PAGE_REQUIRED" => {
            "Open a page in the context with page_create, then read its Cache Storage"
        }
        "CACHE_STORAGE_ENTRY_BOUNDS" => {
            "The cache holds more than 1000 entries; read one entry by url instead"
        }
        "WEB_STORAGE_READ_BOUNDS" | "CACHE_STORAGE_READ_BOUNDS" => {
            "The stored value exceeds 1 MiB and cannot be returned"
        }
        "EVENT_HISTORY_EXPIRED" => {
            "Read events_read for the retained cursor range and inspect current state before starting a new event wait; do not repeat the triggering action automatically"
        }
        "EVENT_CURSOR_AHEAD" => "Use a cursor returned by events_read for this browser connection",
        "CONTROL_NOT_OWNED" | "STALE_CONTROL_LEASE" | "CONTROL_HANDOFF_PENDING" => {
            "Read control_status and explicitly acquire the current controlVersion before new input"
        }
        "SESSION_UNCERTAIN" => {
            "Close owned pages with uncertain input before retrying control handoff"
        }
        _ => "Browser lifecycle request refused; inspect browser_status",
    };
    error.message = message.into();
    if let Some(details) = &mut error.details
        && details.get("partial").is_some()
    {
        details["nextAction"] = if matches!(
            error.code.as_str(),
            "SESSION_UNCERTAIN" | "CONTROL_HANDOFF_FAILED" | "STALE_CONTROL_LEASE"
        ) {
            json!("control_status")
        } else {
            json!("browser_status")
        };
    }
    error
}

/// The manager stamps live status. The remote client preserves that identity.
pub(super) fn present(name: &str, value: &mut Value) {
    if value["live"] == false || !matches!(name, "browser_status" | "browser_connect") {
        return;
    }
    if let Some(rows) = value.get_mut("browsers").and_then(Value::as_array_mut) {
        for row in rows {
            snapshot(row);
        }
        value["testrunVersion"] = json!(env!("CARGO_PKG_VERSION"));
    } else if value.get("browser").is_some() || value.get("operations").is_some() {
        snapshot(value);
    }
}

pub(super) fn snapshot(value: &mut Value) {
    if value["live"] == false {
        return;
    }
    value["testrunVersion"] = json!(env!("CARGO_PKG_VERSION"));
    if value.get("operation").is_none()
        && ((!value["failure"].is_null() && value["browser"].is_null())
            || value["browser"]["phase"] == "lost")
    {
        value["nextAction"] = json!("browser_disconnect");
    }
}

pub(super) fn compact(args: &Value, status: Value) -> crate::error::Result<Value> {
    let manager = status.get("testrunVersion").cloned();
    let mut reply =
        crate::browser::runtime::compact_manager_status(args, status).map_err(refusal)?;
    if let Some(version) = manager {
        reply["testrunVersion"] = version;
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_guidance_stays_on_the_affected_connection() {
        let mut page = json!({"browsers":[
            {"targetId":"a","browser":null,"failure":"BUNDLE_CORRUPT"},
            {"targetId":"b","browser":{"phase":"lost"}},
            {"targetId":"c","browser":null,"failure":null}
        ]});
        present("browser_status", &mut page);
        assert_eq!(page["testrunVersion"], env!("CARGO_PKG_VERSION"));
        assert_eq!(
            page["browsers"][0]["testrunVersion"],
            page["testrunVersion"]
        );
        assert_eq!(page["browsers"][0]["nextAction"], "browser_disconnect");
        assert_eq!(page["browsers"][1]["nextAction"], "browser_disconnect");
        assert!(page["browsers"][2].get("nextAction").is_none());
    }

    #[test]
    fn only_manager_status_carries_the_product_version() {
        let mut discovery = json!({"browsers":[{"engine":"chrome"}]});
        present("browser_list", &mut discovery);
        assert_eq!(discovery, json!({"browsers":[{"engine":"chrome"}]}));
        let mut history = json!({"targetId":"a","operations":[]});
        present("browser_status", &mut history);
        assert_eq!(history["testrunVersion"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn remote_compaction_preserves_manager_identity_and_native_failure_text() {
        let id = uuid::Uuid::new_v4();
        let args = json!({"operationId":id});
        let status = json!({"testrunVersion":"older","targetId":"a",
            "operation":{"id":id,"settled":true},"browser":{"phase":"lost"}});
        let result = compact(&args, status).unwrap();
        assert_eq!(result["testrunVersion"], "older");
        assert!(result.get("nextAction").is_none());
        let list = json!({"testrunVersion":"older","browsers":[]});
        assert_eq!(compact(&json!({}), list.clone()).unwrap(), list);
        let error = compact(&args, list).unwrap_err();
        assert_eq!(error.code, "UNKNOWN_OPERATION");
        assert!(error.message.contains("browser_status"));
        let specific = refusal(Error::new("invalid_cursor", "Snapshot changed"));
        assert_eq!(specific.message, "Snapshot changed");
    }

    #[test]
    fn offline_status_does_not_claim_a_live_version() {
        let mut page = json!({"live":false,"browsers":[]});
        present("browser_status", &mut page);
        assert!(page.get("testrunVersion").is_none());
    }

    #[test]
    fn evidence_on_an_absent_connection_keeps_the_recovery_command() {
        let owners = crate::browser::runtime::Owners::default();
        let target = crate::browser::runtime::target(uuid::Uuid::new_v4());
        let operation = uuid::Uuid::new_v4().to_string();
        let error = owners
            .diagnostic_operation(
                "pool",
                &target,
                &operation,
                &json!({"operation":"context_list"}),
            )
            .unwrap_err();
        assert_eq!(error.code, "NOT_CONNECTED");
        assert_eq!(
            refusal(error).details.unwrap()["nextAction"],
            "browser_connect"
        );
    }

    #[test]
    fn partial_failures_preserve_evidence_and_direct_recovery() {
        let error = refusal(
            Error::new("SESSION_UNCERTAIN", "Browser operation refused")
                .details(json!({"partial":{"accepted":true}})),
        );
        let details = error.details.unwrap();
        assert_eq!(details["partial"]["accepted"], true);
        assert_eq!(details["nextAction"], "control_status");
    }
}
