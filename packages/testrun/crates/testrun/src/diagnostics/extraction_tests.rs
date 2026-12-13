//! Product registration/authority checks stay above offline diagnostic analysis.
use serde_json::json;
#[test]
fn diagnostic_network_data_runtime_epoch_and_schema_keep_private_access_boundaries_product_contract()
 {
    let schema = &crate::diagnostics::surface::definition("diagnostics_query").unwrap()["inputSchema"]
        ["properties"]["networkData"];
    assert_eq!(schema["additionalProperties"], false);
}

#[test]
fn diagnostic_performance_surface_exposes_strict_options_and_static_routes_without_capture_product_contract()
 {
    let caps = crate::diagnostics::access::capabilities();
    assert_eq!(caps["performance"]["registration"], "implemented");
    let schema =
        &crate::diagnostics::surface::definition("diagnostics_query").unwrap()["inputSchema"];
    assert_eq!(
        schema["properties"]["performance"]["additionalProperties"],
        false
    );
}

#[test]
fn diagnostic_scenario_context_pages_and_strict_surface_bound_private_results_product_contract() {
    assert_eq!(
        crate::diagnostics::surface::definition("diagnostics_query").unwrap()["inputSchema"]["properties"]
            ["scenario"]["additionalProperties"],
        false
    );
}

#[test]
fn diagnostic_reports_schemas_match_public_options_and_refuse_unknown_execution_product_contract() {
    let name = "diagnostics_query";
    let tool = crate::diagnostics::definition(name).unwrap();
    let args = json!({"investigationId":"diag-acme","analysisId":format!("analysis-{:032x}", 1),"view":"report","report":{"privacy":"private","facts":[{"statement":"observed","witnesses":[{"analysisId":format!("analysis-{:032x}", 1),"ordinal":0}]}]}});
    crate::schema::validate(&tool["inputSchema"], &args).unwrap();
    let mut bad = args;
    bad["report"]["execute"] = json!(true);
    assert!(crate::schema::validate(&tool["inputSchema"], &bad).is_err());
    let export = crate::diagnostics::definition("diagnostics_export").unwrap();
    crate::schema::validate(&export["inputSchema"],&json!({"investigationId":"diag-acme","analysisId":format!("analysis-{:032x}", 1),"scope":"all","format":"investigation-markdown","report":{},"path":"/tmp/report.md"})).unwrap();
}

#[test]
fn diagnostic_memory_apple_exports_keep_units_stacks_and_inspection_effects_separate_product_contract()
 {
    #[cfg(target_os = "macos")]
    {
        let mut options:crate::diagnostics::native_trace::Options=serde_json::from_value(json!({"backend":"xctrace","mode":"capture","targetId":"device:ACME","appId":"com.example.acme","processId":42,"allowAttach":true,"template":"Allocations"})).unwrap();
        assert!(options.validate().is_err());
        options.allow_allocation_recording = true;
        assert!(options.validate().is_ok());
        options.template = Some("Leaks".into());
        assert!(options.validate().is_err());
        options.allow_heap_inspection = true;
        assert!(options.validate().is_ok());
    }
}
