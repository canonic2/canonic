//! Release archives: SHA-256 digests, normalized tar.gz and zip packaging,
//! and bounded extraction of regular files and folders only.
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use sha2::{Digest, Sha256};

use crate::Result;

const MAX_ENTRIES: usize = 20_000;
const MAX_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;

/// Lowercase hexadecimal SHA-256 of a file's bytes.
pub fn digest(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = match file.read(&mut buffer) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result.map_err(|error| format!("cannot read {}: {error}", path.display()))?,
        };
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hex(&hasher.finalize()))
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

/// Whether `value` is exactly `length` lowercase hexadecimal digits.
pub fn lower_hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Every regular file below `root`, sorted.
pub fn files_below(root: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in fs::read_dir(&folder)
            .map_err(|error| format!("cannot list {}: {error}", folder.display()))?
        {
            let path = entry
                .map_err(|error| format!("cannot list {}: {error}", folder.display()))?
                .path();
            if path.is_dir() {
                pending.push(path);
            } else if path.is_file() {
                found.push(path);
            }
        }
    }
    found.sort();
    Ok(found)
}

/// `path`'s components joined with `/`, as archives and manifests name them.
pub fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Every file and folder below `stage`, sorted, as paths relative to it.
fn entries(stage: &Path) -> Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let folder = stage.join(&relative);
        let mut children = fs::read_dir(&folder)
            .map_err(|error| format!("cannot list {}: {error}", folder.display()))?
            .map(|entry| entry.map(|entry| relative.join(entry.file_name())))
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| format!("cannot list {}: {error}", folder.display()))?;
        children.sort();
        for child in children.into_iter().rev() {
            let kind = fs::symlink_metadata(stage.join(&child))
                .map_err(|error| format!("cannot inspect {}: {error}", child.display()))?
                .file_type();
            if kind.is_dir() {
                pending.push(child.clone());
            } else if !kind.is_file() {
                return Err(format!("unexpected package entry: {}", child.display()));
            }
            found.push(child);
        }
    }
    found.sort();
    Ok(found)
}

fn executable(metadata: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

/// Writes `stage` as a gzip tar under the single folder `root`, with owner,
/// group and times zeroed: folders and executables 0755, other files 0644.
pub fn write_tar_gz(stage: &Path, root: &str, archive: &Path) -> Result<()> {
    let output = File::create_new(archive)
        .map_err(|error| format!("cannot create {}: {error}", archive.display()))?;
    let mut builder = tar::Builder::new(GzEncoder::new(output, Compression::default()));
    let mut add = |relative: &Path, source: Option<&Path>| -> io::Result<()> {
        let name = if relative.as_os_str().is_empty() {
            root.to_owned()
        } else {
            format!("{root}/{}", slash_path(relative))
        };
        let mut header = tar::Header::new_gnu();
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_username("")?;
        header.set_groupname("")?;
        match source {
            None => {
                header.set_entry_type(tar::EntryType::Directory);
                header.set_mode(0o755);
                header.set_size(0);
                builder.append_data(&mut header, format!("{name}/"), io::empty())
            }
            Some(path) => {
                let metadata = fs::metadata(path)?;
                header.set_entry_type(tar::EntryType::Regular);
                header.set_mode(if executable(&metadata) { 0o755 } else { 0o644 });
                header.set_size(metadata.len());
                builder.append_data(&mut header, name, File::open(path)?)
            }
        }
    };
    let fail = |error: io::Error| format!("cannot write {}: {error}", archive.display());
    add(Path::new(""), None).map_err(fail)?;
    for relative in entries(stage)? {
        let path = stage.join(&relative);
        add(&relative, path.is_file().then_some(path.as_path())).map_err(fail)?;
    }
    builder
        .into_inner()
        .and_then(GzEncoder::finish)
        .and_then(|mut file| file.flush())
        .map_err(fail)
}

/// Writes the files of `stage` as a deflated zip under the single folder
/// `root`, in sorted order.
pub fn write_zip(stage: &Path, root: &str, archive: &Path) -> Result<()> {
    let output = File::create_new(archive)
        .map_err(|error| format!("cannot create {}: {error}", archive.display()))?;
    let fail =
        |error: &dyn std::fmt::Display| format!("cannot write {}: {error}", archive.display());
    let mut writer = zip::ZipWriter::new(output);
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for relative in entries(stage)? {
        let path = stage.join(&relative);
        if !path.is_file() {
            continue;
        }
        writer
            .start_file(format!("{root}/{}", slash_path(&relative)), options)
            .map_err(|error| fail(&error))?;
        io::copy(
            &mut File::open(&path).map_err(|error| fail(&error))?,
            &mut writer,
        )
        .map_err(|error| fail(&error))?;
    }
    writer.finish().map_err(|error| fail(&error))?;
    Ok(())
}

/// Admission for one archive member: a relative path without `..`,
/// backslashes or repetition, within the entry and size limits.
struct Admission<'a> {
    destination: &'a Path,
    seen: std::collections::HashSet<PathBuf>,
    size: u64,
}

