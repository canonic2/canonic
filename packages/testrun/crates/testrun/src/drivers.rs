//! Authorized native transports for the shared browser and device drivers.
use crate::browser::contract::{CallbackResponse, ConnectOptions, Engine, Request, RuntimeOptions};
use crate::browser::runtime::Owners;
use crate::error::{Error, Result};
use canonic_driver_kit::browser::{
    Backend, Dialog, Download, DownloadState, Outcome, Page, Reading, Reference, Refusal, Reply,
    Response,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::{path::PathBuf, time::Duration};
use uuid::Uuid;

/// Fresh headless browser profiles under a caller-owned directory.
#[derive(Clone, Default)]
pub struct Browser(Arc<Owners>);

/// The operation ID and the decoding needed for its settled payload.
pub struct Receipt {
    id: Uuid,
    decode: fn(&Value) -> Outcome<Response<Browser>>,
}

fn reference(value: &Value) -> Outcome<Reference> {
    serde_json::from_value(value.clone()).map_err(|_| Refusal::uncertain("INVALID_REFERENCE"))
}

fn items(value: &Value) -> Outcome<&[Value]> {
    value["items"]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| Refusal::new("INVALID_LIST"))
}

fn downloads(value: &Value) -> Outcome<Response<Browser>> {
    let list = items(value)?
        .iter()
        .map(|item| {
            let state = match item["state"].as_str() {
                Some("complete") => DownloadState::Complete(PathBuf::from(
                    item["artifact"]["path"]
                        .as_str()
                        .ok_or_else(|| Refusal::new("DOWNLOAD_FAILED"))?,
                )),
                Some("partial_or_failed" | "cancelled" | "canceled") => DownloadState::Failed(
                    item["code"]
                        .as_str()
                        .unwrap_or("DOWNLOAD_FAILED")
                        .to_owned(),
                ),
                _ => DownloadState::Pending,
            };
            Ok(Download {
                reference: reference(&item["reference"])?,
                state,
            })
        })
        .collect::<Outcome<Vec<_>>>()?;
    Ok(Reply::Downloads(list))
}

fn reading(value: &Value) -> Outcome<Response<Browser>> {
    let result = &value["result"];
    let data = &result["value"];
    let observation = &value["inputObservation"];
    Ok(Reply::Reading(Reading {
        text: data
            .as_str()
            .or_else(|| data.get("value")?.as_str())
            .map(str::to_owned),
        url: result["url"].as_str().map(str::to_owned),
        count: data.as_u64(),
        truncated: result["truncated"] == true,
        observation: (!observation.is_null())
            .then(|| reference(observation))
            .transpose()?,
    }))
}

fn decode_for(request: &Request) -> fn(&Value) -> Outcome<Response<Browser>> {
    use crate::browser::page::Read;
    match request {
        Request::FrameEnter { .. } => |v| reference(&v["frame"]).map(Reply::Frame),
        Request::FixtureRegister { .. } => {
            |v| reference(&v["fixture"]["reference"]).map(Reply::Fixture)
        }
        Request::PageList {} => |v| {
            items(v)?
                .iter()
                .map(|item| reference(&item["reference"]))
                .collect::<Outcome<_>>()
                .map(Reply::Pages)
        },
        Request::DownloadList {} => downloads,
        Request::PageRead {
            read: Read::State | Read::Text | Read::Count | Read::Geometry | Read::Aria,
            ..
        } => reading,
        Request::PageScreenshot { capture, .. } if capture.output_path.is_none() => |v| {
            v["attachment"]["path"]
                .as_str()
                .and_then(|path| std::fs::read(path).ok())
                .map(Reply::Screenshot)
                .ok_or_else(|| Refusal::new("CAPTURE_UNREADABLE"))
        },
        _ => |v| Ok(Reply::Native(v.clone())),
    }
}

fn settled(operation: &Value) -> Refusal {
    let result = &operation["result"];
    let code = [&result["cause"], &operation["code"], &operation["outcome"]]
        .into_iter()
        .find_map(Value::as_str);
    Refusal {
        code: code.unwrap_or("UNKNOWN").to_owned(),
        // A cause such as a stale page can follow input that was sent.
        uncertain: !matches!(operation["outcome"].as_str(), Some("failed" | "refused"))
            || operation["code"] == "INPUT_PARTIAL"
            || result["dispatchCompleted"] == true,
    }
}

