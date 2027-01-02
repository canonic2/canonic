use canonic_driver_kit::desktop::diagnostics::logs::Query;

#[cfg(not(target_os = "macos"))]
#[tokio::test]
async fn desktop_diagnostics_need_macos() {
    use canonic_driver_kit::desktop::diagnostics::process::usage;
    let error = Query::default().stream().err().unwrap();
    assert_eq!(error.code, "CAPABILITY_UNAVAILABLE");
    let error = usage(&[], std::time::Duration::from_secs(1)).await;
    assert_eq!(error.unwrap_err().code, "CAPABILITY_UNAVAILABLE");
}

/// These inspect only a program they build and start, which needs no permission.
#[cfg(target_os = "macos")]
mod macos {
    use super::Query;
    use canonic_driver_kit::desktop::diagnostics::{
        debugger::{Debuggee, debug},
        logs::{Entry, History, Logs, Range},
        memory::{Report, Subject, footprint, inspect, leaks, save_graph},
        process::{open_files, sample, usage},
        trace::{Recording, Target, contents, export, templates},
    };
    use std::{
        io::{BufRead, BufReader},
        num::NonZeroU32,
        path::PathBuf,
        process::{Child, Command, Stdio},
        time::{Duration, Instant, SystemTime},
    };

    /// All the calls of one test together stay below the limit that
    /// `.config/nextest.toml` sets for these tests.
    const TIMEOUT: Duration = Duration::from_secs(40);
    const SOURCE: &str = r#"
#include <os/log.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
static char *repeated[20];
__attribute__((noinline)) static void acme_leak(void) {
    for (int i = 0; i < 20; i++) { void **lost = malloc(4096); lost[0] = lost; }
}
__attribute__((noinline)) static void acme_wait(void) { usleep(100000); }
int main(void) {
    acme_leak();
    for (int i = 0; i < 20; i++) { repeated[i] = strdup("acme repeated text"); }
    os_log_t log = os_log_create("com.example.acme", "probe");
    puts("ready");
    fflush(stdout);
    for (int i = 0; i < 6000; i++) { os_log(log, "tick %d", i); acme_wait(); }
}
"#;

    /// Removes its folder and stops its program, also when a test fails.
    struct Acme {
        folder: PathBuf,
        child: Option<Child>,
    }

    impl Acme {
        fn build() -> Self {
            let folder = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
            std::fs::create_dir(&folder).unwrap();
            let acme = Self {
                folder: folder.canonicalize().unwrap(),
                child: None,
            };
            std::fs::write(acme.folder.join("acme.c"), SOURCE).unwrap();
            let built = Command::new("cc")
                .args(["-g", "-o", "acme", "acme.c"])
                .current_dir(&acme.folder)
                .status()
                .unwrap();
            assert!(built.success());
            acme
        }

        fn start() -> Self {
            let mut acme = Self::build();
            let child = Command::new(acme.program())
                .env("MallocStackLogging", "1")
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let child = acme.child.insert(child);
            let mut ready = String::new();
            BufReader::new(child.stdout.as_mut().unwrap())
                .read_line(&mut ready)
                .unwrap();
            assert_eq!(ready, "ready\n");
            acme
        }

        fn stop(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }

        fn program(&self) -> String {
            self.folder.join("acme").to_str().unwrap().to_owned()
        }

        fn pid(&self) -> NonZeroU32 {
            NonZeroU32::new(self.child.as_ref().unwrap().id()).unwrap()
        }

        fn log(&self) -> Query {
            Query {
                process: Some(self.pid().to_string()),
                // Every process matches the second half.
                predicate: Some("category == \"probe\" OR category == \"connection\"".into()),
                ..Query::default()
            }
        }
    }

