//! Advisory translation of inline Git diffs. The native Codex tool owns edits.

use super::{Checkpoint, Context, Error};
use crate::review::storage::Store;
use serde_json::{Value, json};
use shield_policy::hub_workspace::{LINK, ManagedRoots};
use std::{collections::HashSet, fs, os::unix::fs::MetadataExt, path::Path};

pub(super) const TOOL: &str = "patch_prepare";
pub(super) const MAX_BYTES: usize = 128 * 1024;

const MAX_FILES: usize = 32;
const MAX_HUNKS: usize = 256;
const MAX_PATH_BYTES: usize = 4096;
const INVALID_PATCH: Error = Error::Invalid("malformed or unsupported Git text diff");
const INVALID_TARGET: Error =
    Error::Invalid("patch checkout must be a verified Hub checkout root of this project");
const INVALID_FILE: Error = Error::Invalid(
    "patch paths must name distinct existing regular files inside the selected checkout without links",
);

pub(super) fn call(
    context: &Context,
    args: &Value,
    checkpoint: Checkpoint<'_>,
) -> Result<Value, Error> {
    super::fields(args, &["patch", "checkout"])?;
    let source = args["patch"].as_str().ok_or(INVALID_PATCH)?;
    let files = parse(source, checkpoint)?;

    let project = Path::new(&context.project_root);
    Store::inspect(project)?.verify_enrollment(context)?;
    let target = match super::text(args, "checkout")? {
        None => project,
        Some(path) => {
            let checkout = Path::new(path);
            if !checkout.is_absolute()
                || !ManagedRoots::new(project)
                    .holding(project, checkout)
                    .any(|verified| verified.as_os_str() == checkout.as_os_str())
            {
                return Err(INVALID_TARGET);
            }
            checkout
        }
    };
    let mut identities = HashSet::new();
    let mut command = String::from("*** Begin Patch\n");
    for file in files {
        checkpoint()?;
        let path = target.join(file.path);
        let metadata = fs::symlink_metadata(&path).map_err(|_| INVALID_FILE)?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || path.canonicalize().map_err(|_| INVALID_FILE)? != path
            || !identities.insert((metadata.dev(), metadata.ino()))
        {
            return Err(INVALID_FILE);
        }
        let path = path
            .to_str()
            .filter(|path| {
                path.len() <= MAX_PATH_BYTES
                    && !path.contains(['\\', ':'])
                    && !path.chars().any(char::is_control)
            })
            .ok_or(INVALID_FILE)?;
        command.push_str("*** Update File: ");
        command.push_str(path);
        command.push('\n');
        for line in file.lines {
            command.push_str(line);
            command.push('\n');
        }
    }
    command.push_str("*** End Patch\n");
    let mut data = json!({"target_root":target,"apply_patch":{"command":command}});
    // The shared envelope redacts secrets. Refuse instead of returning
    // a redacted patch whose contents or grammar have changed.
    if crate::review::model::redact(&mut data) {
        return Err(Error::Invalid(
            "patch preparation would alter the payload during redaction",
        ));
    }
    Ok(data)
}

struct FileUpdate<'a> {
    path: &'a str,
    lines: Vec<&'a str>,
}

