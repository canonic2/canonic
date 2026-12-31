//! Shield's settings, which are keys of `config.yml` and `config.local.yml`:
//! reading them when review state loads, writing a command's change into
//! `config.local.yml`, and moving the settings an earlier checkpoint held into
//! that file once.
use super::{Context, Error, model::State};
use crate::configuration::settings::{
    self, DefaultMode, Enforcement, Fallback, History, Layer, Values,
};
use canonic_registry_kit::registrations::Registrations;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::{Arc, Mutex},
};

#[cfg(test)]
mod tests;

const LOCAL: &str = "config.local.yml";

struct Parsed {
    sources: Sources,
    layer: Layer,
}

#[derive(PartialEq, Eq)]
struct Sources {
    shared: String,
    local: Option<String>,
}

impl Sources {
    fn read(root: &Path) -> Result<Option<Self>, Error> {
        let _trace = crate::diagnostics::trace::span("settings.source_files");
        let selection = crate::layout::select(root)?;
        if selection.source == crate::layout::Source::Absent {
            return Ok(None);
        }
        let Some(shared) = text(&selection.file)? else {
            return Ok(None);
        };
        let local = text(&selection.bundle().join(LOCAL))?;
        Ok(Some(Self { shared, local }))
    }

    fn parse(&self) -> Result<Layer, Error> {
        crate::diagnostics::trace::count("settings.parses", 1);
        let shared: Layer = crate::policy::parse(&self.shared)?;
        if shared.reviewer.is_some() {
            return Err(Error::Invalid(
                "reviewer cannot be configured in shared config.yml; use config.local.yml or ~/.shield/reviewer.yml",
            ));
        }
        shared.validate()?;
        let local = match &self.local {
            Some(local) => crate::policy::parse(local)?,
            None => Layer::default(),
        };
        local.validate()?;
        Ok(shared.under(&local))
    }
}
// A single bounded pure decode, never file metadata or authority. Every use
// still reads both current files, including while holding the writer lock.
static LAST_PARSED: Mutex<Option<Arc<Parsed>>> = Mutex::new(None);
const PARSED_BYTES: usize = 64 * 1024;

/// Own parsed settings across one request's fresh, independently locked reads.
/// Legacy checkpoint settings are merged from each fresh state separately.
#[derive(Default)]
pub(in crate::review) struct Reader(Option<Arc<Parsed>>);

impl Reader {
    fn read(&mut self, root: &Path) -> Result<Option<Layer>, Error> {
        crate::diagnostics::trace::count("settings.source_reads", 1);
        // Discard the previous value on absence, read error or invalid bytes.
        let previous = self.0.take();
        let Some(sources) = Sources::read(root)? else {
            return Ok(None);
        };
        let cached = match previous.filter(|parsed| parsed.sources == sources) {
            Some(parsed) => {
                crate::diagnostics::trace::count("settings.request_reuses", 1);
                Some(parsed)
            }
            None => LAST_PARSED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .filter(|parsed| parsed.sources == sources)
                .cloned(),
        };
        if let Some(parsed) = cached {
            let layer = parsed.layer.clone();
            self.0 = Some(parsed);
            return Ok(Some(layer));
        }
        let layer = sources.parse()?;
        if sources
            .shared
            .len()
            .saturating_add(sources.local.as_ref().map_or(0, String::len))
            <= PARSED_BYTES
        {
            let parsed = Arc::new(Parsed {
                sources,
                layer: layer.clone(),
            });
            *LAST_PARSED
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::clone(&parsed));
            self.0 = Some(parsed);
        }
        Ok(Some(layer))
    }

    /// Use legacy values for unset keys and keep enforcement active when file
    /// settings cannot be read.
    fn current(&mut self, root: &Path, legacy: &Legacy) -> Values {
        match self.read(root) {
            Ok(Some(files)) => legacy.under(&files).values(),
            Ok(None) => legacy.layer().values(),
            Err(_) => {
                let mut values = legacy.layer().values();
                values.enforcement = Enforcement::Enabled;
                values
            }
        }
    }

    pub(in crate::review) fn load(&mut self, root: &Path, state: &mut State) {
        let taken = Legacy::take(state);
        if !taken.is_empty() {
            state.legacy_settings = taken;
        }
        state.settings = self.current(root, &state.legacy_settings);
    }
}

/// The settings of the policy files under `root`, local layer applied, or
/// `None` for a folder without `config.yml`.
///
/// # Errors
/// Refuses unreadable files and invalid settings.
pub(in crate::review) fn read(root: &Path) -> Result<Option<Layer>, Error> {
    Reader::default().read(root)
}

fn text(path: &Path) -> Result<Option<String>, Error> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
        Ok(_) => crate::application::read(path)
            .map(Some)
            .map_err(|_| Error::Invalid("policy file unreadable")),
    }
}

