use canonic_driver_kit::desktop::scripting::{Language, Script, Source, dictionary};
use std::{path::Path, time::Duration};

#[tokio::test]
async fn desktop_scripts_refuse_invalid_input_before_running() {
    let mut script = Script::new(Language::AppleScript, "return 1");
    script.arguments = vec!["a\0b".into()];
    assert_eq!(script.run().await.unwrap_err().code, "INVALID_ARGUMENT");

    script.arguments.clear();
    let missing = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    for file in ["acme.scpt".into(), missing] {
        script.source = Source::File(file);
        assert_eq!(script.run().await.unwrap_err().code, "INVALID_ARGUMENT");
    }

    let relative = dictionary(Path::new("Acme.app"), Duration::from_secs(1)).await;
    assert_eq!(relative.unwrap_err().code, "INVALID_ARGUMENT");
}

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn desktop_scripts_need_macos() {
    let script = Script::new(Language::AppleScript, "return 1");
    assert_eq!(
        script.run().await.unwrap_err().code,
        "CAPABILITY_UNAVAILABLE"
    );
}

/// These scripts address no application, so they need no permission.
#[cfg(target_os = "macos")]
mod macos {
    use super::{Duration, Language, Script, Source};

    #[tokio::test]
    async fn desktop_scripts_take_arguments_and_return_their_result() {
        let mut script = Script::new(
            Language::AppleScript,
            "on run argv\nreturn {item 1 of argv, count of argv, \"✓\"}\nend run",
        );
        // A leading dash is an argument, not an option of osascript.
        script.arguments = vec!["-e Zoë".into(), String::new()];
        assert_eq!(script.run().await.unwrap(), "-e Zoë, 2, ✓");
        script.literal = true;
        assert_eq!(script.run().await.unwrap(), r#"{"-e Zoë", 2, "✓"}"#);

        let mut script = Script::new(
            Language::JavaScript,
            "function run(argv) { return JSON.stringify({ sum: Number(argv[0]) + 1 }) }",
        );
        script.arguments = vec!["41".into()];
        assert_eq!(script.run().await.unwrap(), r#"{"sum":42}"#);

        let file = std::env::temp_dir().join(format!("{}.applescript", uuid::Uuid::new_v4()));
        std::fs::write(&file, "return \"from a file\"").unwrap();
        let mut script = Script::new(Language::AppleScript, "");
        script.source = Source::File(file.clone());
        let result = script.run().await;
        std::fs::remove_file(file).unwrap();
        assert_eq!(result.unwrap(), "from a file");
    }

    #[tokio::test]
    async fn desktop_scripts_report_their_own_errors_and_not_their_logs() {
        // The log is larger than a diagnostic may be, and ends like an error.
        let script = Script::new(
            Language::AppleScript,
            "repeat 2000 times\nlog \"progress (7)\"\nend repeat\n\
             error \"Acme is\nclosed\" number 4200",
        );
        let error = script.run().await.unwrap_err();
        assert_eq!(error.code, "SCRIPT_FAILED");
        let details = error.details.unwrap();
        assert_eq!(details["number"], 4200);
        let message = details["message"].as_str().unwrap();
        assert!(message.contains("Acme is\nclosed"), "{message}");
        assert!(!message.contains("progress"), "{message}");
    }

    #[tokio::test]
    async fn desktop_scripts_stop_with_their_commands_at_the_timeout() {
        let record = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        let mut script = Script::new(
            Language::AppleScript,
            "on run argv\n\
             do shell script \"echo $$ > \" & quoted form of item 1 of argv & \"; exec sleep 60\"\n\
             end run",
        );
        script.arguments = vec![record.to_str().unwrap().into()];
        script.timeout = Duration::from_secs(5);
        assert_eq!(script.run().await.unwrap_err().code, "TIMEOUT");

        let pid = std::fs::read_to_string(&record).expect("the command did not start");
        std::fs::remove_file(record).unwrap();
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while running(pid.trim()) {
            assert!(
                std::time::Instant::now() < until,
                "the command is still running"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    fn running(pid: &str) -> bool {
        std::process::Command::new("/bin/ps")
            .args(["-p", pid])
            .output()
            .unwrap()
            .status
            .success()
    }
}
