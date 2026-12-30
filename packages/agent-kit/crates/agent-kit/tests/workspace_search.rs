#![cfg(feature = "relay")]

use canonic_agent_kit::dispatch::{
    t3::project::folder::{Origin, Style, check},
    workspace::search::{Index, Limits, Location, Match, Query, Results},
};
use std::{fs, path::PathBuf, time::Instant};

fn limits() -> Limits {
    Limits {
        entries: 10,
        name_bytes: 256,
        file_bytes: 4096,
        read_bytes: 8192,
        hits: 32,
    }
}

fn literal(text: &str) -> Query<'_> {
    Query::Contents(Match {
        text,
        ignore_ascii_case: false,
        whole_word: true,
    })
}

#[test]
fn typed_and_physical_paths_do_not_silently_change_folder_names() {
    let typed = |input| check(input, Origin::Typed, Style::Posix);
    for input in [
        "/srv/demo /",
        "/srv/demo /.",
        "/srv/demo /child/..",
        "demo /.",
        "./demo \t/one/two/../../",
    ] {
        assert!(typed(input).is_err());
    }
    assert_eq!(typed("/srv/demo ").unwrap(), "/srv/demo");
    assert_eq!(typed(" /srv/demo /ok ").unwrap(), "/srv/demo /ok");
    assert_eq!(typed("demo/").unwrap(), "demo/");
    assert!(check("/srv/demo ", Origin::Picked, Style::Posix).is_err());
    assert_eq!(
        check("C:/demo /", Origin::Typed, Style::Windows).unwrap(),
        "C:/demo /"
    );
}

#[cfg(unix)]
#[test]
fn physical_siblings_stay_distinct_and_t3_refuses_the_ambiguous_one() {
    use canonic_agent_kit::dispatch::t3::{Action, Selection};
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    for (name, marker) in [("demo", "plain"), ("demo ", "spaced")] {
        let root = parent.join(name);
        fs::create_dir(&root).unwrap();
        fs::write(root.join(marker), marker).unwrap();
        let found = Index::open(&root, limits())
            .unwrap()
            .search(literal(marker), Instant::now(), |_| {
                Ok([PathBuf::from(marker)])
            })
            .unwrap();
        assert_eq!(found.hits.len(), 1);
        let start = Action::Start {
            project: &root,
            worktree: None,
            selection: Selection::default(),
            prompt: "local",
            wait: false,
        };
        assert_eq!(start.prepare().is_ok(), name == "demo");
    }
}

#[cfg(unix)]
#[test]
fn a_replacement_retires_both_indexes_even_after_the_original_folder_returns() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("workspace");
    let moved = parent.join("moved");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("before"), "old").unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    let now = Instant::now();
    for query in [Query::Paths("before"), literal("old")] {
        let page = index
            .search(query, now, |_| Ok([PathBuf::from("before")]))
            .unwrap();
        assert_eq!(page.hits.len(), 1);
    }
    fs::rename(&root, &moved).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(root.join("after"), "new").unwrap();
    let refused = index
        .search(literal("old"), now, |_| Ok(Vec::new()))
        .err()
        .unwrap();
    assert_eq!(refused.code, "workspace_changed");
    let mut replacement = Index::open(&root, limits()).unwrap();
    for query in [Query::Paths("after"), literal("new")] {
        let page = replacement
            .search(query, now, |_| Ok([PathBuf::from("after")]))
            .unwrap();
        assert_eq!(page.hits.len(), 1);
    }
    fs::rename(&root, parent.join("second")).unwrap();
    fs::rename(&moved, &root).unwrap();
    assert!(
        index
            .search(Query::Paths("before"), now, |_| Ok(Vec::new()))
            .is_err()
    );
    assert!(
        replacement
            .search(literal("new"), now, |_| Ok(Vec::new()))
            .is_err()
    );
}

#[cfg(unix)]
#[test]
fn changing_the_root_during_enumeration_never_discloses_a_result() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().canonicalize().unwrap();
    let root = parent.join("workspace");
    fs::create_dir(&root).unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    let result = index.search(literal("new"), Instant::now(), |path| {
        fs::rename(path, parent.join("old")).unwrap();
        fs::create_dir(path).unwrap();
        fs::write(path.join("file"), "new").unwrap();
        Ok([PathBuf::from("file")])
    });
    assert_eq!(result.err().unwrap().code, "workspace_changed");
}

