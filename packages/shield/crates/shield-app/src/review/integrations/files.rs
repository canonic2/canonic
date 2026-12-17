//! Contained native registration files and resumable publication.
use super::{Error, MAX_CONFIG};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{Read, Write},
    path::{Component, Path},
};

fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        metadata.file_attributes() & 0x0400 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct Change {
    pub(in crate::review) path: String,
    pub(in crate::review) before: Option<String>,
    pub(in crate::review) after: Option<String>,
}

fn checked_path(root: &Path, name: &str, legacy: bool) -> Result<std::path::PathBuf, Error> {
    let allowed = super::host_definition::owning(name).is_some()
        || super::mcp_surfaces::is_allowed_path(name)
        || name == super::prefix_rules::CODEX_RULES_IGNORE
        || super::access_roots::agent_for(name).is_some()
        || (legacy && super::legacy::asset_path(name))
        || crate::agents::ADAPTERS.iter().any(|a| {
            a.spec().hooks_path == name
                || a.spec().mcp_path == Some(name)
                || a.spec().prefix_rules_path == Some(name)
        });
    if !allowed {
        return Err(Error::Invalid("invalid owned integration path"));
    }
    let mut path = root.to_path_buf();
    for part in Path::new(name).components() {
        if !matches!(part, Component::Normal(_)) {
            return Err(Error::Invalid("invalid integration path"));
        }
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if linked(&metadata) => {
                return Err(Error::Invalid("linked integration configuration path"));
            }
            Ok(_) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}
pub(in crate::review) fn read(root: &Path, name: &str) -> Result<Option<String>, Error> {
    read_with(root, name, false)
}

pub(super) fn read_legacy(root: &Path, name: &str) -> Result<Option<String>, Error> {
    if !super::legacy::asset_path(name) {
        return Err(Error::Invalid("invalid legacy integration asset path"));
    }
    read_with(root, name, true)
}

fn read_with(root: &Path, name: &str, legacy: bool) -> Result<Option<String>, Error> {
    let path = checked_path(root, name, legacy)?;
    match fs::symlink_metadata(&path) {
        Ok(m) if m.is_file() && m.len() <= MAX_CONFIG => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if m.nlink() != 1 {
                    return Err(Error::Invalid("linked integration configuration"));
                }
            }
            let mut text = String::new();
            #[cfg(windows)]
            let file = crate::windows_security::read_regular(&path)?;
            #[cfg(not(windows))]
            let file = fs::File::open(path)?;
            file.take(MAX_CONFIG + 1).read_to_string(&mut text)?;
            if text.len() as u64 > MAX_CONFIG {
                return Err(Error::Invalid("integration configuration exceeds limit"));
            }
            Ok(Some(text))
        }
        Ok(_) => Err(Error::Invalid(
            "integration configuration must be a bounded regular file",
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
/// Compose edits against pending contents, retaining one original snapshot and
/// publication per path, including paths shared by adapter configuration.
pub(in crate::review) fn edit(
    root: &Path,
    changes: &mut Vec<Change>,
    name: &str,
    transform: impl FnOnce(Option<&str>) -> Result<String, Error>,
) -> Result<(), Error> {
    edit_optional(root, changes, name, |source| transform(source).map(Some))
}

pub(in crate::review) fn edit_optional(
    root: &Path,
    changes: &mut Vec<Change>,
    name: &str,
    transform: impl FnOnce(Option<&str>) -> Result<Option<String>, Error>,
) -> Result<(), Error> {
    let index = changes.iter().position(|change| change.path == name);
    let before = match index {
        Some(index) => changes[index].after.clone(),
        None => read(root, name)?,
    };
    let after = super::reconcile::planned(name, before.as_deref(), transform(before.as_deref())?);
    if after.as_ref().is_some_and(|s| s.len() as u64 > MAX_CONFIG) {
        return Err(Error::Invalid("native configuration exceeds limit"));
    }
    if let Some(index) = index {
        changes[index].after = after;
    } else {
        changes.push(Change {
            path: name.into(),
            before,
            after,
        });
    }
    Ok(())
}
pub(in crate::review) fn validate_before(root: &Path, files: &[Change]) -> Result<(), Error> {
    validate_before_with(root, files, false)
}

pub(super) fn validate_plan_before(root: &Path, plan: &super::Plan) -> Result<(), Error> {
    super::legacy::validate_plan(plan)?;
    validate_before_with(root, &plan.files, true)
}

fn validate_before_with(root: &Path, files: &[Change], legacy: bool) -> Result<(), Error> {
    for f in files {
        if read_with(root, &f.path, legacy)? != f.before {
            return Err(Error::Invalid(
                "integration files changed during confirmation",
            ));
        }
    }
    Ok(())
}
pub(super) fn validate_plan_recovery(root: &Path, plan: &super::Plan) -> Result<(), Error> {
    super::legacy::validate_plan(plan)?;
    validate_recovery_with(root, &plan.files, true)
}

pub(super) fn validate_native_publication(
    root: &Path,
    plan: &super::Plan,
    started: bool,
    finished: bool,
) -> Result<(), Error> {
    use super::claude_permissions::{SETTINGS, same_settings};
    for change in &plan.files {
        if super::access_roots::agent_for(&change.path).is_some() {
            let current = read_with(root, &change.path, true)?;
            super::access_roots::validate_publication(
                plan,
                &change.path,
                current.as_deref(),
                finished,
            )?;
        }
    }
    if let Some(change) = plan.files.iter().find(|change| change.path == SETTINGS) {
        let current = read_with(root, SETTINGS, true)?;
        let before = !finished && same_settings(current.as_deref(), change.before.as_deref())?;
        let after = started && same_settings(current.as_deref(), change.after.as_deref())?;
        if !before && !after {
            return Err(Error::Invalid(
                "Claude permissions changed during publication. Review the pending setup to preserve user entries",
            ));
        }
    }
    Ok(())
}

fn validate_recovery_with(root: &Path, files: &[Change], legacy: bool) -> Result<(), Error> {
    for f in files {
        let value = read_with(root, &f.path, legacy)?;
        super::reconcile::reconcile(
            &f.path,
            f.before.as_deref(),
            f.after.as_deref(),
            value.as_deref(),
        )?;
    }
    Ok(())
}
/// Creates the replacement for `target` with the target's current permissions,
/// or the user's default file permissions when it does not exist yet, so
/// Shield's edits never change who can read a settings file.
pub(in crate::review) fn create_like(temporary: &Path, target: &Path) -> Result<fs::File, Error> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.access_mode(0x4006_0080);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o666);
    }
    let file = options.open(temporary)?;
    #[cfg(windows)]
    let file = {
        let mut file = file;
        match crate::windows_security::copy_dacl(&mut file, target) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                drop(file);
                let _ = fs::remove_file(temporary);
                return Err(error.into());
            }
        }
        file
    };
    match fs::metadata(target) {
        Ok(existing) => file.set_permissions(existing.permissions())?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(file)
}

