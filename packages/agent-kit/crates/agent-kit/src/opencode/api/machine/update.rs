//! Authorize a single worker update and verify its eventual result.
use super::{Error, Update, Value, inventory, json, name_allowed};

/// Approved SDK input bound to one worker and update policy.
#[must_use]
pub struct UpdateRequest(Value);

/// The worker's first reply is not proof that a restart succeeded.
#[must_use]
pub struct UpdateReceipt(Value);

fn version(value: &str) -> bool {
    let mut parts = value.split('.');
    (0..3).all(|_| {
        parts.next().is_some_and(|n| {
            !n.is_empty()
                && (n.len() == 1 || !n.starts_with('0'))
                && n.bytes().all(|b| b.is_ascii_digit())
        })
    }) && parts.next().is_none()
}

impl UpdateRequest {
    /// Review the exact worker, optional version and interruption policy.
    /// Omitting a pin asks this server for its recommended worker version.
    ///
    /// # Errors
    /// Rejects invalid names, noncanonical versions and unapproved changes.
    pub fn prepare(
        name: &str,
        pin: Option<&str>,
        mode: Update,
        approve: impl FnOnce(&Value) -> bool,
    ) -> Result<Self, Error> {
        if !name_allowed(name) || pin.is_some_and(|v| !version(v)) {
            return Err(Error::Parameters);
        }
        let action = match mode {
            Update::Drain => "drain",
            Update::Force => "force",
        };
        let mut input = json!({"name":name,"mode":action});
        if let Some(pin) = pin {
            input["version"] = pin.into();
        }
        if !approve(&input) {
            return Err(Error::Parameters);
        }
        Ok(Self(input))
    }

    /// Send once to `experimental.machine.update` on the reviewed server.
    #[must_use]
    pub fn input(&self) -> &Value {
        &self.0
    }

    pub(super) fn payload(&self) -> Value {
        let mut body = self.0.clone();
        if let Some(object) = body.as_object_mut() {
            object.remove("name");
        }
        body
    }

    /// Bind the first answer to this request. If the response is lost,
    /// inspect the worker inventory before deciding whether to try again.
    ///
    /// # Errors
    /// Rejects another worker or pin, invalid state or malformed counters.
    pub fn confirm(self, data: Value) -> Result<UpdateReceipt, Error> {
        if data["machine"] != self.0["name"]
            || !data["version"].as_str().is_some_and(version)
            || self
                .0
                .get("version")
                .is_some_and(|pin| pin != &data["version"])
            || !matches!(
                data["state"].as_str(),
                Some("downloading" | "draining" | "restarting" | "up-to-date")
            )
            || ["runningProcesses", "activeForwards"]
                .iter()
                .any(|key| data.get(*key).is_some_and(|n| !n.is_u64()))
        {
            return Err(Error::Response);
        }
        Ok(UpdateReceipt(data))
    }
}

impl UpdateReceipt {
    /// Includes any active forwards and running processes awaiting a drain.
    #[must_use]
    pub fn data(&self) -> &Value {
        &self.0
    }

    /// Check a fresh inventory from the same server after reconnection.
    /// This checks the advertised version, not the installed binary.
    ///
    /// # Errors
    /// Rejects malformed inventories and duplicate worker names.
    pub fn online(&self, list: Value) -> Result<bool, Error> {
        Ok(inventory(list)?.iter().any(|row| {
            row["id"] == self.0["machine"]
                && row["status"]["type"] == "online"
                && row["status"]["version"] == self.0["version"]
        }))
    }

    pub(super) fn into_data(self) -> Value {
        self.0
    }
}
