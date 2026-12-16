use super::{CONFIG_LIMIT, Git, providers::VALUE_LIMIT};
use crate::features::configuration::variable_name;
use crate::workspaces::model::{Error, Result};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    io::Read,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

pub(super) fn value(
    cache: &mut BTreeMap<PathBuf, BTreeMap<String, String>>,
    root: &Path,
    relative: &str,
    key: &str,
) -> Result<String> {
    let entries = match cache.entry(root.join(relative)) {
        Entry::Occupied(entry) => entry.into_mut(),
        Entry::Vacant(entry) => {
            let entries = read(root, relative, entry.key())?;
            entry.insert(entries)
        }
    };
    entries.get(key).cloned().ok_or_else(|| {
        Error::new(
            "secret_missing",
            format!("declared key is missing from dotenv file {relative}"),
        )
    })
}

fn read(root: &Path, relative: &str, path: &Path) -> Result<BTreeMap<String, String>> {
    let raw = contents(root, relative, path)?;
    if !ignored(root, relative) {
        return Err(Error::new(
            "secret_source",
            format!("dotenv file {relative} must be ignored and untracked in this checkout"),
        ));
    }
    parse(std::str::from_utf8(&raw).expect("validated UTF-8"))
}

#[cfg(unix)]
pub(crate) fn environment(root: &Path, relative: &str) -> Result<BTreeMap<String, String>> {
    read(root, relative, &root.join(relative))
}

pub(crate) fn contents(root: &Path, relative: &str, path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let file = open(root, path).map_err(|_| {
        Error::new(
            "secret_missing",
            format!("expected a readable regular dotenv file at {relative}"),
        )
    })?;
    let mut raw = Zeroizing::new(Vec::new());
    file.take((CONFIG_LIMIT + 1) as u64).read_to_end(&mut raw)?;
    if raw.len() > CONFIG_LIMIT {
        return Err(Error::new(
            "secret_source",
            format!("dotenv file {relative} exceeds 1 MiB"),
        ));
    }
    std::str::from_utf8(&raw).map_err(|_| {
        Error::new(
            "secret_source",
            format!("dotenv file {relative} must be UTF-8"),
        )
    })?;
    Ok(raw)
}

#[cfg(unix)]
fn open(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
    use rustix::fs::{Mode, OFlags, open, openat};

    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut directory = open(root, flags | OFlags::DIRECTORY, Mode::empty())?;
    let relative = path.strip_prefix(root).expect("dotenv path is relative");
    for component in relative.parent().expect("dotenv path has a parent") {
        directory = openat(
            directory,
            component,
            flags | OFlags::DIRECTORY,
            Mode::empty(),
        )?;
    }
    let file = std::fs::File::from(openat(
        directory,
        relative.file_name().expect("dotenv path names a file"),
        flags | OFlags::NONBLOCK,
        Mode::empty(),
    )?);
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("dotenv input is not a regular file"));
    }
    Ok(file)
}

#[cfg(not(unix))]
fn open(_root: &Path, path: &Path) -> Result<std::fs::File> {
    let parent = path.parent().expect("dotenv path has a parent");
    if parent.canonicalize()? != parent {
        return Err(Error::new(
            "secret_source",
            "dotenv parent resolves through a symlink",
        ));
    }
    super::open_regular(path)
}

pub(crate) fn ignored(root: &Path, path: &str) -> bool {
    ignored_paths(root, &[path]).contains(path)
}

/// The `paths`, relative to `root`, that Git or Gate ignores there, asked in
/// one call. Tracked files are never ignored, and a folder that isn't the top
/// of a work tree ignores nothing.
pub(crate) fn ignored_paths(root: &Path, paths: &[&str]) -> BTreeSet<String> {
    let _ignored = crate::interface::trace::span("checkout.check_ignore");
    if paths.is_empty() {
        return BTreeSet::new();
    }
    if root.join("gate.yml").is_file() && root.join(".gate").is_dir() {
        let owned: Vec<String> = paths.iter().map(|path| (*path).to_owned()).collect();
        return crate::checkout::gate::ignored_paths(root, &owned, root).unwrap_or_default();
    }
    Git::installed()
        .and_then(|git| {
            // Git prints the top without symlinks; `root` may go through one.
            let top = git
                .text(root, &["rev-parse", "--show-toplevel"])
                .ok()
                .and_then(|top| std::fs::canonicalize(top).ok());
            if top.is_none() || top != std::fs::canonicalize(root).ok() {
                return Ok(Vec::new());
            }
            git.check_ignore(root, paths)
        })
        .map_or_else(
            |_| BTreeSet::new(),
            |bytes| {
                bytes
                    .split(|byte| *byte == 0)
                    .filter_map(|path| std::str::from_utf8(path).ok())
                    .filter(|path| paths.contains(path))
                    .map(str::to_owned)
                    .collect()
            },
        )
}

