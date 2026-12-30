#![cfg(feature = "opencode-projects")]
//! Remote driver results and host-owned session link updates.
use canonic_agent_kit::opencode::api::{
    Error,
    project::{
        identity::{Remote, directory},
        workspace::{Limits, OPENCODE, Output, Probe, Reconciliation, Resolver, Status},
    },
};
use serde_json::json;
use std::{
    future::{Future, pending, ready},
    time::Duration,
};
use tokio::time::advance;

fn exercise(test: impl Future<Output = ()>) {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("test timer")
        .block_on(test);
}

fn output(code: i32, text: &str) -> Output {
    Output {
        code,
        stdout: text.as_bytes().to_vec(),
    }
}

const INPUT: &str = "/team/code/packages/app";
const ORIGIN: &str = "github.com:Sample/Project.git";
const ROOT: &str = "/team/code";

#[test]
fn connected_probes_cache_only_inside_the_live_binding() {
    exercise(async {
        let mut driver = Resolver::new("one", OPENCODE).unwrap();
        let mut calls = 0;
        let mut run = |p: Probe| {
            calls += 1;
            assert_eq!(p.workspace, "one");
            assert_eq!(p.bytes, 65_536);
            ready(Ok(Some(match p.args {
                ["rev-parse", "--show-toplevel"] => {
                    assert_eq!(p.cwd, INPUT);
                    output(0, ROOT)
                }
                ["remote", "get-url", "origin"] => {
                    assert_eq!(p.cwd, ROOT);
                    output(0, ORIGIN)
                }
                _ => panic!(),
            })))
        };
        for seconds in [0, 299, 1] {
            advance(Duration::from_secs(seconds)).await;
            let got = driver.connected(INPUT, &mut run).await.unwrap();
            assert_eq!(got.id(), Remote::parse(ORIGIN).unwrap().id());
            assert_eq!(got.root(), ROOT);
            assert_eq!(got.input(), INPUT);
            assert_eq!(got.workspace(), "one");
            assert_eq!(got.status(), Status::Git);
        }
        assert_eq!(calls, 4);
        assert_eq!(
            driver.disconnected(INPUT, &[]).unwrap().status(),
            Status::Cold
        );
        assert!(
            driver
                .connected(INPUT, |_| ready(Err(Error::Transport)))
                .await
                .is_err()
        );
        let missing = driver
            .connected(INPUT, |_| ready(Ok(Some(output(128, "")))))
            .await
            .unwrap();
        assert_eq!(missing.status(), Status::Directory);
        assert_eq!(missing.id(), directory(INPUT));
    });
}

#[test]
fn bounded_reuse_does_not_share_capacity_or_authority_across_bindings() {
    exercise(async {
        let mut driver = Resolver::new(
            "one",
            Limits {
                capacity: 1,
                ..OPENCODE
            },
        )
        .unwrap();
        let mut calls = 0;
        let mut lookup = |_: Probe| {
            calls += 1;
            ready(Ok(Some(output(128, ""))))
        };
        for input in [ROOT, ROOT, INPUT, INPUT, ROOT] {
            assert_eq!(
                driver.connected(input, &mut lookup).await.unwrap().status(),
                Status::Directory
            );
        }
        assert_eq!(calls, 3);
        let mut replacement = Resolver::new("one", OPENCODE).unwrap();
        assert!(
            replacement
                .connected(ROOT, |_| ready(Err(Error::Transport)))
                .await
                .is_err()
        );
        let mut bounded = Resolver::new(
            "two",
            Limits {
                bytes: ROOT.len() - 1,
                ..OPENCODE
            },
        )
        .unwrap();
        let refused = bounded
            .connected(INPUT, |p| {
                assert_eq!(p.args[0], "rev-parse");
                ready(Ok(Some(output(0, ROOT))))
            })
            .await
            .unwrap();
        assert_eq!(refused.status(), Status::Unavailable);
    });
}