/// Read one effective settings value for callers with no retained reader.
pub(in crate::review) fn current(root: &Path, legacy: &Legacy) -> Values {
    Reader::default().current(root, legacy)
}

/// Load the checkpoint's legacy fields and overlay the current policy files.
pub(in crate::review) fn load(root: &Path, state: &mut State) {
    Reader::default().load(root, state);
}

/// Whether a checkpoint just decoded holds settings records, as earlier
/// formats did, without taking them.
pub(in crate::review) fn held(state: &State) -> bool {
    let operator = &state.operator;
    state.legacy_enforcement.is_some()
        || state.legacy_history_enabled.is_some()
        || state.legacy_history_limit.is_some()
        || !operator["path_access"].is_null()
        || operator["sources"]
            .as_object()
            .is_some_and(|sources| !sources.is_empty())
        || !operator["default"].is_null()
        || operator["integration"].get("ask_fallback").is_some()
}

/// The settings an earlier checkpoint held. A checkpoint written since holds
/// none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Legacy {
    enforcement: Option<bool>,
    history_enabled: Option<bool>,
    history_limit: Option<usize>,
    registries: Option<Registrations>,
    /// The checkpoint's `ask_fallback` record, read as default modes.
    default_mode: BTreeMap<String, DefaultMode>,
}

impl Legacy {
    fn take(state: &mut State) -> Self {
        let mut legacy = Self {
            enforcement: state.legacy_enforcement.take().map(|mode| mode.enabled),
            history_enabled: state.legacy_history_enabled.take(),
            history_limit: state
                .legacy_history_limit
                .take()
                .filter(|limit| (1..=settings::MAX_HISTORY_LIMIT).contains(limit)),
            ..Self::default()
        };
        let Some(operator) = state.operator.as_object_mut() else {
            return legacy;
        };
        // Earlier releases kept protected file access here. `access_paths`
        // decides those files now, so the record is dropped.
        operator.remove("path_access");
        let sources = operator.remove("sources");
        let default = operator.remove("default");
        let named = sources
            .as_ref()
            .and_then(Value::as_object)
            .is_some_and(|sources| !sources.is_empty())
            || default.as_ref().is_some_and(|default| !default.is_null());
        if named {
            legacy.registries = serde_json::from_value(json!({
                "sources": sources.unwrap_or_else(|| json!({})),
                "default": default.unwrap_or(Value::Null),
            }))
            .ok();
        }
        if let Some(fallbacks) = operator
            .get_mut("integration")
            .and_then(Value::as_object_mut)
            .and_then(|integration| integration.remove("ask_fallback"))
        {
            legacy.default_mode = settings::legacy_modes(fallbacks).unwrap_or_default();
            // No earlier fallback applied to a host that prompts; dropping one
            // keeps the decisions it gave.
            legacy
                .default_mode
                .retain(|agent, _| !settings::retired_fallback(agent));
        }
        legacy
    }

    pub(in crate::review) fn is_empty(&self) -> bool {
        self.layer().is_empty()
    }

    /// Put these settings back into an encoded checkpoint, as the earlier
    /// format held them, so values the files could not take yet are kept.
    /// Records the checkpoint already holds stay as they are.
    pub(in crate::review) fn keep(&self, checkpoint: &mut Value) {
        if let Some(enabled) = self.enforcement
            && checkpoint["enforcement"].is_null()
        {
            checkpoint["enforcement"] = json!(super::mode::Mode::with(enabled));
        }
        if let Some(enabled) = self.history_enabled
            && checkpoint["history_enabled"].is_null()
        {
            checkpoint["history_enabled"] = json!(enabled);
        }
        if let Some(limit) = self.history_limit
            && checkpoint["history_limit"].is_null()
        {
            checkpoint["history_limit"] = json!(limit);
        }
        if let Some(registries) = &self.registries {
            for (alias, source) in &registries.sources {
                if checkpoint["operator"]["sources"].get(alias).is_none() {
                    checkpoint["operator"]["sources"][alias] = json!(source);
                }
            }
            if checkpoint["operator"]["default"].is_null() {
                checkpoint["operator"]["default"] = json!(registries.default);
            }
        }
        if !self.default_mode.is_empty()
            && checkpoint["operator"]["integration"].is_object()
            && checkpoint["operator"]["integration"]["ask_fallback"].is_null()
        {
            let earlier: BTreeMap<_, _> = self
                .default_mode
                .iter()
                .map(|(agent, mode)| {
                    let fallback = match mode {
                        DefaultMode::DenyAsks => Fallback::Block,
                        DefaultMode::AllowAsks => Fallback::Allow,
                    };
                    (agent, fallback)
                })
                .collect();
            checkpoint["operator"]["integration"]["ask_fallback"] = json!(earlier);
        }
    }

