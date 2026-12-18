//! Whether Claude Code would skip the checkout's project hooks, read from its
//! settings layers before Hub selects auto mode.
//!
//! Managed settings that allow only managed hooks block project hooks, and
//! `disableAllHooks` turns off every hook outside managed settings. A file
//! that exists but can't be read or parsed could hold either, so it counts as
//! suppressing hooks. Only the two keys are read; nothing else in the files
//! is interpreted or reported.

use serde::Serialize;
use serde_json::{Map, Value};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const ALLOW_MANAGED_HOOKS_ONLY: &str = "allowManagedHooksOnly";
const DISABLE_ALL_HOOKS: &str = "disableAllHooks";
/// The managed preferences domain Claude Code reads on macOS.
const PREFERENCES: &str = "com.anthropic.claudecode.plist";

/// The Claude Code settings layer that suppresses project hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Layer {
    Managed,
    Local,
    Project,
    User,
}

/// Which file keeps Claude Code from running the checkout's hooks, and why:
/// a `setting` that is true, or a `problem` reading the file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Suppression {
    pub(crate) layer: Layer,
    pub(crate) path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) setting: Option<&'static str>,
    /// `unreadable`, or `invalid_value` for a setting that isn't a boolean.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) problem: Option<&'static str>,
}

impl Suppression {
    fn new(
        layer: Layer,
        path: &Path,
        setting: Option<&'static str>,
        problem: Option<&'static str>,
    ) -> Self {
        Self {
            layer,
            path: path.display().to_string(),
            setting,
            problem,
        }
    }
}

/// The first reason Claude Code would skip the checkout's project hooks, or
/// `None` when its settings leave them on. `user_settings` is the profile's
/// `settings.json`, or `None` when the profile can't be located.
pub(crate) fn suppression(checkout: &Path, user_settings: Option<&Path>) -> Option<Suppression> {
    managed(&managed_root()).or_else(|| layered(checkout, user_settings))
}

/// The folder standing in for `/` when locating managed settings: a fixture
/// folder from `HUB_TEST_CLAUDE_MANAGED_ROOT` in debug builds only.
fn managed_root() -> PathBuf {
    if cfg!(debug_assertions)
        && let Some(root) = std::env::var_os("HUB_TEST_CLAUDE_MANAGED_ROOT")
    {
        return root.into();
    }
    PathBuf::from("/")
}

/// Every managed source Hub can read: the managed preferences domain, then
/// `managed-settings.json` and its `managed-settings.d/` drop-ins. Claude Code
/// may apply only the highest-ranked source, but a suppressing value in any of
/// them counts, so Hub never selects auto mode on a source it ranked wrongly.
fn managed(root: &Path) -> Option<Suppression> {
    let preferences = root.join("Library/Managed Preferences");
    let mut plists = vec![preferences.join(PREFERENCES)];
    if let Some(user) = std::env::var_os("USER") {
        plists.push(preferences.join(user).join(PREFERENCES));
    }
    let check = |path: &Path, document: io::Result<Option<Map<String, Value>>>| {
        let document = match document {
            Ok(document) => document?,
            Err(_) => {
                return Some(Suppression::new(
                    Layer::Managed,
                    path,
                    None,
                    Some("unreadable"),
                ));
            }
        };
        [ALLOW_MANAGED_HOOKS_ONLY, DISABLE_ALL_HOOKS]
            .into_iter()
            .find_map(|setting| suppressing(Layer::Managed, path, &document, setting))
    };
    for plist in plists {
        if let Some(found) = check(&plist, read_plist(&plist)) {
            return Some(found);
        }
    }
    let folder = root.join("Library/Application Support/ClaudeCode");
    let file = folder.join("managed-settings.json");
    if let Some(found) = check(&file, read_json(&file)) {
        return Some(found);
    }
    let drop_ins = folder.join("managed-settings.d");
    let Ok(names) = drop_in_names(&drop_ins) else {
        return Some(Suppression::new(
            Layer::Managed,
            &drop_ins,
            None,
            Some("unreadable"),
        ));
    };
    names.into_iter().find_map(|name| {
        let path = drop_ins.join(name);
        check(&path, read_json(&path))
    })
}

/// `disableAllHooks` from the highest layer that sets it: local, then
/// project, then user settings. A `false` there leaves hooks on whatever lower
/// layers say, so their files aren't read.
fn layered(checkout: &Path, user_settings: Option<&Path>) -> Option<Suppression> {
    let Some(user) = user_settings else {
        return Some(Suppression::new(
            Layer::User,
            Path::new("~/.claude/settings.json"),
            None,
            Some("unreadable"),
        ));
    };
    let layers = [
        (Layer::Local, checkout.join(".claude/settings.local.json")),
        (Layer::Project, checkout.join(".claude/settings.json")),
        (Layer::User, user.to_owned()),
    ];
    for (layer, path) in layers {
        let document = match read_json(&path) {
            Ok(Some(document)) => document,
            Ok(None) => continue,
            Err(_) => return Some(Suppression::new(layer, &path, None, Some("unreadable"))),
        };
        if document.contains_key(DISABLE_ALL_HOOKS) {
            return suppressing(layer, &path, &document, DISABLE_ALL_HOOKS);
        }
    }
    None
}

