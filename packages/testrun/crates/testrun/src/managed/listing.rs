//! Discovery listings with the live capabilities of connected devices.
//! Discovery runs in the client's process, while capabilities a device actor
//! verifies, such as a registered keyboard, live in each managed device actor.
use super::Caller;
use super::remote::Client;
use serde_json::{Value, json};
use std::time::Duration;

impl Client {
    /// `list` with each connected device's capabilities replaced by the ones
    /// its device actor reports. Older managers expose them through status.
    pub(crate) async fn with_held_capabilities(&mut self, mut list: Value) -> Value {
        let target_ids: Vec<_> = list["targets"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|row| row["targetId"].as_str())
            .collect();
        if target_ids.is_empty() {
            return list;
        }
        if let Ok(Ok(status)) = tokio::time::timeout(Duration::from_secs(3), async {
            match self
                .control("held_capabilities", json!({"targetIds":target_ids}))
                .await
            {
                Err(error)
                    if error.code == "OWNER_PROTOCOL"
                        && error
                            .details
                            .as_ref()
                            .is_some_and(|details| details["reason"] == "unknown_action") =>
                {
                    self.call("status", json!({})).await
                }
                result => result,
            }
        })
        .await
        {
            overlay(&mut list, &status);
        }
        list
    }
}

impl Caller {
    pub(super) async fn target_capabilities(&self) -> Option<Value> {
        let connection = self.selected(&self.directory().ok()?).ok()?;
        if !connection.held().ok()? {
            return None;
        }
        let status = tokio::time::timeout(
            Duration::from_secs(1),
            Self::send(&connection, json!({"kind":"status"})),
        )
        .await
        .ok()?
        .ok()?;
        if status["state"] != "ready" {
            return None;
        }
        status["target"]
            .get("capabilities")
            .filter(|value| value.is_object())
            .cloned()
    }
}

/// Older status replies can describe one target at the top level.
fn overlay(list: &mut Value, reply: &Value) {
    if reply["owner"] == "absent" {
        return;
    }
    let Some(targets) = list["targets"].as_array_mut() else {
        return;
    };
    let held_targets = reply["targets"]
        .as_array()
        .map_or(std::slice::from_ref(reply), Vec::as_slice);
    for held in held_targets {
        if held["nextAction"] == "connect" {
            continue;
        }
        let (Some(id), Some(capabilities)) =
            (held["targetId"].as_str(), held["capabilities"].as_object())
        else {
            continue;
        };
        for target in targets.iter_mut().filter(|target| target["targetId"] == id) {
            target["capabilities"] = Value::Object(capabilities.clone());
            target["capabilitiesSource"] = json!("connected_session");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Value {
        json!({"targets":[
            {"targetId":"device:Acme-1","capabilities":{"key":{"state":"unknown"}}},
            {"targetId":"device:Acme-2","capabilities":{"key":{"state":"unknown"}}},
        ]})
    }

    #[test]
    fn held_targets_take_their_session_capabilities() {
        let mut listed = list();
        overlay(
            &mut listed,
            &json!({"targets":[
                {"targetId":"device:Acme-2","capabilities":{"key":{"state":"supported"}}},
                {"targetId":"device:Acme-1"},
            ]}),
        );
        assert_eq!(
            listed["targets"][1]["capabilities"]["key"]["state"],
            "supported"
        );
        assert_eq!(
            listed["targets"][1]["capabilitiesSource"],
            "connected_session"
        );
        assert_eq!(listed["targets"][0], list()["targets"][0]);
    }

    #[test]
    fn unreported_targets_keep_discovery_capabilities() {
        for reply in [json!({"targets":[]}), json!({"owner":"absent"})] {
            let mut listed = list();
            overlay(&mut listed, &reply);
            assert_eq!(listed, list());
        }
    }
}
