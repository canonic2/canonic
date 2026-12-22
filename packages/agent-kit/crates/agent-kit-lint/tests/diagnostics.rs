use canonic_agent_kit_lint::{Host, Options, analyze};

#[test]
fn resolves_instruction_links_inside_the_selected_project() {
    let root = tempfile::tempdir().unwrap();
    let guide = root.path().join("AGENTS.md");
    std::fs::write(&guide, "# Project\n\n[Notes](notes.md)\n").unwrap();
    let options = Options {
        agents: vec!["codex".into()],
        ..Options::default()
    };
    let report = analyze(root.path(), &options).unwrap();
    assert_eq!(report.agents, ["codex"]);
    assert!(!report.passed);
    let broken = report
        .findings
        .iter()
        .find(|f| f.code == "broken_link")
        .unwrap();
    assert_eq!(broken.path, "AGENTS.md");
    assert_eq!(broken.line, Some(3));

    std::fs::write(root.path().join("notes.md"), "# Notes\n").unwrap();
    let repaired = analyze(root.path(), &options).unwrap();
    assert!(repaired.findings.iter().all(|f| f.code != "broken_link"));
}

#[test]
fn registration_alone_does_not_enable_lint() {
    assert_eq!(Host::parse("claude"), Some(Host::Claude));
    assert!(Host::parse_explicit(&["cursor".into()]).is_err());
}
