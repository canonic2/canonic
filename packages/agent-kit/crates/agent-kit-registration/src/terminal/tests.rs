use super::{Provider, submission, terminal_invocation, terminal_program};
use crate::events::Agent;

#[test]
fn clients_select_one_provider_and_share_its_registration_identity() {
    for provider in Provider::ALL {
        let id = provider.id();
        assert_eq!(Provider::from_id(id), Some(provider));
        assert_eq!(Agent::from_id(id), Some(provider.into()));
        assert_eq!(terminal_program(id), Some(provider.program()));
        assert_eq!(provider.host().id, id);
        assert_eq!(crate::surface(id).unwrap().name, provider.display_name());
        for client in provider.client_names() {
            assert_eq!(Provider::from_client(client), Some(provider), "{client}");
        }
        let offered = provider.capabilities(false);
        assert_eq!(offered["terminal_launch"].status, "available");
        assert_eq!(
            offered["terminal_message"].status == "available",
            provider.observable()
        );
    }
    assert_eq!(
        Provider::from_client("codex-mcp-client"),
        Some(Provider::Codex)
    );
    assert_eq!(
        Provider::from_client("github-copilot-cli"),
        Some(Provider::CopilotCli)
    );
    assert_eq!(Provider::from_client("copilot"), None);
    assert_eq!(Provider::from_id("copilot-vscode"), None);
    assert_eq!(Provider::from_id("qwen"), None);
    assert_eq!(terminal_program("copilot-vscode"), None);
    assert_eq!(terminal_program("goose"), None);
    assert_eq!(terminal_program("unknown"), None);
}

#[test]
fn terminal_launch_preserves_explicit_executables_and_prompt_boundaries() {
    for (id, expected) in [
        ("codex", vec!["codex", "--model=x", "--", "-hello"]),
        ("claude", vec!["claude", "--model=x", "--", "-hello"]),
        (
            "kiro",
            vec!["kiro-cli", "chat", "--model=x", "--", "-hello"],
        ),
        (
            "cline-cli",
            vec!["cline", "-i", "--model=x", "--", "-hello"],
        ),
        (
            "gemini",
            vec![
                "gemini",
                "--screen-reader",
                "--model=x",
                "--prompt-interactive=-hello",
            ],
        ),
        (
            "agy",
            vec!["agy", "--model=x", "--prompt-interactive=-hello"],
        ),
        (
            "qwen",
            vec!["qwen", "--model=x", "--prompt-interactive=-hello"],
        ),
        (
            "copilot-cli",
            vec!["copilot", "--model=x", "--interactive=-hello"],
        ),
    ] {
        let prompt = Some("-hello");
        let limit = expected.last().unwrap().len();
        let full = terminal_invocation(id, Some("x"), prompt, limit).unwrap();
        assert_eq!(full.argv, expected, "{id}");
        assert!(full.pending_prompt.is_none());
        let short = terminal_invocation(id, Some("x"), prompt, limit - 1).unwrap();
        let empty = terminal_invocation(id, Some("x"), None, limit).unwrap();
        assert_eq!(short.argv, empty.argv);
        assert_eq!(short.pending_prompt, prompt);
    }
    let manual = terminal_invocation("kimi", Some("x"), Some("hello"), 100).unwrap();
    assert_eq!(manual.argv, ["kimi", "--model=x"]);
    assert_eq!(manual.pending_prompt, Some("hello"));
    for (id, program) in [("amp", "amp"), ("augment-cli", "auggie")] {
        let launch = terminal_invocation(id, None, Some("hello"), 100).unwrap();
        assert_eq!(launch.argv, [program]);
        assert_eq!(launch.pending_prompt, Some("hello"));
    }
    for (id, expected) in [
        ("droid", vec!["droid", "--", "-hello"]),
        ("opencode", vec!["opencode", "--prompt=-hello"]),
    ] {
        let launch = terminal_invocation(id, None, Some("-hello"), 100).unwrap();
        assert_eq!(launch.argv, expected);
        assert!(launch.pending_prompt.is_none());
    }
    for id in ["amp", "augment-cli", "droid", "opencode"] {
        let refused = terminal_invocation(id, Some("x"), None, 100).err().unwrap();
        assert_eq!(refused.code, "agent_capability", "{id}");
    }
    assert!(terminal_invocation("cursor", None, None, 100).is_err());
}

#[test]
fn every_relay_provider_decides_folder_trust() {
    for provider in Provider::ALL {
        match provider {
            // Claude Code and Codex own dedicated trust modules outside FolderTrust.
            Provider::Claude | Provider::Codex => {
                assert!(provider.folder_trust().is_none(), "{}", provider.id());
            }
            Provider::Gemini | Provider::Agy | Provider::CopilotCli | Provider::Opencode => {
                assert!(provider.folder_trust().is_some(), "{}", provider.id());
            }
        }
    }
}

#[test]
fn submissions_paste_text_and_refuse_key_presses() {
    assert_eq!(
        submission("Fix it\n\tnow").unwrap(),
        b"\x1b[200~Fix it\n\tnow\x1b[201~\r"
    );
    for refused in ["", "  \n", "1\r", "go\x1b[201~\r1", "\x03", "y\u{7f}"] {
        assert_eq!(submission(refused), None, "{refused:?}");
    }
}
