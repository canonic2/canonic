use canonic_agent_kit::opencode::plugins::activation::{Activation, Failure, Revision, Status};
use std::{cell::RefCell, sync::Arc};

fn revision(id: &str, version: &str) -> Revision {
    Revision {
        id: id.into(),
        revision: version.into(),
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("plugin activation runtime")
}

#[test]
fn dependent_registrations_close_in_reverse_order_and_reopen_after_restoration() {
    runtime().block_on(async {
        let mut stack = Activation::default();
        let old = [revision("a", "1"), revision("b", "1"), revision("c", "1")];
        stack.reconcile(&old, async |_| Ok(()), async |_| Ok::<_, ()>(1), |_| false).await.unwrap();
        let first = stack.instance("a").unwrap();
        let held = stack.instance("b").unwrap();
        let last = stack.instance("c").unwrap();
        let updated = [revision("a", "1"), revision("b", "2"), revision("c", "1")];
        let log = RefCell::new(Vec::new());

        let failures = stack.reconcile(&updated, async |live| {
            let id = &live.revision.id;
            log.borrow_mut().push(format!("-{id}"));
            if id == "c" { Err("cleanup") } else { Ok(()) }
        }, async |item| {
            log.borrow_mut().push(format!("+{}{}", item.id, item.revision));
            if *item == updated[1] { Err("setup") } else { Ok(2) }
        }, |prior| prior == &old[1]).await.unwrap();
        assert!(matches!(&failures[..], [Failure::Retire(c, "cleanup"), Failure::Load(b, "setup")] if c == &old[2] && b == &updated[1]));
        assert_eq!(log.into_inner(), ["-c", "-b", "+b2", "+b1", "+c1"]);
        assert!(stack.current(&first));
        assert!(!stack.current(&last));
        assert!(stack.disable(&held).is_none());
        let restored = stack.instance("b").unwrap();
        assert_eq!(stack.slots()[1].selected(), &updated[1]);
        assert_eq!(stack.slots()[1].status(), Status::Restored);
        assert_eq!(restored.revision, old[1]);
        assert_eq!((held.value, restored.value), (1, 2));
        assert!(Arc::ptr_eq(&restored, &stack.disable(&restored).unwrap()));

        let reordered = [revision("c", "1"), revision("b", "2")];
        stack.reconcile(&reordered, async |_| Ok(()), async |item| {
            assert_eq!(item.id, "c");
            Ok::<_, ()>(3)
        }, |_| true).await.unwrap();
        assert_eq!(stack.slots()[1].status(), Status::Disabled);
        assert!(stack.instance("b").is_none());
        assert!(!stack.current(&first));
        stack.reconcile(&old, async |_| Ok(()), async |_| Ok::<_, ()>(4), |_| true).await.unwrap();
        assert_eq!(stack.instance("b").unwrap().value, 4);

        let mut closed = Vec::new();
        stack.reconcile(&[], async |live| {
            closed.push(live.revision.id.clone());
            Ok(())
        }, async |_| Err(()), |_| false).await.unwrap();
        assert_eq!(closed, ["c", "b", "a"]);
        assert!(stack.slots().is_empty());
    });
}

#[test]
fn selection_is_validated_before_retirement_and_restoration_needs_a_fresh_grant() {
    runtime().block_on(async {
        for allow in [false, true] {
            let mut stack = Activation::default();
            let original = revision("editor", "v1");
            stack.reconcile(
                std::slice::from_ref(&original),
                async |_| Ok(()),
                async |_| Ok::<_, ()>(()),
                |_| false,
            ).await.unwrap();
            let handle = stack.instance("editor").unwrap();
            for invalid in [
                vec![revision("a", "x"), revision("a", "y")],
                vec![revision("a", "")],
                vec![revision(" a", "v")],
            ] {
                assert!(stack.reconcile::<()>(&invalid, async |_| panic!(), async |_| panic!(), |_| false).await.is_err());
                assert!(stack.current(&handle));
            }
            let next = [revision("editor", "v2")];

            let failures = stack.reconcile(
                &next,
                async |_| Ok(()),
                async |item| Err(item.revision.clone()),
                |item| allow && item == &original,
            ).await.unwrap();
            assert_eq!(failures.len(), if allow { 2 } else { 1 });
            if allow {
                assert!(matches!(&failures[1], Failure::Restore(item, err) if item == &original && err == "v1"));
            }
            assert_eq!(stack.slots()[0].status(), Status::Failed);
            assert!(stack.instance("editor").is_none());
            let unchanged = stack.reconcile(&next, async |_| Err(()), async |_| Err(()), |_| true).await.unwrap();
            assert!(unchanged.is_empty());
        }
    });
}
