//! Control elapsed time independently of the child's scheduling and pipe buffering.
use super::{
    Duration, Event, Limits, Open, Process, Session, fixture, initialize, limits, node, runtime,
};
use canonic_agent_kit::acp::native::Deadline;
use std::path::Path;

async fn elapsed(seconds: u64) {
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(seconds)).await;
    tokio::time::resume();
}

async fn peer(root: &Path) -> Process {
    let mut command = node(root);
    command.arg(fixture("acp-process.mjs"));
    let mut child = Process::spawn(command).expect("private ACP agent");
    initialize(&mut child).await;
    child
}

fn workspace(root: &Path) -> Session<'_> {
    Session {
        cwd: root,
        servers: &[],
        additional_directories: None,
    }
}

fn budget() -> Limits {
    Limits {
        timeout: Some(Duration::from_secs(90)),
        ..limits()
    }
}

#[test]
fn only_a_matching_update_renews_an_opted_in_load() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let options = workspace(root.path());
        for (name, policy) in [
            ("progress", Deadline::LoadIdle),
            ("unrelated", Deadline::LoadIdle),
            ("noise", Deadline::LoadIdle),
            ("fixed", Deadline::Request),
        ] {
            let mut child = peer(root.path()).await;
            let mut operation = child
                .begin_with(budget(), policy, |client| {
                    client.open(Open::Load(name), &options)
                })
                .unwrap();
            assert!(matches!(operation.next().await.unwrap(), Event::Update(_)));
            elapsed(60).await;
            let middle = operation.next().await.unwrap();
            if name == "noise" {
                assert!(matches!(middle, Event::Notification { .. }));
            } else {
                assert!(matches!(middle, Event::Update(_)));
            }
            elapsed(60).await;
            let result = operation.next().await;
            if name == "progress" {
                assert!(matches!(result, Ok(Event::Reply { result: Ok(_), .. })));
                assert!(child.shutdown(limits()).await.unwrap().success());
            } else {
                assert!(matches!(result,Err(error) if error.message.contains("deadline")));
                assert!(child.shutdown(limits()).await.is_err());
            }
        }
    });
}

#[test]
fn idle_replay_still_times_out_after_an_update() {
    runtime().block_on(async {
        let root = tempfile::tempdir().unwrap();
        let options = workspace(root.path());
        let mut child = peer(root.path()).await;
        let mut operation = child
            .begin_with(budget(), Deadline::LoadIdle, |client| {
                client.open(Open::Load("silent"), &options)
            })
            .unwrap();
        assert!(matches!(operation.next().await.unwrap(), Event::Update(_)));
        elapsed(91).await;
        assert!(matches!(operation.next().await,Err(error) if error.message.contains("deadline")));
        assert!(operation.next().await.is_err());
        assert!(child.shutdown(limits()).await.is_err());
    });
}
