//! Trusted integration observations, never deserialized from tool input.
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent file and client observations can occur together"
)]
pub(crate) struct WorkingFiles {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// Adapter-selected skill libraries and agent memory folders, editable
    /// without opening the configuration folder around them.
    pub skills: Vec<PathBuf>,
    /// Adapter-selected configuration folders; temporary access never opens them.
    pub protected: Vec<PathBuf>,
    /// The user's home folder, where HTTP clients read their configuration.
    pub home: Option<PathBuf>,
    /// Native HTTP configuration/proxy environment may change a literal fetch.
    pub http_environment: bool,
    /// A native hook inherited Node options that can change test execution.
    pub node_options: bool,
    /// Names observed with nonempty values. Missing observation differs from an empty environment.
    pub nonempty_environment: Option<Arc<BTreeSet<String>>>,
    /// All Docker lookups during one shell evaluation share this deadline.
    #[cfg(unix)]
    pub docker_deadline: Arc<std::sync::OnceLock<std::time::Instant>>,
    /// The shell analyzer found one plain text-filter invocation, so no other
    /// operation in the request can create an input first.
    pub sole_operation: bool,
    /// An earlier or concurrent shell operation may create or redirect inputs.
    pub filesystem_unknown: bool,
}

impl WorkingFiles {
    #[cfg(unix)]
    pub(crate) fn docker_deadline(&self) -> std::time::Instant {
        *self
            .docker_deadline
            .get_or_init(crate::docker::inspection_deadline)
    }

    pub(crate) fn observe_environment(&mut self, names: impl Iterator<Item = String>) {
        Arc::make_mut(self.nonempty_environment.get_or_insert_with(Arc::default)).extend(names);
    }

    pub(crate) fn roots(&self, read: bool) -> impl Iterator<Item = &PathBuf> {
        self.write
            .iter()
            .chain(self.skills.iter())
            .chain(self.read.iter().filter(move |_| read))
    }
}
