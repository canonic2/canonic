//! Bind a host-selected file tool to model arguments, with no filesystem
//! access other than the host's explicit identity resolution. Tool names,
//! descriptions and model visibility remain application choices.
use super::{
    Error,
    edit::{self, Plan, Proposal},
    local, read,
    search::{Query, Search},
};
use crate::opencode::approval::{Check, Target};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    Read,
    Edit,
    Write,
    Patch,
    Glob,
    Grep,
}

enum Field {
    Text,
    Flag,
    Count,
}

impl Field {
    fn valid(&self, value: &Value) -> bool {
        match self {
            Self::Text => value.as_str().is_some_and(|s| !s.contains('\0')),
            Self::Flag => value.is_boolean(),
            Self::Count => value
                .as_u64()
                .is_some_and(|n| n > 0 && usize::try_from(n).is_ok()),
        }
    }
}

/// Resolve paths against this directory with the same host that authorizes
/// access and invokes the tool. Budgets are independent of model input.
pub struct Scope<'a> {
    pub directory: &'a Path,
    pub worktree: Option<&'a Path>,
    pub edits: edit::Limits,
    pub search_bytes: usize,
    pub search_results: usize,
}

/// Exact input to a read, including its normalized permission resource.
pub struct Read {
    path: PathBuf,
    target: Target,
    offset: usize,
    limit: usize,
}

impl Read {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// # Errors
    /// Returns any content rejection from [`local::Snapshot::page`].
    pub fn page<'a>(
        &self,
        snapshot: &'a local::Snapshot,
        limits: &read::Limits,
    ) -> Result<read::Content<'a>, Error> {
        snapshot.page(limits, self.offset, self.limit)
    }
}

/// A signed native read request. Bind the target once and check its
/// permissions before obtaining an authorized file or directory snapshot.
pub struct NativeRead {
    path: PathBuf,
    target: Target,
    range: read::native::Range,
}

impl NativeRead {
    #[must_use]
    pub fn schema() -> Value {
        let mut schema = Tool::Read.schema();
        schema["properties"]["offset"] = json!({"type":"integer"});
        schema
    }

    /// Validate every argument before consulting the host path resolver.
    ///
    /// # Errors
    /// Refuses additional arguments, invalid offsets or limits and
    /// unavailable paths. Negative offsets apply only to file content.
    pub fn prepare(
        input: &Value,
        scope: &Scope<'_>,
        resolve: impl FnOnce(&Path) -> Result<PathBuf, Error>,
    ) -> Result<Self, Error> {
        let fields = input.as_object().ok_or(Error::Input)?;
        if fields
            .keys()
            .any(|key| !matches!(key.as_str(), "offset" | "limit" | "path"))
        {
            return Err(Error::Input);
        }
        let name = input["path"]
            .as_str()
            .filter(|name| !name.contains('\0'))
            .ok_or(Error::Input)?;
        let offset = input
            .get("offset")
            .map(|value| value.as_i64().ok_or(Error::Input))
            .transpose()?;
        let limit = input
            .get("limit")
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .filter(|&n| n > 0)
                    .ok_or(Error::Input)
            })
            .transpose()?;
        let (path, target) = read_target(name, scope, resolve)?;
        Ok(Self {
            path,
            target,
            range: read::native::Range { offset, limit },
        })
    }
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn checks(&self) -> impl Iterator<Item = Check<'_>> {
        self.target.checks("read")
    }
    #[must_use]
    pub const fn range(&self) -> read::native::Range {
        self.range
    }
}

fn read_target(
    name: &str,
    scope: &Scope<'_>,
    resolve: impl FnOnce(&Path) -> Result<PathBuf, Error>,
) -> Result<(PathBuf, Target), Error> {
    if name.is_empty() {
        return Err(Error::Input);
    }
    let path = resolve(Path::new(name))?;
    let target = if path == scope.directory || path.parent().is_none() {
        Target::directory(&path, scope.directory, scope.worktree)
    } else {
        Target::file(&path, scope.directory, scope.worktree)
    }
    .map_err(|_| Error::Target)?;
    Ok((path, target))
}

/// The caller can provide a different backend for each variant.
pub enum Prepared<'a> {
    Read(Read),
    Edit(Plan<'a>),
    Search {
        directory: PathBuf,
        target: Target,
        search: Search<'a>,
    },
}

impl Prepared<'_> {
    #[must_use]
    pub fn checks(&self) -> Vec<Check<'_>> {
        match self {
            Self::Read(read) => read.target.checks("read").collect(),
            Self::Edit(plan) => plan.checks().collect(),
            Self::Search { target, search, .. } => target
                .external()
                .into_iter()
                .chain([search.check()])
                .collect(),
        }
    }
}

impl Tool {
    /// Optional file-tool visibility preset for the selected model alias
    /// and remote model ID. This is a presentation filter. Independently
    /// check permissions and host policy when publishing and executing.
    #[must_use]
    pub fn visible_for(self, alias: &str, model: &str, full_code_mode: bool) -> bool {
        match self {
            Self::Read => true,
            Self::Glob | Self::Grep => !full_code_mode,
            Self::Edit | Self::Write | Self::Patch => {
                let names = [alias.to_ascii_lowercase(), model.to_ascii_lowercase()];
                let patch = names.iter().any(|id| id.contains("gpt-"))
                    && !names
                        .iter()
                        .any(|id| id.contains("oss") || id.contains("gpt-4"));
                patch == (self == Self::Patch)
            }
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Glob => "glob",
            Self::Grep => "grep",
            Self::Edit => "edit",
            Self::Write => "write",
            Self::Patch => "patch",
        }
    }

