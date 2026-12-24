//! Durable action lookup and target status without restoring input authority.
use super::{Caller, Receipt, hash, presentation, storage};
use crate::{
    error::{Error, Result},
    qa::journal::Archive,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

pub(super) fn selects_retained_status(args: &Value) -> bool {
    args["history"] == true || args["actionId"].is_string()
}

impl Caller {
    pub(super) fn last_action(&self, directory: &Path) -> Result<Value> {
        let Some(receipt) = storage::read::<Receipt>(&directory.join("last-action.json"))? else {
            return Ok(Value::Null);
        };
        Ok(self.receipt_status(directory, &receipt))
    }
    /// The last action without its images, for replies whose own fresh
    /// observation is the current screen. Status keeps the full record.
    pub(super) fn last_action_summary(&self, directory: &Path) -> Result<Value> {
        let mut action = self.last_action(directory)?;
        without_images(&mut action);
        Ok(action)
    }
    pub(super) fn receipt_status(&self, directory: &Path, receipt: &Receipt) -> Value {
        self.receipt_outcome(directory, receipt, Archive::status)
    }
    pub(super) fn receipt_summary(&self, directory: &Path, receipt: &Receipt) -> Value {
        let mut status = self.receipt_command_status(directory, receipt);
        action_summary(&mut status);
        status
    }
    pub(super) fn receipt_command_status(&self, directory: &Path, receipt: &Receipt) -> Value {
        self.receipt_outcome(directory, receipt, Archive::command_status)
    }

    pub(super) fn receipt_archive(&self, directory: &Path, receipt: &Receipt) -> Result<Archive> {
        let actor = receipt.connection.saved_path(&self.root, directory)?;
        crate::artifacts::check_private_directory(&actor)?;
        let session = actor.join("s");
        crate::artifacts::check_private_directory(&session)?;
        Ok(Archive::at(&session))
    }

    fn receipt_outcome(
        &self,
        directory: &Path,
        receipt: &Receipt,
        read: impl FnOnce(&Archive, &str) -> Result<Value>,
    ) -> Value {
        let mut status = self
            .receipt_archive(directory, receipt)
            .and_then(|archive| read(&archive, &receipt.command))
            .unwrap_or_else(|_| {
                json!({"status":"outcome_unknown","reason":"No complete durable outcome is available"})
            });
        status["actionId"] = json!(receipt.command);
        status
    }

    fn latest_action(&self, directory: &Path) -> Result<Value> {
        Ok(
            storage::read::<Receipt>(&directory.join("last-action.json"))?
                .map(|receipt| self.receipt_summary(directory, &receipt))
                .unwrap_or(Value::Null),
        )
    }

    fn history(&self, directory: &Path, args: &Value) -> Result<Value> {
        use canonic_mcp_kit::page::{Builder, Error as PageError, Limits, Position};
        let target = self
            .target
            .as_deref()
            .ok_or_else(|| Error::invalid("Device history requires targetId"))?;
        if !args["actionId"].is_null() {
            return Err(Error::invalid(
                "Device history cannot be combined with actionId",
            ));
        }
        let scope = crate::pagination::scope("status.history", &(directory, target))?;
        let (request, after) = crate::pagination::request(args, &scope)?;
        let after = after
            .as_deref()
            .map(std::str::from_utf8)
            .transpose()
            .map_err(|_| PageError::InvalidCursor)?
            .unwrap_or_default();
        let root = directory.join("receipts");
        if root.exists() {
            crate::artifacts::check_private_directory(&root)?;
        }
        let keys = crate::pagination::directory_keys(&root, after)?;
        let mut builder = Builder::new(
            &scope,
            request.limit,
            Limits::STANDARD,
            super::wire::MAX_REPLY_FRAME,
            "status with actionId",
        )?;
        let mut more = keys.len() == 100;
        for key in keys {
            if builder.is_full() {
                more = true;
                break;
            }
            if let Some(id) = key.strip_suffix(".json")
                && id.len() == 64
                && id.bytes().all(|b| b.is_ascii_hexdigit())
                && let Some(receipt) = storage::read::<Receipt>(&root.join(&key))?
            {
                let mut summary = self.receipt_summary(directory, &receipt);
                summary["createdAtMs"] = json!(Duration::from_nanos(receipt.created).as_millis());
                if !builder.push(summary, &Position::Keyset(key.into_bytes()))? {
                    more = true;
                    break;
                }
            }
        }
        let page = builder.finish(more);
        Ok(json!({"targetId":target,"history":page.items,"nextCursor":page.next_cursor}))
    }
    /// Status of this request's target or, without one, of every connected
    /// target: the only one's status, or each one's beside the others.
    pub(super) async fn status(&self, directory: &Path, args: Value) -> Result<Value> {
        if args["history"] == true {
            return self.history(directory, &args);
        }
        let action_id = args["actionId"].as_str();
        if self.target.is_some() || action_id.is_some() {
            let page = canonic_mcp_kit::page::Request::from_mcp(
                &args,
                canonic_mcp_kit::page::Limits::STANDARD,
            )?;
            if page.cursor.is_some() {
                return Err(canonic_mcp_kit::page::Error::InvalidCursor.into());
            }
        }
        if self.target.is_some() {
            return self.target_status(directory, action_id).await;
        }
        if action_id.is_some() {
            // Action IDs are unique: find the record in whichever target's
            // records have it, open or closed.
            for records in super::selection::target_directories(&self.pool_records()?) {
                if let Ok(found) = self.target_status(&records, action_id).await {
                    return Ok(found);
                }
            }
            return self.target_status(directory, action_id).await;
        }
        self.status_page(directory, &args).await
    }
    async fn status_page(&self, directory: &Path, args: &Value) -> Result<Value> {
        use canonic_mcp_kit::page::{Builder, Limits, Position};
        let scope = crate::pagination::scope("status", &(directory, &self.pool))?;
        let (request, after) = crate::pagination::request(args, &scope)?;
        let mut targets: Vec<_> = self
            .pool_targets()?
            .into_iter()
            .map(|target| (crate::pagination::identity_key(&target), target))
            .collect();
        targets.sort_by(|(left, _), (right, _)| left.cmp(right));
        let total = targets.len();
        let mut rows = targets
            .into_iter()
            .filter(|(key, _)| after.as_ref().is_none_or(|after| key > after));
        let mut builder = Builder::new(
            &scope,
            request.limit,
            Limits::STANDARD,
            crate::protocol::MAX_REPLY,
            "status with targetId",
        )?;
        let mut ended = false;
        while !builder.is_full() {
            let Some((key, target)) = rows.next() else {
                ended = true;
                break;
            };
            let caller = self.with_target(&target);
            let status = caller
                .target_status(&caller.directory()?, None)
                .await
                .unwrap_or_else(|error| json!({"targetId":target,"error":error}));
            if !builder.push(status, &Position::Keyset(key))? {
                break;
            }
        }
        let page = builder.finish(!ended && rows.size_hint().1 != Some(0));
        Ok(
            json!({"state":if total==0{"not_connected"}else{"connected"},"targets":page.items,"total":total,"nextCursor":page.next_cursor,"nextAction":"observe"}),
        )
    }
    async fn target_status(&self, directory: &Path, action_id: Option<&str>) -> Result<Value> {
        if let Some(reference) = action_id {
            if reference.starts_with("app-") {
                return Ok(
                    json!({"appOperation":crate::applications::inspect(&directory.join("applications"),reference).await?}),
                );
            }
            let receipt: Receipt = storage::read(
                &directory
                    .join("receipts")
                    .join(format!("{}.json", hash(reference))),
            )?
            .ok_or_else(|| {
                Error::new(
                    "OUTCOME_UNKNOWN",
                    "This action record is unavailable; no replay is safe",
                )
            })?;
            return Ok(json!({"action":self.receipt_status(directory, &receipt)}));
        }
        let connection = match self.selected(directory) {
            Ok(c) => c,
            Err(error) if error.code == "NOT_CONNECTED" => {
                return self.recent_operations(
                    directory,
                    json!({"state":"disconnected","nextAction":"connect"}),
                );
            }
            Err(error) => return Err(error),
        };
        let state = if connection.held()? {
            match tokio::time::timeout(
                Duration::from_secs(2),
                Self::send(&connection, json!({"kind":"status"})),
            )
            .await
            {
                Ok(Ok(status)) => status,
                _ => {
                    let state = storage::read::<Value>(&connection.directory.join("state.json"))?;
                    match state {
                        Some(state)
                            if state["state"] == "failed"
                                && state["error"]["code"] == "CLEANUP_FAILED" =>
                        {
                            json!({"state":"failed","closed":false,"cleanupError":state["error"]})
                        }
                        Some(state) if waits_for_user(&state) => {
                            let waiting = presentation::error(recorded_error(&state["error"]));
                            json!({"state":"opening","message":waiting.message,"waitingFor":waiting})
                        }
                        state => {
                            json!({"state":"recovering","closed":false,"phase":state.as_ref().map(|s|&s["state"]),"message":"Testrun is restoring the connection; no input was repeated"})
                        }
                    }
                }
            }
        } else {
            stopped_owner_state(&connection.directory)?
        };
        let mut result = self.recent_operations(directory, json!({"state":state["state"],"targetId":connection.target,"health":state,"capabilities":state["target"]["capabilities"],"controlPath":connection.control_path.as_deref().unwrap_or("native"),"profile":"fast","lastAction":self.latest_action(directory)?,"nextAction":if connection.held()? {"observe"}else{"connect"}}))?;
        result["cleanup"] = json!(storage::read::<Value>(
            &connection.directory.join("cleanup.json")
        )?);
        if connection.require_build().is_err() && connection.held()? {
            result["upgradeRequired"] = json!(true);
            result["nextAction"] = json!("connect");
        }
        if result["state"] == "opening" {
            result["nextAction"] = json!("connect");
        }
        if result["health"]["reason"] == "RUNNER_EXITED"
            || result["state"] == "closing"
            || result["state"] == "failed" && result["cleanup"]["complete"] == false
        {
            result["nextAction"] = json!("disconnect");
        }
        Ok(result)
    }
    fn recent_operations(&self, directory: &Path, mut result: Value) -> Result<Value> {
        result["lastAppOperation"] = crate::applications::last(&directory.join("applications"))?;
        action_summary(&mut result["lastAppOperation"]);
        result["lastMediaOperation"] = self.last_media(directory)?;
        result["lastNetworkOperation"] = self.last_network(directory)?;
        Ok(result)
    }
    /// The pool a status describes: live in the manager, or the durable
    /// record read offline, which is never reported as live. A target whose
    /// failed release the manager is retrying says so.
    pub(super) fn pool_status(&self, result: &mut Value) {
        match &self.service {
            Some(service) => {
                if let Some(target) = result["targetId"].as_str()
                    && let Some(release) = service.pending_release(target)
                {
                    result["state"] = json!("releasing");
                    result["release"] = json!({"attempts":release.attempts,"running":release.running,"error":release.error,"retrying":true});
                    result["nextAction"] = json!("connect");
                }
                if let Some(pool) = service.pool_status_summary() {
                    result["manager"] = pool;
                }
            }
            None => {
                result["owner"] = json!("absent");
                if let Ok(directory) = self.pool_records()
                    && let Ok(Some(mut record)) =
                        storage::read::<Value>(&directory.join("pool.json"))
                {
                    compact_pool(&mut record);
                    record["live"] = json!(false);
                    result["manager"] = record;
                }
                if matches!(
                    result["state"].as_str(),
                    Some("ready" | "recovering" | "connected" | "opening")
                ) {
                    result["state"] = json!("lost");
                    result["nextAction"] = json!("connect");
                }
            }
        }
    }
}

/// Whether a status, or any target it lists, reports a connection that is
/// still opening, recovering or being released. A failed connection whose live
/// owner has unfinished cleanup is being released: the manager retries it.
pub(super) fn changing(status: &Value) -> bool {
    let releasing = status["state"] == "failed"
        && status["health"]["closed"] == false
        && status["cleanup"]["complete"] == false;
    releasing
        || matches!(
            status["state"].as_str(),
            Some("recovering" | "closing" | "releasing")
        )
        || status["targets"]
            .as_array()
            .is_some_and(|targets| targets.iter().any(changing))
}

pub(super) fn action_summary(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        let code = fields
            .get("error")
            .and_then(|error| error.get("code"))
            .cloned();
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "actionId"
                    | "operationId"
                    | "targetId"
                    | "state"
                    | "status"
                    | "code"
                    | "reason"
                    | "settled"
            )
        });
        if let Some(code) = code {
            fields.entry("code").or_insert(code);
        }
    }
}