    impl Drop for Acme {
        fn drop(&mut self) {
            self.stop();
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    async fn next(logs: &mut Logs) -> Option<Entry> {
        let next = tokio::time::timeout(TIMEOUT, logs.next());
        next.await.expect("no message arrived").unwrap()
    }

    /// The `log` processes that follow this program.
    fn followers(acme: &Acme) -> usize {
        let pattern = format!("log stream.*processIdentifier == {}[)]", acme.pid());
        let found = Command::new("/usr/bin/pgrep")
            .args(["-f", &pattern])
            .output();
        let text = String::from_utf8(found.unwrap().stdout).unwrap();
        text.lines().count()
    }

    #[tokio::test]
    async fn desktop_logs_arrive_live_and_stay_searchable() {
        let acme = Acme::start();
        let mut live = acme.log().stream().unwrap();
        let first = next(&mut live).await.unwrap();
        assert!(first.message.as_deref().unwrap().starts_with("tick "));
        assert_eq!(first.process, Some(acme.pid().get()));
        assert_eq!(first.category.as_deref(), Some("probe"));
        assert_eq!(first.level.as_deref(), Some("Default"));
        let second = next(&mut live).await.unwrap();
        assert!(second.timestamp > first.timestamp);

        assert_eq!(followers(&acme), 1);
        drop(live);
        let until = Instant::now() + Duration::from_secs(10);
        while followers(&acme) > 0 {
            assert!(Instant::now() < until, "log is still running");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let now = SystemTime::now();
        for range in [
            Range::Last(Duration::from_secs(60)),
            Range::Between(now - Duration::from_secs(60), Some(now)),
        ] {
            let history = History {
                range,
                signposts: false,
                archive: None,
            };
            let mut past = acme.log().history(&history).unwrap();
            let mut found = 0;
            while let Some(entry) = next(&mut past).await {
                assert_eq!(entry.process, Some(acme.pid().get()));
                assert_eq!(entry.category.as_deref(), Some("probe"));
                found += 1;
            }
            assert!(found > 0);
            assert!(next(&mut past).await.is_none(), "the end is repeatable");
        }
    }

    #[tokio::test]
    async fn desktop_logs_explain_a_rejected_filter() {
        let query = Query {
            predicate: Some("nonsense ===".into()),
            ..Query::default()
        };
        let error = query.stream().unwrap().next().await.unwrap_err();
        assert_eq!(error.code, "PLATFORM_FAILED");
        let details = error.details.unwrap();
        let diagnostic = details["diagnostic"].as_str().unwrap();
        assert!(diagnostic.contains("nonsense"), "{details}");
    }

    #[tokio::test]
    async fn desktop_processes_report_usage_files_and_stacks() {
        let acme = Acme::start();
        let usage = usage(&[acme.pid()], TIMEOUT).await.unwrap();
        assert_eq!(usage.len(), 1);
        assert_eq!(usage[0].pid, acme.pid().get());
        assert_eq!(usage[0].parent, std::process::id());
        assert!(usage[0].resident_bytes > 0);
        assert_eq!(usage[0].program, acme.program());

        let files = open_files(acme.pid(), TIMEOUT).await.unwrap();
        let has = |descriptor: &str, name: &str| {
            files
                .iter()
                .any(|file| file.descriptor == descriptor && file.name == name)
        };
        assert!(
            has("txt", &acme.program()) && has("2", "/dev/null"),
            "{files:?}"
        );

        let second = Duration::from_secs(1);
        let interval = Duration::from_millis(5);
        let options = ["-fullPaths"];
        let stacks = sample(acme.pid(), second, interval, &options, TIMEOUT).await;
        assert!(stacks.unwrap().contains("acme_wait"));
    }

    #[tokio::test]
    async fn desktop_process_tools_handle_a_process_that_ended() {
        let mut acme = Acme::start();
        let pid = acme.pid();
        acme.stop();
        assert!(usage(&[pid], TIMEOUT).await.unwrap().is_empty());
        let second = Duration::from_secs(1);
        let subject = Subject::Process(pid);
        let errors = [
            open_files(pid, TIMEOUT).await.unwrap_err(),
            sample(pid, second, second, &[], TIMEOUT).await.unwrap_err(),
            leaks(&subject, &[], TIMEOUT).await.unwrap_err(),
            footprint(pid, TIMEOUT).await.unwrap_err(),
        ];
        for error in errors {
            assert_eq!(error.code, "PLATFORM_FAILED", "{error:?}");
        }
    }

    #[tokio::test]
    async fn desktop_memory_finds_leaks_live_and_in_a_saved_graph() {
        let acme = Acme::start();
        let live = Subject::Process(acme.pid());
        let found = leaks(&live, &["-noContent"], TIMEOUT).await.unwrap();
        assert!(found.found);
        assert!(found.report.contains("acme_leak"), "{}", found.report);

        let allocations = inspect(Report::Allocations, &live, &["-allBySize"], TIMEOUT).await;
        assert!(allocations.unwrap().contains("acme_leak"));
        let measured = footprint(acme.pid(), TIMEOUT).await.unwrap();
        assert!(measured["processes"][0]["footprint"].as_u64().unwrap() > 0);

        let file = acme.folder.join("acme.memgraph");
        let saved = save_graph(acme.pid(), &file, true, &[], TIMEOUT).await;
        saved.unwrap();
        let saved = Subject::Graph(file);
        assert!(leaks(&saved, &[], TIMEOUT).await.unwrap().found);
        for (report, options, expected) in [
            (Report::Heap, &["-sortBySize"][..], "nodes malloced"),
            (Report::Regions, &["-summary"], "REGION TYPE"),
            (Report::Strings, &[], "acme repeated text"),
        ] {
            let text = inspect(report, &saved, options, TIMEOUT).await.unwrap();
            assert!(text.contains(expected), "{report:?}: {text}");
        }

        let relative = "acme.memgraph".as_ref();
        let refused = save_graph(acme.pid(), relative, false, &[], TIMEOUT).await;
        assert_eq!(refused.unwrap_err().code, "INVALID_ARGUMENT");
    }

    /// Reading a program's file attaches to nothing, so macOS doesn't ask.
    #[tokio::test]
    async fn desktop_debugger_runs_commands_in_order() {
        let acme = Acme::build();
        let program = Debuggee::Program(acme.program().into());
        let commands = ["image lookup --name acme_wait", "script print(6 * 7)"];
        let output = debug(&program, &commands, &[], TIMEOUT).await.unwrap();
        let (symbol, answer) = (output.find("acme.c:"), output.rfind("42"));
        assert!(symbol.is_some() && symbol < answer, "{output}");

        let failed = debug(&program, &["nonsense"], &[], TIMEOUT).await;
        assert_eq!(failed.unwrap_err().code, "PLATFORM_FAILED");
    }

    #[tokio::test]
    async fn desktop_traces_record_running_and_launched_programs() {
        let acme = Acme::start();
        let template = "Time Profiler".to_owned();
        assert!(templates(TIMEOUT).await.unwrap().contains(&template));
        let mut recording = Recording {
            template,
            instruments: Vec::new(),
            target: Target::Process(acme.pid()),
            device: None,
            duration: Duration::from_secs(1),
            options: Vec::new(),
        };
        let trace = acme.folder.join("running.trace");
        recording.save(&trace, TIMEOUT).await.unwrap();
        let tables = contents(&trace, TIMEOUT).await.unwrap();
        assert!(tables.contains("schema=\"time-profile\""));
        let table = acme.folder.join("table.xml");
        let xpath = "/trace-toc/run[@number=\"1\"]/data/table[@schema=\"time-profile\"]";
        export(&trace, xpath, &table, TIMEOUT).await.unwrap();
        let table = std::fs::read_to_string(table).unwrap();
        assert!(table.contains("trace-query-result"));

        // The time limit ends a program that the recording started.
        recording.target = Target::Launch {
            program: acme.program(),
            arguments: Vec::new(),
            environment: vec![("ACME".into(), "yes".into())],
        };
        let trace = acme.folder.join("launched.trace");
        recording.save(&trace, TIMEOUT).await.unwrap();
        let tables = contents(&trace, TIMEOUT).await.unwrap();
        assert!(tables.contains("key=\"ACME\" value=\"yes\""));
    }
}
