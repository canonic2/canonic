//! Goal browser steps in real Chrome, Firefox and WebKit through the
//! published `testrun suite run`: values kept for later steps, JavaScript
//! dialogs, uploads, downloads, popups and a review about a screenshot.
use super::*;
use std::io::{BufRead, Write};

/// The page the goal drives, and what its links serve.
fn respond(path: &str) -> (&'static str, &'static str, String) {
    match path {
        "/popup" => ("text/html", "", "<h1>Receipt</h1>".to_owned()),
        "/export.csv" => (
            "text/csv",
            "Content-Disposition: attachment; filename=export.csv\r\n",
            "id,name\n1,Acme\n".to_owned(),
        ),
        _ => (
            "text/html",
            "",
            r#"<!doctype html><title>Acme</title>
<label>Order <input value="A-42"></label>
<label>Copy <input></label>
<button onclick="r.textContent = confirm('Delete Acme?') ? 'Deleted' : 'Kept'">Delete</button>
<p id=r></p>
<button onclick="n.textContent = prompt('Rename Acme to?', 'Acme')">Rename</button>
<p id=n></p>
<label for=avatar>Avatar</label>
<input id=avatar type=file style="display:none" onchange="f.textContent = this.files[0].name + ':' + this.files[0].size">
<p id=f></p>
<a href="/export.csv" download="export.csv">Export</a>
<a href="/popup" target="_blank">Receipt</a>
<button onclick="s.textContent = window.open('/popup') ? 'Opened' : 'Blocked'">Open receipt</button>
<p id=s></p>"#
                .to_owned(),
        ),
    }
}

/// Serves `respond` on a loopback port until the test ends.
fn serve() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        // A browser can open a connection and send nothing on it yet, so each
        // connection gets its own thread.
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let mut reader = std::io::BufReader::new(&stream);
                let mut request = String::new();
                if reader.read_line(&mut request).is_err() {
                    return;
                }
                let path = request.split_whitespace().nth(1).unwrap_or("/").to_owned();
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let (kind, extra, body) = respond(&path);
                let _ = write!(
                    &stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    format!("http://{address}/")
}

const GOAL: &str = r#"version: 1
name: Browser events
inputs:
  engine: {type: string, default: chrome}
  url: {type: string}
steps:
  - {id: avatar, file: avatar.txt, contents: "Acme\n"}
  - id: open
    browser: open
    with: {engine: 'browser.${{ inputs.engine }}', url: '${{ inputs.url }}'}
  - {id: launch, browser: click, with: {element: {role: button, name: Open receipt}}}
  - {id: opened, browser: expect, with: {element: {role: text, name: Opened}}}
  - {id: first, browser: popup, with: {name: first}}
  - {id: heading, browser: expect, with: {element: {role: heading, name: Receipt}}}
  - {id: close_first, browser: close}
  - {id: main, browser: on, with: {name: browser}}
  - {id: order, browser: read, with: {element: {role: field, name: Order}}}
  - id: copy
    browser: fill
    with: {element: {role: field, name: Copy}, value: '${{ steps.order.result }}'}
  - {id: copied, browser: read, with: {element: {role: field, name: Copy}}}
  - {id: equal, assert: 'steps.copied.result == "A-42"'}
  - {id: delete, browser: click, with: {element: {role: button, name: Delete}}}
  - {id: confirm, browser: dialog, with: {contains: delete acme, accept: true}}
  - {id: deleted, browser: expect, with: {element: {role: text, name: Deleted}}}
  - {id: rename, browser: click, with: {element: {role: button, name: Rename}}}
  - {id: prompt, browser: dialog, with: {contains: Rename, accept: true, prompt: Acme 2}}
  - {id: renamed, browser: expect, with: {element: {role: text, name: Acme 2}}}
  - {id: upload, browser: upload, with: {element: {role: field, name: Avatar}, paths: [avatar.txt]}}
  - {id: uploaded, browser: expect, with: {element: {role: text, name: 'avatar.txt:5'}}}
  - {id: download, browser: download, with: {element: {role: link, name: Export}, path: out/export.csv}}
  - {id: verify, run: [/usr/bin/grep, -F, '1,Acme', out/export.csv]}
  - {id: click, browser: click, with: {element: {role: link, name: Receipt}}}
  - {id: receipt, browser: popup, with: {name: receipt}}
  - {id: visible, browser: expect, with: {element: {role: heading, name: Receipt}}}
  - {id: address, browser: url}
  - {id: capture, browser: screenshot, with: {name: receipt}}
  - {id: close_receipt, browser: close}
  - {id: back, browser: on, with: {name: browser}}
  - {id: navigate, browser: goto, with: {url: '${{ steps.address.result }}'}}
  - {id: check, browser: expect, with: {element: {role: heading, name: Receipt}}}
  - {id: question, review: Does the receipt show its heading?}
"#;

#[tokio::test]
async fn installed_goal_browser_event_steps() {
    let cache = std::env::var_os("TESTRUN_BROWSER_ROOT").expect("Select a private browser cache");
    let fixture = Fixture {
        workspace: crate::Workspace::new(),
        cache: cache.into(),
    };
    let project = fixture.workspace.path().join("acme");
    std::fs::create_dir_all(project.join("goals")).unwrap();
    std::fs::write(
        project.join("testrun.yml"),
        "version: 2\nprojects:\n  acme:\n    root: .\n    kind: cli\n",
    )
    .unwrap();
    std::fs::write(project.join("goals/events.yml"), GOAL).unwrap();
    let url = format!("url={}", serve());
    for engine in ["chrome", "firefox", "webkit"] {
        let engine_arg = format!("engine={engine}");
        // A failed suite exits 1 with its report on stdout, which the
        // assertions below print.
        let output = tokio::time::timeout(
            Duration::from_secs(360),
            fixture
                .command()
                .current_dir(&project)
                .args(["suite", "run", "--report-dir", "report", "--arg"])
                .args([&engine_arg, "--arg", &url])
                .output(),
        )
        .await
        .unwrap()
        .unwrap();
        let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            panic!(
                "{engine}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )
        });
        let goal = &report["goals"][0];
        assert_eq!(
            goal["outcome"],
            "review",
            "{engine}: {report:#}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let picture = goal["reviews"][0]["screenshotPath"].as_str().unwrap();
        let png = std::fs::read(picture).unwrap();
        assert!(png.starts_with(b"\x89PNG"), "{engine}: {picture}");
    }
}
