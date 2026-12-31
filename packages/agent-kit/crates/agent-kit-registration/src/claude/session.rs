//! Claude Code conversations: the arguments that name one, and the folder one
//! was started in.
//!
//! Claude Code saves a conversation as `projects/<folder>/<session ID>.jsonl`
//! in its profile. Its entries record the working folder, which the name of
//! the containing folder only approximates.

use super::UserConfigDir;
use serde_json::Value;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::PathBuf,
};

const NEW: &str = "--session-id";
const RESUME: &str = "--resume";
/// How much of a session file is read to find its folder.
const HEAD: u64 = 4 * 1024 * 1024;

/// Whether `id` has the form of a Claude Code session ID, a lowercase UUID.
#[must_use]
pub fn is_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte),
        })
}

/// A host-selected conversation for an interactive Claude Code launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conversation<'a> {
    New(&'a str),
    Resume(&'a str),
}

impl Conversation<'_> {
    /// Launch arguments only for a valid session ID. The host is responsible
    /// for selecting an authorized session in the right profile and folder.
    #[must_use]
    pub fn arguments(self) -> Option<[String; 2]> {
        match self {
            Self::New(id) => is_id(id).then(|| start(id)),
            Self::Resume(id) => is_id(id).then(|| resume(id)),
        }
    }
}

/// The arguments that start a conversation with the ID `id`.
#[must_use]
pub fn start(id: &str) -> [String; 2] {
    [NEW.to_owned(), id.to_owned()]
}

/// The arguments that continue the conversation `id`.
#[must_use]
pub fn resume(id: &str) -> [String; 2] {
    [RESUME.to_owned(), id.to_owned()]
}

/// The session ID a launch with [`start`] or [`resume`] named, or `None` for a
/// launch without one. A prompt after `--` never counts.
#[must_use]
pub fn launched(command: &[String]) -> Option<&str> {
    let mut words = command.iter().take_while(|word| *word != "--");
    words.find(|word| *word == NEW || *word == RESUME)?;
    words.next().map(String::as_str).filter(|id| is_id(id))
}

/// The folders in which the profile's conversation `id` was started: none
/// when nothing was saved for it.
///
/// # Errors
/// Returns an error when the profile's session folders can't be read.
pub fn folders(profile: &UserConfigDir, id: &str) -> io::Result<Vec<PathBuf>> {
    let mut folders = Vec::new();
    for path in files(profile, id)? {
        folders.extend(folder(File::open(path)?));
    }
    Ok(folders)
}

/// The file that holds the profile's conversation `id`, or `None` before
/// Claude Code saves its first turn.
///
/// # Errors
/// Returns an error when the profile's session folders can't be read.
pub fn file(profile: &UserConfigDir, id: &str) -> io::Result<Option<PathBuf>> {
    Ok(files(profile, id)?.into_iter().next())
}

fn files(profile: &UserConfigDir, id: &str) -> io::Result<Vec<PathBuf>> {
    if !is_id(id) {
        return Ok(Vec::new());
    }
    let projects = match profile.settings_dir().join(super::PROJECTS).read_dir() {
        Ok(projects) => projects,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut files = Vec::new();
    for project in projects {
        let path = project?.path().join(format!("{id}.jsonl"));
        // A folder can also hold plain files and other conversations.
        if path.is_file() {
            files.push(path);
        }
    }
    Ok(files)
}

/// The first working folder a session file records.
fn folder(file: impl Read) -> Option<PathBuf> {
    BufReader::new(file.take(HEAD))
        .split(b'\n')
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_slice::<Value>(&line).ok())
        .find_map(|entry| entry["cwd"].as_str().map(PathBuf::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::Path};

    const ID: &str = "0b8f7a52-7c1e-4d0a-9f3b-2f6f0a1c9d11";

    #[test]
    fn a_launch_names_its_session_and_a_prompt_cannot() {
        for arguments in [start(ID), resume(ID)] {
            let mut command = vec!["/usr/bin/env".to_owned(), "claude".to_owned()];
            command.extend(arguments);
            command.extend(["--".to_owned(), "Go".to_owned()]);
            assert_eq!(launched(&command), Some(ID));
        }
        let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        assert_eq!(launched(&words("claude --model=opus -- Go")), None);
        assert_eq!(launched(&words(&format!("claude -- --resume {ID}"))), None);
        assert_eq!(launched(&words("claude --resume")), None);
        assert!(!is_id("../../etc/passwd") && !is_id(&ID.to_uppercase()));
    }

    #[test]
    fn a_session_belongs_to_the_folder_it_records() {
        let temp = tempfile::tempdir().unwrap();
        let profile = UserConfigDir::Override(temp.path().into());
        assert_eq!(folders(&profile, ID).unwrap(), Vec::<PathBuf>::new());
        let project = temp.path().join("projects/-srv-acme-feature");
        fs::create_dir_all(&project).unwrap();
        fs::write(temp.path().join("projects/notes.txt"), "").unwrap();
        assert_eq!(folders(&profile, ID).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(super::file(&profile, ID).unwrap(), None);
        let file = project.join(format!("{ID}.jsonl"));
        // Entries without a folder can come first.
        let saved = [
            json!({"type": "summary"}),
            json!({"type": "user", "cwd": "/srv/acme-feature"}),
            json!({"type": "user", "cwd": "/srv/acme-feature/docs"}),
        ]
        .map(|entry| entry.to_string());
        fs::write(&file, saved.join("\n")).unwrap();
        assert_eq!(
            folders(&profile, ID).unwrap(),
            [Path::new("/srv/acme-feature")]
        );
        // A file that records no folder proves nothing.
        fs::write(&file, &saved[0]).unwrap();
        assert_eq!(folders(&profile, ID).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(super::file(&profile, ID).unwrap(), Some(file));
    }
}
