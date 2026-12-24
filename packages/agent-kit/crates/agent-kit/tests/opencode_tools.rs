#![cfg(feature = "opencode")]
use canonic_agent_kit::opencode::tools::{
    Error,
    edit::{Limits, Plan, Proposal},
    local::{self, Snapshot},
    read::{Content, Limits as ReadLimits},
    search::{Query, Search},
};
use std::{collections::BTreeMap, fs, path::Path};

#[path = "opencode_tools/hints.rs"]
mod hints;

fn limits() -> Limits {
    Limits {
        input: 65_536,
        paths: 10,
        total_bytes: 65_536,
        comparison_bytes: 65_536,
    }
}

fn plan<'a>(root: &Path, proposal: Proposal<'a>) -> Plan<'a> {
    proposal
        .plan(root, None, limits(), |name| Ok(root.join(name)))
        .expect("valid test proposal")
}

#[test]
fn signed_read_windows_keep_crlf_and_return_a_tail_when_the_offset_is_past_eof() {
    use canonic_agent_kit::opencode::tools::read::native::Range;
    let limits = ReadLimits::opencode();
    let source = b"\xef\xbb\xbfstart\r\n\r\nlast\n";
    let full = Range::default().text(source, &limits).unwrap();
    assert_eq!((full.offset, full.line_count, full.next), (1, 3, None));
    assert_eq!(full.content, "start\r\n\r\nlast\n");
    let range = |offset, limit| Range {
        offset: Some(offset),
        limit: Some(limit),
    };
    let first = range(0, 1).text(source, &limits).unwrap();
    assert_eq!(first.content, "start");
    assert_eq!(first.next, Some(2));
    let page = range(-2, 1).text(source, &limits).unwrap();
    assert_eq!(page.content, "");
    assert_eq!((page.offset, page.line_count, page.next), (2, 1, Some(3)));
    let tail = range(50, 2).text(source, &limits).unwrap();
    assert_eq!(tail.content, "\nlast");
    assert_eq!((tail.offset, tail.line_count, tail.next), (2, 2, None));
    let many = "short\n".repeat(4000);
    assert_eq!(
        range(i64::MAX, 900)
            .text(many.as_bytes(), &limits)
            .unwrap()
            .offset,
        3901
    );
    assert_eq!(
        range(i64::MIN, 4000)
            .text(many.as_bytes(), &limits)
            .unwrap()
            .next,
        Some(2001)
    );
    assert!(range(1, 1).text(b"a\n\0", &limits).is_ok());
    assert!(matches!(
        range(2, 1).text(b"a\n\0", &limits),
        Err(Error::Binary)
    ));
}

#[test]
fn signed_request_validates_before_lookup_and_respects_directory_and_excerpt_limits() {
    use canonic_agent_kit::opencode::tools::files::{NativeRead, Scope};
    use serde_json::json;
    let root = std::env::temp_dir().join("project");
    let scope = Scope {
        directory: &root,
        worktree: None,
        edits: limits(),
        search_bytes: 50,
        search_results: 5,
    };
    assert_eq!(
        NativeRead::schema()["properties"]["offset"],
        json!({"type":"integer"})
    );
    for bad in [
        json!({"path":"a","offset":null}),
        json!({"path":"a","offset":1.5}),
        json!({"path":"a","limit":0}),
        json!({"path":"a","links":true}),
    ] {
        assert!(NativeRead::prepare(&bad, &scope, |_| panic!()).is_err());
    }
    let request = |offset| {
        NativeRead::prepare(
            &json!({"path":"a","offset":offset,"limit":2}),
            &scope,
            |p| Ok(root.join(p)),
        )
        .unwrap()
    };
    let signed = request(-2);
    assert_eq!(signed.path(), root.join("a"));
    assert_eq!(signed.checks().next().unwrap().action, "read");
    let names = vec!["second/".into(), "alpha".into(), "first/".into()];
    let limits = ReadLimits {
        bytes: 8,
        characters_per_line: 2,
        ..ReadLimits::opencode()
    };
    assert!(signed.range().directory(&names, &limits, str::cmp).is_err());
    let first = request(1)
        .range()
        .directory(&names, &limits, str::cmp)
        .unwrap();
    assert_eq!(first.entries, ["first/", "second/"]);
    assert_eq!(first.next, Some(3));
    let source = "one\n界界界\nend".as_bytes();
    let page = request(1).range().text(source, &limits).unwrap();
    assert_eq!(page.next, Some(2));
    let page = signed.range().text(source, &limits).unwrap();
    assert_eq!(page.next, Some(3));
    let large = page.oversized.unwrap();
    assert_eq!((large.line, large.bytes), (2, 9));
    assert_eq!(large.excerpt, "界界");
    assert_eq!(
        request(9).range().text(source, &limits).unwrap().content,
        "end"
    );
    assert_eq!(signed.range().text(&[0xff; 4], &limits), Err(Error::Limit));
}

