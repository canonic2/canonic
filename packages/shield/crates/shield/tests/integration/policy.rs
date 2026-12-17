//! Verifies local policy files, preview statuses, and registry fixture workflows.

use assert_cmd::cargo::cargo_bin_cmd;
use assert_fs::prelude::*;
use serde_json::{Value, json};

pub(super) fn candidate(project: &assert_fs::TempDir) -> assert_fs::fixture::ChildPath {
    let pack = project.child("pack.json");
    pack.write_str(&json!({"schema_version":2,"id":"acme/test","version":"0.1.0","description":"Acme integration fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","structured-rules-v1"],"rules":[{"id":"mutation","reason":"Review Acme writes","conditions":{"domain":"argv","executable":"acme","arguments":{"kind":"exact","values":["write"]}},"decision":"ask"}],"kind":"pack"}).to_string()).expect("write synthetic pack");
    pack
}

fn output_json(output: &assert_cmd::assert::Assert) -> Value {
    serde_json::from_slice(&output.get_output().stdout).expect("CLI returns JSON")
}

#[test]
fn fixture_runner_distinguishes_pass_mismatch_and_invalid_input() {
    let project = assert_fs::TempDir::new().unwrap();
    let pack = candidate(&project);
    let cases = project.child("cases.json");
    for (expected, code) in [("ask", 0), ("allow", 1)] {
        cases.write_str(&json!({"schema_version":2,"cases":[{"name":"write","argv":["acme","write"],"expected":expected}]}).to_string()).unwrap();
        let output = cargo_bin_cmd!("shield")
            .arg("__internal")
            .args(["test-pack", "--pack"])
            .arg(pack.path())
            .arg("--cases")
            .arg(cases.path())
            .assert()
            .code(code);
        assert_eq!(output_json(&output)["passed"], code == 0);
        assert_eq!(output_json(&output)["cases"][0]["actual"], "ask");
    }
    cases.write_str("{\"schema_version\":2,\"cases\":[{\"name\":\"bad\",\"argv\":[],\"expected\":\"ask\"}]}").unwrap();
    cargo_bin_cmd!("shield")
        .arg("__internal")
        .args(["test-pack", "--pack"])
        .arg(pack.path())
        .arg("--cases")
        .arg(cases.path())
        .assert()
        .code(2);
}

#[test]
fn fixture_runner_refuses_format_one_cases_and_names_the_current_format() {
    let project = assert_fs::TempDir::new().unwrap();
    let pack = candidate(&project);
    let cases = project.child("cases.json");
    cases.write_str(&json!({"schema_version":1,"cases":[{"name":"write","profile":"recommended","argv":["acme","write"],"expected":"ask"}]}).to_string()).unwrap();
    let output = cargo_bin_cmd!("shield")
        .args(["__internal", "test-pack", "--pack"])
        .arg(pack.path())
        .arg("--cases")
        .arg(cases.path())
        .assert()
        .code(2);
    let report = output_json(&output);
    assert_eq!(report["error"]["code"], "invalid-contract", "{report}");
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("schema_version 2"),
        "{report}"
    );
}

