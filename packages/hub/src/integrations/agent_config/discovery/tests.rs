//! Discovery across nested folders, checkout boundaries, runtime-only state,
//! older formats, linked markers and the home folder.

use super::*;
use assert_fs::TempDir;
use std::fs;

const MARKER: &str = "schema_version: 1\n";

fn configure(dir: &Path) {
    fs::create_dir_all(dir.join(".hub")).unwrap();
    fs::write(dir.join(".hub/config.yml"), MARKER).unwrap();
}

struct Fixture {
    _temp: TempDir,
    home: PathBuf,
    work: PathBuf,
}

fn fixture() -> Fixture {
    let temp = TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let home = base.join("home");
    let work = base.join("work");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&work).unwrap();
    Fixture {
        _temp: temp,
        home,
        work,
    }
}

#[test]
fn the_nearest_marker_wins_in_plain_folders() {
    let f = fixture();
    configure(&f.work);
    let nested = f.work.join("apps/web");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(
        discover_below(&nested, false, &f.home).unwrap().path,
        f.work
    );
    configure(&f.work.join("apps"));
    assert_eq!(
        discover_below(&nested, false, &f.home).unwrap().path,
        f.work.join("apps")
    );
}

#[test]
fn a_checkout_boundary_stops_discovery_and_is_the_suggestion() {
    let f = fixture();
    configure(&f.work);
    let checkout = f.work.join("nested-checkout");
    fs::create_dir_all(checkout.join(".git")).unwrap();
    let inside = checkout.join("src");
    fs::create_dir_all(&inside).unwrap();
    let error = discover_below(&inside, false, &f.home).unwrap_err();
    assert_eq!(error.code(), "project_not_configured");
    let Error::NotConfigured { suggestion, .. } = error else {
        panic!()
    };
    assert_eq!(suggestion, checkout);
    for boundary in ["hub.yml", "gate.yml"] {
        let other = f.work.join(boundary.replace('.', "-"));
        fs::create_dir_all(&other).unwrap();
        fs::write(other.join(boundary), "").unwrap();
        assert_eq!(
            discover_below(&other, false, &f.home).unwrap_err().code(),
            "project_not_configured"
        );
    }
}

#[test]
fn runtime_state_alone_is_not_an_incomplete_configuration() {
    let f = fixture();
    fs::create_dir_all(f.work.join(".hub/local/state")).unwrap();
    fs::write(f.work.join("hub.yml"), "").unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Absent);
    let plugins = f.work.join(".hub/plugins");
    fs::write(&plugins, "").unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Incomplete);
    fs::remove_file(&plugins).unwrap();
    fs::create_dir(&plugins).unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Absent);
    // File-manager metadata is not configuration either, in either tree.
    for name in [".DS_Store", "._local", "Thumbs.db", "desktop.ini"] {
        fs::write(f.work.join(".hub").join(name), "").unwrap();
    }
    assert_eq!(classify(&f.work).unwrap(), State::Absent);
    fs::create_dir_all(f.work.join(".config/hub")).unwrap();
    fs::write(f.work.join(".config/hub/.DS_Store"), "").unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Absent);
    fs::remove_dir_all(f.work.join(".config")).unwrap();
    fs::write(f.work.join(".hub/notes.txt"), "").unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Incomplete);
    assert_eq!(
        discover_below(&f.work, false, &f.home).unwrap_err().code(),
        "configuration_incomplete"
    );
}

#[test]
fn other_tools_folders_are_not_agent_configuration() {
    let f = fixture();
    let other_tool = f.work.join(".other-tool");
    fs::create_dir_all(&other_tool).unwrap();
    fs::write(other_tool.join("config.yml"), MARKER).unwrap();
    assert_eq!(classify(&f.work).unwrap(), State::Absent);
    configure(&f.work);
    assert_eq!(classify(&f.work).unwrap(), State::Configured(".hub".into()));
}

fn configure_grouped(dir: &Path) {
    fs::create_dir_all(dir.join(".config/hub")).unwrap();
    fs::write(dir.join(".config/hub/config.yml"), MARKER).unwrap();
}

