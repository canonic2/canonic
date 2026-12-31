//! Trusted integration observations, never deserialized from tool input.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StdinSource {
    #[default]
    Unverified,
    /// The shell analyzer established that this invocation receives a pipe on fd 0.
    Pipe,
    /// The shell analyzer established that this invocation receives a direct `|`
    /// pipe from an allowed, bounded local `git fast-export` producer.
    GitFastExport,
}

impl StdinSource {
    #[must_use]
    pub const fn from_pipe(piped: bool) -> Self {
        if piped { Self::Pipe } else { Self::Unverified }
    }

    #[must_use]
    pub const fn is_pipe(self) -> bool {
        matches!(self, Self::Pipe | Self::GitFastExport)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileSearch {
    #[default]
    Content,
    NamesOnly,
}

/// What first made filesystem observations uncertain in a shell request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChangeCause {
    /// Another stage of the same pipeline.
    PipelineStage(String),
    /// An earlier command in the request.
    EarlierCommand(String),
    /// Only literal output redirections in the request.
    OutputRedirection,
    /// A broader file mutation with no single named program (for example an
    /// opaque or unresolved command), which prevents later steps from being
    /// blamed instead.
    Unknown,
}

impl FileChangeCause {
    /// The executable name when a diagnostic message can safely show it.
    #[must_use]
    pub fn program(&self) -> Option<&str> {
        match self {
            Self::PipelineStage(name) | Self::EarlierCommand(name) => {
                crate::agent_message::program_name(name)
            }
            Self::OutputRedirection | Self::Unknown => None,
        }
    }

    /// The clause naming this cause in a diagnostic sentence, or `None` when
    /// no specific program or redirection can be named safely.
    #[must_use]
    pub fn subject(&self) -> Option<String> {
        match self {
            Self::PipelineStage(name) => crate::agent_message::program_name(name)
                .map(|stage| format!("the `{stage}` stage of its pipeline")),
            Self::EarlierCommand(name) => crate::agent_message::program_name(name)
                .map(|command| format!("an earlier `{command}` in this request")),
            Self::OutputRedirection => Some("an output redirection in this request".to_owned()),
            Self::Unknown => None,
        }
    }

    /// Convert a concurrent pipeline cause into an earlier-command cause once
    /// the pipeline itself has finished.
    #[must_use]
    pub fn finished(self) -> Self {
        match self {
            Self::PipelineStage(name) => Self::EarlierCommand(name),
            other => other,
        }
    }

    /// Record the first cause in `slot`, letting a command, pipeline stage or
    /// unnamed broader mutation supersede an earlier output-redirection-only
    /// cause. Once an unnamed mutation is recorded, later steps do not replace
    /// it.
    pub fn record(slot: &mut Option<Self>, cause: Self) {
        match (&*slot, &cause) {
            (None, _)
            | (
                Some(Self::OutputRedirection),
                Self::EarlierCommand(_) | Self::PipelineStage(_) | Self::Unknown,
            ) => *slot = Some(cause),
            _ => {}
        }
    }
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
    /// Writable temporary or scratch folders verified by the adapter as owned
    /// by the requesting session, never shared system temp or external write roots.
    pub session_temp: Vec<PathBuf>,
    /// Adapter-selected configuration folders; temporary access never opens them.
    pub protected: Vec<PathBuf>,
    /// The user's home folder, where HTTP clients read their configuration.
    pub home: Option<PathBuf>,
    /// `HOME` as the agent host exports it to its hooks and shells. Tilde and
    /// `$HOME` expansion keep this spelling, unlike the resolved `home`.
    pub shell_home: Option<String>,
    /// The working folder as the agent host spells it, when that differs from
    /// the resolved one because it goes through a link.
    pub shell_folder: Option<String>,
    /// The native HTTP environment, which can change a literal fetch.
    /// Previews have no native observation, even when they have path scope.
    pub http_environment: Option<crate::http_client::Environment>,
    /// A native hook inherited Node options that can change test execution.
    pub node_options: bool,
    /// Names observed with nonempty values. Missing observation differs from an empty environment.
    pub nonempty_environment: Option<Arc<BTreeSet<String>>>,
    /// Names observed with empty values. The shell still exports what a request
    /// assigns to them.
    pub empty_environment: BTreeSet<String>,
    /// The shell analyzer found one plain text-filter invocation, so no other
    /// operation in the request can create an input first.
    pub sole_operation: bool,
    /// An earlier or concurrent shell operation may create or redirect inputs.
    pub filesystem_unknown: bool,
    /// When `filesystem_unknown` is true, `Some` means every file change so
    /// far was a verified literal output redirection to one of these canonical
    /// destinations; `None` means unknown writes may have occurred.
    pub written_files: Option<Vec<PathBuf>>,
    /// What first made `filesystem_unknown` true, for actionable diagnostics.
    pub file_change_cause: Option<FileChangeCause>,
    /// Every operation behind `filesystem_unknown` was a sed edit in place
    /// that creates nothing, so a name observed absent is still absent.
    pub absences_hold: bool,
    /// A loop around this operation can run it again after its later steps, so
    /// a name observed absent may exist by then.
    pub repeated: bool,
    /// The other folders this operation may run in, when that depends on
    /// whether an earlier `cd` succeeded.
    pub other_folders: Vec<PathBuf>,
    /// The adapter verified a names-only host file search.
    pub file_search: FileSearch,
    pub stdin: StdinSource,
}

impl WorkingFiles {
    /// The value of [`Self::shell_folder`] for the folder a host reports. A
    /// shell's `cd ..` can name another parent there than the resolved folder's.
    #[must_use]
    pub fn linked_folder(cwd: &str) -> Option<String> {
        let resolved = Path::new(cwd).canonicalize().ok()?;
        let same = if cfg!(windows) {
            // Windows resolves to a `\\?\` path in the case stored on disk.
            let native = |path: &str| path.trim_start_matches(r"\\?\").replace('/', r"\");
            native(resolved.to_str()?).eq_ignore_ascii_case(&native(cwd))
        } else {
            resolved == Path::new(cwd)
        };
        (!same).then(|| cwd.to_owned())
    }

    pub fn observe_environment(&mut self, names: impl Iterator<Item = String>) {
        Arc::make_mut(self.nonempty_environment.get_or_insert_with(Arc::default)).extend(names);
    }

    /// Writable roots that the agent may create on first use and that remain
    /// editable even inside a protected configuration home.
    pub fn creatable_roots(&self) -> impl Iterator<Item = &PathBuf> {
        self.skills.iter().chain(self.session_temp.iter())
    }

    pub fn roots(&self, read: bool) -> impl Iterator<Item = &PathBuf> {
        self.write
            .iter()
            .chain(self.creatable_roots())
            .chain(self.read.iter().filter(move |_| read))
    }
}
