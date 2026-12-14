use super::*;
#[test]
fn diagnostic_services_host_selection_and_native_units_are_explicit() {
    let options = Options {
        target_id: "process:Acme:42".into(),
        service_id: "api".into(),
        host_id: "Acme".into(),
        process_id: 42,
        expected_generation: None,
    };
    Capture::new(options.clone()).unwrap();
    let mut invalid = options;
    invalid.process_id = 0;
    assert!(Capture::new(invalid).is_err());
    let (parent, metrics, native) =
        ps_snapshot(42, "42 1 512 2.5 /Acme Application/worker").unwrap();
    assert_eq!(parent, Some(1));
    assert_eq!(metrics[0]["value"], 524288.0);
    assert_eq!(metrics[0]["unit"], "bytes");
    assert_eq!(metrics[1]["unit"], "percent");
    assert_eq!(native["environmentRead"], false);
    assert!(ps_snapshot(43, "42 1 512 2.5 worker").is_err());
    assert!(ps_snapshot(42, "42 1 512 NaN worker").is_err());
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
async fn diagnostic_services_owned_child_snapshot_fences_birth_and_never_signals_the_borrowed_source()
 {
    let mut child = tokio::process::Command::new("/bin/sleep")
        .arg("20")
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let pid = child.id().unwrap();
    let mut options = Options {
        target_id: format!("process:Acme:{pid}"),
        service_id: "api".into(),
        host_id: "Acme".into(),
        process_id: pid,
        expected_generation: None,
    };
    let raw = Capture::new(options.clone())
        .unwrap()
        .read(Duration::from_secs(3))
        .await
        .unwrap();
    let packet: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(packet["pid"], pid);
    assert_eq!(packet["ownership"], "borrowed");
    assert!(packet["metrics"].as_array().unwrap().len() >= 2);
    let index = crate::diagnostics::analysis::decode::decode("host-process-v1", &raw).unwrap();
    assert!(index.rows.iter().any(|r| r.kind == "metric"));
    options.expected_generation = packet["processGeneration"].as_str().map(str::to_owned);
    Capture::new(options.clone())
        .unwrap()
        .read(Duration::from_secs(3))
        .await
        .unwrap();
    options.expected_generation = Some("different-birth".into());
    assert_eq!(
        Capture::new(options.clone())
            .unwrap()
            .read(Duration::from_secs(3))
            .await
            .unwrap_err()
            .code,
        "PROCESS_GENERATION_CHANGED"
    );
    assert!(child.try_wait().unwrap().is_none());
    child.kill().await.unwrap();
    child.wait().await.unwrap();
    assert_eq!(
        Capture::new(options)
            .unwrap()
            .read(Duration::from_secs(3))
            .await
            .unwrap_err()
            .code,
        "PROCESS_UNAVAILABLE"
    );
}
