//! Authorized native transports for the shared browser and device drivers.
use crate::browser::contract::{
    CallbackResponse, ConnectOptions, Engine, Mode, Request, RuntimeOptions,
};
use crate::browser::runtime::Owners;
use crate::error::{Error, Result};
use crate::goal::run::browser_session::{
    Backend, Dialog, Management, Outcome, Page, Refusal, Response, Session,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

/// Fresh browser profiles under a caller-owned directory, headless by default.
#[derive(Clone, Default)]
pub struct Browser(Arc<Owners>, Mode);

impl Browser {
    /// Browsers with a window, for a person to watch and use.
    pub(crate) fn visible() -> Self {
        Self(Arc::default(), Mode::Headed)
    }
}

pub use crate::browser::runtime::Receipt;

fn session_arguments(command: Session) -> (&'static str, Value) {
    let (name, mut args) = match command {
        Session::Status {
            details,
            operation,
            wait_ms,
        } => (
            "browser_status",
            json!({"includeDetails":details,"operationId":operation,"waitMs":wait_ms}),
        ),
        Session::History { cursor, limit } => (
            "browser_status",
            json!({"history":true,"cursor":cursor,"limit":limit}),
        ),
        Session::Cancel { operation } => ("browser_cancel", json!({"operationId":operation})),
        Session::ControlStatus => ("browser_control_status", json!({})),
        Session::Acquire {
            version,
            viewer: None,
        } => (
            "browser_control_acquire",
            json!({"expectedVersion":version,"owner":"agent"}),
        ),
        Session::Acquire {
            version,
            viewer: Some((viewer, page)),
        } => (
            "browser_control_acquire",
            json!({"expectedVersion":version,"owner":"viewer","viewerId":viewer,"page":page}),
        ),
        Session::Release { version } => (
            "browser_control_release",
            json!({"expectedVersion":version}),
        ),
    };
    if let Some(fields) = args.as_object_mut() {
        fields.retain(|_, v| !v.is_null());
    }
    (name, args)
}

/// CLI/MCP retain their paging, multi-cancel and owner envelopes. Apply the
/// same operation limits as a library call before entering the owner queue.
pub(crate) fn validate_managed(name: &str, args: &Value) -> Result<()> {
    let connection = args["targetId"]
        .as_str()
        .and_then(|target| target.strip_prefix("browser:"))
        .and_then(|id| Uuid::parse_str(id).ok());
    let invalid = || Error::invalid("Invalid browser session request");
    let check = |command: Session| {
        command
            .validate(connection)
            .map_err(|e| Error::new(&e.code, "Invalid browser session request"))
    };
    let version = || args["expectedVersion"].as_u64().ok_or_else(invalid);
    let id = |value: &Value| serde_json::from_value::<Uuid>(value.clone()).map_err(|_| invalid());
    let command = match name {
        "browser_status" if args["history"] == true => Session::History {
            cursor: args["cursor"].as_str().map(str::to_owned),
            limit: canonic_mcp_kit::page::Request::from_mcp(
                args,
                canonic_mcp_kit::page::Limits::STANDARD,
            )?
            .limit
            .get(),
        },
        "browser_status" => Session::Status {
            details: args["includeDetails"] == true,
            operation: args.get("operationId").map(id).transpose()?,
            wait_ms: u32::try_from(args["waitMs"].as_u64().unwrap_or(0)).map_err(|_| invalid())?,
        },
        "browser_cancel" => {
            if let Some(ids) = args["operationIds"].as_array() {
                for operation in ids {
                    check(Session::Cancel {
                        operation: id(operation)?,
                    })?;
                }
                return Ok(());
            }
            Session::Cancel {
                operation: id(&args["operationId"])?,
            }
        }
        "browser_control_status" => Session::ControlStatus,
        "browser_control_acquire" => Session::Acquire {
            version: version()?,
            viewer: if args["owner"] == "viewer" {
                Some((
                    args["viewerId"].as_str().ok_or_else(invalid)?.to_owned(),
                    serde_json::from_value(args["page"].clone()).map_err(|_| invalid())?,
                ))
            } else {
                None
            },
        },
        "browser_control_release" => Session::Release {
            version: version()?,
        },
        _ => return device::validate_managed(name, args),
    };
    check(command)
}

impl Management for Browser {
    async fn inspect(&self, engine: Option<Engine>, details: bool) -> Outcome<Value> {
        let (name, args) = match engine {
            None => ("browser_list", json!({"includeDetails":details})),
            Some(engine) => (
                "browser_doctor",
                json!({"engine":engine,"includeDetails":details}),
            ),
        };
        crate::browser::inspect(name, args).map_err(|e| Refusal::new(e.code))
    }

    async fn manage(&self, pool: &str, connection: Uuid, command: Session) -> Outcome<Value> {
        let (name, args) = session_arguments(command);
        self.0
            .call(pool, name, args, Some(connection))
            .await
            .map_err(|e| Refusal::new(e.code))
    }
}

impl Backend for Browser {
    type Platform = RuntimeOptions;
    type Output = Value;
    type Artifact = PathBuf;
    type Receipt = Receipt;
    type Engine = Engine;

    async fn connect(
        &self,
        pool: &str,
        directory: &std::path::Path,
        connection: Uuid,
        engine: Engine,
    ) -> Result<()> {
        let mut options: ConnectOptions =
            serde_json::from_value(json!({"engine":engine,"mode":self.1}))
                .map_err(|error| Error::invalid(error.to_string()))?;
        options.launch.context.accept_downloads = true;
        self.0
            .connect(pool, 1, directory, connection, options)
            .await
            .map(drop)
    }

    async fn ready(&self, pool: &str, connection: Uuid, wait: Duration) -> Result<Option<Page>> {
        self.0.ready(pool, connection, wait).await
    }

    async fn submit(
        &self,
        pool: &str,
        connection: Uuid,
        request: Request,
        timeout: Duration,
    ) -> Outcome<Receipt> {
        self.0.start(pool, connection, request, timeout)
    }

    async fn poll(
        &self,
        pool: &str,
        receipt: &Receipt,
        wait: Duration,
    ) -> Outcome<Option<Response<Browser>>> {
        self.0.poll(pool, receipt, wait).await
    }

    async fn dialogs(&self, pool: &str, page: Page) -> Outcome<Vec<Dialog>> {
        self.0.dialogs(pool, page)
    }

    fn dialog_response(accept: bool, prompt_text: Option<String>) -> CallbackResponse {
        CallbackResponse::Dialog {
            accept,
            prompt_text,
        }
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

mod config;
pub mod sign_in;
pub use config::configure_drivers;
pub(crate) use config::data_root;
mod device;
pub use crate::diagnostics::Diagnostic;
pub use device::Device;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn management_envelopes_fit_the_browser_contract() {
        let connection_id = Uuid::new_v4();
        let page = Page {
            connection_id,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
        };
        for command in [
            Session::Status {
                details: true,
                operation: None,
                wait_ms: 5,
            },
            Session::History {
                cursor: None,
                limit: 2,
            },
            Session::Cancel {
                operation: Uuid::new_v4(),
            },
            Session::ControlStatus,
            Session::Acquire {
                version: 1,
                viewer: None,
            },
            Session::Acquire {
                version: 1,
                viewer: Some(("viewer".into(), page)),
            },
            Session::Release { version: 2 },
        ] {
            let (name, mut args) = session_arguments(command);
            args["targetId"] = json!(format!("browser:{connection_id}"));
            crate::browser::surface::validate(name, &args)
                .unwrap_or_else(|error| panic!("{name}: {error:?}"));
            validate_managed(name, &args).unwrap();
        }
        assert!(validate_managed("browser_status", &json!({"history":true,"limit":101})).is_err());
    }
}