fn compact_pool(value: &mut Value) {
    if let Some(pool) = value.as_object_mut() {
        for (list, total) in [
            ("targets", "targetsTotal"),
            ("operations", "operationsTotal"),
        ] {
            if let Some(rows) = pool
                .remove(list)
                .and_then(|rows| rows.as_array().map(Vec::len))
            {
                pool.insert(total.into(), json!(rows));
            }
        }
    }
}

/// Apply the compact contract to replies received from an older manager.
pub(super) fn compact_status(args: &Value, mut value: Value) -> Value {
    if !args["actionId"].is_null() || args["history"] == true {
        if let Some(fields) = value.as_object_mut() {
            fields.remove("manager");
        }
        return value;
    }
    if let Some(manager) = value.get_mut("manager") {
        compact_pool(manager);
    }
    fn compact_row(row: &mut Value) {
        if let Some(fields) = row.as_object_mut() {
            fields.remove("history");
            for key in ["lastAction", "lastAppOperation", "lastMediaOperation"] {
                if let Some(action) = fields.get_mut(key) {
                    action_summary(action);
                }
            }
            if let Some(network) = fields.get_mut("lastNetworkOperation") {
                super::network::compact_network_status(network);
            }
        }
    }
    if let Some(rows) = value.get_mut("targets").and_then(Value::as_array_mut) {
        rows.iter_mut().for_each(compact_row);
    } else {
        compact_row(&mut value);
    }
    value
}

