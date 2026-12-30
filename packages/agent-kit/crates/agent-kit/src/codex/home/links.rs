use super::{BTreeMap, Overlay, Path, Result, Share, conflict, fs, storage};
use std::{collections::BTreeSet, fs::Metadata, io::ErrorKind};

const MAINTENANCE: &str = ".sqlite-maintenance.lock";

fn private(name: &str) -> bool {
    matches!(name, "auth.json" | "auth.lock")
        || name.starts_with("models_cache.")
            && Path::new(name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
}

fn reserved(name: &str) -> bool {
    private(name)
        || matches!(name, "log" | "memories" | "tmp" | ".ds_store" | MAINTENANCE)
        || [".sqlite", ".sqlite-wal", ".sqlite-shm", ".sqlite-journal"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

type Plan<'a> = BTreeMap<&'a str, Share<'a>>;

pub(super) fn selection<'a>(entries: &[Share<'a>]) -> Result<Plan<'a>> {
    if entries.len() > 256 {
        return Err(conflict());
    }
    let mut names = BTreeSet::new();
    let mut plan = Plan::new();
    for &entry in entries {
        let name = match entry {
            Share::File(name) | Share::Directory(name) => {
                if name.is_empty()
                    || name.len() > 255
                    || name.ends_with('.')
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                    || reserved(&name.to_ascii_lowercase())
                {
                    return Err(conflict());
                }
                name
            }
            Share::MaintenanceLock => MAINTENANCE,
        };
        if !names.insert(name.to_ascii_lowercase()) {
            return Err(conflict());
        }
        plan.insert(name, entry);
    }
    Ok(plan)
}

fn metadata(path: &Path) -> Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => Ok(Some(info)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn regular(info: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if info.nlink() != 1 {
            return false;
        }
    }
    info.is_file()
}

// Inspect names and metadata only. A second setup must not silently retain
// links omitted from the new plan, including private state from older layouts.
fn check_account(overlay: &Overlay, plan: &Plan<'_>) -> Result<()> {
    for (index, entry) in fs::read_dir(&overlay.account)?.enumerate() {
        if index >= 4096 {
            return Err(conflict());
        }
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(conflict)?;
        let info = fs::symlink_metadata(entry.path())?;
        if info.is_symlink() && !plan.contains_key(name)
            || private(&name.to_ascii_lowercase()) && !regular(&info)
        {
            return Err(conflict());
        }
    }
    Ok(())
}

fn check_source(path: &Path, entry: Share<'_>) -> Result<()> {
    let info = metadata(path)?;
    let accepted = match entry {
        Share::Directory(_) => info.as_ref().is_none_or(Metadata::is_dir),
        Share::File(_) => info.as_ref().is_some_and(regular),
        Share::MaintenanceLock => info.as_ref().is_none_or(regular),
    };
    if !accepted {
        return Err(conflict());
    }
    Ok(())
}

pub(super) fn install(overlay: &Overlay, plan: &Plan<'_>) -> Result<()> {
    check_account(overlay, plan)?;
    let mut missing = Vec::new();
    for (&name, &entry) in plan {
        let target = overlay.shared.join(name);
        let link = overlay.account.join(name);
        check_source(&target, entry)?;
        let directory = matches!(entry, Share::Directory(_));
        if let Some(info) = metadata(&link)? {
            if !info.is_symlink() || fs::read_link(&link)? != target {
                return Err(conflict());
            }
        } else {
            missing.push((target, link, directory));
        }
    }
    // Validate all existing entries before publishing the first new link.
    for (&name, entry) in plan {
        if matches!(entry, Share::Directory(_)) {
            storage::directory(&overlay.shared.join(name), true).map_err(|_| conflict())?;
        }
    }
    for (target, link, directory) in missing {
        publish(&target, &link, directory)?;
    }
    Ok(())
}

#[cfg(unix)]
fn publish(target: &Path, link: &Path, _directory: bool) -> Result<()> {
    std::os::unix::fs::symlink(target, link)?;
    Ok(())
}

#[cfg(windows)]
fn publish(target: &Path, link: &Path, directory: bool) -> Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    if directory {
        symlink_dir(target, link)?;
    } else {
        symlink_file(target, link)?;
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn publish(_target: &Path, _link: &Path, _directory: bool) -> Result<()> {
    Err(conflict())
}