#[test]
fn timeouts_and_invalid_driver_output_never_start_an_out_of_scope_probe() {
    exercise(async {
        let mut driver = Resolver::new(
            "one",
            Limits {
                bytes: 16,
                ..OPENCODE
            },
        )
        .unwrap();
        let failed = driver.connected(INPUT, |_| pending()).await.unwrap();
        assert_eq!(failed.status(), Status::Unavailable);
        advance(Duration::from_secs(29)).await;
        driver
            .connected(INPUT, |_| ready(Err(Error::Transport)))
            .await
            .unwrap();
        for bad in [
            "/team/coder",
            "/team/other/../code",
            "/team/code\nother",
            "relative",
        ] {
            advance(Duration::from_secs(30)).await;
            let lookup = driver
                .connected(INPUT, |p| {
                    assert_eq!(p.cwd, INPUT);
                    ready(Ok(Some(output(0, bad))))
                })
                .await
                .unwrap();
            assert_eq!(lookup.status(), Status::Unavailable);
        }
        assert!(
            driver
                .connected("/team/../code", |_| pending())
                .await
                .is_err()
        );
    });
}

#[test]
fn root_commit_order_unborn_and_transient_origin_errors_are_distinct() {
    exercise(async {
        let first = "1".repeat(40);
        let roots = format!("{}\n{first}\n", "2".repeat(40));
        let mut driver = Resolver::new(
            "one",
            Limits {
                capacity: 0,
                ..OPENCODE
            },
        )
        .unwrap();
        for (origin, code, expected) in [
            (2, 0, first),
            (2, 128, directory(ROOT)),
            (1, 0, directory(INPUT)),
        ] {
            let found = driver
                .connected(INPUT, |p| {
                    ready(Ok(Some(match p.args {
                        ["rev-parse", _] => output(0, ROOT),
                        ["remote", _, _] => output(origin, ""),
                        ["rev-list", "--max-parents=0", "HEAD"] => output(code, &roots),
                        _ => panic!(),
                    })))
                })
                .await
                .unwrap();
            assert_eq!(found.id(), expected);
        }
    });
}

#[test]
fn reconnect_moves_only_matching_project_links_and_keeps_shared_roots() {
    exercise(async {
        let mut driver = Resolver::new("one", OPENCODE).unwrap();
        let row = |id: &str, workspace: &str, project: &str, path: &str| json!({"id":id,"workspace_id":workspace,"project_id":project,"directory":path});
        let root = directory(ROOT);
        let sub = directory(INPUT);
        let mut rows = vec![
            row("root", "one", &root, ROOT),
            row("app", "one", &sub, INPUT),
            row("other", "two", &root, ROOT),
            row("child", "one", "global", "/team/code/lib"),
            row("adjacent", "one", "global", "/team/code-next"),
        ];
        let found = driver
            .connected(INPUT, |p| {
                ready(Ok(Some(output(
                    0,
                    if p.args[0] == "remote" { ORIGIN } else { ROOT },
                ))))
            })
            .await
            .unwrap();
        let plan = Reconciliation::prepare(&found, &rows).unwrap();
        assert_eq!(plan.target().root(), ROOT);
        assert_eq!(
            plan.changes().collect::<Vec<_>>(),
            vec![
                ("app", sub.as_str(), "packages/app"),
                ("child", "global", "lib"),
                ("root", root.as_str(), ""),
            ]
        );
        assert_eq!(plan.unused().collect::<Vec<_>>(), vec![sub.as_str()]);
        assert!(
            Reconciliation::prepare(&found, &rows)
                .unwrap()
                .reviewed(&found, &rows, |_| false)
                .is_err()
        );
        rows.pop();
        rows.pop();
        assert!(plan.reviewed(&found, &rows, |_| panic!()).is_err());
        let check = Reconciliation::prepare(&found, &rows).unwrap();
        assert!(
            check
                .reviewed(&found, &rows, |p| p.changes().count() == 2)
                .is_ok()
        );
    });
}

#[test]
fn disconnected_locations_recover_the_latest_exact_project_only() {
    let mut driver = Resolver::new("one", OPENCODE).unwrap();
    let row = |workspace, project, updated, created| {
        json!({
            "workspace_id":workspace,"project_id":project,"directory":INPUT,"path":"packages/app",
            "time_updated":updated,"time_created":created
        })
    };
    let rows = [
        row("one", "old", 12, 2),
        row("one", "new", 12, 3),
        row("two", "foreign", 30, 7),
        row("one", "global", 40, 8),
        row("one", "scratch-a", 50, 9),
        row("one", &directory(INPUT), 60, 10),
    ];
    let remembered = driver.disconnected(INPUT, &rows).unwrap();
    assert_eq!(remembered.id(), "new");
    assert_eq!(remembered.root(), ROOT);
    assert_eq!(remembered.status(), Status::Remembered);
    assert_eq!(
        driver.disconnected(ROOT, &rows).unwrap().status(),
        Status::Cold
    );
}
