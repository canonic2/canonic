//! Bounded project document reads and declarative registry validation.

use crate::{
    cli::Selection,
    policy::{self, CustomRules, Pack, Request, resolution::normalized::Context},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    fs::File,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("filesystem access failed: {0}")]
    Read(#[from] std::io::Error),
    #[error(transparent)]
    Policy(#[from] policy::Error),
    #[error("candidate policy must be UTF-8")]
    Encoding,
    #[error("context must resolve to a directory with a UTF-8 path")]
    Context,
}

impl Error {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Policy(policy::Error::Interrupted) => "interrupted",
            Self::Context => "context",
            Self::Policy(policy::Error::Limit) => "resource-limit",
            Self::Read(_) => "io",
            Self::Encoding => "encoding",
            Self::Policy(policy::Error::Syntax | policy::Error::Schema(_)) => "invalid-document",
            Self::Policy(
                policy::Error::ArtifactMismatch
                | policy::Error::Contract(_)
                | policy::Error::Capabilities(_)
                | policy::Error::Engine { .. }
                | policy::Error::DirectoryOptionConflict(_)
                | policy::Error::McpDefaults { .. }
                | policy::Error::Resolution { .. }
                | policy::Error::Binding { .. },
            ) => "invalid-contract",
            Self::Policy(policy::Error::Format { .. }) => "unsupported-format",
        }
    }
}

pub(crate) fn read(path: &Path) -> Result<String, Error> {
    read_bounded(path, policy::MAX_DOCUMENT_BYTES)
}

fn read_bounded(path: &Path, limit: usize) -> Result<String, Error> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take((limit + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(policy::Error::Limit.into());
    }
    String::from_utf8(bytes).map_err(|_| Error::Encoding)
}

fn load(selection: &Selection) -> Result<(Vec<Pack>, Option<CustomRules>), Error> {
    if selection.pack.len() > 64 {
        return Err(policy::Error::Limit.into());
    }
    let packs = selection
        .pack
        .iter()
        .map(|path| Ok(Pack::from_yaml(&read(path)?)?))
        .collect::<Result<Vec<_>, Error>>()?;
    let custom = selection
        .rules
        .as_ref()
        .map(|path| -> Result<_, Error> { Ok(CustomRules::from_yaml(&read(path)?)?) })
        .transpose()?;
    let mut ids = BTreeSet::new();
    if packs.iter().any(|pack| !ids.insert(pack.id())) {
        return Err(policy::Error::Contract("duplicate pack identity").into());
    }
    Ok((packs, custom))
}

pub(crate) fn validate(selection: &Selection) -> Result<Value, Error> {
    let (packs, custom) = load(selection)?;
    Ok(
        json!({"schema_version":1,"mode":"preview","valid":true,"packs":packs.iter().map(Pack::id).collect::<Vec<_>>(),"custom_rules":custom.is_some()}),
    )
}

fn context(path: &Path) -> Result<String, Error> {
    let canonical = path.canonicalize()?;
    if !canonical.is_dir() {
        return Err(Error::Context);
    }
    canonical
        .into_os_string()
        .into_string()
        .map_err(|_| Error::Context)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cases {
    schema_version: u8,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    argv: Option<Vec<String>>,
    input: Option<policy::resolution::normalized::Input>,
    expected: policy::Decision,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    mcp: crate::mcp_connections::Connections,
}

/// The fixture case format. Format 1 cases named a pack profile.
const FIXTURE_FORMAT: u8 = 2;
const MAX_FIXTURE_FILES: usize = 16;
const MAX_FIXTURE_CASES: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub(crate) enum FixtureError {
    #[error(transparent)]
    Invocation(#[from] Error),
    #[error("fixture {path:?}: {source}")]
    File { path: PathBuf, source: Box<Error> },
}

impl FixtureError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Invocation(source) => source,
            Self::File { source, .. } => source.as_ref(),
        }
        .code()
    }
}