/// Whether a recorded startup is waiting for the user.
pub(super) fn waits_for_user(state: &Value) -> bool {
    state["state"] == "opening" && !state["error"].is_null()
}
/// The error an owner recorded in its state.
pub(super) fn recorded_error(error: &Value) -> Error {
    let mut recorded = Error::new(
        error["code"].as_str().unwrap_or("CONNECTION_FAILED"),
        error["message"].as_str().unwrap_or("The connection failed"),
    )
    .details(error["details"].clone());
    recorded.retryable = error["retryable"].as_bool().unwrap_or(false);
    recorded
}
/// The saved state of a connection whose device actor is no longer running.
/// Cleanup that recovery reconciled after the actor was lost is closed.
fn stopped_owner_state(directory: &Path) -> Result<Value> {
    let reconciled = storage::read::<Value>(&directory.join("cleanup.json"))?
        .is_some_and(|cleanup| cleanup["complete"] == true && cleanup.get("reconciled").is_some());
    Ok(
        match storage::read::<Value>(&directory.join("state.json"))? {
            Some(state) if state["state"] == "closed" || reconciled => {
                json!({"state":"closed","closed":true})
            }
            Some(state) if state["state"] == "failed" => {
                let failure = presentation::error(recorded_error(&state["error"]));
                json!({"state":"failed","message":failure.message,"failure":failure})
            }
            _ => {
                json!({"state":"lost","message":"The device actor stopped unexpectedly; reconnect for recovery"})
            }
        },
    )
}