impl Admission<'_> {
    fn admit(&mut self, name: &str, length: u64) -> Result<PathBuf> {
        let trimmed = name.trim_end_matches('/');
        let relative = Path::new(trimmed);
        // Windows reads `C:x` as a drive prefix once it is pushed as its own
        // component, which would replace the destination, and `file:stream`
        // names an NTFS stream, so no member name may contain a colon.
        let normal = !trimmed.is_empty()
            && !name.contains(['\\', ':'])
            && relative
                .components()
                .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
        let relative: PathBuf = relative
            .components()
            .filter(|component| matches!(component, Component::Normal(_)))
            .collect();
        if !normal || relative.as_os_str().is_empty() || !self.seen.insert(relative.clone()) {
            return Err(format!("Invalid or duplicate archive member {name:?}"));
        }
        self.size += length;
        if self.seen.len() > MAX_ENTRIES || self.size > MAX_EXPANDED_BYTES {
            return Err("Release archive exceeds extraction limits".into());
        }
        Ok(self.destination.join(relative))
    }
}

fn write_member(path: &Path, stream: &mut impl Read, mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut file = File::create_new(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    io::copy(stream, &mut file)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
            .map_err(|error| format!("cannot set the mode of {}: {error}", path.display()))?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

/// Extracts only regular files and folders of a `.zip`, or otherwise of a
/// tar.gz, into the new folder `destination`.
pub fn unpack(artifact: &Path, destination: &Path) -> Result<()> {
    fs::create_dir(destination)
        .map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    let mut admission = Admission {
        destination,
        seen: std::collections::HashSet::new(),
        size: 0,
    };
    let source = File::open(artifact)
        .map_err(|error| format!("cannot read {}: {error}", artifact.display()))?;
    let fail =
        |error: &dyn std::fmt::Display| format!("cannot read {}: {error}", artifact.display());
    if artifact
        .extension()
        .is_some_and(|extension| extension == "zip")
    {
        let mut archive = zip::ZipArchive::new(source).map_err(|error| fail(&error))?;
        for index in 0..archive.len() {
            let mut member = archive.by_index(index).map_err(|error| fail(&error))?;
            let name = member.name().map_err(|error| fail(&error))?;
            let mode = member.unix_mode().unwrap_or(0);
            if !matches!(mode & 0o170_000, 0 | 0o040_000 | 0o100_000) {
                return Err(format!("Unsupported zip member {name:?}"));
            }
            let path = admission.admit(&name, member.size())?;
            if member.is_dir() {
                fs::create_dir_all(&path)
                    .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
            } else {
                write_member(&path, &mut member, mode)?;
            }
        }
        return Ok(());
    }
    let mut archive = tar::Archive::new(GzDecoder::new(source));
    for member in archive.entries().map_err(|error| fail(&error))? {
        let mut member = member.map_err(|error| fail(&error))?;
        let name = String::from_utf8_lossy(&member.path_bytes()).into_owned();
        let kind = member.header().entry_type();
        if !matches!(
            kind,
            tar::EntryType::Directory | tar::EntryType::Regular | tar::EntryType::Continuous
        ) {
            return Err(format!("Unsupported tar member {name:?}"));
        }
        let path = admission.admit(&name, member.size())?;
        if kind == tar::EntryType::Directory {
            fs::create_dir_all(&path)
                .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
        } else {
            let mode = member.header().mode().map_err(|error| fail(&error))?;
            write_member(&path, &mut member, mode)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tar_round_trip_keeps_executable_mode_and_zeroes_owners() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        fs::create_dir_all(stage.join("licenses/acme-1.0.0")).unwrap();
        fs::write(stage.join("hub"), b"app").unwrap();
        fs::write(stage.join("licenses/acme-1.0.0/LICENSE"), b"Acme").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(stage.join("hub"), fs::Permissions::from_mode(0o755)).unwrap();
        }
        let archive = root.path().join("hub.tar.gz");
        write_tar_gz(&stage, "hub-1.2.3", &archive).unwrap();

        let mut reader = tar::Archive::new(GzDecoder::new(File::open(&archive).unwrap()));
        for member in reader.entries().unwrap() {
            let header = member.unwrap().header().clone();
            assert_eq!(
                (
                    header.uid().unwrap(),
                    header.gid().unwrap(),
                    header.mtime().unwrap()
                ),
                (0, 0, 0)
            );
        }
        unpack(&archive, &root.path().join("out")).unwrap();
        let installed = root.path().join("out/hub-1.2.3/hub");
        assert_eq!(fs::read(&installed).unwrap(), b"app");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&installed).unwrap().permissions().mode() & 0o777,
                0o755
            );
        }
    }

    #[test]
    fn extraction_refuses_links() {
        let root = tempfile::tempdir().unwrap();
        let linked = root.path().join("link.tar.gz");
        let mut builder = tar::Builder::new(GzEncoder::new(
            File::create(&linked).unwrap(),
            Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        builder
            .append_link(&mut header, "pkg/link", "/etc/passwd")
            .unwrap();
        builder.into_inner().unwrap().finish().unwrap();
        let error = unpack(&linked, &root.path().join("linked")).unwrap_err();
        assert!(error.contains("Unsupported tar member"), "{error}");
    }

    #[test]
    fn zip_round_trip_keeps_files_under_the_root_folder() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        fs::create_dir_all(stage.join("licenses/acme-1.0.0")).unwrap();
        fs::write(stage.join("hub.exe"), b"app").unwrap();
        fs::write(stage.join("licenses/acme-1.0.0/LICENSE"), b"Acme").unwrap();
        let archive = root.path().join("hub.zip");
        write_zip(&stage, "hub-1.2.3", &archive).unwrap();

        let names: Vec<String> = {
            let reader = zip::ZipArchive::new(File::open(&archive).unwrap()).unwrap();
            reader
                .file_names()
                .map(|name| name.unwrap().into_owned())
                .collect()
        };
        assert!(
            names.iter().all(|name| name.starts_with("hub-1.2.3/")),
            "{names:?}"
        );
        unpack(&archive, &root.path().join("out")).unwrap();
        assert_eq!(
            fs::read(root.path().join("out/hub-1.2.3/hub.exe")).unwrap(),
            b"app"
        );
        assert_eq!(
            fs::read(
                root.path()
                    .join("out/hub-1.2.3/licenses/acme-1.0.0/LICENSE")
            )
            .unwrap(),
            b"Acme"
        );
    }

    #[test]
    fn zip_extraction_refuses_paths_outside_the_destination() {
        let root = tempfile::tempdir().unwrap();
        let zipped = root.path().join("escape.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zipped).unwrap());
        writer
            .start_file("../escape", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"x").unwrap();
        writer.finish().unwrap();
        let error = unpack(&zipped, &root.path().join("bad")).unwrap_err();
        assert!(
            error.contains("Invalid or duplicate archive member"),
            "{error}"
        );
    }

    #[test]
    fn extraction_refuses_drive_and_stream_names() {
        for name in ["hub/C:evil", "hub/file:stream"] {
            let root = tempfile::tempdir().unwrap();
            let zipped = root.path().join("colon.zip");
            let mut writer = zip::ZipWriter::new(File::create(&zipped).unwrap());
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"x").unwrap();
            writer.finish().unwrap();
            let error = unpack(&zipped, &root.path().join("out")).unwrap_err();
            assert!(
                error.contains("Invalid or duplicate archive member"),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn zip_extraction_refuses_links() {
        let root = tempfile::tempdir().unwrap();
        let zipped = root.path().join("link.zip");
        let mut writer = zip::ZipWriter::new(File::create(&zipped).unwrap());
        writer
            .add_symlink(
                "pkg/link",
                "/etc/passwd",
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
        writer.finish().unwrap();
        let error = unpack(&zipped, &root.path().join("linked")).unwrap_err();
        assert!(error.contains("Unsupported zip member"), "{error}");
    }
}