fn parse<'a>(source: &'a str, checkpoint: Checkpoint<'_>) -> Result<Vec<FileUpdate<'a>>, Error> {
    if source.len() > MAX_BYTES {
        return Err(Error::Invalid("patch exceeds 128 KiB of UTF-8"));
    }
    if !source.ends_with('\n')
        || source
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t' | '\n'))
    {
        return Err(INVALID_PATCH);
    }
    let mut lines = source.split_terminator('\n').peekable();
    let mut files = Vec::new();
    let mut paths = HashSet::new();
    let mut hunk_count = 0;
    while let Some(header) = lines.next() {
        checkpoint()?;
        let (old, new) = header
            .strip_prefix("diff --git ")
            .and_then(|paths| paths.split_once(' '))
            .ok_or(INVALID_PATCH)?;
        let path = old.strip_prefix("a/").ok_or(INVALID_PATCH)?;
        if files.len() == MAX_FILES
            || new.strip_prefix("b/") != Some(path)
            || !path
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._/".contains(&b))
            || path.split('/').any(|part| matches!(part, "" | "." | ".."))
            || !paths.insert(path)
        {
            return Err(INVALID_PATCH);
        }
        // These files supply the enrollment and Hub provider evidence below.
        // A proposed source file must never double as verification input.
        if registration_evidence(path) {
            return Err(Error::Invalid(
                "patch contains a project or Hub registration path",
            ));
        }
        if let Some(index) = lines.next_if(|line| line.starts_with("index ")) {
            validate_index(index)?;
        }
        if lines.next().and_then(|line| line.strip_prefix("--- ")) != Some(old)
            || lines.next().and_then(|line| line.strip_prefix("+++ ")) != Some(new)
        {
            return Err(INVALID_PATCH);
        }

        let mut update_lines = Vec::new();
        let (mut old_end, mut new_end) = (0, 0);
        while let Some(header) = lines.next_if(|line| line.starts_with("@@ ")) {
            checkpoint()?;
            hunk_count += 1;
            let (old, new) = hunk_ranges(header).ok_or(INVALID_PATCH)?;
            let old_gap = old.start.checked_sub(old_end).ok_or(INVALID_PATCH)?;
            if hunk_count > MAX_HUNKS
                || old.count == 0
                || new.start.checked_sub(new_end) != Some(old_gap)
            {
                return Err(INVALID_PATCH);
            }
            old_end = old.start.checked_add(old.count).ok_or(INVALID_PATCH)?;
            new_end = new.start.checked_add(new.count).ok_or(INVALID_PATCH)?;
            update_lines.push("@@");
            append_hunk_lines(&mut lines, &mut update_lines, old.count, new.count)
                .ok_or(INVALID_PATCH)?;
        }
        if update_lines.is_empty() {
            return Err(INVALID_PATCH);
        }
        files.push(FileUpdate {
            path,
            lines: update_lines,
        });
    }
    Ok(files)
}

fn registration_evidence(path: &str) -> bool {
    let folded = path.to_ascii_lowercase();
    let path = Path::new(&folded);
    folded == LINK
        || folded.split('/').any(|part| part == ".git")
        || crate::layout::state_directories(Path::new(""))
            .iter()
            .any(|directory| path.starts_with(directory))
}

fn validate_index(line: &str) -> Result<(), Error> {
    let mut fields = line.split(' ').skip(1);
    let (old, new) = fields
        .next()
        .and_then(|ids| ids.split_once(".."))
        .ok_or(INVALID_PATCH)?;
    let object_id = |id: &str| {
        (4..=64).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
            && id.bytes().any(|b| b != b'0')
    };
    if object_id(old)
        && object_id(new)
        && matches!(fields.next(), None | Some("100644" | "100755"))
        && fields.next().is_none()
    {
        Ok(())
    } else {
        Err(INVALID_PATCH)
    }
}

struct Range {
    start: u32,
    count: u32,
}

fn hunk_ranges(header: &str) -> Option<(Range, Range)> {
    let (ranges, trailing) = header.strip_prefix("@@ -")?.split_once(" @@")?;
    if !trailing.is_empty() && !trailing.starts_with(' ') {
        return None;
    }
    let (old, new) = ranges.split_once(" +")?;
    Some((range(old)?, range(new)?))
}

fn range(text: &str) -> Option<Range> {
    fn number(text: &str) -> Option<u32> {
        if text.bytes().all(|b| b.is_ascii_digit()) {
            text.parse().ok()
        } else {
            None
        }
    }
    let (start, count) = text.split_once(',').unwrap_or((text, "1"));
    let count = number(count)?;
    // Nonempty ranges are one-based. Empty ranges name the preceding line.
    let start = number(start)?.checked_sub(u32::from(count != 0))?;
    Some(Range { start, count })
}

fn append_hunk_lines<'a>(
    lines: &mut impl Iterator<Item = &'a str>,
    update_lines: &mut Vec<&'a str>,
    mut old: u32,
    mut new: u32,
) -> Option<()> {
    let mut changed = false;
    while old != 0 || new != 0 {
        let line = lines.next()?;
        match line.as_bytes().first()? {
            b' ' => {
                old = old.checked_sub(1)?;
                new = new.checked_sub(1)?;
            }
            b'-' => {
                old = old.checked_sub(1)?;
                changed = true;
            }
            b'+' => {
                new = new.checked_sub(1)?;
                changed = true;
            }
            _ => return None,
        }
        update_lines.push(line);
    }
    changed.then_some(())
}