#[test]
fn native_mutations_keep_one_mark_and_preserve_the_original_for_conflict_checks() {
    use canonic_agent_kit::opencode::tools::edit::Matching;
    let root = std::env::temp_dir().join("native-mark");
    let before = "\u{feff}\u{feff}first\n";
    let write = || Proposal::Write {
        path: "a",
        content: "new\n",
    };
    let read = |_: &Path| Ok(Some(before.to_owned()));
    let exact = plan(&root, write()).preview(read).unwrap();
    assert_eq!(exact.changes()[0].after.as_deref(), Some("new\n"));
    for action in [
        write(),
        Proposal::Replace {
            path: "a",
            old: "first",
            new: "new",
            all: false,
        },
        Proposal::Patch("*** Begin Patch\n*** Update File: a\n@@\n-first\n+new\n*** End Patch"),
    ] {
        let batch = plan(&root, action)
            .preview_with(Matching::Native, read)
            .unwrap();
        let change = &batch.changes()[0];
        assert_eq!(change.before.as_deref(), Some(before));
        assert_eq!(change.after.as_deref(), Some("\u{feff}new\n"));
        let mut snapshot = BTreeMap::from([(root.join("a"), "first\n".to_owned())]);
        assert_eq!(batch.apply(&mut snapshot), Err(Error::Conflict));
    }
    let moved = Proposal::Patch(
        "*** Begin Patch\n*** Update File: a\n*** Move to: b\n@@\n-first\n+new\n*** End Patch",
    );
    let batch = plan(&root, moved)
        .preview_with(Matching::Native, |path| {
            Ok((path == root.join("a")).then(|| before.to_owned()))
        })
        .unwrap();
    let mut snapshot = BTreeMap::from([(root.join("a"), before.to_owned())]);
    batch.apply(&mut snapshot).unwrap();
    assert_eq!(
        snapshot,
        BTreeMap::from([(root.join("b"), "\u{feff}new\n".to_owned())])
    );
    let short = write()
        .plan(
            &root,
            None,
            Limits {
                total_bytes: before.len() + 4,
                ..limits()
            },
            |path| Ok(root.join(path)),
        )
        .unwrap();
    assert!(matches!(
        short.preview_with(Matching::Native, read),
        Err(Error::Limit)
    ));
}

