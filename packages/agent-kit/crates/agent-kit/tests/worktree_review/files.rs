use super::{Repo, Review};
use canonic_agent_kit::worktree::review::files::Totals;
use std::fs;

#[test]
fn pinned_totals_can_be_regrouped_without_rereading_git_or_clipping_the_patch() {
    let repo = Repo::new();
    let folder = "src/main/kotlin/spec";
    fs::create_dir_all(repo.0.path().join(folder)).unwrap();
    repo.commit(
        "add files",
        &[
            ("src/main/kotlin/spec/TopicSpec.kt", "first\nsecond\n"),
            (".pnp.cjs", "artifact\n"),
            ("pylock.docs.toml", "lock-version = '1.0'\n"),
            ("changes.md", "text\n"),
            ("base.txt", "updated\n"),
            ("asset.bin", "\0raw"),
        ],
    );
    let mut git = |args: &[&str], limit| repo.run(args, limit);
    let range = Review::pin(&mut git, "release", None).unwrap();
    repo.commit("another commit", &[("later.md", "unrelated\n")]);
    let stats = range.statistics(&mut git, 4096).unwrap();
    let context = range.context(&mut git, &[], 16384).unwrap();
    assert!(context.files().eq(stats.files().map(|f| f.path)));
    assert!(context.patch.windows(9).any(|w| w == b"+artifact"));
    let groups = stats
        .group(|path| match path {
            b".pnp.cjs" | b"pylock.docs.toml" => "dependencies",
            b"asset.bin" => "assets",
            _ if path.starts_with(b"src/") => "source",
            _ => "other",
        })
        .unwrap();
    assert_eq!(
        groups["source"],
        Totals {
            files: 1,
            additions: 2,
            deletions: 0,
            binary: 0
        }
    );
    assert_eq!(groups["dependencies"].additions, 2);
    assert_eq!(groups["assets"].binary, 1);
    assert!(context.patch.windows(13).any(|w| w == b"+lock-version"));
    assert_eq!(
        groups["other"],
        Totals {
            files: 3,
            additions: 3,
            deletions: 1,
            binary: 0
        }
    );
    let own = stats.group(|path| path.starts_with(b"src/")).unwrap();
    assert_eq!(own[&true].files, 1);
    assert_eq!(own[&false].files, 6);
    assert!(!range.current(&mut git).unwrap());
    assert!(range.statistics(&mut git, 1).is_err());
}

#[cfg(unix)]
#[test]
fn trailing_spaces_tabs_and_newlines_round_trip_through_both_git_views() {
    let repo = Repo::new();
    let names = ["file", "file ", " file\t ", "line\nend"];
    repo.commit("literal names", &names.map(|name| (name, "data\n")));
    let mut git = |args: &[&str], limit| repo.run(args, limit);
    let review = Review::pin(&mut git, "release", None).unwrap();
    let context = review.context(&mut git, &[], 16384).unwrap();
    let statistics = review.statistics(&mut git, 4096).unwrap();
    for path in names {
        assert!(context.files().any(|raw| raw == path.as_bytes()));
        let row = statistics
            .files()
            .find(|file| file.path == path.as_bytes())
            .unwrap();
        assert_eq!(row.lines, Some((1, 0)));
    }
    assert_eq!(statistics.files().count(), names.len() + 1);
}

#[test]
fn incomplete_binary_counts_overflow_and_partial_records_never_produce_a_breakdown() {
    let repo = Repo::new();
    let review = Review::pin(&mut |args, limit| repo.run(args, limit), "release", None).unwrap();
    let raw = review
        .statistics(&mut |_, _| Ok(Some(b"-\t-\tfile\xff\0".to_vec())), 100)
        .unwrap();
    assert_eq!(raw.files().next().unwrap().path, b"file\xff");
    assert_eq!(raw.group(<[u8]>::is_ascii).unwrap()[&false].binary, 1);
    for tail in [
        "\0",
        "-\t1\tbad\0",
        "1\t-\tbad\0",
        "1\t2\t\0",
        "+1\t0\tbad\0",
        "1\t2\tnul missing",
    ] {
        let result = format!("1\t0\tfile\0{tail}").into_bytes();
        let refusal = review.statistics(&mut |_, _| Ok(Some(result.clone())), 100);
        assert!(refusal.is_err());
    }
    let too_many = format!("{}\t0\tone\0{}\t0\ttwo\0", u64::MAX, 1).into_bytes();
    let stats = review
        .statistics(&mut |_, _| Ok(Some(too_many.clone())), 100)
        .unwrap();
    assert!(stats.group(<[u8]>::is_ascii).is_err());
    assert!(
        review
            .statistics(&mut |_, _| Ok(Some(Vec::new())), 0)
            .unwrap()
            .files()
            .next()
            .is_none()
    );
}