/// The suppression `setting` causes in one document: `true`, or any value
/// other than a boolean, which Claude Code might read either way.
fn suppressing(
    layer: Layer,
    path: &Path,
    document: &Map<String, Value>,
    setting: &'static str,
) -> Option<Suppression> {
    match document.get(setting)? {
        Value::Bool(false) => None,
        Value::Bool(true) => Some(Suppression::new(layer, path, Some(setting), None)),
        _ => Some(Suppression::new(
            layer,
            path,
            Some(setting),
            Some("invalid_value"),
        )),
    }
}

/// A settings file's top-level object; `None` when the file doesn't exist.
fn read_json(path: &Path) -> io::Result<Option<Map<String, Value>>> {
    match fs::read(path) {
        Ok(bytes) => object(&bytes).map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A managed preferences file converted to JSON by `plutil`, spawned only
/// when the file exists.
fn read_plist(path: &Path) -> io::Result<Option<Map<String, Value>>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
        Ok(_) => {}
    }
    let output = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "--"])
        .arg(path)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other("plutil could not convert the file"));
    }
    object(&output.stdout).map(Some)
}

fn object(bytes: &[u8]) -> io::Result<Map<String, Value>> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(document)) => Ok(document),
        Ok(_) => Err(io::Error::other("settings are not a JSON object")),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// The drop-in files Claude Code merges, in its alphabetical order: visible