#[test]
fn the_grouped_tree_is_used_without_a_root_marker_and_never_hides_one() {
    let f = fixture();
    configure_grouped(&f.work);
    let root = discover_below(&f.work, false, &f.home).unwrap();
    assert_eq!(
        (root.path.as_path(), root.source.as_path()),
        (f.work.as_path(), Path::new(".config/hub"))
    );
    assert_eq!(root.config(), Path::new(".config/hub/config.yml"));
    // Runtime state and OS metadata alone in .hub/ leave the grouped tree selected.
    fs::create_dir_all(f.work.join(".hub/local/state")).unwrap();
    fs::write(f.work.join(".hub/.DS_Store"), "").unwrap();
    assert_eq!(
        discover_below(&f.work, false, &f.home).unwrap().source,
        Path::new(".config/hub")
    );
    // A metadata name that is not a regular file is content.
    fs::create_dir_all(f.work.join(".hub/Thumbs.db")).unwrap();
    assert_eq!(
        discover_below(&f.work, false, &f.home).unwrap_err().code(),
        "configuration_incomplete"
    );
    fs::remove_dir(f.work.join(".hub/Thumbs.db")).unwrap();
    // An incomplete root tree refuses rather than falling back to the grouped one.
    fs::create_dir_all(f.work.join(".hub/mcp")).unwrap();
    assert_eq!(
        discover_below(&f.work, false, &f.home).unwrap_err().code(),
        "configuration_incomplete"
    );
    // A root marker wins, and the trees are never merged.
    fs::write(f.work.join(".hub/config.yml"), MARKER).unwrap();
    assert_eq!(
        discover_below(&f.work, false, &f.home).unwrap().source,
        Path::new(".hub")
    );
}

#[test]
fn grouped_project_and_gate_configuration_are_boundaries() {
    let f = fixture();
    configure(&f.work);
    for (folder, file) in [("hub", ".config/hub.yml"), ("gate", ".config/gate.yml")] {
        let other = f.work.join(folder);
        fs::create_dir_all(other.join(".config")).unwrap();
        fs::write(other.join(file), "").unwrap();
        let Error::NotConfigured { suggestion, .. } =
            discover_below(&other, false, &f.home).unwrap_err()
        else {
            panic!("{file} is not a boundary")
        };
        assert_eq!(suggestion, other);
    }
}

#[test]
fn an_explicit_marker_selects_the_source_folder_without_falling_back() {
    let f = fixture();
    fs::create_dir_all(f.work.join(".git")).unwrap();
    configure(&f.work);
    fs::create_dir_all(f.work.join("agents")).unwrap();
    fs::write(f.work.join("agents/config.yml"), MARKER).unwrap();
    let nested = f.work.join("src");
    fs::create_dir_all(&nested).unwrap();
    let root = select_marker(&nested, false, &f.work.join("agents/config.yml"), &f.home).unwrap();
    assert_eq!(
        (root.path.as_path(), root.source.as_path()),
        (f.work.as_path(), Path::new("agents"))
    );
    for marker in [
        f.work.join("agents/missing/config.yml"),
        f.work.join("agents/other.yml"),
        f.home.join("config.yml"),
    ] {
        if marker.ends_with("other.yml") || marker.starts_with(&f.home) {
            fs::write(&marker, MARKER).unwrap();
        }
        let error = select_marker(&nested, false, &marker, &f.home).unwrap_err();
        assert_eq!(
            error.code(),
            "configuration_invalid",
            "{}",
            marker.display()
        );
    }
}

#[test]
fn an_explicit_root_is_used_exactly() {
    let f = fixture();
    configure(&f.work);
    let nested = f.work.join("package");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(
        discover_below(&nested, true, &f.home).unwrap_err().code(),
        "project_not_configured"
    );
    assert_eq!(discover_below(&f.work, true, &f.home).unwrap().path, f.work);
}

#[test]
fn the_home_folder_and_its_ancestors_are_never_projects() {
    let f = fixture();
    configure(&f.home);
    let project = f.home.join("acme");
    fs::create_dir_all(&project).unwrap();
    assert_eq!(
        discover_below(&project, false, &f.home).unwrap_err().code(),
        "project_not_configured"
    );
    assert_eq!(
        discover_below(&f.home, true, &f.home).unwrap_err().code(),
        "configuration_incomplete"
    );
}

#[cfg(unix)]
#[test]
fn linked_markers_refuse_instead_of_continuing_upward() {
    let f = fixture();
    configure(&f.work);
    let nested = f.work.join("package");
    fs::create_dir_all(nested.join(".hub")).unwrap();
    std::os::unix::fs::symlink(
        f.work.join(".hub/config.yml"),
        nested.join(".hub/config.yml"),
    )
    .unwrap();
    assert_eq!(
        discover_below(&nested, false, &f.home).unwrap_err().code(),
        "configuration_invalid"
    );
}