pub(crate) fn test_pack(input: &crate::cli::PackTest) -> Result<(Value, u8), FixtureError> {
    if input.cases.is_empty() {
        return Err(Error::from(policy::Error::Contract(
            "at least one fixture file is required",
        ))
        .into());
    }
    if input.cases.len() > MAX_FIXTURE_FILES {
        return Err(Error::from(policy::Error::Limit).into());
    }
    let (sources, packs): (Vec<_>, Vec<_>) = fixture_packs(input)?.into_iter().unzip();
    let cwd = context(Path::new("."))?;
    let fixture_context = Context {
        // Keep client configuration inside the fixture directory.
        working_files: Some(crate::location::WorkingFiles {
            home: Some(Path::new(&cwd).to_path_buf()),
            http_environment: Some(crate::http_client::Environment::default()),
            ..Default::default()
        }),
        cwd,
        environment: Some(
            input
                .request_path
                .iter()
                .map(|path| ("PATH".into(), path.clone()))
                .collect(),
        ),
    };

    let mut engines = BTreeMap::new();
    let batch = input.cases.len() > 1;
    let mut input_left = policy::MAX_DOCUMENT_BYTES;
    let mut output = batch.then_some(ReportBudget(policy::MAX_DOCUMENT_BYTES));
    let mut report =
        json!({"schema_version":1,"mode":"preview","pack":packs[0].id(),"passed":false});
    if let Some(output) = &mut output {
        report["files"] = json!([]);
        output.charge(&report).map_err(Error::from)?;
    }
    let mut passed = true;
    let mut files = Vec::new();
    for path in &input.cases {
        let evaluate = |case: &Case| -> Result<_, Error> {
            let key = json!([case.settings, case.mcp]).to_string();
            let at_capacity = engines.len() == MAX_FIXTURE_CASES;
            let engine = match engines.entry(key) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => {
                    if at_capacity {
                        return Err(policy::Error::Limit.into());
                    }
                    entry.insert(fixture_engine(&sources, &packs, case)?)
                }
            };
            fixture_evaluation(case, engine, &fixture_context, input.details)
        };
        let (result, file_passed) = fixture_file(path, &mut input_left, evaluate, output.as_mut())
            .map_err(|source| {
                if batch {
                    FixtureError::File {
                        path: path.clone(),
                        source: Box::new(source),
                    }
                } else {
                    source.into()
                }
            })?;
        passed &= file_passed;
        if batch {
            files.push(result);
        } else {
            report["cases"] = result;
        }
    }
    if batch {
        report["files"] = Value::Array(files);
    }
    report["passed"] = json!(passed);
    Ok((report, u8::from(!passed)))
}

/// Runs one fixture file and returns its pass status and cases, wrapped in a file entry for a batch.
fn fixture_file(
    path: &Path,
    input_left: &mut usize,
    mut evaluate: impl FnMut(&Case) -> Result<(policy::Decision, Option<Value>), Error>,
    output: Option<&mut ReportBudget>,
) -> Result<(Value, bool), Error> {
    #[derive(Deserialize)]
    struct Header {
        schema_version: Option<Value>,
    }
    let mut output = output
        .map(|budget| {
            // Preserve each supplied path's identity in the JSON report.
            let label = path
                .to_str()
                .ok_or(policy::Error::Contract("batch fixture path must be UTF-8"))?;
            Ok::<_, policy::Error>((budget, label))
        })
        .transpose()?;
    let source = read_bounded(path, *input_left)?;
    *input_left -= source.len();
    if policy::parse::<Header>(&source)
        .is_ok_and(|header| header.schema_version.is_some_and(|v| v != FIXTURE_FORMAT))
    {
        return Err(policy::Error::Contract(
            "fixture files use schema_version 2: cases name no profile and bind `settings`",
        )
        .into());
    }
    let cases: Cases = policy::parse(&source)?;
    if cases.schema_version != FIXTURE_FORMAT
        || cases.cases.is_empty()
        || cases.cases.len() > MAX_FIXTURE_CASES
    {
        return Err(policy::Error::Contract("unsupported fixture version or case count").into());
    }
    let mut names = BTreeSet::new();
    let mut results = Vec::with_capacity(cases.cases.len());
    let mut passed = true;
    for case in cases.cases {
        if case.name.trim().is_empty() || case.name.len() > 256 || !names.insert(case.name.clone())
        {
            return Err(
                policy::Error::Contract("fixture names must be nonempty and unique").into(),
            );
        }
        let (actual, evaluation) = evaluate(&case)?;
        let matches = actual == case.expected;
        passed &= matches;
        let mut result =
            json!({"name":case.name,"expected":case.expected,"actual":actual,"passed":matches});
        if !case.settings.is_empty() {
            result["settings"] = json!(case.settings);
        }
        if let Some(evaluation) = evaluation {
            result["evaluation"] = evaluation;
        }
        if let Some((budget, _)) = &mut output {
            budget.charge(&result)?;
        }
        results.push(result);
    }
    let cases = Value::Array(results);
    let Some((budget, label)) = output else {
        return Ok((cases, passed));
    };
    let mut file = json!({"path":label,"passed":false,"cases":[]});
    budget.charge(&file)?;
    file["passed"] = json!(passed);
    file["cases"] = cases;
    Ok((file, passed))
}

