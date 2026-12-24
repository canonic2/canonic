use super::Repo;
use canonic_agent_kit::worktree::branch::{Branch, Local, Origin, PageError, Pages, local};

#[test]
fn only_local_ref_components_reserve_the_namespace() {
    let repo = Repo::new();
    repo.git(&["tag", "documentation"]);
    repo.git(&["update-ref", "refs/remotes/upstream/task", "HEAD"]);
    repo.git(&["branch", "queue\u{a0}"]);
    let listing = repo.git(&["for-each-ref", "--format=%(refname)"]);
    for (branch, want) in [
        ("release", Local::Present),
        ("release/next", Local::Blocked("release")),
        ("feature", Local::Blocked("feature/example")),
        ("features", Local::Absent),
        ("feature/examples", Local::Absent),
        ("releases/next", Local::Absent),
        ("task/next", Local::Absent),
        ("documentation", Local::Absent),
        ("queue", Local::Absent),
        ("queue\u{a0}", Local::Present),
    ] {
        assert_eq!(local(branch, listing.lines()), want, "{branch:?}");
    }
}

fn pick(name: &str, origin: Origin, metadata: &'static str) -> Branch<&'static str> {
    Branch {
        name: name.into(),
        origin,
        metadata,
    }
}

#[test]
fn paged_search_preserves_local_worktree_and_default_in_either_order() {
    let local_rows = || {
        [
            pick("main", Origin::Local, "current, default"),
            pick("topic", Origin::Local, "checked out elsewhere"),
        ]
    };
    let remote_rows = || {
        [
            pick("main", Origin::Remote, "origin/main"),
            pick("topic", Origin::Remote, "upstream/topic"),
        ]
    };
    for (first, second) in [(local_rows(), remote_rows()), (remote_rows(), local_rows())] {
        let mut pages = Pages::new(1);
        pages.push(&1, None, Some("page2".into()), first).unwrap();
        assert!(!pages.finished());
        pages
            .push(
                &1,
                Some("page2"),
                None,
                second.into_iter().chain([
                    pick("topic\u{a0}", Origin::Remote, "distinct"),
                    pick("other", Origin::Remote, "origin/other"),
                    pick("other", Origin::Remote, "newer"),
                ]),
            )
            .unwrap();
        assert!(pages.finished());
        let choices: Vec<_> = pages
            .rows()
            .iter()
            .map(|row| (row.name.as_str(), row.origin, row.metadata))
            .collect();
        assert_eq!(
            choices,
            [
                ("main", Origin::Local, "current, default"),
                ("topic", Origin::Local, "checked out elsewhere"),
                ("topic\u{a0}", Origin::Remote, "distinct"),
                ("other", Origin::Remote, "newer"),
            ]
        );
    }
}

#[test]
fn stale_or_cyclic_pages_cannot_mix_workspaces_or_overwrite_the_last_result() {
    let scope = ("dev", "/new", "top", 2);
    let mut pages = Pages::new(scope);
    let rejected = || [pick("topic", Origin::Local, "stale")];
    for other in [("dev", "/old", "top", 2), ("dev", "/new", "top", 1)] {
        assert_eq!(
            pages.push(&other, None, None, rejected()),
            Err(PageError::Stale)
        );
    }
    pages
        .push(
            &scope,
            None,
            Some("a".into()),
            [pick("topic", Origin::Local, "first")],
        )
        .unwrap();
    pages.push(&scope, Some("a"), Some("b".into()), []).unwrap();
    assert_eq!(
        pages.push(&scope, Some("a"), None, rejected()),
        Err(PageError::Stale)
    );
    assert_eq!(
        pages.push(&scope, Some("b"), Some("a".into()), rejected()),
        Err(PageError::Cycle)
    );
    assert_eq!(pages.cursor(), Some("b"));
    assert_eq!(pages.rows()[0].metadata, "first");
    pages
        .push(
            &scope,
            Some("b"),
            None,
            [pick("topic", Origin::Local, "updated")],
        )
        .unwrap();
    assert_eq!(
        pages.push(&scope, None, None, rejected()),
        Err(PageError::Stale)
    );
    assert_eq!(pages.rows()[0].metadata, "updated");
}
