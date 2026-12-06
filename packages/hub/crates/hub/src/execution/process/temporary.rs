//! Short macOS paths for Unix sockets, backed by private generation storage.

#[cfg(target_os = "macos")]
use crate::workspaces::Result;
use std::path::Path;
#[cfg(unix)]
use std::path::PathBuf;

/// The path commands see: the short alias on macOS, otherwise the storage itself.
#[cfg(unix)]
pub(crate) fn path(generation: &Path) -> PathBuf {
    #[cfg(target_os = "macos")]
    if let Some(alias) = alias(generation) {
        return alias;
    }
    storage(generation)
}

/// The generation's private temporary storage, which sandboxes grant and the alias names.
#[cfg(unix)]
pub(crate) fn storage(generation: &Path) -> PathBuf {
    generation.join(".tmp")
}

#[cfg(target_os = "macos")]
const SYSTEM_TEMP: &str = "/private/tmp";

#[cfg(target_os = "macos")]
fn alias(generation: &Path) -> Option<PathBuf> {
    let id = generation.file_name()?.to_str()?;
    crate::workspaces::model::valid_id(id)
        .then(|| Path::new(SYSTEM_TEMP).join(format!("hub-{id}")).join("tmp"))
}

#[cfg(target_os = "macos")]
pub(crate) fn prepare(generation: &Path, plan: &super::model::Plan) -> Result<()> {
    if let Some(alias) = alias(generation)
        && plan
            .services
            .values()
            .any(|service| uses(&alias, &service.command))
    {
        return create_alias(&alias, &storage(generation));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn verify(generation: &Path, command: &super::model::Command) -> Result<()> {
    if let Some(alias) = alias(generation)
        && uses(&alias, command)
    {
        check_parent(&alias)?;
        if !links_to(&alias, &storage(generation), |path| {
            std::fs::read_link(path)
        })? {
            return Err(alias_error(
                "short generation temporary path is missing or replaced",
            ));
        }
    }
    Ok(())
}

/// A temporary link holds no process. Report cleanup failures independently
/// of the generation's verified result.
pub(crate) fn retire(plan: &Path) {
    #[cfg(target_os = "macos")]
    if let Some(generation) = plan.parent()
        && let Some(alias) = alias(generation)
        && let Err(error) = retire_alias(&alias, &storage(generation), |path| {
            std::fs::read_link(path)
        })
    {
        eprintln!(
            "hub manager: retire temporary path {}: {error}",
            alias.display()
        );
    }
    #[cfg(not(target_os = "macos"))]
    let _ = plan;
}

#[cfg(target_os = "macos")]
fn retire_alias(
    alias: &Path,
    target: &Path,
    read_link: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Result<()> {
    if private_parent(alias)? && links_to(alias, target, read_link)? {
        missing_ok(std::fs::remove_file(alias))?;
        missing_ok(std::fs::remove_dir(
            alias.parent().expect("temporary alias parent"),
        ))?;
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn missing_ok(result: std::io::Result<()>) -> std::io::Result<()> {
    match result {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
#[cfg(target_os = "macos")]
fn uses(alias: &Path, command: &super::model::Command) -> bool {
    command
        .environment
        .get("TMPDIR")
        .is_some_and(|value| Path::new(value) == alias)
}

#[cfg(target_os = "macos")]
fn check_parent(alias: &Path) -> Result<()> {
    if private_parent(alias)? {
        Ok(())
    } else {
        Err(alias_error(
            "the Hub temporary directory must be owner-private",
        ))
    }
}

#[cfg(target_os = "macos")]
fn private_parent(alias: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let parent = alias.parent().expect("temporary alias parent");
    match std::fs::symlink_metadata(parent) {
        Ok(metadata) => Ok(metadata.is_dir()
            && metadata.uid() == nix::unistd::geteuid().as_raw()
            && metadata.mode() & 0o777 == 0o700),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
fn create_alias(alias: &Path, target: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let parent = alias.parent().expect("temporary alias parent");
    let metadata = std::fs::symlink_metadata(SYSTEM_TEMP)?;
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o1000 == 0 {
        return Err(alias_error(
            "the system temporary directory must be root-owned and sticky",
        ));
    }
    std::fs::DirBuilder::new().mode(0o700).create(parent)?;
    if let Err(error) = check_parent(alias).and_then(|()| {
        std::os::unix::fs::symlink(target, alias)
            .map_err(|_| alias_error("could not create the short generation temporary path"))
    }) {
        if let Err(cleanup) = missing_ok(std::fs::remove_dir(parent)) {
            eprintln!(
                "hub manager: retire temporary directory {}: {cleanup}",
                parent.display()
            );
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn links_to(
    alias: &Path,
    target: &Path,
    read_link: impl FnOnce(&Path) -> std::io::Result<PathBuf>,
) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let result = std::fs::symlink_metadata(alias).and_then(|metadata| {
        if metadata.is_symlink() && metadata.uid() == nix::unistd::geteuid().as_raw() {
            read_link(alias).map(|path| path == target)
        } else {
            Ok(false)
        }
    });
    match result {
        Ok(matches) => Ok(matches),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "macos")]
fn alias_error(message: &str) -> crate::workspaces::Error {
    crate::workspaces::Error::new("runtime_temporary_path", message)
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn occupied_namespace_does_not_block_another_generation() {
        let fixture = tempfile::tempdir().unwrap();
        let generation_alias = |id: &str| {
            let alias = alias(Path::new(id)).unwrap();
            fixture
                .path()
                .join(alias.strip_prefix(SYSTEM_TEMP).unwrap())
        };
        let occupied = generation_alias("00000000000000000000000000000001");
        let foreign = occupied.parent().unwrap();
        fs::create_dir(foreign).unwrap();
        fs::write(foreign.join("sentinel"), "occupied").unwrap();
        let target = fixture.path().join(".tmp");
        fs::create_dir(&target).unwrap();

        assert!(create_alias(&occupied, &target).is_err());
        let available = generation_alias("00000000000000000000000000000002");
        create_alias(&available, &target).unwrap();
        assert_eq!(fs::read_link(&available).unwrap(), target);
        retire_alias(&available, &target, |path| fs::read_link(path)).unwrap();
        assert!(!available.parent().unwrap().exists());
        assert_eq!(
            fs::read_to_string(foreign.join("sentinel")).unwrap(),
            "occupied"
        );
    }

    #[test]
    fn link_removed_after_metadata_is_already_retired() {
        let fixture = tempfile::tempdir().unwrap();
        let alias = fixture.path().join("private").join("tmp");
        let target = fixture.path().join(".tmp");
        create_alias(&alias, &target).unwrap();

        retire_alias(&alias, &target, |path| {
            fs::remove_file(path)?;
            fs::read_link(path)
        })
        .unwrap();
        retire_alias(&alias, &target, |_| panic!("retired link must not be read")).unwrap();
    }
}