    /// The policy files' settings over these. Registry aliases the files do
    /// not name stay enrolled, so moving them never drops a registry.
    fn under(&self, files: &Layer) -> Layer {
        let legacy = self.layer();
        let mut merged = legacy.under(files);
        if let (Some(earlier), Some(registries)) = (&legacy.registries, &mut merged.registries) {
            for (alias, source) in &earlier.sources {
                registries
                    .sources
                    .entry(alias.clone())
                    .or_insert_with(|| source.clone());
            }
            if registries.default.is_none() {
                registries.default.clone_from(&earlier.default);
            }
        }
        merged
    }

    /// These settings as a layer that sets only what the checkpoint held.
    fn layer(&self) -> Layer {
        let history =
            (self.history_enabled.is_some() || self.history_limit.is_some()).then_some(History {
                enabled: self.history_enabled,
                limit: self.history_limit,
            });
        Layer {
            enforcement: self.enforcement.map(|enabled| {
                if enabled {
                    Enforcement::Enabled
                } else {
                    Enforcement::Disabled
                }
            }),
            protection: None,
            default_mode: self.default_mode.clone(),
            ask_fallback: BTreeMap::new(),
            history,
            registries: self.registries.clone(),
            claude_auto_mode_review: None,
            approvals: BTreeMap::new(),
            reviewer: None,
        }
    }
}

/// The MCP tool approvals the policy files under `root` set, local layer
/// applied; none for a folder without policy files.
///
/// # Errors
/// Refuses unreadable files and invalid settings.
pub(crate) fn approvals(root: &Path) -> Result<BTreeMap<String, settings::Approval>, Error> {
    Ok(read(root)?.map_or_default(|layer| layer.approvals))
}

/// The project-local reviewer agent override in `.shield/config.local.yml`, if any.
///
/// # Errors
/// Refuses unreadable files and invalid settings.
pub(crate) fn configured_reviewer(root: &Path) -> Result<Option<settings::Reviewer>, Error> {
    Ok(read(root)?.and_then(|layer| layer.reviewer))
}

/// Whether `state` holds settings from an earlier checkpoint that its folder's
/// policy files can take.
pub(in crate::review) fn pending(state: &State) -> bool {
    !state.legacy_settings.is_empty() && crate::layout::configured(Path::new(&state.project_root))
}

/// Move the settings an earlier checkpoint held into `config.local.yml`,
/// for the keys the files leave unset, under the writer lock. Afterwards the
/// checkpoint written holds none of them.
///
/// # Errors
/// Refuses files Shield cannot read or write; the checkpoint keeps its
/// values and the next reader tries again.
pub(in crate::review) fn convert(state: &mut State) -> Result<(), Error> {
    let root = Path::new(&state.project_root);
    let files = read(root)?.ok_or(Error::Invalid("project configuration missing"))?;
    let target = state.legacy_settings.under(&files).values();
    let changes = files.changes_to(&target);
    if !changes.is_empty() {
        let context = Context::new(state.project_id.clone(), state.project_root.clone(), "cli");
        write_local(&context, root, &changes)?;
    }
    state.legacy_settings = Legacy::default();
    state.settings = current(root, &state.legacy_settings);
    Ok(())
}

/// Write `changes`, the keys a command sets, into `config.local.yml`, keeping
/// the file's text and formatting, after checking the result is valid
/// configuration. The setting in effect is then what the command chose.
///
/// # Errors
/// Refuses a folder without policy files, unreadable files and changes that
/// make the configuration invalid.
pub(in crate::review) fn write(context: &Context, changes: &Layer) -> Result<(), Error> {
    let root = Path::new(&context.project_root);
    if !crate::layout::configured(root) {
        return Err(Error::Invalid(
            "this project has no policy files; run shield init to create them",
        ));
    }
    write_local(context, root, changes)
}

fn write_local(context: &Context, root: &Path, changes: &Layer) -> Result<(), Error> {
    let selection = crate::layout::select(root)?;
    let shared = text(&selection.file)?.ok_or(Error::Invalid("project configuration missing"))?;
    let previous = text(&selection.bundle().join(LOCAL))?;
    let mut document: Value = match &previous {
        Some(previous) => crate::policy::parse(previous)?,
        None => json!({"schema_version":1}),
    };
    let fields = document
        .as_object_mut()
        .ok_or(Error::Invalid("config.local.yml must be a mapping"))?;
    settings::set_into(fields, changes);
    let written = crate::policy_files::write(previous.as_deref(), &document)?;
    crate::configuration::Candidate::from_layers(&shared, Some(&written.text))?;
    super::publication::projections::materialize(
        context,
        &BTreeMap::from([(LOCAL.to_owned(), written.text)]),
    )
}

/// The layer that sets native enforcement.
pub(in crate::review) fn enforcement(enabled: bool) -> Layer {
    Layer {
        enforcement: Some(Enforcement::from(enabled)),
        ..Layer::default()
    }
}

