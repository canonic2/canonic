//! Location authority from Hub's private registry and live provider metadata.

use std::path::{Path, PathBuf};

pub struct ManagedRoots {
    #[cfg(unix)]
    registry: Option<unix::Registry>,
    #[cfg(not(unix))]
    roots: [&'static Path; 0],
}

impl ManagedRoots {
    #[must_use]
    pub fn verifies_gate_main(checkout: &Path, main: &Path) -> bool {
        #[cfg(unix)]
        {
            unix::account_home().is_some_and(|home| unix::verifies_gate_main(&home, checkout, main))
        }
        #[cfg(not(unix))]
        {
            let _ = (checkout, main);
            false
        }
    }

    #[must_use]
    pub fn new(project: &Path) -> Self {
        #[cfg(not(unix))]
        let _ = project;
        Self {
            #[cfg(unix)]
            registry: unix::account_home().and_then(|home| unix::registry(&home, project)),
            #[cfg(not(unix))]
            roots: [],
        }
    }

    /// Skip unrelated checkouts before touching provider metadata. A target
    /// above a checkout is relevant to recursive exclusions and protection.
    pub fn paths<'a>(&'a self, target: Option<&'a Path>) -> impl Iterator<Item = &'a Path> + 'a {
        #[cfg(unix)]
        {
            self.registry
                .iter()
                .flat_map(move |registry| registry.paths(target))
        }
        #[cfg(not(unix))]
        {
            let _ = target;
            self.roots.iter().copied()
        }
    }

    /// Verified checkouts of the canonical `project` that hold `folder`, for
    /// locating a command. A record read for another project lists none, so
    /// a cell shared by mistake cannot lend one project's checkouts to
    /// another. Checkouts below `folder` are skipped before verification.
    pub fn holding<'a>(
        &'a self,
        project: &'a Path,
        folder: &'a Path,
    ) -> impl Iterator<Item = &'a Path> + 'a {
        #[cfg(unix)]
        {
            self.registry
                .iter()
                .filter(move |registry| registry.is_for(project))
                .flat_map(move |registry| {
                    registry.verified(move |checkout| folder.starts_with(checkout))
                })
        }
        #[cfg(not(unix))]
        {
            let _ = (project, folder);
            self.roots.iter().copied()
        }
    }
}

#[cfg(unix)]
mod unix {
    use super::Path;
    use super::{LINK, LINK_VERSION, REGISTRY_VERSION, registry_path};
    use serde::Deserialize;
    use std::{
        cell::OnceCell,
        fs::{Metadata, OpenOptions},
        io::Read,
        os::unix::fs::{MetadataExt, OpenOptionsExt},
        path::PathBuf,
        time::UNIX_EPOCH,
    };