pub(super) fn assignment(output: &mut String, key: &str, value: &str) {
    output.push_str(key);
    output.push('=');
    if !value.contains(['\'', '\r', '\n']) {
        output.push('\'');
        output.push_str(value);
        output.push_str("'\n");
        return;
    }
    output.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => output.push_str("\\\\"),
            '"' => output.push_str("\\\""),
            '\n' => output.push_str("\\n"),
            '\r' => output.push_str("\\r"),
            other => output.push(other),
        }
    }
    output.push_str("\"\n");
}

fn parse(text: &str) -> Result<BTreeMap<String, String>> {
    let mut entries = BTreeMap::new();
    for (number, raw) in text.lines().enumerate() {
        let line = raw.trim_start();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || {
            Error::new(
                "secret_dotenv",
                format!("invalid dotenv assignment at line {}", number + 1),
            )
        };
        let line = line.strip_prefix("export ").unwrap_or(line);
        let (key, raw) = line.split_once('=').ok_or_else(invalid)?;
        let key = key.trim();
        if !variable_name(key) || entries.contains_key(key) {
            return Err(invalid());
        }
        let value = literal(raw.trim_start()).ok_or_else(invalid)?;
        if value.len() > VALUE_LIMIT || value.contains('\0') {
            return Err(invalid());
        }
        entries.insert(key.into(), value);
    }
    Ok(entries)
}

fn literal(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let quote = chars.next();
    if !matches!(quote, Some('\'' | '"')) {
        let end = text
            .char_indices()
            .find_map(|(index, ch)| {
                (ch == '#' && (index == 0 || text[..index].ends_with(char::is_whitespace)))
                    .then_some(index)
            })
            .unwrap_or(text.len());
        return Some(text[..end].trim_end().into());
    }
    let mut value = String::new();
    while let Some(ch) = chars.next() {
        if Some(ch) == quote {
            let tail = chars.as_str().trim_start();
            return (tail.is_empty() || tail.starts_with('#')).then_some(value);
        }
        if ch == '\\' && quote == Some('"') {
            let escaped = chars.next()?;
            match escaped {
                'n' => value.push('\n'),
                'r' => value.push('\r'),
                't' => value.push('\t'),
                '"' | '\\' => value.push(escaped),
                _ => {
                    value.push('\\');
                    value.push(escaped);
                }
            }
        } else {
            value.push(ch);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{assignment, parse};

    #[cfg(unix)]
    #[test]
    fn dotenv_never_opens_through_a_symlink_inside_the_project() {
        let fixture = tempfile::tempdir().unwrap();
        let root = fixture.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let outside = fixture.path().join("outside.env");
        std::fs::write(&outside, "KEY=fixture\n").unwrap();
        std::os::unix::fs::symlink(fixture.path(), root.join("linked")).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("linked.env")).unwrap();
        assert!(super::open(&root, &root.join("linked/outside.env")).is_err());
        assert!(super::open(&root, &root.join("linked.env")).is_err());
    }

    #[test]
    fn rendered_assignments_round_trip_through_the_hub_dotenv_reader() {
        for value in ["simple $literal", "quote' and \"quotes\"\n$literal\\", ""] {
            let mut file = String::new();
            assignment(&mut file, "KEY", value);
            assert_eq!(parse(&file).unwrap()["KEY"], value);
        }
    }

    #[test]
    fn dotenv_keeps_literal_dollars_quotes_and_comments() {
        let env = parse("# fixture\nexport KEY=\"$UNCHANGED\\n\\\"x\\\"\" # comment\nVALUE=' a#b '\nURL=a#b # comment\nEMPTY=\n").unwrap();
        assert_eq!(env["KEY"], "$UNCHANGED\n\"x\"");
        assert_eq!(env["VALUE"], " a#b ");
        assert_eq!(env["URL"], "a#b");
        assert_eq!(env["EMPTY"], "");
        assert!(parse("KEY=one\nKEY=two").is_err());
        assert!(parse("KEY='bad").is_err());
    }
}