#[test]
fn native_matching_resolves_offsets_preserves_mixed_endings_and_charges_for_alignment() {
    use canonic_agent_kit::opencode::tools::edit::Matching;
    let root = std::env::temp_dir().join("edits");
    let apply = |mode, source: &str, old: &str, new: &str, all, comparison_bytes| {
        Proposal::Replace {
            path: "a",
            old,
            new,
            all,
        }
        .plan(
            &root,
            None,
            Limits {
                comparison_bytes,
                ..limits()
            },
            |p| Ok(root.join(p)),
        )?
        .preview_with(mode, |_| Ok(Some(source.to_owned())))
        .map(|batch| batch.changes()[0].after.clone().unwrap())
    };
    let native = |source, old, new| apply(Matching::Native, source, old, new, false, 65536);
    let unicode = "‘a’—x\r\n“b”\u{a0}y\r\n";
    assert_eq!(
        native(unicode, "\"b\" y", "z\nnext").unwrap(),
        "‘a’—x\r\nz\r\nnext\r\n"
    );
    assert_eq!(native("a’ a'", "a'", "b").unwrap(), "a’ b");
    assert_eq!(
        native("old   \r\nnext\r\n", "old\nnext", "x\ny").unwrap(),
        "x\r\ny\r\n"
    );
    assert_eq!(
        native("a\r\nb\nc\r\n", "a\nb\nc\n", "a\nnew\nb\nc\n").unwrap(),
        "a\r\nnew\r\nb\nc\r\n"
    );
    assert_eq!(native("one\r\n", "one\r\n", "one\n").unwrap(), "one\n");
    assert_eq!(native("xxx", "xx", "z").unwrap(), "zx");
    assert!(native("a’ a’", "a'", "b").is_err());
    assert_eq!(
        apply(Matching::Native, "a’ a’", "a'", "b", true, 100).unwrap(),
        "b b"
    );
    assert_eq!(
        apply(Matching::Exact, unicode, "\"b\" y", "z", false, 100),
        Err(Error::Conflict)
    );
    assert_eq!(
        apply(
            Matching::Native,
            "a\r\nb\nc\r\n",
            "a\nb\nc\n",
            "a\nx\nb\nc\n",
            false,
            22
        ),
        Err(Error::Limit)
    );
}

#[test]
fn numbered_pages_obey_the_final_byte_limit_and_shorten_at_scalar_boundaries() {
    let mut budget = ReadLimits::opencode();
    budget.characters_per_line = 2;
    budget.bytes = 10;
    let Content::Text(page) = budget
        .read("skipped\n世界a\nnext".as_bytes(), 2, 5)
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(page.text, "2\t世界\n");
    assert_eq!(page.shortened, [2]);
    assert_eq!(page.next, Some(3));
    assert!(budget.read(b"line", 0, 1).is_err());
    assert!(matches!(budget.read(b"\0no", 1, 1), Err(Error::Binary)));
    for (bytes, mime) in [
        (b"GIF89a".as_slice(), "image/gif"),
        (b"\x89PNG\r\n\x1a\n", "image/png"),
        (b"\xff\xd8\xff", "image/jpeg"),
        (b"RIFF0000WEBP", "image/webp"),
        (b"%PDF-1.4", "application/pdf"),
    ] {
        let Content::Media {
            mime: actual,
            bytes: source,
        } = budget.read(bytes, 1, 1).unwrap()
        else {
            panic!()
        };
        assert_eq!(mime, actual);
        assert_eq!(source, bytes);
    }
    budget.media_bytes = 4;
    assert!(matches!(budget.read(b"GIF89a", 1, 1), Err(Error::Limit)));
    let full = ReadLimits::opencode()
        .page(std::iter::repeat_n("x", 2001), 1, usize::MAX)
        .unwrap();
    assert_eq!(full.next, Some(2001));
}

#[test]
fn local_edits_require_approval_before_creating_parents_and_recheck_file_contents() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("src/code");
    let create = || {
        plan(
            &root,
            Proposal::Write {
                path: "src/code",
                content: "first first\n",
            },
        )
        .preview(local::text)
        .unwrap()
    };
    assert!(create().publish_file(false, |_| false).is_err());
    assert!(!root.join("src").exists());
    create()
        .publish_file(false, |change| change.path == path)
        .unwrap();
    let folder = Snapshot::open(&root, 1024, 2).unwrap();
    let Content::Text(page) = folder.page(&ReadLimits::opencode(), 1, 10).unwrap() else {
        panic!()
    };
    assert_eq!(page.text, "1\tsrc/\n");
    let replace = |all| {
        plan(
            &root,
            Proposal::Replace {
                path: "src/code",
                old: "first",
                new: "two",
                all,
            },
        )
        .preview(local::text)
    };
    assert!(matches!(replace(false), Err(Error::Conflict)));
    let proposed = replace(true).unwrap();
    assert_eq!(proposed.changes()[0].after.as_deref(), Some("two two\n"));
    fs::write(&path, "other").unwrap();
    assert!(matches!(
        proposed.publish_file(false, |_| true),
        Err(Error::Conflict)
    ));
    assert_eq!(fs::read_to_string(&path).unwrap(), "other");
    assert!(Snapshot::open(&path, 2, 0).is_err());
    let file = Snapshot::open(&path, 100, 0).unwrap();
    let Content::Text(page) = file.page(&ReadLimits::opencode(), 1, 2).unwrap() else {
        panic!()
    };
    assert_eq!(page.text, "1\tother\n");
}

