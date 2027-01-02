//! The crash, hang and resource reports macOS writes about processes.
use canonic_driver_kit_core::error::{Error, Result};
use serde_json::Value;
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, ErrorKind, Read},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The longest first line to read as a header.
const MAX_HEADER: u64 = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub path: PathBuf,
    /// The process, as the file name gives it.
    pub process: String,
    pub modified: SystemTime,
    pub bytes: u64,
}

impl Report {
    /// Read the summary on the first line of an `.ips` report. It holds
    /// `bug_type`, where `309` is a crash, and usually `app_version`, `bundleID`
    /// and `timestamp`. Other reports have none.
    #[must_use]
    pub fn header(&self) -> Option<Value> {
        let mut line = String::new();
        BufReader::new(File::open(&self.path).ok()?.take(MAX_HEADER))
            .read_line(&mut line)
            .ok()?;
        serde_json::from_str(&line).ok()
    }
}

/// Where macOS keeps reports: first for the current user, then for the system.
/// Other systems have no such folders.
#[must_use]
pub fn folders() -> Vec<PathBuf> {
    const REPORTS: &str = "Library/Logs/DiagnosticReports";
    let mut folders = vec![Path::new("/").join(REPORTS)];
    if let Some(home) = std::env::home_dir() {
        folders.insert(0, home.join(REPORTS));
    }
    folders
}

/// List the reports in one folder, newest first. A folder that doesn't exist
/// has none, so this also works on a folder copied to another system. It reads
/// the folder on the calling thread.
///
/// # Errors
/// `HOST_IO` when the folder can't be read.
pub fn list(folder: &Path) -> Result<Vec<Report>> {
    let unreadable = |_| Error::new("HOST_IO", "cannot read the report folder");
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries.map_err(unreadable)?,
    };
    let mut reports = Vec::new();
    for entry in entries {
        // macOS can retire a report while this reads the folder.
        reports.extend(report(entry.map_err(unreadable)?.path()));
    }
    reports.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.path.cmp(&b.path)));
    Ok(reports)
}

fn report(path: PathBuf) -> Option<Report> {
    let extension = path.extension()?.to_str()?;
    if !["ips", "crash", "hang", "spin", "diag"].contains(&extension) {
        return None;
    }
    let data = fs::metadata(&path).ok().filter(fs::Metadata::is_file)?;
    Some(Report {
        process: process(path.file_stem()?.to_str()?).to_owned(),
        modified: data.modified().ok()?,
        bytes: data.len(),
        path,
    })
}

/// The name before the date in `Acme-2027-01-02-093000` or `Acme_2027-01-02-…`.
fn process(stem: &str) -> &str {
    let date = |rest: &str| {
        let mut parts = rest.split('-').map(|part| {
            let digits = part.bytes().take_while(u8::is_ascii_digit).count();
            (digits, part.len())
        });
        parts.next() == Some((4, 4)) && parts.next() == Some((2, 2)) && {
            parts.next().is_some_and(|(digits, _)| digits == 2)
        }
    };
    stem.match_indices(['-', '_'])
        .find(|(at, _)| date(&stem[at + 1..]))
        .map_or(stem, |(at, _)| &stem[..at])
}

#[cfg(test)]
mod tests {
    use super::{list, process};

    #[test]
    fn process_names_end_at_the_date() {
        assert_eq!(process("Acme Mail-2027-01-02-093000"), "Acme Mail");
        assert_eq!(process("acme-2-tool_2027-01-02-093000_Mac"), "acme-2-tool");
        assert_eq!(process("Acme-1234-notes"), "Acme-1234-notes");
    }

    #[test]
    fn reports_are_listed_newest_first_with_their_headers() {
        let folder = tempfile::tempdir().unwrap();
        assert!(list(&folder.path().join("missing")).unwrap().is_empty());
        let hour = std::time::Duration::from_secs(3600);
        let files = [
            ("Acme-2027-01-02-093000.ips", "{\"bug_type\":\"309\"}\n{}"),
            ("Acme-2027-01-02-103000.ips", "not JSON"),
            ("Acme_2027-01-02-083000_Mac.diag", "Event: disk writes"),
            ("notes.txt", "not a report"),
        ];
        let start = std::time::SystemTime::UNIX_EPOCH + hour * 1000;
        for (index, (name, text)) in (0..).zip(files) {
            let path = folder.path().join(name);
            std::fs::write(&path, text).unwrap();
            let file = std::fs::File::options().write(true).open(path).unwrap();
            file.set_modified(start + hour * index).unwrap();
        }
        let reports = list(folder.path()).unwrap();
        assert_eq!(reports.len(), 3);
        assert!(reports.iter().all(|report| report.process == "Acme"));
        assert!(reports.is_sorted_by(|a, b| a.modified > b.modified));
        assert_eq!(reports[2].header().unwrap()["bug_type"], "309");
        assert!(reports[0].header().is_none() && reports[1].header().is_none());
        assert_eq!(reports[1].bytes, 8);
    }
}
