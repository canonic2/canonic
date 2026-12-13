//! One retained device actor and its native lease, hosted outside the manager.
use super::{Owner, unavailable};
use crate::{
    error::Result,
    managed::{
        Caller, Connection, storage,
        supervisor::{Launcher, Supervisor},
    },
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

pub(super) struct Device {
    supervisor: Arc<Supervisor>,
    connection: Mutex<Option<Arc<Connection>>>,
}

impl Device {
    pub(super) fn new() -> Self {
        Self {
            supervisor: Arc::new(Supervisor::new(Launcher::Product)),
            connection: Mutex::new(None),
        }
    }

    pub(super) fn active(&self) -> bool {
        self.supervisor.alive() > 0
    }

    pub(super) fn settled(&self) -> bool {
        self.connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|connection| {
                self.supervisor.running(&connection.epoch)
                    && connection.held().unwrap_or(false)
                    && storage::read::<Value>(&connection.directory.join("state.json"))
                        .is_ok_and(|state| state.is_some_and(|state| state["state"] == "ready"))
            })
    }

    pub(super) async fn close(&self) {
        self.supervisor.terminate();
        let _ = tokio::time::timeout(Duration::from_secs(90), self.supervisor.finished_all()).await;
    }

    pub(super) async fn call(
        &self,
        root: &Path,
        owner: &Owner,
        name: &str,
        args: Value,
    ) -> Result<Value> {
        if name == "device_start" {
            let connection: Connection =
                serde_json::from_value(args.clone()).map_err(|_| unavailable())?;
            let pool =
                crate::managed::selection::pool_directory(root, crate::managed::identity::POOL)?;
            if connection.target != owner.target
                || connection.epoch != owner.generation.to_string()
                || !connection.directory.starts_with(pool)
                || storage::read::<Value>(&connection.directory.join("owner.json"))?.as_ref()
                    != Some(&args)
            {
                return Err(unavailable());
            }
            connection.require_build()?;
            let mut owned = self
                .connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if owned.is_some() {
                return Err(unavailable());
            }
            self.supervisor.start(connection.clone())?;
            *owned = Some(Arc::new(connection));
            return Ok(json!({"started":true}));
        }
        let connection = self
            .connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(unavailable)?;
        match name {
            "device_request" => Caller::send(&connection, args).await,
            "device_retry" => Ok(json!({"retried":self.supervisor.retry(&connection.epoch)})),
            _ => Err(unavailable()),
        }
    }
}
