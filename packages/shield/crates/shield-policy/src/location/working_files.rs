//! Trusted integration observations, never deserialized from tool input.
use std::{collections::BTreeSet, path::PathBuf, sync::Arc};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StdinSource {
    #[default]
    Unverified,
    /// The shell analyzer established that this invocation receives a pipe on fd 0.
    Pipe,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileSearch {
    #[default]
    Content,
    NamesOnly,
}

#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent observations about one request, each set by its own owner"
)]
pub struct WorkingFiles {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    /// Adapter-selected skill libraries and agent memory folders, editable
    /// without opening the configuration folder around them.
    pub skills: Vec<PathBuf>,
    /// Adapter-selected configuration folders; temporary access never opens them.
    pub protected: Vec<PathBuf>,
    /// The user's home folder, where HTTP clients read their configuration.
    pub home: Option<PathBuf>,
    /// The native HTTP environment, which can change a literal fetch.
    /// Previews have no native observation, even when they have path scope.
    pub http_environment: Option<crate::http_client::Environment>,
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
    /// Every operation behind `filesystem_unknown` was a sed edit in place
    /// that creates nothing, so a name observed absent is still absent.
    pub absences_hold: bool,
    /// A loop around this operation can run it again after its later steps, so
    /// a name observed absent may exist by then.
    pub repeated: bool,
    /// The adapter verified a names-only host file search.
    pub file_search: FileSearch,
    pub stdin: StdinSource,
}

impl WorkingFiles {
    #[cfg(unix)]
    pub(crate) fn docker_deadline(&self) -> std::time::Instant {
        *self
            .docker_deadline
            .get_or_init(crate::docker::inspection_deadline)
    }

    pub fn observe_environment(&mut self, names: impl Iterator<Item = String>) {
        Arc::make_mut(self.nonempty_environment.get_or_insert_with(Arc::default)).extend(names);
    }

    pub fn roots(&self, read: bool) -> impl Iterator<Item = &PathBuf> {
        self.write
            .iter()
            .chain(self.skills.iter())
            .chain(self.read.iter().filter(move |_| read))
    }
}