#[test]
fn fixture_runner_batches_in_argument_order_with_single_file_parity() {
    let project = assert_fs::TempDir::new().unwrap();
    let pack = candidate(&project);
    let run = |files: &[&str], code| {
        let mut command = cargo_bin_cmd!("shield");
        command
            .current_dir(project.path())
            .args(["__internal", "test-pack", "--pack"])
            .arg(pack.path())
            .arg("--details");
        for file in files {
            command.args(["--cases", file]);
        }
        command.assert().code(code)
    };

    let missing = run(&[], 2);
    assert!(String::from_utf8_lossy(&missing.get_output().stderr).contains("--cases"));

    for (file, argv, expected) in [
        ("z.json", ["acme", "write"], "ask"),
        ("a.json", ["acme", "read"], "ask"),
    ] {
        let doc =
            json!({"schema_version":2,"cases":[{"name":"write","argv":argv,"expected":expected}]});
        project.child(file).write_str(&doc.to_string()).unwrap();
    }
    let files = ["z.json", "a.json"];
    let expected_batch = |codes: [i32; 2], passed| {
        let reports = files.iter().zip(codes).map(|(file, code)| {
            let single = output_json(&run(&[file], code));
            assert_eq!(single, json!({"schema_version":1,"mode":"preview","pack":"acme/test","passed":code == 0,"cases":single["cases"]}));
            json!({"path":file,"passed":single["passed"],"cases":single["cases"]})
        }).collect::<Vec<_>>();
        json!({"schema_version":1,"mode":"preview","pack":"acme/test","passed":passed,"files":reports})
    };

    assert_eq!(output_json(&run(&files, 0)), expected_batch([0, 0], true));
    project.child("z.json").write_str(&json!({"schema_version":2,"cases":[{"name":"write","argv":["acme","write"],"expected":"allow"}]}).to_string()).unwrap();
    assert_eq!(output_json(&run(&files, 1)), expected_batch([1, 0], false));

    project.child("a.json").write_str("{").unwrap();
    let report = output_json(&run(&files, 2));
    assert_eq!(report["error"]["code"], "invalid-document");
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("a.json")
    );
    assert!(report.get("files").is_none(), "{report}");
    let report = output_json(&run(&["z.json", "missing.json"], 2));
    assert_eq!(report["error"]["code"], "io");
    assert!(
        report["error"]["message"]
            .as_str()
            .unwrap()
            .contains("missing.json")
    );
}

#[test]
fn fixture_cases_bind_pack_settings_and_leave_omitted_ones_unset() {
    let project = assert_fs::TempDir::new().unwrap();
    let pack = project.child("pack.json");
    pack.write_str(&json!({"schema_version":2,"id":"acme/node","version":"0.1.0","description":"Acme settings fixture","license":"UNLICENSED","maintainers":["Acme"],"engines":{"shield":env!("CARGO_PKG_VERSION")},"capabilities":["argument-rules-v1","preconditions-v1","structured-rules-v1","settings-v1"],"kind":"pack",
        "settings":{"package_manager":{"type":"choice","description":"Package manager","values":["npm","pnpm"]}},
        "rules":[{"id":"install","decision":"allow","conditions":{"domain":"argv","executable":{"one_of":["npm","pnpm"]},"arguments":{"kind":"exact","values":["install"]}}}],
        "preconditions":[{"id":"manager","conditions":{"domain":"argv","executable":{"one_of":["npm","pnpm"]},"arguments":{"kind":"any"}},"requires_any":[{"executable":{"setting":"package_manager"}}],"on_unmet":{"decision":"deny"}}]}).to_string()).unwrap();
    let cases = project.child("cases.json");
    cases.write_str(&json!({"schema_version":2,"cases":[
        {"name":"unset","argv":["npm","install"],"expected":"allow"},
        {"name":"pnpm-gates-npm","argv":["npm","install"],"expected":"deny","settings":{"package_manager":"pnpm"}},
        {"name":"pnpm-allows-pnpm","argv":["pnpm","install"],"expected":"allow","settings":{"package_manager":"pnpm"}}
    ]}).to_string()).unwrap();
    let output = cargo_bin_cmd!("shield")
        .arg("__internal")
        .args(["test-pack", "--pack"])
        .arg(pack.path())
        .arg("--cases")
        .arg(cases.path())
        .assert()
        .code(0);
    assert_eq!(
        output_json(&output)["cases"][1]["settings"]["package_manager"],
        "pnpm"
    );

    let second = project.child("second.json");
    second.write_str(&json!({"schema_version":2,"cases":[
        {"name":"unset","argv":["pnpm","install"],"expected":"deny","settings":{"package_manager":"npm"}},
        {"name":"pnpm-gates-npm","argv":["npm","install"],"expected":"deny","settings":{"package_manager":"pnpm"}},
        {"name":"pnpm-allows-pnpm","argv":["npm","install"],"expected":"allow"}
    ]}).to_string()).unwrap();
    let batched = cargo_bin_cmd!("shield")
        .args(["__internal", "test-pack", "--pack"])
        .arg(pack.path())
        .arg("--cases")
        .arg(cases.path())
        .arg("--cases")
        .arg(second.path())
        .assert()
        .success();
    assert_eq!(
        output_json(&batched)["files"][0]["cases"],
        output_json(&output)["cases"]
    );
}