    pub(super) fn account_home() -> Option<PathBuf> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(home) = std::env::var_os("SHIELD_ISOLATED_HOME") {
            return Some(PathBuf::from(home));
        }
        // Match Hub's account lookup. A project or command may supply HOME.
        let user = nix::unistd::User::from_uid(nix::unistd::geteuid()).ok()??;
        user.dir.is_absolute().then_some(user.dir)
    }

    #[derive(Deserialize)]
    pub(super) struct Registry {
        version: u32,
        project: PathBuf,
        root_id: String,
        workspaces: Vec<ListedCheckout>,
    }

    #[derive(Deserialize)]
    struct ListedCheckout {
        id: String,
        checkout: PathBuf,
        binding: Option<Binding>,
        #[serde(skip)]
        verified: OnceCell<bool>,
    }

    #[derive(Deserialize)]
    struct Binding {
        device: u64,
        inode: u64,
        birth: u64,
        gitfiles: Vec<PathBuf>,
    }

    #[derive(Deserialize)]
    struct Link {
        version: u32,
        project: PathBuf,
        project_id: String,
        workspace_id: String,
    }

    pub(super) fn registry(home: &Path, project: &Path) -> Option<Registry> {
        let project = project.canonicalize().ok()?;
        let home = home.canonicalize().ok()?;
        let registry = registry_path(&home, &project)?;
        // Keep the trust anchor outside the project and refuse redirected
        // or writable endpoint directories, even for an owner-only file.
        if registry.starts_with(&project) || registry.canonicalize().ok()? != registry {
            return None;
        }
        for directory in registry.ancestors().skip(1).take(4) {
            let metadata = directory.symlink_metadata().ok()?;
            if !metadata.is_dir() || !owned(&metadata) || metadata.mode() & 0o022 != 0 {
                return None;
            }
        }
        let mut registry: Registry = decode(&read(&registry, 1024 * 1024, true)?)?;
        if registry.version != REGISTRY_VERSION || registry.project != project {
            return None;
        }
        let hub = home.join(".hub");
        registry.workspaces.retain(|entry| {
            !project.starts_with(&entry.checkout)
                && !home.starts_with(&entry.checkout)
                && !entry.checkout.starts_with(&hub)
        });
        Some(registry)
    }

    pub(super) fn verifies_gate_main(home: &Path, checkout: &Path, main: &Path) -> bool {
        registry(home, main).is_some_and(|registry| {
            registry.project == main
                && registry.workspaces.iter().any(|entry| {
                    entry.checkout == checkout
                        && entry.binding.as_ref().is_some_and(|binding| {
                            binding
                                .gitfiles
                                .iter()
                                .all(|path| path.starts_with(".gate/repos"))
                        })
                        && live(entry, main, &registry.root_id).is_some()
                })
        })
    }

    impl Registry {
        /// Whether this record belongs to the canonical `project`.
        pub(super) fn is_for(&self, project: &Path) -> bool {
            self.project == project
        }

        pub(super) fn paths<'a>(
            &'a self,
            target: Option<&'a Path>,
        ) -> impl Iterator<Item = &'a Path> + 'a {
            self.verified(move |checkout| {
                target.is_none_or(|path| path.starts_with(checkout) || checkout.starts_with(path))
            })
        }

        /// Listed checkouts `relevant` selects that pass live verification,
        /// each verified at most once per record.
        pub(super) fn verified<'a>(
            &'a self,
            relevant: impl Fn(&Path) -> bool + 'a,
        ) -> impl Iterator<Item = &'a Path> + 'a {
            self.workspaces.iter().filter_map(move |entry| {
                let checkout = entry.checkout.as_path();
                (relevant(checkout)
                    && *entry
                        .verified
                        .get_or_init(|| live(entry, &self.project, &self.root_id).is_some()))
                .then_some(checkout)
            })
        }
    }

    fn live(entry: &ListedCheckout, project: &Path, project_id: &str) -> Option<()> {
        let checkout = &entry.checkout;
        let binding = entry.binding.as_ref()?;
        if checkout.canonicalize().ok()? != *checkout {
            return None;
        }
        let metadata = checkout.symlink_metadata().ok()?;
        if !metadata.is_dir()
            || metadata.dev() != binding.device
            || metadata.ino() != binding.inode
            || metadata
                .created()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_nanos()
                != u128::from(binding.birth)
        {
            return None;
        }
        let link = checkout.join(LINK);
        let link: Link = decode(&read(&link, 16 * 1024, false)?)?;
        if link.version != LINK_VERSION
            || link.project_id != project_id
            || link.workspace_id != entry.id
            || checkout.join(link.project).canonicalize().ok()? != project
            || binding.gitfiles.is_empty()
            || binding.gitfiles.len() > 64
        {
            return None;
        }
        for path in &binding.gitfiles {
            let common = provider_common(project, path)?;
            // Gate exposes an entry through a symlink inside the checkout.
            // Compare the provider's backlink with the underlying gitfile.
            let gitfile = checkout.join(path).canonicalize().ok()?;
            if !gitfile.starts_with(checkout) || gitfile.file_name()? != ".git" {
                return None;
            }
            let text = read(&gitfile, 16 * 1024, false)?;
            let pointer = resolve(gitfile.parent()?, text.strip_prefix("gitdir: ")?)?;
            if pointer.parent()? != common.join("worktrees") || !pointer.is_dir() {
                return None;
            }
            let backlink = read(&pointer.join("gitdir"), 16 * 1024, false)?;
            let commondir = read(&pointer.join("commondir"), 16 * 1024, false)?;
            if resolve(&pointer, &backlink)? != gitfile || resolve(&pointer, &commondir)? != common
            {
                return None;
            }
        }
        Some(())
    }

    fn provider_common(project: &Path, gitfile: &Path) -> Option<PathBuf> {
        use std::path::Component::Normal;
        let components: Vec<_> = gitfile.components().collect();
        match components.as_slice() {
            [Normal(git)] if *git == ".git" => {}
            [Normal(gate), Normal(repos), Normal(_), Normal(git)]
                if *gate == ".gate" && *repos == "repos" && *git == ".git" => {}
            _ => return None,
        }
        let common = project.join(gitfile);
        (common.is_dir() && common.canonicalize().ok()? == common).then_some(common)
    }

    fn resolve(base: &Path, path: &str) -> Option<PathBuf> {
        let path = path.trim_end_matches(['\r', '\n']);
        (!path.is_empty() && !path.contains(['\r', '\n'])).then_some(())?;
        base.join(path).canonicalize().ok()
    }

    fn owned(metadata: &Metadata) -> bool {
        metadata.uid() == nix::unistd::geteuid().as_raw()
    }

    fn read(path: &Path, limit: u64, private: bool) -> Option<String> {
        if path.canonicalize().ok()? != path {
            return None;
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(
                nix::fcntl::OFlag::O_NOFOLLOW.bits() | nix::fcntl::OFlag::O_NONBLOCK.bits(),
            )
            .open(path)
            .ok()?;
        let metadata = file.metadata().ok()?;
        if !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.len() > limit
            || (private && (!owned(&metadata) || metadata.mode() & 0o077 != 0))
        {
            return None;
        }
        let mut contents = String::new();
        file.take(limit + 1).read_to_string(&mut contents).ok()?;
        (contents.len() as u64 <= limit).then_some(contents)
    }

    fn decode<T: serde::de::DeserializeOwned>(text: &str) -> Option<T> {
        serde_json::from_value(crate::json::parse(text.as_bytes()).ok()?).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::{super::ManagedRoots, super::fixtures, registry};

        #[test]
        fn locating_a_command_verifies_only_checkouts_that_hold_it() {
            let temp = assert_fs::TempDir::new().unwrap();
            let base = temp.path().canonicalize().unwrap();
            let (home, project) = (base.join("home"), base.join("acme"));
            std::fs::create_dir_all(project.join(".git")).unwrap();
            // Hub's link names the project as a sibling of the checkout.
            let above = base.clone();
            let checkout = base.join("acme-feature");
            let entry = fixtures::checkout(&project, &checkout);
            fixtures::register(&home, &project, &[&entry]);
            let managed = ManagedRoots {
                registry: registry(&home.canonicalize().unwrap(), &project),
            };
            let listed = || &managed.registry.as_ref().unwrap().workspaces[0];
            // A folder above the checkout skips it without reading its metadata.
            assert_eq!(managed.holding(&project, &above).count(), 0);
            assert_eq!(listed().verified.get(), None);
            // Another project's lookup lists nothing, even a verified checkout.
            let nested = checkout.join("src");
            assert_eq!(managed.holding(&base.join("globex"), &nested).count(), 0);
            assert_eq!(listed().verified.get(), None);
            assert_eq!(
                managed.holding(&project, &nested).collect::<Vec<_>>(),
                [checkout.as_path()]
            );
            assert_eq!(listed().verified.get(), Some(&true));
        }
    }
}

