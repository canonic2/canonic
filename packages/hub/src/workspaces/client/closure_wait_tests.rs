//! Advisory closure waits preserve completed results and respond to interruption.

use super::*;

#[test]
fn closure_wait_interrupt_does_not_contact_the_manager() {
    let root = assert_fs::TempDir::new().unwrap();
    let result = json!({"execution":{"workspace_id":"workspace","id":"session"},
        "closure":{"session_execution":"session","request_id":"close","state":"removing"}});
    assert!(finish_closure(root.path(), &result, &|| true).is_ok());
}

#[test]
fn completed_exec_does_not_contact_a_manager_without_an_associated_close() {
    let root = assert_fs::TempDir::new().unwrap();
    let result = json!({"execution":{"workspace_id":"workspace","id":"session"}});
    assert!(finish_closure(root.path(), &result, &|| false).is_ok());
}

#[test]
fn closure_wait_failure_preserves_the_completed_exec_result() {
    let root = assert_fs::TempDir::new().unwrap();
    let result = json!({
        "execution":{"workspace_id":"workspace","id":"session"},
        "closure":{"session_execution":"session","request_id":"close","state":"removing"},
        "command":{"exit_code":0},"operation":{"phase":"succeeded"},"instances":[]
    });
    let (output, status) = completed(root.path(), "workspace", &result, 0, None);
    assert_eq!(status, 0);
    assert_eq!(output["exit_status"], 0);
    assert_eq!(output["command"], result["command"]);
    assert_eq!(output["operation"], result["operation"]);
}