// Count compact JSON without allocating another copy. Each charge also reserves
// a separator, or the trailing newline for the enclosing report.
struct ReportBudget(usize);

impl ReportBudget {
    fn charge(&mut self, value: &Value) -> Result<(), policy::Error> {
        serde_json::to_writer(&mut *self, value).map_err(|_| policy::Error::Limit)?;
        self.write_all(b",").map_err(|_| policy::Error::Limit)
    }
}

impl Write for ReportBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or(io::ErrorKind::FileTooLarge)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn fixture_engine(
    sources: &[String],
    packs: &[Pack],
    case: &Case,
) -> Result<crate::configuration::Evaluator, policy::Error> {
    let selections = packs
        .iter()
        .enumerate()
        .map(|(index, pack)| {
            let mut selection =
                json!({"id":pack.id(),"version":pack.version(),"path":format!("pack{index}.yml")});
            if index == 0 && !case.settings.is_empty() {
                let (local, project): (serde_json::Map<_, _>, serde_json::Map<_, _>) = case
                    .settings
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone()))
                    .partition(|(name, _)| pack.executable_path_settings().contains(name));
                if !project.is_empty() {
                    selection["settings"] = json!(project);
                }
                if !local.is_empty() {
                    selection["local"] = json!({"settings":local});
                }
            }
            selection
        })
        .collect::<Vec<_>>();
    let config = json!({"schema_version":1,"packs":selections,"mcp":case.mcp}).to_string();
    let snapshot = crate::configuration::Candidate::from_yaml(&config)?.capture(sources, None)?;
    crate::configuration::Evaluator::new(vec![(policy::Scope::Project, snapshot)])
}

fn fixture_packs(input: &crate::cli::PackTest) -> Result<Vec<(String, Pack)>, Error> {
    if input.with_pack.len() >= 64 {
        return Err(policy::Error::Limit.into());
    }
    let mut ids = BTreeSet::new();
    std::iter::once(&input.pack)
        .chain(&input.with_pack)
        .map(|path| {
            let source = read(path)?;
            let pack = Pack::from_yaml(&source)?;
            if !ids.insert(pack.id().to_owned()) {
                return Err(policy::Error::Contract("duplicate pack identity").into());
            }
            Ok((source, pack))
        })
        .collect()
}

fn fixture_evaluation(
    case: &Case,
    engine: &crate::configuration::Evaluator,
    context: &Context,
    details: bool,
) -> Result<(policy::Decision, Option<Value>), Error> {
    match (&case.argv, &case.input) {
        (Some(argv), None) => {
            let request = Request {
                executable: argv
                    .first()
                    .ok_or(policy::Error::Contract("fixture executable required"))?
                    .clone(),
                arguments: argv[1..].to_vec(),
                cwd: context.cwd.clone(),
                project: context.cwd.clone(),
            };
            let evaluation = engine.evaluate(&request)?;
            let decision = evaluation.decision;
            let value = if details {
                Some(serde_json::to_value(evaluation)
                    .map_err(|_| policy::Error::Contract("fixture serialization failed"))?["evaluation"].take())
            } else {
                None
            };
            Ok((decision, value))
        }
        (None, Some(input)) => {
            input.validate(context, &context.cwd)?;
            let value = engine.evaluate_normalized(
                input,
                context,
                &context.cwd,
                None,
                &crate::evidence::now(),
                &|| Ok(()),
            )?;
            let actual = serde_json::from_value(value["decision"].clone())
                .map_err(|_| policy::Error::Contract("fixture decision unavailable"))?;
            Ok((actual, details.then_some(value)))
        }
        _ => Err(policy::Error::Contract("fixture requires exactly one of argv or input").into()),
    }
}
