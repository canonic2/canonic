//! Descriptor-relative journal and snapshot I/O for the current writer.

#[cfg(unix)]
use super::Identity;
use super::{Error, Result};
use std::path::Path;

#[cfg(unix)]
mod unix {
    use super::{Error, Identity, Path, Result};
    use crate::workspaces::storage::{previous_segment, read_bounded, regular_metadata, sync};
    use rustix::fs::{
        AtFlags, CWD, FileType, Mode, OFlags, linkat, openat, renameat, statat, unlinkat,
    };
    use std::{
        ffi::OsStr,
        fs::{self, File},
        io::Write,
        os::unix::fs::MetadataExt,
        path::{Component, PathBuf},
    };

    pub(in crate::workspaces::storage) struct Directory {
        root: PathBuf,
        root_id: (u64, u64),
        path: PathBuf,
        handle: File,
        identity: (u64, u64),
    }

    impl Directory {
        pub(in crate::workspaces::storage) fn open(
            root: &Path,
            identity: &Identity,
            path: &Path,
        ) -> Result<Self> {
            let relative = path.strip_prefix(root).map_err(|_| unsafe_path())?;
            let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
            let mut handle = File::from(openat(CWD, root, flags, Mode::empty()).map_err(io_error)?);
            let root_id = (identity.device, identity.inode);
            if directory_identity(&handle.metadata()?)? != root_id {
                return Err(replaced());
            }
            for part in relative.components() {
                let Component::Normal(part) = part else {
                    return Err(unsafe_path());
                };
                handle = File::from(openat(&handle, part, flags, Mode::empty()).map_err(io_error)?);
                directory_identity(&handle.metadata()?)?;
            }
            Ok(Self {
                root: root.to_owned(),
                root_id,
                path: path.to_owned(),
                identity: directory_identity(&handle.metadata()?)?,
                handle,
            })
        }

        fn verify(&self) -> Result<()> {
            if directory_identity(&fs::symlink_metadata(&self.root)?)? != self.root_id
                || (self.path != self.root
                    && directory_identity(&fs::symlink_metadata(&self.path)?)? != self.identity)
            {
                return Err(replaced());
            }
            Ok(())
        }

        fn name<'a>(&self, path: &'a Path) -> Result<&'a OsStr> {
            if path.parent() != Some(&self.path) {
                return Err(unsafe_path());
            }
            path.file_name().ok_or_else(unsafe_path)
        }

        fn file(&self, path: &Path, flags: OFlags) -> Result<File> {
            let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            let file = File::from(
                openat(&self.handle, self.name(path)?, flags, Mode::empty()).map_err(io_error)?,
            );
            regular_metadata(&file.metadata()?)?;
            Ok(file)
        }

        pub(in crate::workspaces::storage) fn append(
            &self,
            path: &Path,
            bytes: &[u8],
        ) -> Result<()> {
            self.verify()?;
            let mut file = self.file(path, OFlags::WRONLY | OFlags::APPEND)?;
            file.write_all(bytes)?;
            sync(&file)?;
            Ok(())
        }

        pub(in crate::workspaces::storage) fn read(&self, path: &Path) -> Result<Vec<u8>> {
            read_bounded(self.file(path, OFlags::RDONLY)?)
        }

        fn replaceable(&self, name: &OsStr) -> Result<()> {
            match statat(&self.handle, name, AtFlags::SYMLINK_NOFOLLOW) {
                Ok(stat) if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile => Err(
                    Error::new("state_file", "expected a private regular state file"),
                ),
                Ok(stat) if stat.st_mode & 0o077 != 0 => Err(Error::new(
                    "private_permissions",
                    "Hub-owned files must have mode 0600",
                )),
                Ok(_) | Err(rustix::io::Errno::NOENT) => Ok(()),
                Err(error) => Err(io_error(error).into()),
            }
        }

        pub(in crate::workspaces::storage) fn atomic(
            &self,
            path: &Path,
            bytes: &[u8],
        ) -> Result<()> {
            self.replace(path, bytes)?;
            self.sync_directory()
        }

        pub(in crate::workspaces::storage) fn replace(
            &self,
            path: &Path,
            bytes: &[u8],
        ) -> Result<()> {
            self.verify()?;
            let name = self.name(path)?;
            let next = path.with_extension(format!("{}.pending", crate::workspaces::model::id()?));
            let next = self.name(&next)?;
            let mut file = File::from(
                openat(
                    &self.handle,
                    next,
                    OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::CLOEXEC,
                    Mode::RUSR | Mode::WUSR,
                )
                .map_err(io_error)?,
            );
            file.write_all(bytes)?;
            sync(&file)?;
            self.replaceable(name)?;
            renameat(&self.handle, next, &self.handle, name).map_err(io_error)?;
            Ok(())
        }

        pub(in crate::workspaces::storage) fn sync_directory(&self) -> Result<()> {
            sync(&self.handle)?;
            Ok(())
        }

        pub(in crate::workspaces::storage) fn keep_segment(&self, journal: &Path) -> Result<()> {
            self.verify()?;
            let previous = previous_segment(journal);
            let link =
                previous.with_extension(format!("{}.pending", crate::workspaces::model::id()?));
            let previous = self.name(&previous)?;
            let link = self.name(&link)?;
            self.replaceable(previous)?;
            linkat(
                &self.handle,
                self.name(journal)?,
                &self.handle,
                link,
                AtFlags::empty(),
            )
            .map_err(io_error)?;
            if let Err(error) = renameat(&self.handle, link, &self.handle, previous) {
                let _ = unlinkat(&self.handle, link, AtFlags::empty());
                return Err(io_error(error).into());
            }
            Ok(())
        }
    }

    fn directory_identity(metadata: &fs::Metadata) -> Result<(u64, u64)> {
        if !metadata.is_dir() {
            return Err(replaced());
        }
        if metadata.mode() & 0o077 != 0 {
            return Err(Error::new(
                "private_permissions",
                "Hub-owned directories must have mode 0700",
            ));
        }
        Ok((metadata.dev(), metadata.ino()))
    }

    fn replaced() -> Error {
        Error::new("path_replaced", "the verified state directory was replaced")
    }

    fn unsafe_path() -> Error {
        Error::new(
            "state_path",
            "path is outside the verified record directory",
        )
    }

    fn io_error(error: rustix::io::Errno) -> std::io::Error {
        error.into()
    }
}

#[cfg(unix)]
pub(super) use unix::Directory;

// Project writer identity is unavailable on non-Unix targets.
#[cfg(not(unix))]
pub(super) struct Directory;

// Each stub keeps the Unix method's receiver, so each carries its own
// expectation: a new method with an unused receiver still warns.
#[cfg(not(unix))]
impl Directory {
    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn append(&self, _path: &Path, _bytes: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn read(&self, _path: &Path) -> Result<Vec<u8>> {
        Err(unsupported())
    }

    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn atomic(&self, _path: &Path, _bytes: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn replace(&self, _path: &Path, _bytes: &[u8]) -> Result<()> {
        Err(unsupported())
    }

    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn sync_directory(&self) -> Result<()> {
        Err(unsupported())
    }

    #[expect(clippy::unused_self, reason = "matches the Unix signature")]
    pub(super) fn keep_segment(&self, _path: &Path) -> Result<()> {
        Err(unsupported())
    }
}

#[cfg(not(unix))]
fn unsupported() -> Error {
    Error::new(
        "unsupported_platform",
        "native record-directory identity is unavailable",
    )
}
