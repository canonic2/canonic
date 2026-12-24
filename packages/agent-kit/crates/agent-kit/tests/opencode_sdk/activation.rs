use super::*;
use canonic_agent_kit::opencode::plugins::activation::{Activation, Failure, Revision, Status};
use std::{cell::RefCell, fmt::Write};

// Project the same changes through the independent, host-driven interface.
async fn transition(stack: &mut Activation<()>, name: &str) -> String {
    let log = RefCell::new(String::new());
    let next = [
        Revision {
            id: "notes".into(),
            revision: name.into(),
        },
        Revision {
            id: "last".into(),
            revision: "tail".into(),
        },
    ];
    let failures = stack
        .reconcile(
            &next,
            async |instance| {
                writeln!(log.borrow_mut(), "-{}", instance.revision.revision).unwrap();
                Ok(())
            },
            async |item| {
                writeln!(log.borrow_mut(), "+{}", item.revision).unwrap();
                if item.revision == "broken" {
                    Err(())
                } else {
                    Ok(())
                }
            },
            |old| old.id == "notes" && old.revision == "next",
        )
        .await
        .unwrap();
    if name == "broken" {
        assert!(matches!(&failures[..], [Failure::Load(item, ())] if *item == next[0]));
        assert_eq!(stack.slots()[0].status(), Status::Restored);
    } else {
        assert!(failures.is_empty());
    }
    log.into_inner()
}

async fn wait(project: &Path, expected: &str) {
    let file = project.join("activations");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let observed = std::fs::read_to_string(&file).unwrap_or_default();
            assert!(
                expected.starts_with(&observed),
                "unexpected activation order"
            );
            if observed == expected {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("plugin activation");
}

pub(super) async fn compare(
    command: Command,
    entry: &Path,
    mode: Mode<'_>,
    project: &Path,
    definition: &Path,
) {
    let mut host = Host::open_effect(command, entry, mode, 3, limits())
        .await
        .unwrap();
    let location = json!({"directory":project});
    let target = Target::Rpc {
        definition,
        method: "lookup",
        location: Some(&location),
    };
    let register = |name: &str| definition.with_file_name(format!("revision-{name}.mjs"));
    for key in ["first", "tail"] {
        host.plugin(&register(key)).await.unwrap();
    }
    for id in ["notes", "last"] {
        active_plugin(&mut host, &location, id).await;
    }

    let mut stack = Activation::default();
    let mut expected = transition(&mut stack, "first").await;
    let admitted = stack.instance("notes").unwrap();
    let ticket = host
        .start(
            target,
            Input::Json(&json!({"name":"hold"})),
            &Headers::new(),
        )
        .await
        .unwrap();
    expected.push_str("held\n");
    wait(project, &expected).await;

    host.plugin(&register("next")).await.unwrap();
    expected.push_str(&transition(&mut stack, "next").await);
    wait(project, &expected).await;
    active_plugin(&mut host, &location, "notes").await;
    assert!(!stack.current(&admitted));
    let current = stack.instance("notes").unwrap();
    extensions::lookup(&mut host, target, "release", &current.revision.revision).await;
    assert!(
        result(&mut host, &ticket).await
            == Poll::Complete(Output::Json(json!({"name":admitted.revision.revision})))
    );

    host.plugin(&register("broken")).await.unwrap();
    expected.push_str(&transition(&mut stack, "broken").await);
    wait(project, &expected).await;
    wait_plugin(&mut host, &location, "notes", "failed").await;
    let restored = stack.instance("notes").unwrap();
    assert!(!stack.current(&current));
    extensions::lookup(&mut host, target, "restored", &restored.revision.revision).await;
    host.close().await.unwrap();
}