const PATCH: &str = "*** Begin Patch
*** Add File: new
+first
+second
*** Update File: old
*** Move to: moved
@@ heading
 before
-old
+updated
@@
-last
+end
*** End of File
*** Delete File: obsolete
*** End Patch";

#[test]
fn patch_validates_every_source_and_destination_before_mutating_any_snapshot() {
    let root = std::env::temp_dir().join("example");
    let mut files = BTreeMap::from([
        (
            root.join("old"),
            "heading\r\nbefore\r\nold\r\nlast".to_owned(),
        ),
        (root.join("obsolete"), "unused".to_owned()),
    ]);
    let parsed = || plan(&root, Proposal::Patch(PATCH));
    assert_eq!(parsed().paths().count(), 4);
    assert_eq!(parsed().checks().filter(|c| c.action == "edit").count(), 4);
    let prepared = parsed()
        .preview(|path| Ok(files.get(path).cloned()))
        .unwrap();
    files.insert(root.join("moved"), "newer".into());
    let original = files.clone();
    assert_eq!(prepared.apply(&mut files), Err(Error::Conflict));
    assert_eq!(original, files);
    assert!(
        parsed()
            .preview(|path| Ok(files.get(path).cloned()))
            .is_err()
    );
    files.remove(&root.join("moved"));
    parsed()
        .preview(|path| Ok(files.get(path).cloned()))
        .unwrap()
        .apply(&mut files)
        .unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[&root.join("new")], "first\nsecond\n");
    assert_eq!(
        files[&root.join("moved")],
        "heading\r\nbefore\r\nupdated\r\nend"
    );
}

#[test]
fn outside_paths_aliases_ambiguous_matches_and_budget_exhaustion_are_visible() {
    let root = std::env::temp_dir().join("project");
    let external = root.with_file_name("another").join("file");
    let write = Proposal::Write {
        path: "selected",
        content: "x",
    };
    let external = write
        .plan(&root, None, limits(), |_| Ok(external.clone()))
        .unwrap();
    assert_eq!(
        external.checks().map(|c| c.action).collect::<Vec<_>>(),
        ["external_directory", "edit"]
    );
    assert!(matches!(
        Proposal::Patch(PATCH).plan(&root, None, limits(), |_| Ok(root.join("same"))),
        Err(Error::Conflict)
    ));
    for patch in [
        "*** Begin Patch\n*** End Patch",
        "*** Begin Patch\n*** Add File: new\n+value",
        "*** Begin Patch\n*** Update File: x\n@@\n*** End Patch",
    ] {
        assert!(
            Proposal::Patch(patch)
                .plan(&root, None, limits(), |p| Ok(root.join(p)))
                .is_err()
        );
    }
    let ambiguous = Proposal::Replace {
        path: "one",
        old: "aa",
        new: "b",
        all: false,
    };
    assert!(matches!(
        plan(&root, ambiguous).preview(|_| Ok(Some("aaa".into()))),
        Err(Error::Conflict)
    ));
    let patch = "*** Begin Patch\n*** Update File: one\n@@\n-line\n+two\n*** End Patch";
    assert!(matches!(
        plan(&root, Proposal::Patch(patch)).preview(|_| Ok(Some("line\nline".into()))),
        Err(Error::Conflict)
    ));
    let mut small = limits();
    small.comparison_bytes = 1;
    let proposal = Proposal::Patch(patch)
        .plan(&root, None, small, |p| Ok(root.join(p)))
        .unwrap();
    assert!(matches!(
        proposal.preview(|_| Ok(Some("line".into()))),
        Err(Error::Limit)
    ));
}

