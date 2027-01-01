//! Catalog and readiness replies for the browser tools.
use crate::error::{Error, Result};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EngineInput {
    pub engine: super::contract::Engine,
    #[serde(default)]
    pub include_details: bool,
}

/// Serve list/doctor in the client process without creating session references.
pub(crate) fn inspect(name: &str, args: Value) -> Result<Value> {
    match name {
        "browser_list" => {
            let include_details = args["includeDetails"] == true;
            let engines = [
                ("chrome", super::contract::Engine::Chrome),
                ("firefox", super::contract::Engine::Firefox),
                ("webkit", super::contract::Engine::Webkit),
            ];
            let page = crate::pagination::collect(
                "browser_list",
                &include_details,
                &args,
                engines
                    .into_iter()
                    .map(|(id, engine)| (id.as_bytes().to_vec(), engine)),
                |engine| super::preparation::doctor(engine, include_details),
                "browser_doctor",
            )?;
            Ok(json!({"browsers":page.items,"nextCursor":page.next_cursor}))
        }
        "browser_doctor" => {
            let input: EngineInput =
                serde_json::from_value(args).map_err(|error| Error::invalid(error.to_string()))?;
            super::preparation::doctor(input.engine, input.include_details)
        }
        _ => Err(Error::invalid("Unknown browser inspection")),
    }
}

#[test]
fn compact_discovery_browser_catalog_preserves_readiness_and_pages_the_selected_view() {
    let reply = inspect("browser_list", json!({})).unwrap();
    assert_eq!(reply["browsers"].as_array().unwrap().len(), 3);
    assert!(reply.to_string().len() < 8192);
    for row in reply["browsers"].as_array().unwrap() {
        assert!(row.get("capabilities").is_none());
        let details = inspect(
            "browser_doctor",
            json!({"engine":row["engine"],"includeDetails":true}),
        )
        .unwrap();
        assert!(details["capabilities"].is_object());
        let default = inspect("browser_doctor", json!({"engine":row["engine"]})).unwrap();
        assert_eq!(&default, row);
        for field in ["hostSupported", "state", "missing", "downloadBytes"] {
            assert_eq!(default[field], details[field]);
        }
    }
    let first = inspect("browser_list", json!({"limit":1})).unwrap();
    let error = inspect(
        "browser_list",
        json!({"includeDetails":true,"cursor":first["nextCursor"]}),
    )
    .unwrap_err();
    assert_eq!(error.code, "invalid_cursor");
}
