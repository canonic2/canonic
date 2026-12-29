//! Debug-only fixture vault. Synthetic secrets remain in the test process's RAM.
use super::{CredentialStore, Secret, StoreError};
use canonic_supervisor_kit::{client, endpoint::Root, protocol::Request};
use serde_json::{Value, json};
pub(super) struct Store {
    pub(super) nonce: String,
}
impl Store {
    fn call(&self, operation: Value) -> Result<Value, StoreError> {
        let started = std::time::Instant::now();
        let operation = super::super::private_wire::Payload(operation);
        let result = (|| -> anyhow::Result<Value> {
            let overrides = super::super::home::Overrides::from_environment();
            anyhow::ensure!(
                overrides.user_dir.is_some(),
                "Fixture vault requires an explicit test home"
            );
            let home = super::super::home::Home::locate(&overrides)?;
            let root = Root::explicit(home.run().join("v"))?;
            let payload = super::super::private_wire::Payload(
                json!({"nonce":self.nonce,"operation":operation}),
            );
            let reply = client::call(
                &root,
                &Request {
                    protocol: 1,
                    request_id: super::super::sessions::grants_token()
                        .map_err(|_| anyhow::anyhow!("Fixture identity unavailable"))?
                        .to_string(),
                    requires: vec!["hub-auth-fixture-v1".into()],
                    payload: payload.0.clone(),
                },
                &client::Options {
                    io: std::time::Duration::from_secs(3),
                    frame_limit: super::super::access::FRAME,
                    ..client::Options::default()
                },
            )?;
            anyhow::ensure!(
                reply.code.is_none() && reply.data["nonce"] == self.nonce,
                "Fixture vault refused"
            );
            Ok(reply.data["result"].clone())
        })();
        result.map_err(|error| {
            StoreError::Unavailable(format!(
                "Synthetic fixture vault is unavailable after {} ms: {error:#}",
                started.elapsed().as_millis(),
            ))
        })
    }
}
impl CredentialStore for Store {
    fn read(&self, id: &str) -> Result<Option<Secret>, StoreError> {
        let value = super::super::private_wire::Payload(self.call(json!({"op":"read","id":id}))?);
        serde_json::from_value(value.0.clone())
            .map_err(|_| StoreError::Failed("Invalid fixture vault reply".into()))
    }
    fn write(&self, id: &str, secret: &Secret) -> Result<(), StoreError> {
        self.call(json!({"op":"write","id":id,"secret":secret}))
            .map(|_| ())
    }
    fn delete(&self, id: &str) -> Result<(), StoreError> {
        self.call(json!({"op":"delete","id":id})).map(|_| ())
    }
}
