//! In-process access for a pre-bound Keeper application.
use super::{Resolver, Result, Sdk, Value, error, keychain, selected_field, validate};
use base64::{Engine, engine::general_purpose::STANDARD};
use keeper_secrets_manager_core::{
    core::{ClientOptions, SecretsManager},
    custom_error::KSMRError,
    dto::{EncryptedPayload, KsmHttpResponse, TransmissionKey},
    storage::InMemoryKeyValueStorage,
};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};
use zeroize::Zeroizing;

fn invalid() -> crate::Error {
    error(
        "secret_sign_in_required",
        "configure an initialized Keeper application",
    )
}

fn endpoint(config: &str) -> Result<String> {
    let bytes = Zeroizing::new(STANDARD.decode(config).map_err(|_| invalid())?);
    let data = crate::parse_json(&bytes)?;
    for field in ["clientId", "appKey", "privateKey"] {
        if data[field].as_str().is_none_or(|s| s.trim().is_empty()) {
            return Err(invalid());
        }
    }
    if !data["clientKey"].is_null() {
        return Err(invalid());
    }
    let host = data["hostname"].as_str().ok_or_else(invalid)?;
    let mut url = crate::origin(&format!("https://{host}"), "Keeper")?;
    if url.host_str() != Some(host) {
        return Err(invalid());
    }
    url.set_path("/api/rest/sm/v1/get_secret");
    Ok(url.into())
}

fn post(
    expected: &str,
    actual: &str,
    key: &TransmissionKey,
    payload: &EncryptedPayload,
    deadline: Instant,
) -> Result<KsmHttpResponse> {
    if actual != expected {
        return Err(invalid());
    }
    let signature = Zeroizing::new(format!(
        "Signature {}",
        STANDARD.encode(payload.signature.as_bytes())
    ));
    response(
        crate::agent(deadline)?
            .post(expected)
            .header("Content-Type", "application/octet-stream")
            .header("Authorization", signature.as_str())
            .header("TransmissionKey", STANDARD.encode(&key.encrypted_key))
            .header("PublicKeyId", key.public_key_id.as_str())
            .send(payload.encrypted_payload.as_slice()),
    )
}

// Only a server key hint needs to reach the SDK. Do not expose arbitrary
// messages or allow its automatic throttle sleeps to outlive the deadline.
fn response(
    mut result: std::result::Result<ureq::http::Response<ureq::Body>, ureq::Error>,
) -> Result<KsmHttpResponse> {
    if let Ok(reply) = &mut result
        && matches!(reply.status().as_u16(), 400 | 401 | 403)
        && let Ok(raw) = reply.body_mut().with_config().limit(4096).read_to_vec()
        && let Ok(data) = crate::parse_json(&raw)
        && data.get("result_code").unwrap_or(&data["error"]) == "key"
        && let Some(id) = data["key_id"]
            .as_u64()
            .or_else(|| data["key_id"].as_str()?.parse().ok())
    {
        let hint = serde_json::json!({"error":"key","key_id":id}).to_string();
        return Ok(KsmHttpResponse::new(
            reply.status().as_u16(),
            hint.as_bytes().to_vec(),
            hint,
        ));
    }
    let body = crate::response_bytes(result)?;
    Ok(KsmHttpResponse {
        status_code: 200,
        data: body.to_vec(),
        http_response: None,
    })
}

