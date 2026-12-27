//! Copied dependency folders whose lockfile differs in the new checkout.

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead as _},
    path::Path,
};

/// Folders a package manager installs, and the lockfiles that say what is in them.
const INSTALLED: [(&str, &[&str]); 5] = [
    (
        "node_modules",
        &[
            "package-lock.json",
            "npm-shrinkwrap.json",
            "yarn.lock",
            "pnpm-lock.yaml",
            "bun.lock",
            "bun.lockb",
        ],
    ),
    (".venv", PYTHON),
    ("venv", PYTHON),
    ("vendor", &["composer.lock"]),
    ("Pods", &["Podfile.lock"]),
];

const PYTHON: &[&str] = &["uv.lock", "poetry.lock", "pdm.lock", "Pipfile.lock"];

/// Each of `copied` that needs an install, with the lockfile that shows it:
/// `checkout` has another version than the `source` the folder came from. Both
/// are paths inside the checkout. Folders in one workspace can share a lockfile
/// further up, so the nearest folder that has one decides.
#[must_use]
pub fn outdated<'a>(
    source: &Path,
    checkout: &Path,
    copied: impl Iterator<Item = &'a str>,
) -> BTreeMap<String, String> {
    let mut compared = BTreeMap::new();
    let mut outdated = BTreeMap::new();
    for path in copied {
        let folder = Path::new(path);
        let Some((_, lockfiles)) = INSTALLED
            .iter()
            .find(|(name, _)| folder.file_name().is_some_and(|last| last == *name))
        else {
            continue;
        };
        let nearest = folder
            .ancestors()
            .skip(1)
            .map(|parent| -> Vec<_> {
                lockfiles
                    .iter()
                    .map(|name| parent.join(name))
                    .filter(|lockfile| regular(&checkout.join(lockfile)))
                    .collect()
            })
            .find(|present| !present.is_empty())
            .unwrap_or_default();
        let differing = nearest.into_iter().find(|lockfile| {
            *compared
                .entry(lockfile.clone())
                .or_insert_with(|| differs(source, checkout, lockfile))
        });
        if let Some(lockfile) = differing {
            outdated.insert(path.to_owned(), lockfile.display().to_string());
        }
    }
    outdated
}

fn regular(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|found| found.is_file())
}

/// Whether the source has another version of `lockfile`, or none. One that
/// cannot be read shows nothing.
fn differs(source: &Path, checkout: &Path, lockfile: &Path) -> bool {
    let original = source.join(lockfile);
    match fs::symlink_metadata(&original) {
        Err(error) => error.kind() == io::ErrorKind::NotFound,
        Ok(found) if !found.is_file() => false,
        Ok(_) => same(&original, &checkout.join(lockfile)).is_ok_and(|same| !same),
    }
}

/// Whether two files hold the same bytes, without keeping either in memory.
fn same(left: &Path, right: &Path) -> io::Result<bool> {
    let (left, right) = (fs::File::open(left)?, fs::File::open(right)?);
    if left.metadata()?.len() != right.metadata()?.len() {
        return Ok(false);
    }
    let (mut left, mut right) = (io::BufReader::new(left), io::BufReader::new(right));
    loop {
        let (ours, theirs) = (left.fill_buf()?, right.fill_buf()?);
        let read = ours.len().min(theirs.len());
        if read == 0 {
            return Ok(ours.len() == theirs.len());
        }
        if ours[..read] != theirs[..read] {
            return Ok(false);
        }
        left.consume(read);
        right.consume(read);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use assert_fs::{TempDir, prelude::*};

    fn folders(source: &[(&str, &str)], checkout: &[(&str, &str)]) -> (TempDir, TempDir) {
        let write = |files: &[(&str, &str)]| {
            let folder = TempDir::new().unwrap();
            for (path, text) in files {
                folder.child(path).write_str(text).unwrap();
            }
            folder
        };
        (write(source), write(checkout))
    }

    fn check(folders: &(TempDir, TempDir), copied: &[&str]) -> Vec<(String, String)> {
        outdated(folders.0.path(), folders.1.path(), copied.iter().copied())
            .into_iter()
            .collect()
    }

    fn found(path: &str, lockfile: &str) -> Vec<(String, String)> {
        let lockfile = lockfile.replace('/', std::path::MAIN_SEPARATOR_STR);
        vec![(path.to_owned(), lockfile)]
    }

    #[test]
    fn only_a_folder_installed_from_another_lockfile_needs_an_install() {
        let same = folders(&[("yarn.lock", "one")], &[("yarn.lock", "one")]);
        assert_eq!(check(&same, &["node_modules"]), []);
        let changed = folders(&[("yarn.lock", "one")], &[("yarn.lock", "two")]);
        assert_eq!(
            check(&changed, &["node_modules", "dist", ".env"]),
            found("node_modules", "yarn.lock")
        );
        // A package manager's lockfile the source never had.
        let replaced = folders(&[("yarn.lock", "one")], &[("pnpm-lock.yaml", "one")]);
        assert_eq!(
            check(&replaced, &["node_modules"]),
            found("node_modules", "pnpm-lock.yaml")
        );
        // Without a lockfile in the checkout nothing says what belongs there.
        let absent = folders(&[("yarn.lock", "one")], &[]);
        assert_eq!(check(&absent, &["node_modules"]), []);
    }

    #[test]
    fn the_nearest_lockfile_decides_for_each_folder() {
        let folders = folders(
            &[
                ("pnpm-lock.yaml", "one"),
                ("tools/package-lock.json", "one"),
                ("api/uv.lock", "one"),
            ],
            &[
                ("pnpm-lock.yaml", "two"),
                ("tools/package-lock.json", "one"),
                ("api/uv.lock", "two"),
            ],
        );
        assert_eq!(
            check(
                &folders,
                &[
                    "packages/web/node_modules",
                    "tools/node_modules",
                    "api/.venv"
                ]
            ),
            [
                found("api/.venv", "api/uv.lock"),
                found("packages/web/node_modules", "pnpm-lock.yaml")
            ]
            .concat()
        );
    }
}