#[test]
fn search_treats_patterns_as_data_and_checks_paths_and_record_boundaries() {
    let root = std::env::temp_dir();
    let query = Query::Grep {
        pattern: "--pre=example",
        literal: true,
        case_sensitive: false,
        include: Some("**/*.rs"),
    };
    let search = Search::opencode(query, 4096);
    let command = search.command(&root.join("rg"), &root).unwrap();
    assert!(command.get_args().any(|s| s == "--regexp=--pre=example"));
    assert_eq!(search.check().action, "grep");
    let output=br#"{"type":"match","data":{"path":{"text":"./src/lib.rs"},"line_number":5,"lines":{"text":"sample\n"}}}
{"type":"summary","data":{}}
"#;
    let hits = search.decode(0, output).unwrap();
    assert_eq!(hits[0].preview.as_deref(), Some("sample"));
    assert_eq!(hits[0].line, Some(5));
    assert!(search.decode(0, &output[..output.len() - 5]).is_err());
    assert!(search.decode(2, output).is_err());
    let mut glob = Search::opencode(Query::Glob("**/*.rs"), 4096);
    glob.limit = 1;
    let paths = glob
        .decode(0, b".hidden/file.rs\0src/one.rs\0src/two.rs\0")
        .unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(paths[0].path, Path::new("src/one.rs"));
    assert!(glob.decode(0, b"../src/lib.rs\0").is_err());
    assert!(glob.decode(0, b"truncated").is_err());
    assert_eq!(glob.decode(1, b"").unwrap(), Vec::new());
}

#[test]
fn disk_patch_stages_all_outputs_and_preserves_mode_across_renames() {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let old = root.join("old");
    let moved = root.join("moved");
    fs::write(&old, "heading\nbefore\nold\nlast\n").unwrap();
    #[cfg(unix)]
    fs::set_permissions(&old, fs::Permissions::from_mode(0o750)).unwrap();
    fs::write(root.join("obsolete"), "old").unwrap();
    let ready = plan(&root, Proposal::Patch(PATCH))
        .preview(local::text)
        .unwrap();
    assert!(ready.publish(false, |_| false).is_err());
    assert!(!root.join("new").exists());
    fs::write(root.join("obsolete"), "edited").unwrap();
    assert_eq!(ready.publish(false, |_| true), Err(Error::Conflict));
    assert!(!root.join("new").exists());
    assert!(!moved.exists());
    assert!(old.exists());
    fs::write(root.join("obsolete"), "old").unwrap();
    ready.publish(false, |changes| changes.len() == 4).unwrap();
    assert!(!old.exists());
    assert!(!root.join("obsolete").exists());
    assert_eq!(
        fs::read_to_string(root.join("new")).unwrap(),
        "first\nsecond\n"
    );
    assert_eq!(
        fs::read_to_string(&moved).unwrap(),
        "heading\nbefore\nupdated\nend\n"
    );
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&moved).unwrap().permissions().mode() & 0o777,
        0o750
    );
    let colliding =
        "*** Begin Patch\n*** Add File: dir\n+file\n*** Add File: dir/file\n+child\n*** End Patch";
    assert!(matches!(
        Proposal::Patch(colliding).plan(&root, None, limits(), |p| Ok(root.join(p))),
        Err(Error::Conflict)
    ));
}

#[cfg(unix)]
#[test]
fn local_snapshot_refuses_an_unapproved_link_target() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("actual"), "data").unwrap();
    let link = root.join("alias");
    std::os::unix::fs::symlink(root.join("actual"), &link).unwrap();
    assert!(Snapshot::open(&link, 4096, 1).is_err());
    assert!(local::text(&link).is_err());
}