#[cfg(unix)]
#[test]
fn expiry_tracks_queries_per_list_and_watches_can_invalidate_renamed_files() {
    use std::time::Duration;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("a"), "old").unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    let now = Instant::now();
    let mut builds = 0;
    let ttl = Duration::from_secs(10);
    for (i, query) in [
        (0, Query::Paths("")),
        (0, literal("old")),
        (9, literal("new")),
        (10, literal("new")),
        (10, Query::Paths("a")),
    ] {
        let at = now + Duration::from_secs(i);
        if i == 9 {
            fs::write(root.join("a"), "new").unwrap();
        }
        index.expire(at, ttl);
        let page = index
            .search(query, at, |_| {
                builds += 1;
                Ok([PathBuf::from("a")])
            })
            .unwrap();
        assert_eq!(page.hits.len(), 1);
    }
    assert_eq!(builds, 3);
    fs::rename(root.join("a"), root.join("b")).unwrap();
    index.invalidate();
    let page = index
        .search(Query::Paths("b"), now + ttl, |_| Ok([PathBuf::from("b")]))
        .unwrap();
    assert_eq!(page.hits.len(), 1);
}

#[test]
fn utf16_columns_ignore_partial_words_and_stop_before_opening_the_next_file() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("a"), "intro\r\n👋\tONE_one  one éone ONE\n").unwrap();
    let mut index = Index::open(
        &root,
        Limits {
            hits: 2,
            ..limits()
        },
    )
    .unwrap();
    let query = Query::Contents(Match {
        text: "one",
        ignore_ascii_case: true,
        whole_word: true,
    });
    let result = index
        .search(query, Instant::now(), |_| {
            Ok(["a", "missing"].map(PathBuf::from))
        })
        .unwrap();
    assert!(result.limited);
    assert_eq!(result.hits.len(), 2);
    assert_eq!(
        result.hits[0].location,
        Some(Location {
            line: 2,
            columns: 12..15
        })
    );
    assert_eq!(
        result.hits[1].location,
        Some(Location {
            line: 2,
            columns: 21..24
        })
    );
}

#[test]
fn project_mentions_keep_the_space_and_never_change_the_approved_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let name = PathBuf::from("docs").join("Release Notes.md");
    fs::create_dir(root.join("docs")).unwrap();
    fs::write(root.join(&name), "private text").unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    for prefix in ["", "./", "/", "../", "../.././"] {
        for (tail, count) in [("", 1), (" ", 1), (" N", 1), (" Z", 0)] {
            let query = format!("{prefix}docs/Release{tail}");
            let page = index
                .search(Query::Mention(&query), Instant::now(), |directory| {
                    assert_eq!(directory, root);
                    Ok([name.clone()])
                })
                .unwrap();
            assert_eq!(page.hits.len(), count, "{query}");
            assert_eq!(page.bytes_read, 0);
            if let Some(hit) = page.hits.first() {
                assert_eq!(hit.path.as_ref(), name);
            }
        }
    }
    for query in [
        Query::Paths("../docs"),
        Query::Mention("./ "),
        Query::Mention("docs/../docs"),
    ] {
        let page = index
            .search(query, Instant::now(), |_| Ok([name.clone()]))
            .unwrap();
        assert!(page.hits.is_empty());
    }
}

#[test]
fn whole_phrases_are_filtered_before_the_last_available_slot() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let mut source = "WHERE thread_id = 1\n".repeat(110);
    source.push_str("WHERE thread.id = 1");
    fs::write(root.join("a.sql"), source).unwrap();
    let mut index = Index::open(
        &root,
        Limits {
            hits: 1,
            ..limits()
        },
    )
    .unwrap();
    let page = index
        .search(literal("WHERE thread"), Instant::now(), |_| {
            Ok(["a.sql", "missing"].map(PathBuf::from))
        })
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(
        page.hits[0].location,
        Some(Location {
            line: 111,
            columns: 0..12
        })
    );
}

#[test]
fn punctuation_supplies_a_boundary_but_a_combining_mark_does_not() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(
        root.join("tokens"),
        "main.rs main.rsx\nsuperuser.id user.id\ncafe\u{301} cafe\n",
    )
    .unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    for (needle, line, columns) in [
        (".rs", 1, 4..7),
        ("user.", 2, 13..18),
        (".", 1, 4..5),
        ("cafe", 3, 6..10),
        ("cafe\u{301}", 3, 0..5),
    ] {
        let page = index
            .search(literal(needle), Instant::now(), |_| {
                Ok([PathBuf::from("tokens")])
            })
            .unwrap();
        assert_eq!(page.hits.len(), if needle == "." { 4 } else { 1 });
        assert_eq!(page.hits[0].location, Some(Location { line, columns }));
    }
}

