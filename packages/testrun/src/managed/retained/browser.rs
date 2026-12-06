//! The retained browser process owns one connection and its native drivers.
use super::{Owner, unavailable};
use crate::{
    browser::{contract::ConnectOptions, runtime},
    error::{Error, Result},
};
use serde_json::{Value, json};
use std::{path::Path, sync::Mutex};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct Browser {
    owners: runtime::Owners,
    pool: Mutex<Option<String>>,
    generation: Uuid,
}

impl Browser {
    pub(super) fn new(generation: Uuid) -> Self {
        Self {
            generation,
            ..Self::default()
        }
    }

    fn pool(&self) -> Option<String> {
        self.pool
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn active(&self) -> bool {
        self.pool()
            .is_some_and(|pool| !self.owners.connections(&pool).is_empty())
    }

    pub(super) fn settled(&self) -> bool {
        self.pool()
            .is_some_and(|pool| self.owners.retained_ready(&pool, self.generation))
    }

    pub(super) async fn close(&self) {
        if let Some(pool) = self.pool() {
            let _ = self.owners.close(&pool).await;
        }
    }

    pub(super) async fn call(
        &self,
        root: &Path,
        owner: &Owner,
        name: &str,
        args: Value,
    ) -> Result<Value> {
        if name == "browser_start" {
            let pool = args["pool"]
                .as_str()
                .filter(|pool| Uuid::parse_str(pool).is_ok())
                .ok_or_else(unavailable)?;
            let generation = args["generation"]
                .as_u64()
                .filter(|generation| *generation != 0)
                .ok_or_else(unavailable)?;
            if runtime::connection(&owner.target)? != self.generation {
                return Err(unavailable());
            }
            {
                let mut existing = self
                    .pool
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if existing.is_some() {
                    return Err(unavailable());
                }
                *existing = Some(pool.into());
            }
            let options: ConnectOptions = serde_json::from_value(args["options"].clone())
                .map_err(|error| Error::invalid(error.to_string()))?;
            let directory =
                crate::managed::selection::pool_directory(root, crate::managed::identity::POOL)?;
            return self
                .owners
                .connect(pool, generation, &directory, self.generation, options)
                .await;
        }
        let pool = self.pool().ok_or_else(unavailable)?;
        match name {
            "browser_disconnect" => self.owners.close_connection(&pool, self.generation).await,
            "browser_snapshot" => self.owners.retained_snapshot(&pool, self.generation, &args),
            "browser_has_operation" => {
                let operation = args
                    .as_str()
                    .and_then(|id| Uuid::parse_str(id).ok())
                    .ok_or_else(unavailable)?;
                Ok(json!(self.owners.retained_operation(
                    &pool,
                    self.generation,
                    operation
                )))
            }
            "browser_evidence" => {
                let operation = args["operationId"].as_str().ok_or_else(unavailable)?;
                self.owners
                    .diagnostic_operation(&pool, &owner.target, operation, &args["request"])
            }
            _ => {
                self.owners
                    .call(&pool, name, args, Some(self.generation))
                    .await
            }
        }
    }
}
