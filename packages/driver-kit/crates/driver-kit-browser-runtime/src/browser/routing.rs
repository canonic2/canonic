//! Bind a caller's file to a typed browser callback before dispatch.
pub use canonic_driver_kit_browser_network::browser::routing::*;

/// Attach the snapshot of a `route_fulfill` `path`; other replies pass through.
pub async fn load_fulfill_file(
    mut response: crate::browser::contract::CallbackResponse,
    deadline: tokio::time::Instant,
) -> Result<crate::browser::contract::CallbackResponse, &'static str> {
    if let crate::browser::contract::CallbackResponse::RouteFulfill {
        path: Some(path),
        file,
        ..
    } = &mut response
        && file.is_none()
    {
        *file = Some(read_fulfill_file(path.clone(), deadline).await?);
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::AbortCode;
    use serde_json::{Value, json};
    #[test]
    fn route_abort_codes_match_the_pinned_table_and_default_to_failed() {
        use crate::browser::contract::CallbackResponse;
        let parse = |value: Value| serde_json::from_value::<CallbackResponse>(value);
        let Ok(CallbackResponse::RouteAbort { error_code }) = parse(json!({"kind":"route_abort"}))
        else {
            panic!("Omitted errorCode")
        };
        assert_eq!(error_code.unwrap_or_default(), AbortCode::Failed);
        assert_eq!(AbortCode::Failed.chrome_reason(), "Failed");
        for code in AbortCode::ALL {
            let Ok(CallbackResponse::RouteAbort {
                error_code: Some(parsed),
            }) = parse(json!({"kind":"route_abort","errorCode":code}))
            else {
                panic!("{code}")
            };
            assert_eq!(parsed.code(), code);
            // Pinned Chromium errorReasons are the same words in UpperCamelCase.
            assert_eq!(parsed.chrome_reason().to_ascii_lowercase(), code);
        }
        assert!(parse(json!({"kind":"route_abort","errorCode":"Aborted"})).is_err());
        assert!(parse(json!({"kind":"route_abort","errorCode":"acme"})).is_err());
    }
}