#[test]
fn selected_files_tool_checks_argument_names_limits_and_external_search_roots() {
    use canonic_agent_kit::opencode::tools::files::{Prepared, Scope, Tool};
    use serde_json::json;
    let root = std::env::temp_dir().join("project");
    let scope = Scope {
        directory: &root,
        worktree: None,
        edits: limits(),
        search_bytes: 4096,
        search_results: 3,
    };
    let search = json!({"path":"external","pattern":"*.rs","limit":12,"hidden":true});
    let prepared = Tool::Glob
        .prepare(&search, &scope, |_| Ok(root.with_file_name("away")))
        .unwrap();
    assert_eq!(
        prepared
            .checks()
            .iter()
            .map(|c| c.action)
            .collect::<Vec<_>>(),
        ["external_directory", "glob"]
    );
    let Prepared::Search { search, .. } = prepared else {
        panic!()
    };
    assert!(search.hidden);
    assert_eq!(search.limit, 3);
    for invalid in [
        json!({"path":"README","offset":0}),
        json!({"path":"README","limit":null}),
        json!({"path":"README","follow":true}),
        json!({"path":2}),
    ] {
        assert!(
            Tool::Read
                .prepare(&invalid, &scope, |_| panic!(
                    "invalid arguments must fail before resolution"
                ))
                .is_err()
        );
    }
    let read = json!({"path":".","offset":2,"limit":1});
    let prepared = Tool::Read
        .prepare(&read, &scope, |_| Ok(root.clone()))
        .unwrap();
    assert_eq!(prepared.checks()[0].action, "read");
    let Prepared::Read(page) = prepared else {
        panic!()
    };
    let listing = Snapshot::Directory(vec!["one".into(), "two".into(), "three".into()]);
    let Content::Text(result) = page.page(&listing, &ReadLimits::opencode()).unwrap() else {
        panic!()
    };
    assert_eq!(result.text, "2\ttwo\n");
    assert_eq!(result.next, Some(3));
    let patch = json!({"patchText":PATCH});
    let prepared = Tool::Patch
        .prepare(&patch, &scope, |p| Ok(root.join(p)))
        .unwrap();
    assert_eq!(prepared.checks().len(), 4);
    assert_eq!(
        Tool::Edit.schema()["required"],
        json!(["path", "oldString", "newString"])
    );
    let edit = json!({"path":"selected","oldString":"x","newString":"y","replaceAll":true});
    let Prepared::Edit(plan) = Tool::Edit
        .prepare(&edit, &scope, |p| Ok(root.join(p)))
        .unwrap()
    else {
        panic!()
    };
    let batch = plan.preview(|_| Ok(Some("x x".into()))).unwrap();
    assert_eq!(batch.changes()[0].after.as_deref(), Some("y y"));
}

#[cfg(feature = "sessions")]
#[test]
#[ignore = "requires AGENT_KIT_TEST_RIPGREP pointing to a trusted absolute rg executable"]
fn isolated_ripgrep_search() {
    let program = std::env::var_os("AGENT_KIT_TEST_RIPGREP").unwrap();
    let program = Path::new(&program);
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(dir.join("src/code.rs"), "abc\n--flag\n").unwrap();
    fs::write(dir.join("other.txt"), "--flag\n").unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let glob = Search::opencode(Query::Glob("**/*.rs"), 65536);
        assert!(matches!(
            glob.run(program, &dir, |_, _| false).await,
            Err(Error::Target)
        ));
        let names = glob.run(program, &dir, |_, _| true).await.unwrap();
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].path, Path::new("src/code.rs"));
        let grep = |pattern| {
            Search::opencode(
                Query::Grep {
                    pattern,
                    literal: true,
                    case_sensitive: true,
                    include: Some("**/*.rs"),
                },
                65536,
            )
        };
        let hits = grep("--flag")
            .run(program, &dir, |_, _| true)
            .await
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, Some(2));
        assert_eq!(hits[0].path, names[0].path);
        assert_eq!(
            grep("absent")
                .run(program, &dir, |_, _| true)
                .await
                .unwrap(),
            Vec::new()
        );
    });
}
