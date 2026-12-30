//! Host-selected administrator settings. Only supply trusted paths and readers.
use super::{Candidate, Invalid, LIMIT, Layer, Source, document};
use std::path::Path;

pub const LINUX_SYSTEM: &str = "/etc/opencode";
pub const MACOS_SYSTEM: &str = "/Library/Application Support/opencode";
pub const MACOS_PREFERENCES: &str = "/Library/Managed Preferences";
pub const DOMAIN: &str = "ai.opencode.managed.plist";
pub const REGISTRY_KEY: &str = r"HKLM\SOFTWARE\Policies\opencode";
pub const REGISTRY_VALUE: &str = "Config";

/// Use the host's verified `ProgramData` directory. The result also locates
/// machine-wide agent, skill, command and plugin definitions.
///
/// # Errors
/// Refuses relative paths and parent traversals.
pub fn windows_system(program_data: &Path) -> Result<Candidate, Invalid> {
    super::root(program_data)?;
    Ok(Candidate {
        source: Source::System,
        directory: program_data.join("opencode"),
    })
}

fn managed(text: &str) -> Result<Layer, Invalid> {
    if text.len() as u64 > LIMIT {
        return Err(Invalid);
    }
    Ok(Layer {
        source: Source::Managed,
        settings: document::parse_json_object(text).map_err(|_| Invalid)?,
        delivery: None,
    })
}

/// Choose the user's macOS profile when present. The reader returns a
/// converted property list as JSON or None for a genuinely absent file.
///
/// # Errors
/// Refuses unsafe paths, invalid settings and read errors. An invalid user
/// profile never causes fallback to a different policy.
pub fn preferences(
    directory: &Path,
    user: Option<&str>,
    mut read: impl FnMut(&Path) -> Result<Option<String>, Invalid>,
) -> Result<Option<Layer>, Invalid> {
    super::root(directory)?;
    if let Some(user) = user {
        if matches!(user, "" | "." | "..")
            || user.contains(['/', '\\', ':'])
            || user.chars().any(char::is_control)
        {
            return Err(Invalid);
        }
        if let Some(text) = read(&directory.join(user).join(DOMAIN))? {
            return managed(&text).map(Some);
        }
    }
    read(&directory.join(DOMAIN))?
        .as_deref()
        .map(managed)
        .transpose()
}

/// Read a trusted Windows machine policy through a host registry adapter.
/// Return only `REG_SZ` code units with or without a terminal NUL. Return
/// None only if the named value is absent.
///
/// # Errors
/// Refuses lookup failures, malformed UTF-16, embedded NULs and invalid JSON.
pub fn registry(
    read: impl FnOnce(&str, &str) -> Result<Option<Vec<u16>>, Invalid>,
) -> Result<Option<Layer>, Invalid> {
    let Some(units) = read(REGISTRY_KEY, REGISTRY_VALUE)? else {
        return Ok(None);
    };
    let text = units.strip_suffix(&[0]).unwrap_or(&units);
    if text.len() as u64 > LIMIT || text.contains(&0) {
        return Err(Invalid);
    }
    managed(&String::from_utf16(text).map_err(|_| Invalid)?).map(Some)
}

/// Read one managed property list with the system converter. Pass this as
/// the reader to preferences on macOS. No preferences are read implicitly.
///
/// # Errors
/// Refuses links, oversized files and failed or invalid conversions.
#[cfg(target_os = "macos")]
pub fn plist(path: &Path) -> Result<Option<String>, Invalid> {
    use std::{
        io::{Read, Seek, Write},
        process::{Command, Stdio},
    };
    let Some((bytes, _)) = crate::storage::read_file(path).map_err(|_| Invalid)? else {
        return Ok(None);
    };
    let mut input = tempfile::tempfile().map_err(|_| Invalid)?;
    input.write_all(&bytes).map_err(|_| Invalid)?;
    input.rewind().map_err(|_| Invalid)?;
    let mut child = Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-", "-"])
        .env_clear()
        .stdin(input)
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| Invalid)?;
    let mut output = String::new();
    let read = child
        .stdout
        .take()
        .and_then(|pipe| pipe.take(LIMIT + 1).read_to_string(&mut output).ok());
    let valid = read.is_some_and(|n| n as u64 <= LIMIT);
    if !valid {
        let _ = child.kill();
    }
    if !child.wait().map_err(|_| Invalid)?.success() || !valid {
        return Err(Invalid);
    }
    Ok(Some(output))
}