/// Removes step and final images, keeping each step's outcome.
fn without_images(value: &mut Value) {
    match value {
        Value::Object(object) => {
            if object
                .get("observation")
                .is_some_and(|value| !value.is_null())
            {
                object.remove("observation");
            }
            for item in object.values_mut() {
                without_images(item);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(without_images),
        _ => {}
    }
}

#[cfg(test)]
mod changing_tests {
    use super::changing;
    use serde_json::json;

    #[test]
    fn a_failed_connection_settles_once_its_cleanup_finishes_or_its_owner_stops() {
        let retrying =
            json!({"state":"failed","health":{"closed":false},"cleanup":{"complete":false}});
        assert!(changing(&retrying));
        assert!(changing(
            &json!({"state":"connected","targets":[{"state":"ready"}, retrying]})
        ));
        assert!(!changing(
            &json!({"state":"failed","health":{"closed":false},"cleanup":{"complete":true}})
        ));
        assert!(!changing(
            &json!({"state":"failed","health":{"state":"failed"},"cleanup":{"complete":false}})
        ));
    }
}

#[cfg(test)]
mod image_tests {
    #[test]
    fn action_summaries_drop_images_but_keep_outcomes() {
        let mut action = serde_json::json!({"status":"completed","actionId":"a","observation":{"attachment":{"path":"/tmp/old.jpeg"}},"steps":[{"tool":"tap","ok":true,"observation":{"attachment":{"path":"/tmp/step.jpeg"}}}]});
        super::without_images(&mut action);
        assert_eq!(
            action,
            serde_json::json!({"status":"completed","actionId":"a","steps":[{"tool":"tap","ok":true}]})
        );
        let mut unknown =
            serde_json::json!({"status":"outcome_unknown","observation":null,"steps":[]});
        let original = unknown.clone();
        super::without_images(&mut unknown);
        assert_eq!(unknown, original);
    }
}