/// `*.json` names. A missing folder has none.
fn drop_in_names(folder: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let name = entry?.file_name();
        // A name that isn't UTF-8 can't be ordered like Claude Code's list.
        let name = name
            .into_string()
            .map_err(|_| io::Error::other("drop-in name is not UTF-8"))?;
        #[expect(
            clippy::case_sensitive_file_extension_comparisons,
            reason = "Claude Code reads only lowercase `.json` drop-ins"
        )]
        let json = name.ends_with(".json");
        if !name.starts_with('.') && json {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        checkout: PathBuf,
        user: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().join("root");
            let checkout = dir.path().join("checkout");
            let user = dir.path().join("profile/settings.json");
            for folder in [
                root.join("Library/Application Support/ClaudeCode/managed-settings.d"),
                root.join("Library/Managed Preferences"),
                checkout.join(".claude"),
                dir.path().join("profile"),
            ] {
                fs::create_dir_all(folder).unwrap();
            }
            Self {
                _dir: dir,
                root,
                checkout,
                user,
            }
        }

        fn managed_file(&self, name: &str) -> PathBuf {
            self.root
                .join("Library/Application Support/ClaudeCode")
                .join(name)
        }

        fn found(&self) -> Option<Suppression> {
            managed(&self.root).or_else(|| layered(&self.checkout, Some(&self.user)))
        }
    }

    fn write(path: &Path, document: &Value) {
        fs::write(path, document.to_string()).unwrap();
    }

    #[expect(
        clippy::unnecessary_wraps,
        reason = "compared with the optional result of `found`"
    )]
    fn because(
        layer: Layer,
        path: &Path,
        setting: Option<&'static str>,
        problem: Option<&'static str>,
    ) -> Option<Suppression> {
        Some(Suppression::new(layer, path, setting, problem))
    }

    #[test]
    fn hooks_run_without_settings_or_with_settings_that_leave_them_on() {
        let fixture = Fixture::new();
        assert_eq!(fixture.found(), None);
        write(
            &fixture.managed_file("managed-settings.json"),
            &json!({"allowManagedHooksOnly": false, "permissions": {"deny": ["Bash(rm:*)"]}}),
        );
        write(
            &fixture.user,
            &json!({"disableAllHooks": false, "model": "acme"}),
        );
        assert_eq!(fixture.found(), None);
    }

    #[test]
    fn managed_settings_that_allow_only_managed_hooks_or_disable_all_suppress_them() {
        let fixture = Fixture::new();
        let file = fixture.managed_file("managed-settings.json");
        write(&file, &json!({"allowManagedHooksOnly": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::Managed, &file, Some(ALLOW_MANAGED_HOOKS_ONLY), None)
        );
        write(&file, &json!({"disableAllHooks": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::Managed, &file, Some(DISABLE_ALL_HOOKS), None)
        );
        // A managed `false` doesn't vouch for the other layers: Claude Code may
        // rank another managed source above this file.
        write(&file, &json!({"disableAllHooks": false}));
        write(&fixture.user, &json!({"disableAllHooks": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::User, &fixture.user, Some(DISABLE_ALL_HOOKS), None)
        );
    }

    #[test]
    fn drop_ins_count_in_order_and_hidden_or_other_files_are_ignored() {
        let fixture = Fixture::new();
        let folder = fixture.managed_file("managed-settings.d");
        write(
            &folder.join(".acme.json"),
            &json!({"allowManagedHooksOnly": true}),
        );
        fs::write(folder.join("acme.txt"), "not json").unwrap();
        write(
            &folder.join("10-acme.json"),
            &json!({"allowManagedHooksOnly": false}),
        );
        assert_eq!(fixture.found(), None);
        write(
            &folder.join("20-acme.json"),
            &json!({"allowManagedHooksOnly": true}),
        );
        write(
            &folder.join("30-acme.json"),
            &json!({"disableAllHooks": true}),
        );
        assert_eq!(
            fixture.found(),
            because(
                Layer::Managed,
                &folder.join("20-acme.json"),
                Some(ALLOW_MANAGED_HOOKS_ONLY),
                None
            )
        );
    }

    #[test]
    fn the_highest_layer_that_sets_disable_all_hooks_decides() {
        let fixture = Fixture::new();
        let local = fixture.checkout.join(".claude/settings.local.json");
        let project = fixture.checkout.join(".claude/settings.json");
        write(&fixture.user, &json!({"disableAllHooks": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::User, &fixture.user, Some(DISABLE_ALL_HOOKS), None)
        );
        // The project's `false` outranks the user's `true`.
        write(&project, &json!({"disableAllHooks": false}));
        assert_eq!(fixture.found(), None);
        write(&local, &json!({"disableAllHooks": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::Local, &local, Some(DISABLE_ALL_HOOKS), None)
        );
        // A layer without the key leaves the decision to the next one.
        write(&local, &json!({"model": "acme"}));
        write(&project, &json!({"disableAllHooks": true}));
        assert_eq!(
            fixture.found(),
            because(Layer::Project, &project, Some(DISABLE_ALL_HOOKS), None)
        );
    }

    #[test]
    fn unreadable_or_invalid_settings_that_could_suppress_hooks_fail_safe() {
        let fixture = Fixture::new();
        let project = fixture.checkout.join(".claude/settings.json");
        fs::write(&project, "{not json").unwrap();
        assert_eq!(
            fixture.found(),
            because(Layer::Project, &project, None, Some("unreadable"))
        );
        write(&project, &json!(["disableAllHooks"]));
        assert_eq!(
            fixture.found(),
            because(Layer::Project, &project, None, Some("unreadable"))
        );
        write(&project, &json!({"disableAllHooks": "true"}));
        assert_eq!(
            fixture.found(),
            because(
                Layer::Project,
                &project,
                Some(DISABLE_ALL_HOOKS),
                Some("invalid_value")
            )
        );
        // A lower layer can't matter once a higher one sets `false`.
        write(&project, &json!({"disableAllHooks": false}));
        fs::write(&fixture.user, "{not json").unwrap();
        assert_eq!(fixture.found(), None);
        let file = fixture.managed_file("managed-settings.json");
        fs::create_dir(&file).unwrap();
        assert_eq!(
            fixture.found(),
            because(Layer::Managed, &file, None, Some("unreadable"))
        );
        // Without a located profile, the user layer can't be checked.
        assert_eq!(
            layered(&fixture.checkout, None).map(|found| (found.layer, found.problem)),
            Some((Layer::User, Some("unreadable")))
        );
    }

    #[test]
    fn managed_preferences_are_read_and_an_unconvertible_one_fails_safe() {
        let fixture = Fixture::new();
        let plist = fixture
            .root
            .join("Library/Managed Preferences")
            .join(PREFERENCES);
        fs::write(
            &plist,
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>allowManagedHooksOnly</key><true/></dict></plist>
"#,
        )
        .unwrap();
        assert_eq!(
            fixture.found(),
            because(Layer::Managed, &plist, Some(ALLOW_MANAGED_HOOKS_ONLY), None)
        );
        fs::write(&plist, "not a property list").unwrap();
        assert_eq!(
            fixture.found(),
            because(Layer::Managed, &plist, None, Some("unreadable"))
        );
    }

    #[test]
    fn the_report_names_the_setting_and_layer_without_file_contents() {
        let found = Suppression::new(
            Layer::Managed,
            Path::new("/Library/Application Support/ClaudeCode/managed-settings.json"),
            Some(ALLOW_MANAGED_HOOKS_ONLY),
            None,
        );
        assert_eq!(
            serde_json::to_value(found).unwrap(),
            json!({"layer":"managed",
                "path":"/Library/Application Support/ClaudeCode/managed-settings.json",
                "setting":"allowManagedHooksOnly"})
        );
    }
}