fn require_clean_transport(is_set: impl Fn(&str) -> bool) -> Result<()> {
    for name in [
        "KSM_TOKEN",
        "KSM_SKIP_VERIFY",
        "KSM_HOSTNAME",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        if is_set(name) {
            return Err(error(
                "secret_provider_config",
                "launch Keeper without transport overrides",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn keeper_requires_unmodified_transport() {
    for value in [
        "KSM_TOKEN",
        "KSM_SKIP_VERIFY",
        "KSM_HOSTNAME",
        "HTTPS_PROXY",
        "all_proxy",
    ] {
        assert!(require_clean_transport(|name| name == value).is_err());
    }
    assert!(require_clean_transport(|_| false).is_ok());
}

impl Resolver for Sdk {
    fn resolve(&self, host: &dyn crate::Host, deadline: Instant) -> Result<String> {
        validate(&self.record_uid, &self.field)?;
        require_clean_transport(|name| std::env::var_os(name).is_some())?;
        let config = keychain::token(host, &self.config_entry)?;
        let expected = endpoint(&config)?;
        let storage = InMemoryKeyValueStorage::new_config_storage(Some(config.to_string()))
            .map_err(|_| invalid())?;
        let mut options = ClientOptions::new_client_options(storage);
        let rotated = AtomicBool::new(false);
        options.set_custom_post_function(move |url, key, payload| {
            let reply = post(&expected, &url, &key, &payload, deadline)
                .map_err(|e| KSMRError::HTTPError(e.code.to_owned()))?;
            if reply.status_code != 200 && rotated.swap(true, Ordering::Relaxed) {
                return Err(KSMRError::HTTPError("rotation failed".into()));
            }
            Ok(reply)
        });
        let mut client = SecretsManager::new(options).map_err(|_| invalid())?;
        crate::check_deadline(deadline)?;
        let records = client
            .get_secrets(vec![self.record_uid.clone()])
            .map_err(|cause| {
                let code = match &cause {
                    KSMRError::HTTPError(code) if code == "secret_access_denied" => {
                        "secret_access_denied"
                    }
                    KSMRError::HTTPError(code) if code == "secret_sign_in_required" => {
                        "secret_sign_in_required"
                    }
                    KSMRError::HTTPError(code) if code == "secret_provider_timeout" => {
                        "secret_provider_timeout"
                    }
                    _ => "secret_provider_unavailable",
                };
                error(code, "Keeper read failed")
            })?;
        let [record] = records.as_slice() else {
            return Err(error("secret_reference", "expected one Keeper record"));
        };
        if record.uid != self.record_uid {
            return Err(error(
                "secret_reference",
                "Keeper returned a different record UID",
            ));
        }
        let data: Value = crate::parse_json(record.raw_json.as_bytes())?;
        selected_field(&data, &self.field)
    }
}

#[cfg(test)]
#[test]
fn keeper_requires_a_bound_application_and_a_bounded_successful_reply() {
    use serde_json::json;
    let mut config = json!({"hostname":"keeper.example.com","clientId":"id","appKey":"app","privateKey":"fixture"});
    let encoded = |v: &Value| STANDARD.encode(v.to_string());
    assert_eq!(
        endpoint(&encoded(&config)).expect("url"),
        "https://keeper.example.com/api/rest/sm/v1/get_secret"
    );
    assert!(endpoint(&encoded(&json!({}))).is_err());
    assert!(endpoint(&encoded(&json!({"clientKey":"unbound"}))).is_err());
    config["clientKey"] = json!("unbound");
    assert!(endpoint(&encoded(&config)).is_err());
    for (status, size) in [(307, 1), (200, crate::RESPONSE_LIMIT + 1)] {
        let reply = ureq::http::Response::builder()
            .status(status)
            .body(ureq::Body::builder().data(vec![0u8; size]))
            .expect("response");
        assert!(response(Ok(reply)).is_err());
    }
}

#[cfg(test)]
#[test]
fn keeper_requires_an_explicit_key_hint_before_a_retry() {
    let send = |data: &'static str| {
        response(Ok(ureq::http::Response::builder()
            .status(403)
            .body(ureq::Body::builder().data(data))
            .expect("response")))
    };
    let rotated = send(r#"{"error":"key","key_id":12,"message":"private"}"#).expect("rotation");
    assert_eq!(rotated.status_code, 403);
    let hint = rotated.http_response.expect("key");
    assert_eq!(
        crate::parse_json(hint.as_bytes()).expect("json"),
        serde_json::json!({"error":"key","key_id":12})
    );
    for bad in [
        r#"{"error":"throttled"}"#,
        r#"{"error":"key"}"#,
        r#"{"key_id":12}"#,
    ] {
        assert!(matches!(send(bad),Err(e) if e.code=="secret_access_denied"));
    }
}
