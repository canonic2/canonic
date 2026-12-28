//! Connectors owned by one MCP connection. Drop stops every worker.
use super::{
    Cli, ConnectorOptions, ControllerOptions, DEFAULT_CONTROLLER, Error, PathBuf, Result,
    Selection, Value, id, json, open, registration,
};
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::JoinHandle;

struct Worker {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<anyhow::Result<()>>,
}

#[derive(Default)]
pub(crate) struct Connections(Mutex<BTreeMap<String, Worker>>);

impl Drop for Connections {
    fn drop(&mut self) {
        let workers = self
            .0
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for worker in workers.values() {
            worker.stop.store(true, Ordering::Release);
        }
        for (_, worker) in std::mem::take(workers) {
            let _ = worker.thread.join();
        }
    }
}

impl Connections {
    pub(crate) fn connect(&self, cli: &Cli, args: &Value) -> Result<Value> {
        let get = |name: &str| args[name].as_str().map(str::to_owned);
        let selection = Selection {
            controller: ControllerOptions {
                controller: get("controller").unwrap_or_else(|| DEFAULT_CONTROLLER.into()),
                controller_ca: get("controller_ca").map(PathBuf::from),
            },
            remote_project: get("remote_project")
                .ok_or_else(|| Error::new("proxy_invocation", "select a remote project"))?,
        };
        let options = ConnectorOptions {
            workspace: get("workspace")
                .ok_or_else(|| Error::new("proxy_invocation", "select a local workspace"))?,
            service: args["services"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            default_service: get("default_service"),
            grant: get("grant"),
            grant_revision: args["grant_revision"].as_u64(),
            edge_ca: get("edge_ca").map(PathBuf::from),
            private_config: None,
        };
        let client = open(&selection.controller)?;
        let root = format!("/api/v1/projects/{}/proxy", id(&selection.remote_project)?);
        // Serializes enrollment and publication within this MCP connection.
        let mut workers = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (registration, token) = registration(cli, &client, &selection, &root, &options)?;
        let key = format!(
            "{}:{}:{}",
            client.endpoint(""),
            selection.remote_project,
            registration.grant_id
        );
        if let Some(previous) = workers.remove(&key) {
            previous.stop.store(true, Ordering::Release);
            let _ = previous.thread.join();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = stop.clone();
        let thread = std::thread::Builder::new()
            .name("hub-proxy".into())
            .spawn(move || {
                crate::integrations::proxy_connector::connect_until(
                    &registration,
                    token,
                    &worker_stop,
                )
            })
            .map_err(|error| Error::new("proxy_client", error.to_string()))?;
        workers.insert(key.clone(), Worker { stop, thread });
        Ok(json!({"connection_id":key,"owner":"connection","state":"connecting"}))
    }

    pub(crate) fn disconnect(&self, connection: &str) -> Result<Value> {
        let worker = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(connection);
        if let Some(worker) = worker {
            worker.stop.store(true, Ordering::Release);
            let _ = worker.thread.join();
            Ok(json!({"disconnected":true}))
        } else {
            Err(Error::new(
                "proxy_connection_not_found",
                "this MCP connection does not own that connector",
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn worker() -> (Worker, std::sync::mpsc::Receiver<()>) {
        let stop = Arc::new(AtomicBool::new(false));
        let watched = stop.clone();
        let (done, observed) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            while !watched.load(Ordering::Acquire) {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            done.send(()).unwrap();
            Ok(())
        });
        (Worker { stop, thread }, observed)
    }

    #[test]
    fn proxy_disconnect_only_stops_a_worker_owned_by_this_connection() {
        let connections = Connections::default();
        let (worker, done) = worker();
        connections.0.lock().unwrap().insert("owned".into(), worker);
        assert!(connections.disconnect("other").is_err());
        assert!(done.try_recv().is_err());
        assert_eq!(
            connections.disconnect("owned").unwrap()["disconnected"],
            true
        );
        done.recv_timeout(std::time::Duration::from_secs(1))
            .unwrap();
        assert!(connections.0.lock().unwrap().is_empty());
    }

    #[test]
    fn proxy_connection_close_stops_and_joins_all_its_workers() {
        let connections = Connections::default();
        let mut receivers = Vec::new();
        for name in ["first", "second"] {
            let (worker, done) = worker();
            connections.0.lock().unwrap().insert(name.into(), worker);
            receivers.push(done);
        }
        drop(connections);
        for done in receivers {
            done.recv_timeout(std::time::Duration::from_secs(1))
                .unwrap();
        }
    }
}
