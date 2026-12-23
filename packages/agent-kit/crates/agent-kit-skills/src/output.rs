//! Portable bundle paths and collision checks for rendered files.
use crate::{Result, invalid};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    pub bytes: Vec<u8>,
    pub execute_bits: u32,
}

/// Validate a relative skill file path.
///
/// # Errors
/// Returns an error for an empty, nonportable or escaping path.
pub fn safe_path(path: &str) -> Result<()> {
    if path.is_empty()
        || path.contains('\\')
        || path.contains(':')
        || path.contains(['<', '>', '"', '|', '?', '*'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|p| p.is_empty() || p.ends_with('.') || p.ends_with(' '))
        || !Path::new(path)
            .components()
            .all(|p| matches!(p, Component::Normal(_)))
    {
        return Err(invalid(
            "bundle",
            "path",
            "expected a normalized bundle-relative path",
        ));
    }
    for part in path.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        {
            return Err(invalid("bundle", "path", "reserved native path"));
        }
    }
    Ok(())
}

pub fn path_key(path: &str) -> String {
    path.nfc()
        .flat_map(char::to_uppercase)
        .collect::<String>()
        .nfc()
        .collect()
}

#[derive(Default)]
pub struct Output {
    pub files: BTreeMap<String, File>,
    paths: BTreeSet<String>,
}

impl Output {
    pub(super) fn remove(&mut self, path: &str) {
        self.files.remove(path);
        self.paths.remove(&path_key(path));
    }
}

/// Add a file to the rendered skill.
///
/// # Errors
/// Returns an error on an unsafe path or a collision with another file.
pub fn insert(output: &mut Output, path: &str, file: File, id: &str) -> Result<()> {
    safe_path(path)?;
    let normalized = path_key(path);
    if normalized
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext == "TFTPL")
        || normalized == "SKILL.YML"
        || normalized.starts_with("CUSTOM/")
        || normalized
            .split('/')
            .any(|p| p.starts_with('.') || p == "AGENTS.MD" || p == "CLAUDE.MD")
    {
        return Err(invalid(id, path, "reserved native output path"));
    }
    let prefix = format!("{normalized}/");
    let mut parent = normalized.as_str();
    let mut ancestor = false;
    while let Some((path, _)) = parent.rsplit_once('/') {
        ancestor |= output.paths.contains(path);
        parent = path;
    }
    if ancestor
        || output.paths.contains(&normalized)
        || output
            .paths
            .range(prefix.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&prefix))
    {
        return Err(invalid(
            id,
            path,
            "duplicate, nonportable or overlapping native output path",
        ));
    }
    output.paths.insert(normalized);
    output.files.insert(path.to_owned(), file);
    Ok(())
}
