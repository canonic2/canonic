//! Project writes made by the default Supabase migration creation command.
use super::{Descendants, Observer, Target, Targets};
use crate::policy::resolution::normalized::Input;
use std::{
    collections::BTreeSet,
    fs,
    io::{self, ErrorKind, Read},
    path::{Path, PathBuf},
};

const OVERRIDES: [&str; 4] = [
    "SUPABASE_WORKDIR",
    "SUPABASE_PROFILE",
    "SUPABASE_HOME",
    "BUN_OPTIONS",
];

pub(super) mod test_db;

/// The arguments of a request that runs the Supabase CLI from a standard location.
fn supabase_arguments(observer: &Observer) -> Option<&[String]> {
    let Input::Argv {
        executable,
        arguments,
        ..
    } = &observer.input
    else {
        return None;
    };
    matches!(
        executable.as_str(),
        "supabase" | "/usr/bin/supabase" | "/usr/local/bin/supabase" | "/opt/homebrew/bin/supabase"
    )
    .then_some(arguments.as_slice())
}

pub(super) fn migration_new(observer: &Observer, stable: bool) -> Option<Targets> {
    let [migration, new, slug] = supabase_arguments(observer)? else {
        return None;
    };
    if migration != "migration" || new != "new" {
        return None;
    }
    if !stable || !valid_slug(slug) || !default_environment(observer, &[]) {
        return Some(Targets::default());
    }
    Some(destinations(observer, slug).unwrap_or_default())
}

fn default_environment(observer: &Observer, overrides: &[&str]) -> bool {
    observer
        .working_files
        .as_ref()
        .and_then(|scope| scope.nonempty_environment.as_deref())
        .is_some_and(|environment| {
            !environment.iter().any(|name| {
                OVERRIDES
                    .iter()
                    .chain(overrides)
                    .any(|key| name == *key || (cfg!(windows) && name.eq_ignore_ascii_case(key)))
            })
        })
}