#[test]
fn previews_keep_overlaps_and_find_the_first_valid_word_beyond_the_window() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let long = "a-a ".repeat(700);
    fs::write(
        root.join("a"),
        format!("xa-a-a\n👋\ta-a a-a\n{long}\na-ax a-ax a-a a-a"),
    )
    .unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    let query = Query::Preview {
        pattern: Match {
            text: "a-a",
            ignore_ascii_case: false,
            whole_word: true,
        },
        columns: std::num::NonZeroUsize::new(5).unwrap(),
    };
    let page = index
        .search(query, Instant::now(), |_| Ok([PathBuf::from("a")]))
        .unwrap();
    let locations: Vec<_> = page
        .hits
        .into_iter()
        .map(|hit| {
            let location = hit.location.unwrap();
            (location.line, location.columns)
        })
        .collect();
    assert_eq!(
        locations,
        [(1, 3..6), (2, 3..6), (3, 0..3), (3, 4..7), (4, 10..13)]
    );
}

#[test]
fn clearing_and_retyping_retires_the_previous_page_and_any_delayed_answer() {
    let mut results = Results::default();
    let first = results.begin();
    assert!(results.finish(&first, Ok("alpha.ts")));
    assert!(!results.finish(&first, Err("duplicate")));
    let old = results.begin();
    assert_eq!(results.shown(), Some(Ok(&"alpha.ts")));
    results.clear();
    let same_text = results.begin();
    assert!(!results.finish(&old, Err("stale error")));
    assert!(results.shown().is_none());
    assert!(results.pending());
    let next = results.begin();
    assert!(!results.finish(&same_text, Ok("alpha.ts")));
    let mut other = Results::<(), ()>::default();
    assert!(!results.finish(&other.begin(), Ok("foreign")));
    assert!(results.finish(&next, Err("current error")));
    assert_eq!(results.shown(), Some(Err(&"current error")));
    let last = results.begin();
    assert!(results.shown().is_none());
    assert!(results.finish(&last, Ok("beta.ts")));
    assert!(!results.pending());
    assert_eq!(results.shown(), Some(Ok(&"beta.ts")));
}

#[test]
fn read_and_name_budgets_fail_closed_and_do_not_expand_patterns() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let name = "[id].rs";
    fs::write(root.join(name), "word").unwrap();
    fs::write(root.join("next"), "word").unwrap();
    let mut index = Index::open(
        &root,
        Limits {
            read_bytes: 7,
            ..limits()
        },
    )
    .unwrap();
    let now = Instant::now();
    for invalid in [
        vec![".."],
        vec![name, name],
        vec!["a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k"],
    ] {
        assert!(
            index
                .search(Query::Paths(""), now, |_| Ok(invalid
                    .into_iter()
                    .map(PathBuf::from)))
                .is_err()
        );
    }
    let long_name = PathBuf::from("a".repeat(257));
    let refusal = index
        .search(Query::Paths(""), now, |_| Ok([long_name]))
        .err()
        .unwrap();
    assert_eq!(refusal.code, "workspace_search");
    let paths = [name, "next"].map(PathBuf::from);
    let page = index
        .search(Query::Paths("[id]"), now, |_| Ok(paths.clone()))
        .unwrap();
    assert_eq!(page.hits.len(), 1);
    assert_eq!(page.bytes_read, 0);
    let page = index.search(literal("word"), now, |_| Ok(paths)).unwrap();
    assert_eq!(page.hits.len(), 1);
    assert!(page.limited);
    assert_eq!(page.bytes_read, 4);
}

#[cfg(unix)]
#[test]
fn changing_a_file_to_a_link_invalidates_the_result_before_returning_earlier_hits() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("a"), "word").unwrap();
    fs::write(root.join("b"), "word").unwrap();
    let mut index = Index::open(&root, limits()).unwrap();
    let now = Instant::now();
    let paths = ["a", "b"].map(PathBuf::from);
    assert_eq!(
        index
            .search(literal("word"), now, |_| Ok(paths))
            .unwrap()
            .hits
            .len(),
        2
    );
    fs::remove_file(root.join("b")).unwrap();
    symlink("a", root.join("b")).unwrap();
    let result = index.search(literal("word"), now, |_| Ok(Vec::new()));
    assert_eq!(result.err().unwrap().code, "workspace_changed");
}