fn session_arguments(command: canonic_driver_kit::browser::Session) -> (&'static str, Value) {
    use canonic_driver_kit::browser::Session;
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
    use canonic_driver_kit::browser::Session;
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

impl canonic_driver_kit::browser::Management for Browser {
    async fn inspect(&self, engine: Option<Engine>, details: bool) -> Outcome<Value> {
        let (name, args) = match engine {
            None => ("browser_list", json!({"includeDetails":details})),
            Some(engine) => (
                "browser_doctor",
                json!({"engine":engine,"includeDetails":details}),
            ),
        };
        crate::browser::runtime::inspect(name, args).map_err(|e| Refusal::new(e.code))
    }

    async fn manage(
        &self,
        pool: &str,
        connection: Uuid,
        command: canonic_driver_kit::browser::Session,
    ) -> Outcome<Value> {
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
            serde_json::from_value(json!({"engine":engine,"mode":"headless"}))
                .map_err(|error| Error::invalid(error.to_string()))?;
        options.launch.context.accept_downloads = true;
        self.0
            .connect(pool, 1, directory, connection, options)
            .await
            .map(drop)
    }

    async fn ready(&self, pool: &str, connection: Uuid, wait: Duration) -> Result<Option<Page>> {
        let wait = wait.as_millis().clamp(1, 30_000);
        let status = self
            .0
            .call(
                pool,
                "browser_status",
                json!({"waitMs":wait}),
                Some(connection),
            )
            .await?;
        let browser = &status["browser"];
        if browser["phase"] == "ready" && browser["selectedPage"].is_object() {
            return serde_json::from_value(browser["selectedPage"].clone())
                .map(Some)
                .map_err(|_| Error::invalid("Missing page identity"));
        }
        if let Some(code) = [
            &status["failure"],
            &browser["failure"]["code"],
            &browser["failure"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        {
            return Err(Error::new("START_FAILED", code));
        }
        if status["waitExpired"] == true {
            return Ok(None);
        }
        Err(Error::new(
            "START_FAILED",
            format!(
                "it stopped while starting ({})",
                browser["phase"].as_str().unwrap_or("unknown")
            ),
        ))
    }

    async fn submit(
        &self,
        pool: &str,
        connection: Uuid,
        request: Request,
        timeout: Duration,
    ) -> Outcome<Receipt> {
        let decode = decode_for(&request);
        let id = self
            .0
            .submit(pool, connection, request, timeout)
            .map_err(|error| Refusal {
                uncertain: matches!(
                    error.code.as_str(),
                    "TRANSPORT_IO"
                        | "SESSION_UNCERTAIN"
                        | "BATCH_OUTCOME_UNKNOWN"
                        | "CLIENT_STOPPED"
                        | "CONNECTION_CLOSED"
                ),
                code: error.code,
            })?;
        Ok(Receipt { id, decode })
    }

    async fn poll(
        &self,
        pool: &str,
        connection: Uuid,
        receipt: &Receipt,
        wait: Duration,
    ) -> Outcome<Option<Response<Self>>> {
        let status = self
            .0
            .call(
                pool,
                "browser_status",
                json!({"operationId":receipt.id,"waitMs":wait.as_millis()}),
                Some(connection),
            )
            .await
            .map_err(|error| Refusal::uncertain(error.code))?;
        let operation = &status["operation"];
        if operation["settled"] != true {
            return Ok(None);
        }
        if operation["outcome"] != "succeeded" {
            return Err(settled(operation));
        }
        (receipt.decode)(&operation["result"]).map(Some)
    }

    async fn dialogs(&self, pool: &str, page: Page) -> Outcome<Vec<Dialog>> {
        let status = self
            .0
            .call(
                pool,
                "browser_status",
                json!({"includeDetails":true}),
                Some(page.connection_id),
            )
            .await
            .map_err(|error| Refusal::new(error.code))?;
        let browser = &status["browser"];
        // Chrome lists callbacks. The other engines expose dialog resources.
        ["callbacks", "resources"]
            .into_iter()
            .flat_map(|field| browser[field].as_array().into_iter().flatten())
            .filter(|item| item["kind"] == "dialog")
            .filter(|item| {
                ["page", "parent"]
                    .iter()
                    .any(|field| reference(&item[*field]).ok() == Some(page))
            })
            .map(|item| {
                Ok(Dialog {
                    reference: reference(&item["reference"])?,
                    message: item["details"]["message"]
                        .as_str()
                        .unwrap_or_default()
                        .to_owned(),
                })
            })
            .collect()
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

mod device;
pub use device::Device;

#[cfg(test)]
mod tests {
    use super::*;

    /// A stale page is safe to try again only when nothing was sent to it.
    #[test]
    fn input_that_was_sent_is_never_repeated() {
        let before = json!({"outcome":"failed","code":"INPUT_OBSERVATION_STALE","result":null});
        assert!(settled(&before).replaced());
        for sent in [
            json!({"outcome":"failed","code":"INPUT_PARTIAL","result":{"cause":"INPUT_OBSERVATION_STALE"}}),
            json!({"outcome":"unknown","code":"OUTCOME_UNKNOWN","result":{"cause":"DOCUMENT_CHANGED"}}),
            json!({"outcome":"failed","code":"STALE_REFERENCE","result":{"dispatchCompleted":true}}),
        ] {
            let refusal = settled(&sent);
            assert!(!refusal.replaced(), "{sent}");
            assert!(refusal.qualify(String::new()).contains("may have received"));
        }
    }

    #[test]
    fn management_envelopes_fit_the_browser_contract() {
        use canonic_driver_kit::browser::Session;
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