/// Hub records and checkouts that pass live verification, for tests.
#[cfg(all(unix, any(test, feature = "test-support")))]
#[allow(
    clippy::unwrap_used,
    clippy::must_use_candidate,
    reason = "fixture setup fails the calling test, which may ignore the record path"
)]
pub mod fixtures {
    use serde_json::{Value, json};
    use std::{
        fs,
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::{Path, PathBuf},
    };

    /// Writes `value` as an owner-only file, as Hub writes its records.
    ///
    /// # Panics
    /// Panics when the file cannot be written.
    pub fn write_private(path: &Path, value: &Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, value.to_string()).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    /// Makes `checkout`, a sibling of the canonical `project`, a linked Git
    /// worktree of it with Hub's link file, and returns the record entry that
    /// binds it.
    ///
    /// # Panics
    /// Panics when the fixture cannot be written.
    #[must_use]
    pub fn checkout(project: &Path, checkout: &Path) -> Value {
        let registration = project
            .join(".git/worktrees")
            .join(checkout.file_name().unwrap());
        fs::create_dir_all(&registration).unwrap();
        fs::create_dir_all(checkout).unwrap();
        let gitfile = checkout.join(".git");
        fs::write(&gitfile, format!("gitdir: {}\n", registration.display())).unwrap();
        fs::write(
            registration.join("gitdir"),
            format!("{}\n", gitfile.display()),
        )
        .unwrap();
        fs::write(registration.join("commondir"), "../..\n").unwrap();
        let name = project.file_name().unwrap().to_str().unwrap();
        write_private(
            &checkout.join(super::LINK),
            &json!({"version":1,"project":format!("../{name}"),"project_id":"r","workspace_id":"w"}),
        );
        let metadata = fs::metadata(checkout).unwrap();
        let birth = metadata
            .created()
            .unwrap()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        json!({"id":"w","checkout":checkout,"binding":{
            "device":metadata.dev(),"inode":metadata.ino(),
            "birth":u64::try_from(birth).unwrap(),"gitfiles":[".git"]}})
    }