/// The layer that sets request history.
pub(in crate::review) fn history(enabled: bool, limit: usize) -> Layer {
    Layer {
        history: Some(History {
            enabled: Some(enabled),
            limit: Some(limit),
        }),
        ..Layer::default()
    }
}

/// The layer that sets the project's registries, whole.
pub(in crate::review) fn registries(registries: Registrations) -> Layer {
    Layer {
        registries: Some(registries),
        ..Layer::default()
    }
}

/// The layer that sets agents' default modes; deny-asks for agents the setup
/// no longer covers, so their choice leaves the files too.
pub(in crate::review) fn default_modes(modes: BTreeMap<String, DefaultMode>) -> Layer {
    Layer {
        default_mode: modes,
        ..Layer::default()
    }
}

/// The layer that sets the project-local reviewer agent override.
pub(in crate::review) fn reviewer(reviewer: settings::Reviewer) -> Layer {
    Layer {
        reviewer: Some(reviewer),
        ..Layer::default()
    }
}

/// Remove the `reviewer` key from `config.local.yml`, keeping all other local
/// settings and formatting intact. Returns whether a key was present.
pub(in crate::review) fn remove_reviewer(context: &Context) -> Result<bool, Error> {
    let root = Path::new(&context.project_root);
    if !crate::layout::configured(root) {
        return Err(Error::Invalid(
            "this project has no policy files; run shield init to create them",
        ));
    }
    let selection = crate::layout::select(root)?;
    let shared = text(&selection.file)?.ok_or(Error::Invalid("project configuration missing"))?;
    let Some(previous) = text(&selection.bundle().join(LOCAL))? else {
        return Ok(false);
    };
    let mut document: Value = crate::policy::parse(&previous)?;
    let fields = document
        .as_object_mut()
        .ok_or(Error::Invalid("config.local.yml must be a mapping"))?;
    if fields.remove("reviewer").is_none() {
        return Ok(false);
    }
    let written = crate::policy_files::write(Some(&previous), &document)?;
    crate::configuration::Candidate::from_layers(&shared, Some(&written.text))?;
    super::publication::projections::materialize(
        context,
        &BTreeMap::from([(LOCAL.to_owned(), written.text)]),
    )?;
    Ok(true)
}

/// Change the project's registries without review: in `config.local.yml`, as
/// a registry command does, or in a folder without policy files, where an
/// earlier checkpoint holds them.
#[cfg(test)]
pub(crate) fn registries_fixture(context: &Context, edit: impl FnOnce(&mut Registrations)) {
    let root = Path::new(&context.project_root);
    if crate::layout::configured(root) {
        let mut current = super::project::checkpoint(context)
            .unwrap()
            .settings
            .registries;
        edit(&mut current);
        write(context, &registries(current)).unwrap();
        return;
    }
    super::storage::Store::open(root)
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            edit(&mut state.settings.registries);
            state.legacy_settings.registries = Some(state.settings.registries.clone());
            Ok(json!({}))
        })
        .unwrap();
}

/// Turn request history on or off without review, like
/// [`registries_fixture`].
#[cfg(test)]
pub(crate) fn history_fixture(context: &Context, enabled: bool) {
    let root = Path::new(&context.project_root);
    if crate::layout::configured(root) {
        let limit = super::project::checkpoint(context)
            .unwrap()
            .settings
            .history_limit;
        write(context, &history(enabled, limit)).unwrap();
        return;
    }
    super::storage::Store::open(root)
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            state.settings.history_enabled = enabled;
            state.legacy_settings.history_enabled = Some(enabled);
            Ok(json!({}))
        })
        .unwrap();
}

/// Set `claude_auto_mode_review` in `config.local.yml` without review.
#[cfg(test)]
pub(crate) fn claude_auto_mode_review_fixture(context: &Context, enabled: bool) {
    let changes = Layer {
        claude_auto_mode_review: Some(enabled),
        ..Layer::default()
    };
    write(context, &changes).unwrap();
}

/// Set an agent's default mode without review, like [`registries_fixture`].
#[cfg(test)]
pub(crate) fn default_mode_fixture(context: &Context, agent: &str, mode: DefaultMode) {
    let root = Path::new(&context.project_root);
    if crate::layout::configured(root) {
        write(
            context,
            &default_modes(BTreeMap::from([(agent.to_owned(), mode)])),
        )
        .unwrap();
        return;
    }
    super::storage::Store::open(root)
        .unwrap()
        .update(context, &|| Ok(()), |state| {
            state.settings.default_mode.insert(agent.to_owned(), mode);
            state
                .legacy_settings
                .default_mode
                .insert(agent.to_owned(), mode);
            Ok(json!({}))
        })
        .unwrap();
}