    fn fields(self) -> &'static [(&'static str, Field, bool)] {
        use Field::{Count, Flag, Text};
        match self {
            Self::Read => &[
                ("path", Text, true),
                ("offset", Count, false),
                ("limit", Count, false),
            ],
            Self::Glob => &[
                ("pattern", Text, true),
                ("path", Text, false),
                ("hidden", Flag, false),
                ("limit", Count, false),
            ],
            Self::Grep => &[
                ("pattern", Text, true),
                ("literal", Flag, false),
                ("caseSensitive", Flag, false),
                ("path", Text, false),
                ("include", Text, false),
                ("limit", Count, false),
            ],
            Self::Edit => &[
                ("path", Text, true),
                ("oldString", Text, true),
                ("newString", Text, true),
                ("replaceAll", Flag, false),
            ],
            Self::Write => &[("path", Text, true), ("content", Text, true)],
            Self::Patch => &[("patchText", Text, true)],
        }
    }

    /// Advertise only selected tools. For example, choose patch for one
    /// model and edit and write for another.
    #[must_use]
    pub fn schema(self) -> Value {
        let mut required = vec![];
        let mut properties = serde_json::Map::new();
        for (name, field, needed) in self.fields() {
            if *needed {
                required.push(*name);
            }
            let schema = match field {
                Field::Text => json!({"type":"string"}),
                Field::Count => json!({"type":"integer","minimum":1,"maximum":usize::MAX}),
                Field::Flag => json!({"type":"boolean"}),
            };
            properties.insert((*name).to_owned(), schema);
        }
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
    }

    /// Bind the same arguments the model was offered. The resolver identifies
    /// existing and prospective paths without opening file contents.
    ///
    /// # Errors
    /// Refuses undeclared arguments, absolute search roots,
    /// missing values, invalid targets and exhausted budgets.
    pub fn prepare<'a>(
        self,
        input: &'a Value,
        scope: &Scope<'_>,
        mut resolve: impl FnMut(&Path) -> Result<PathBuf, Error>,
    ) -> Result<Prepared<'a>, Error> {
        let arguments = input.as_object().ok_or(Error::Input)?;
        let mut recognized = 0;
        for (name, field, needed) in self.fields() {
            match arguments.get(*name) {
                None if !needed => {}
                Some(v) if field.valid(v) => recognized += 1,
                _ => return Err(Error::Input),
            }
        }
        if recognized != arguments.len() {
            return Err(Error::Input);
        }
        let text = |key: &str| input[key].as_str().ok_or(Error::Input);
        let count = |key: &str, default: usize| {
            input[key]
                .as_u64()
                .and_then(|v| usize::try_from(v).ok())
                .unwrap_or(default)
        };
        let flag = |key: &str| input[key].as_bool().unwrap_or_default();
        let proposal = match self {
            Self::Edit => Proposal::Replace {
                path: text("path")?,
                old: text("oldString")?,
                new: text("newString")?,
                all: flag("replaceAll"),
            },
            Self::Write => Proposal::Write {
                path: text("path")?,
                content: text("content")?,
            },
            Self::Patch => Proposal::Patch(text("patchText")?),
            Self::Read => {
                let (path, target) = read_target(text("path")?, scope, resolve)?;
                return Ok(Prepared::Read(Read {
                    path,
                    target,
                    offset: count("offset", 1),
                    limit: count("limit", usize::MAX),
                }));
            }
            Self::Glob | Self::Grep => {
                return self.prepare_search(
                    input,
                    scope,
                    &mut resolve,
                    count("limit", Search::DEFAULT_LIMIT),
                );
            }
        };
        proposal
            .plan(scope.directory, scope.worktree, scope.edits, resolve)
            .map(Prepared::Edit)
    }

    fn prepare_search<'a>(
        self,
        input: &'a Value,
        scope: &Scope<'_>,
        resolve: &mut impl FnMut(&Path) -> Result<PathBuf, Error>,
        limit: usize,
    ) -> Result<Prepared<'a>, Error> {
        let base = Path::new(input["path"].as_str().unwrap_or("."));
        if base.as_os_str().is_empty()
            || base.has_root()
            || matches!(
                base.components().next(),
                Some(std::path::Component::Prefix(_))
            )
        {
            return Err(Error::Input);
        }
        let directory = resolve(base)?;
        let target = Target::directory(&directory, scope.directory, scope.worktree)
            .map_err(|_| Error::Target)?;
        let pattern = input["pattern"].as_str().ok_or(Error::Input)?;
        if pattern.is_empty() {
            return Err(Error::Input);
        }
        let query = if self == Self::Glob {
            Query::Glob(pattern)
        } else {
            Query::Grep {
                pattern,
                literal: input["literal"].as_bool().unwrap_or_default(),
                case_sensitive: input["caseSensitive"].as_bool().unwrap_or(true),
                include: input["include"].as_str(),
            }
        };
        let mut search = Search::opencode(query, scope.search_bytes);
        search.limit = limit.min(scope.search_results);
        search.hidden = input["hidden"].as_bool().unwrap_or_default();
        if search.limit == 0 || search.bytes == 0 {
            return Err(Error::Limit);
        }
        Ok(Prepared::Search {
            directory,
            target,
            search,
        })
    }
}
