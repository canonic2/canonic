//! Shared registration fixtures for feature-specific test cases.
mod adapters;
mod approvals;
mod definitions;
mod discovery;
mod prompt_hooks;
mod publication;
mod setup;

use super::*;
use serde_json::{Value, json};
use std::fs;

fn fixture() -> (tempfile::TempDir, Context) {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let context = Context {
        product: "acme".into(),
        program: base.join("Program Files/acme"),
        arguments: vec!["mcp".into(), "serve".into()],
        launch_command: None,
        check_arguments: vec!["--check".into()],
        root: base.join("project"),
        home: base.join("home"),
        state: base.join("state"),
        agent_homes: BTreeMap::default(),
        tools: Vec::new(),
        prompt_hook: None,
    };
    fs::create_dir_all(&context.root).unwrap();
    fs::create_dir_all(&context.home).unwrap();
    (temp, context)
}

fn options(ids: &[&str]) -> Options {
    Options {
        agents: ids.iter().map(|s| (*s).into()).collect(),
        ..Options::default()
    }
}

fn prompt_hook(command: &str) -> Value {
    json!({"hooks":[{"type":"command","command":command,"timeout":5}]})
}