fn valid_slug(slug: &str) -> bool {
    let mut bytes = slug.bytes();
    bytes
        .next()
        .is_some_and(|first| first.is_ascii_alphanumeric())
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn destinations(observer: &Observer, slug: &str) -> Option<Targets> {
    let cwd = observer.observed(&observer.cwd, true)?;
    let project = observer.observed(&observer.project, true)?;
    if !cwd.starts_with(&project) {
        return None;
    }
    let workdir = default_workdir(&cwd, &project)?;
    let supabase = observer.observed(&workdir.join("supabase"), true)?;
    if !supabase.starts_with(&project) {
        return None;
    }
    let directory = observer.observed(&supabase.join("migrations"), true)?;
    // The Go CLI also refreshes its project-local version cache.
    let cache_entry = supabase.join(".temp/cli-latest");
    let cache = observer.observed(&cache_entry, true)?;
    if !directory.starts_with(&project)
        || !cache.starts_with(&project)
        || !default_configuration(&cwd, &supabase, &[]).ok()?
    {
        return None;
    }
    existing_output(&cache_entry).ok()?;
    let protected = super::protected_roots(observer.working_files.as_ref());
    if protected.iter().any(|path| {
        let path = if path.is_absolute() {
            path.clone()
        } else {
            project.join(path)
        };
        directory.starts_with(&path) || path.starts_with(&directory) || cache.starts_with(&path)
    }) {
        return None;
    }

    let mut items = vec![
        write_target(directory.clone(), true),
        write_target(cache, false),
    ];
    add_existing_destinations(&directory, slug, &mut items).ok()?;
    Some(Targets {
        items,
        complete: true,
        ..Targets::default()
    })
}

fn default_configuration(cwd: &Path, supabase: &Path, overrides: &[&str]) -> io::Result<bool> {
    if plain_file(&cwd.join("bunfig.toml"))? {
        return Ok(false);
    }
    // Supabase's standalone Bun build can load dotenv before it reads
    // process.env. The CLI also has project-level dotenv files.
    for path in [
        cwd.join(".env"),
        cwd.join(".env.local"),
        cwd.join(".env.development"),
        cwd.join(".env.production"),
        cwd.join(".env.test"),
        supabase.join(".env"),
        supabase.join(".env.local"),
    ] {
        if !plain_file(&path)? {
            continue;
        }
        let bytes = bounded_file(&path)?;
        if OVERRIDES.iter().chain(overrides).any(|name| {
            bytes.windows(name.len()).any(|part| {
                part == name.as_bytes()
                    || (cfg!(windows) && part.eq_ignore_ascii_case(name.as_bytes()))
            })
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn bounded_file(path: &Path) -> io::Result<Vec<u8>> {
    const MAX_BYTES: usize = 64 * 1024;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

// By default Supabase searches upward for the nearest configuration. Current
// clients also recognize JSON/JSONC, while older clients recognize only TOML.
// Require both searches to agree on a project in the approved checkout.
fn default_workdir<'a>(cwd: &'a Path, project: &Path) -> Option<&'a Path> {
    let mut current = None;
    for directory in cwd.ancestors().take(64) {
        let config = directory.join("supabase");
        if plain_file(&config.join("config.toml")).ok()? {
            return (directory.starts_with(project)
                && current.is_none_or(|root| root == directory))
            .then_some(directory);
        }
        if current.is_none()
            && (plain_file(&config.join("config.json")).ok()?
                || plain_file(&config.join("config.jsonc")).ok()?)
        {
            current = Some(directory);
        }
        if directory.parent().is_none() {
            // An older CLI with no TOML marker uses the invocation directory.
            return current.is_none_or(|root| root == cwd).then_some(cwd);
        }
    }
    None
}

fn plain_file(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => Ok(true),
        Ok(_) => Err(ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

// Supabase chooses its UTC timestamp at execution time and truncates an existing
// migration with the same name. Check every existing possible timestamp for this
// slug using the exact CLI spelling so the filesystem handles name aliases.
fn add_existing_destinations(
    directory: &Path,
    slug: &str,
    targets: &mut Vec<Target>,
) -> io::Result<()> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    let mut timestamps = BTreeSet::new();
    for (index, entry) in entries.enumerate() {
        if index >= 4096 {
            return Err(ErrorKind::InvalidData.into());
        }
        let name = entry?.file_name();
        let Some(timestamp) = name.as_encoded_bytes().get(..14) else {
            continue;
        };
        if !timestamp.iter().all(u8::is_ascii_digit) {
            continue;
        }
        let timestamp = std::str::from_utf8(timestamp).expect("ASCII digits");
        if timestamps.insert(timestamp.to_owned()) {
            let path = directory.join(format!("{timestamp}_{slug}.sql"));
            if existing_output(&path)? {
                targets.push(write_target(path, false));
            }
        }
    }
    Ok(())
}

fn existing_output(path: &Path) -> io::Result<bool> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Err(ErrorKind::InvalidData.into()),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let ordinary = {
        use std::os::unix::fs::MetadataExt;
        metadata.nlink() == 1
    };
    #[cfg(windows)]
    let ordinary = {
        use std::os::windows::fs::MetadataExt;
        // Reparse points can redirect an open even when reported as files.
        metadata.file_attributes() & 0x400 == 0 && super::windows::single_link(path)?
    };
    #[cfg(not(any(unix, windows)))]
    let ordinary = false;
    if ordinary {
        Ok(true)
    } else {
        Err(ErrorKind::InvalidData.into())
    }
}

fn write_target(path: PathBuf, recursive: bool) -> Target {
    Target {
        action: "write",
        role: "destination",
        path,
        recursive,
        descendants: Descendants::All,
        follow: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (assert_fs::TempDir, PathBuf) {
        let temp = assert_fs::TempDir::new().unwrap();
        let project = temp.path().canonicalize().unwrap();
        fs::create_dir_all(project.join("supabase/migrations")).unwrap();
        fs::write(project.join("supabase/config.toml"), "project_id='acme'").unwrap();
        (temp, project)
    }

    fn migration(
        project: &Path,
        cwd: &Path,
        slug: &str,
        overrides: &[&str],
        protected: Vec<PathBuf>,
    ) -> Targets {
        let mut scope = crate::location::WorkingFiles {
            protected,
            ..Default::default()
        };
        scope.observe_environment(overrides.iter().map(|name| (*name).into()));
        let input = Input::Argv {
            executable: "supabase".into(),
            arguments: vec!["migration".into(), "new".into(), slug.into()],
            original_input: serde_json::json!({}),
        };
        let observer = Observer::new(
            &input,
            project.to_str().unwrap(),
            cwd.to_str().unwrap(),
            None,
        )
        .with_working_files(Some(&scope));
        migration_new(&observer, true).unwrap()
    }

    #[test]
    fn supabase_migration_targets_include_version_cache_and_matching_existing_file() {
        let (_temp, project) = fixture();
        let directory = project.join("supabase/migrations");
        let existing = directory.join("20260102123456_add_index.sql");
        fs::write(&existing, "").unwrap();
        fs::write(directory.join("20260102123456_other.sql"), "").unwrap();
        let targets = migration(&project, &project, "add_index", &[], vec![]);
        assert!(targets.complete);
        assert_eq!(
            targets
                .items
                .iter()
                .map(|item| (item.action, item.path.as_path(), item.recursive))
                .collect::<Vec<_>>(),
            [
                ("write", directory.as_path(), true),
                (
                    "write",
                    project.join("supabase/.temp/cli-latest").as_path(),
                    false
                ),
                ("write", existing.as_path(), false)
            ]
        );
    }

    #[test]
    fn supabase_migration_refuses_invalid_or_overridden_targets() {
        let (_temp, project) = fixture();
        for slug in ["", "../escape", "with spaces", "-option"] {
            assert!(
                !migration(&project, &project, slug, &[], vec![]).complete,
                "{slug}"
            );
        }
        assert!(!migration(&project, &project, "acme", &["SUPABASE_WORKDIR"], vec![]).complete);
        assert!(
            !migration(
                &project,
                &project,
                "acme",
                &[],
                vec![project.join("supabase/migrations/protected.sql")]
            )
            .complete
        );
        fs::write(project.join(".env"), "SUPABASE_WORKDIR=/outside\n").unwrap();
        assert!(!migration(&project, &project, "acme", &[], vec![]).complete);
        fs::remove_file(project.join(".env")).unwrap();
        let nested = project.join("nested");
        fs::create_dir_all(nested.join("supabase")).unwrap();
        fs::write(nested.join("supabase/config.json"), "{}").unwrap();
        assert!(!migration(&project, &nested, "acme", &[], vec![]).complete);
    }

    #[cfg(unix)]
    #[test]
    fn supabase_migration_refuses_linked_destinations() {
        let (_temp, project) = fixture();
        let target = project.join("original");
        fs::write(&target, "").unwrap();
        let output = project.join("supabase/migrations/20260102123456_acme.sql");
        fs::hard_link(&target, &output).unwrap();
        assert!(!migration(&project, &project, "acme", &[], vec![]).complete);
        fs::remove_file(&output).unwrap();
        std::os::unix::fs::symlink(&target, &output).unwrap();
        assert!(!migration(&project, &project, "acme", &[], vec![]).complete);
    }
}
