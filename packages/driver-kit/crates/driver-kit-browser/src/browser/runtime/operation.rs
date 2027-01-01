//! Typed, connection-bound browser operations. Polling never resubmits input.
use super::{Owners, Request, lifecycle};
use crate::browser::{
    contract::Reference,
    reply::{Dialog, Download, DownloadState, Reading, Refusal, Reply},
};
use crate::error::{Error, Result};
use serde_json::{Value, json};
use std::{path::PathBuf, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub type Response = Reply<Value, PathBuf>;
type Outcome<T> = std::result::Result<T, Refusal>;

/// The operation ID and the decoding needed for its settled payload.
pub struct Receipt {
    id: Uuid,
    connection: Uuid,
    decode: fn(&Value) -> Outcome<Response>,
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

fn downloads(value: &Value) -> Outcome<Response> {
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

fn reading(value: &Value) -> Outcome<Response> {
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

fn decode_for(request: &Request) -> fn(&Value) -> Outcome<Response> {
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
            || result["completedActions"].as_u64().is_some_and(|n| n > 0)
            || result["dispatchCompleted"] == true
            || result["partial"]["dispatchCompleted"] == true
            || result["partial"]["code"] == "INPUT_PARTIAL",
    }
}

impl Receipt {
    pub fn connection(&self) -> Uuid {
        self.connection
    }

    pub fn id(&self) -> Uuid {
        self.id
    }
}

impl Owners {
    /// Submit exactly once. Keep the receipt to poll or cancel the operation.
    pub fn start(
        &self,
        pool: &str,
        connection: Uuid,
        request: Request,
        timeout: Duration,
    ) -> Outcome<Receipt> {
        let decode = decode_for(&request);
        let id = self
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
        Ok(Receipt {
            id,
            connection,
            decode,
        })
    }

    /// Return None while the operation is pending. Losing a reply cannot establish non-delivery.
    pub async fn poll(
        &self,
        pool: &str,
        receipt: &Receipt,
        wait: Duration,
    ) -> Outcome<Option<Response>> {
        // Closing refuses new input, but callers can still recover a settled outcome.
        let entry = self
            .entry(pool, receipt.connection)
            .map_err(|error| Refusal::uncertain(error.code))?;
        let session = entry
            .state
            .lock()
            .expect("Browser startup")
            .session
            .clone()
            .ok_or_else(|| Refusal::uncertain("NOT_CONNECTED"))?;
        let deadline = Instant::now() + wait.min(Duration::from_secs(30));
        let operation = session
            .wait(receipt.id, deadline)
            .await
            .map_err(|error| Refusal::uncertain(error.code))?;
        let operation = json!(operation);
        if operation["settled"] != true {
            return Ok(None);
        }
        if operation["outcome"] != "succeeded" {
            return Err(settled(&operation));
        }
        (receipt.decode)(&operation["result"]).map(Some)
    }

    /// Request cancellation. Effects already dispatched cannot be undone.
    pub async fn cancel(&self, pool: &str, receipt: &Receipt) -> Result<()> {
        self.session_for(pool, receipt.connection)?
            .cancel(receipt.id)
            .await
            .map_err(lifecycle)
    }

    /// Wait for the first usable page without opening another connection.
    pub async fn ready(
        &self,
        pool: &str,
        connection: Uuid,
        wait: Duration,
    ) -> Result<Option<Reference>> {
        let entry = self.entry(pool, connection)?;
        let status = entry
            .inspect_status(json!({"waitMs":wait.as_millis().clamp(1, 30_000)}))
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

    pub fn dialogs(&self, pool: &str, page: Reference) -> Outcome<Vec<Dialog>> {
        let entry = self
            .entry(pool, page.connection_id)
            .map_err(|error| Refusal::new(error.code))?;
        let status = entry.status_snapshot(None);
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lost_connection_cannot_cancel_or_prove_non_delivery() {
        let owners = Owners::default();
        let receipt = Receipt {
            id: Uuid::new_v4(),
            connection: Uuid::new_v4(),
            decode: reading,
        };
        let Err(error) = owners.poll("pool", &receipt, Duration::ZERO).await else {
            panic!("a missing connection has no operation result")
        };
        assert!(error.uncertain);
        assert_eq!(
            owners.cancel("pool", &receipt).await.unwrap_err().code,
            "NOT_CONNECTED"
        );
    }

    /// A stale page is safe to try again only when nothing was sent to it.
    #[test]
    fn input_that_was_sent_is_never_repeated() {
        let before = json!({"outcome":"failed","code":"INPUT_OBSERVATION_STALE","result":null});
        assert!(settled(&before).replaced());
        for sent in [
            json!({"outcome":"failed","code":"INPUT_PARTIAL","result":{"cause":"INPUT_OBSERVATION_STALE"}}),
            json!({"outcome":"unknown","code":"OUTCOME_UNKNOWN","result":{"cause":"DOCUMENT_CHANGED"}}),
            json!({"outcome":"failed","code":"STALE_REFERENCE","result":{"dispatchCompleted":true}}),
            json!({"outcome":"failed","code":"STALE_REFERENCE","result":{"completedActions":1}}),
            json!({"outcome":"failed","code":"STALE_REFERENCE","result":{"completedActions":0,"partial":{"dispatchCompleted":true}}}),
        ] {
            let refusal = settled(&sent);
            assert!(!refusal.replaced(), "{sent}");
            assert!(refusal.qualify(String::new()).contains("may have received"));
        }
    }
}
