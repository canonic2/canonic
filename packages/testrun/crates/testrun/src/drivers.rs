//! Authorized native transports for the shared browser and device drivers.
use crate::browser::contract::{ConnectOptions, Engine};
use crate::browser::runtime::Owners;
use crate::error::{Error, Result};
use canonic_driver_kit::browser::Backend;
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

/// Fresh headless browser profiles under a caller-owned directory.
#[derive(Clone, Default)]
pub struct Browser(Arc<Owners>);

impl Backend for Browser {
    type Engine = Engine;

    async fn connect(
        &self,
        pool: &str,
        directory: &std::path::Path,
        connection: Uuid,
        engine: Engine,
    ) -> Result<()> {
        let mut options: ConnectOptions =
            serde_json::from_value(json!({"engine":engine,"mode":"headless"}))
                .map_err(|error| Error::invalid(error.to_string()))?;
        options.launch.context.accept_downloads = true;
        self.0
            .connect(pool, 1, directory, connection, options)
            .await
            .map(drop)
    }

    async fn call(
        &self,
        pool: &str,
        operation: &str,
        args: Value,
        connection: Uuid,
    ) -> Result<Value> {
        self.0.call(pool, operation, args, Some(connection)).await
    }

    fn active(&self, pool: &str) -> bool {
        !self.0.connections(pool).is_empty()
    }

    async fn close_connection(&self, pool: &str, connection: Uuid) -> Result<()> {
        self.0.close_connection(pool, connection).await.map(drop)
    }

    async fn close(&self, pool: &str) -> Result<()> {
        self.0.close(pool).await
    }
}

/// Use the same signing context and manager as the command-line client.
pub struct Device(crate::managed::remote::Client);

impl Device {
    pub fn for_project(root: &std::path::Path, config: Option<&std::path::Path>) -> Self {
        Self(crate::managed::remote::Client::for_project(root, config))
    }
}

impl canonic_driver_kit::device::Backend for Device {
    async fn call(&self, name: &str, args: Value) -> Result<Value> {
        // Build the manager client's deep future on the blocking pool.
        let mut client = self.0.clone();
        let name = name.to_owned();
        crate::managed::service::detached(move || async move { client.call(&name, args).await })
            .await
            .map_err(|_| Error::new("CLIENT_STOPPED", "the device request stopped"))?
    }
}