/// Whether `name` is a publisher's private local layer file.
fn private_layer(name: &str) -> bool {
    super::host_definition::owning(name).is_some_and(|host| host.local_path == name)
}

/// Create a file's missing parent folders. Private publisher layers get
/// owner-only folders. Existing folders keep their permissions.
fn create_parent(name: &str, parent: &Path) -> Result<(), Error> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    if private_layer(name) || super::legacy::asset_path(name) {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    #[cfg(not(unix))]
    let _ = name;
    builder.create(parent)?;
    Ok(())
}

/// Whether the host's private local file grants group or other access, which
/// publisher setup refuses. Absent files and non-Unix hosts report no exposure.
pub(super) fn private_exposed(root: &Path, host: &super::host_definition::Host) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::symlink_metadata(root.join(host.local_path))
            .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o077 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = (root, host);
        false
    }
}

/// Make an existing private-layer file owner-only without rewriting it.
#[cfg(unix)]
fn restrict_private(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::symlink_metadata(path)?;
    if metadata.is_file() && metadata.permissions().mode() & 0o077 != 0 {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

pub(in crate::review) fn publish(root: &Path, files: &[Change]) -> Result<(), Error> {
    publish_with(root, files, false, false, None)
}

pub(super) fn publish_plan(root: &Path, plan: &super::Plan) -> Result<(), Error> {
    super::legacy::validate_plan(plan)?;
    publish_with(
        root,
        &plan.files,
        true,
        super::claude_permissions::publishes_permissions(plan),
        Some(plan),
    )
}

fn publish_with(
    root: &Path,
    files: &[Change],
    legacy: bool,
    native: bool,
    roots_plan: Option<&super::Plan>,
) -> Result<(), Error> {
    validate_recovery_with(root, files, legacy)?;
    for f in files {
        let current = read_with(root, &f.path, legacy)?;
        if let Some(plan) = roots_plan {
            // Check the snapshot used for this write too: an independent root
            // added since admission must not become Shield-owned at publish.
            super::access_roots::validate_publication(plan, &f.path, current.as_deref(), false)?;
        }
        if native
            && f.path == super::claude_permissions::SETTINGS
            && !super::claude_permissions::same_settings(current.as_deref(), f.before.as_deref())?
            && !super::claude_permissions::same_settings(current.as_deref(), f.after.as_deref())?
        {
            return Err(Error::StaleSnapshot);
        }
        let after = super::reconcile::reconcile(
            &f.path,
            f.before.as_deref(),
            f.after.as_deref(),
            current.as_deref(),
        )?;
        if current == after {
            // An earlier setup may have left the right text with a mode the host refuses.
            if current.is_some() && private_layer(&f.path) {
                let path = checked_path(root, &f.path, legacy)?;
                #[cfg(unix)]
                restrict_private(&path)?;
                #[cfg(not(unix))]
                let _ = path;
            }
            continue;
        }
        let path = checked_path(root, &f.path, legacy)?;
        let parent = path
            .parent()
            .ok_or(Error::Invalid("integration file parent"))?;
        create_parent(&f.path, parent)?;
        checked_path(root, &f.path, legacy)?;
        if let Some(after) = &after {
            let tmp = parent.join(format!(".shield-{}.tmp", std::process::id()));
            let mut file = create_like(&tmp, &path)?;
            // Publisher setup requires an owner-only private local layer.
            #[cfg(unix)]
            if private_layer(&f.path) || (super::legacy::asset_path(&f.path) && f.before.is_none())
            {
                use std::os::unix::fs::PermissionsExt;
                file.set_permissions(fs::Permissions::from_mode(0o600))?;
            }
            let result = (|| {
                file.write_all(after.as_bytes())?;
                crate::review::storage::sync(&file)?;
                if read_with(root, &f.path, legacy)? != current {
                    return Err(Error::Invalid(
                        "integration file changed during publication",
                    ));
                }
                crate::review::storage::replace(&tmp, &path)?;
                Ok::<(), Error>(())
            })();
            drop(file);
            if result.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            result?;
        } else {
            if read_with(root, &f.path, legacy)? != current {
                return Err(Error::Invalid("integration file changed during removal"));
            }
            fs::remove_file(&path)?;
        }
        #[cfg(unix)]
        crate::review::storage::sync(&fs::File::open(parent)?)?;
    }
    Ok(())
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_permissions::{
        constants::{SeObjectType, SecurityInformation},
        wrappers,
    };

    /// The access list alone: Windows can also report the owner, and may mark a
    /// copied list as auto-inherited, which grants nothing.
    fn dacl(path: &Path) -> String {
        let file = fs::OpenOptions::new()
            .read(true)
            .access_mode(0x0002_0080)
            .custom_flags(0x0020_0000)
            .open(path)
            .expect("open settings security descriptor");
        let descriptor = wrappers::GetSecurityInfo(
            &file,
            SeObjectType::SE_FILE_OBJECT,
            SecurityInformation::Dacl,
        )
        .expect("read settings DACL");
        let sddl = descriptor.as_sddl().expect("encode settings DACL");
        let sddl = sddl.to_str().expect("text settings DACL");
        let start = sddl.find("D:").expect("settings DACL");
        sddl[start..].replacen("AI(", "(", 1)
    }

    #[test]
    fn windows_settings_replacements_preserve_private_and_inherited_permissions() {
        let root = assert_fs::TempDir::new().unwrap();
        let target = root.path().join("settings.json");
        for private in [false, true] {
            fs::write(&target, "Acme").unwrap();
            if private {
                crate::windows_security::make_private(&target).unwrap();
            }
            let temporary = root.path().join("replacement");
            drop(create_like(&temporary, &target).unwrap());
            assert_eq!(dacl(&target), dacl(&temporary));
            fs::remove_file(temporary).unwrap();
        }
    }

    #[test]
    fn windows_settings_reads_refuse_hard_link_aliases() {
        let root = assert_fs::TempDir::new().unwrap();
        fs::create_dir(root.path().join(".claude")).unwrap();
        let target = root.path().join(".claude/settings.local.json");
        fs::write(&target, "{}").unwrap();
        assert_eq!(
            read(root.path(), ".claude/settings.local.json")
                .unwrap()
                .as_deref(),
            Some("{}")
        );
        let alias = root.path().join("alias");
        fs::hard_link(&target, &alias).unwrap();
        assert!(read(root.path(), ".claude/settings.local.json").is_err());
        fs::remove_file(alias).unwrap();
        assert!(read(root.path(), ".claude/settings.local.json").is_ok());
    }
}