    /// Writes Hub's per-user record for the canonical `project` in the
    /// canonical `home`, listing `entries`, below owner-only folders.
    ///
    /// # Panics
    /// Panics when the record cannot be written.
    pub fn register(home: &Path, project: &Path, entries: &[&Value]) -> PathBuf {
        fs::create_dir_all(project.join(".hub/local")).unwrap();
        let path = super::registry_path(home, project).unwrap();
        write_private(
            &path,
            &json!({"version":1,"project":project,"root_id":"r","workspaces":entries}),
        );
        for folder in path.ancestors().skip(1).take(4) {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        }
        path
    }
}

pub const LINK: &str = ".hub/local/workspace.json";
const STATE: &str = ".hub/local/state";
const REGISTRY: &str = "workspaces.json";
pub const LINK_VERSION: u32 = 1;
pub const REGISTRY_VERSION: u32 = 1;

/// Hub's per-user record of the canonical project root `project`: in the
/// project's folder under `<home>/.hub/projects/`, named by the first 16 hex
/// digits of the SHA-256 of its canonical state folder path.
#[must_use]
pub fn registry_path(home: &Path, project: &Path) -> Option<PathBuf> {
    let state = project
        .join(STATE)
        .parent()?
        .canonicalize()
        .ok()?
        .join("state");
    let digest = ring::digest::digest(&ring::digest::SHA256, state.as_os_str().as_encoded_bytes());
    let name = digest.as_ref()[..8]
        .iter()
        .fold(String::new(), |mut name, byte| {
            use std::fmt::Write as _;
            let _ = write!(name, "{byte:02x}");
            name
        });
    Some(home.join(".hub/projects").join(name).join(REGISTRY))
}
