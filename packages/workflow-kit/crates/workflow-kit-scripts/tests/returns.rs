//! Check the return channel independently from user log output.
use canonic_workflow_kit_scripts::{Language, Prepared};
use serde_json::json;

#[test]
fn literal_input_and_one_complete_record_are_required() {
    let source = "function main({value}) { return value }";
    let p = Prepared::new(Language::Node, source, &json!({"value":"';echo text"}), 42).unwrap();
    assert!(!p.source.contains("echo text"));
    let line = format!("\u{1e}{:032x}:[1,true]\n", 42);
    let out = p.decode(format!("log!\n{line}tail").into_bytes()).unwrap();
    assert_eq!(out.stdout, b"log!\ntail");
    assert_eq!(out.result, json!([1, true]));
    assert!(p.decode(format!("{line}{line}").into_bytes()).is_err());
    assert!(p.decode(line.trim_end().as_bytes().to_vec()).is_err());
    assert!(p.decode(b"{\"fake\":1}".to_vec()).is_err());
}
