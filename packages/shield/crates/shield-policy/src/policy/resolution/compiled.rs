//! Indexed scope postings and invocation dispatch; authority remains in the resolver.
mod invocations;
mod mcp;
mod workspace;
use crate::policy::{
    CustomRules, Error, Pack, Profile, Request,
    baseline::Behaviors,
    model,
    resolution::{index, normalized},
    rules::{
        Facts, Rule,
        patterns::{self, Provider},
        selectors,
    },
};
pub use mcp::ResolvedMcp;
use regex_automata::nfa::thompson::pikevm::PikeVM;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
/// The plan format this engine writes and loads. Change it whenever compiled
/// bytes would decide differently, such as how patterns are prepared, so
/// plans written before the change are rebuilt instead of loaded.
pub const FORMAT: &str = "SHPLAN21";
const MAGIC: &[u8] = FORMAT.as_bytes();
const HEADER: usize = 16;
const ENTRY: usize = 16;
pub const MAX_BYTES: usize = 512 * 1024 * 1024;
const MAX_ROWS: usize = 1_000_000;
const PATTERN_OWNER: usize = u32::MAX as usize;
type Timestamp = canonic_registry_kit::timestamp::Parts;

/// The clock interval in which the set of active custom rules stays the same.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct ExpirationWindow {
    since: Option<Timestamp>,
    until: Option<Timestamp>,
}

impl ExpirationWindow {
    ///
    /// # Errors
    /// Returns an error if the current policy time cannot be interpreted.
    pub fn contains_now(&self) -> Result<bool, Error> {
        let now = policy_time()?;
        Ok(self.since.is_none_or(|since| since <= now)
            && self.until.is_none_or(|until| now < until))
    }
}

fn policy_time() -> Result<Timestamp, Error> {
    canonic_registry_kit::timestamp::parse(&crate::evidence::policy_now())
        .ok_or(Error::Contract("current clock unavailable"))
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    engine: String,
    packs: Vec<PackMetadata>,
    custom: Option<CustomMetadata>,
    effective: serde_json::Value,
    historical_semantic: bool,
    /// Codex prefixes of active rules that allow, in owner order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    codex_prefixes: Vec<crate::policy::rules::agent_outputs::CodexPrefix>,
}
impl Metadata {
    fn validate(&self) -> Result<(), Error> {
        for pack in &self.packs {
            if pack.origins.len() > 1024 {
                return Err(Error::Limit);
            }
            pack.document.validate_schema()?;
            crate::policy::resolution::invocations::definitions(&pack.document)?;
            for precondition in &pack.document.preconditions {
                let mut precondition = precondition.clone();
                crate::graphql::descriptor(&mut precondition.conditions)?;
                for alternative in &mut precondition.requires_any {
                    crate::graphql::descriptor(alternative)?;
                }
                precondition.validate_bound()?;
            }
        }
        if let Some(custom) = &self.custom {
            custom.document.validate_schema()?;
        }
        Ok(())
    }
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PackMetadata {
    document: model::PackDocument,
    retained_legacy: bool,
    digest: String,
    semantic: bool,
    profile: Profile,
    origins: BTreeMap<String, crate::policy::resolution::provenance::Original>,
    baseline: crate::policy::baseline::Recognized,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CustomMetadata {
    document: model::CustomDocument,
    digest: String,
    semantic: bool,
    expirations: Vec<Timestamp>,
}
struct Entry {
    start: usize,
    end: usize,
    key_end: usize,
    owner: usize,
}
pub(crate) struct Plan {
    bytes: Vec<u8>,
    metadata: Metadata,
    table: usize,
    count: usize,
    custom: Option<CustomRules>,
    programs: Mutex<Programs>,
    /// Directory options declared by the selected packs and custom rules.
    directory_options: Vec<crate::policy::rules::directories::DirectoryOption>,
}
/// Executable prefixes from selected packs and rule prefixes under the active profiles.
fn codex_prefixes(
    packs: &[(Pack, Profile)],
    custom: Option<&CustomRules>,
) -> Vec<crate::policy::rules::agent_outputs::CodexPrefix> {
    use crate::policy::rules::agent_outputs::{CodexPrefix, codex_prefixes};

    let executables = packs.iter().flat_map(|(pack, _)| {
        pack.document
            .codex_executable_prefixes
            .iter()
            .map(|[executable]| CodexPrefix::executable(pack.id(), executable))
    });
    let rules = packs.iter().flat_map(|(pack, profile)| {
        pack.document
            .rules
            .iter()
            .map(move |rule| (rule, pack.id(), *profile))
    });
    let custom = custom.into_iter().flat_map(|custom| {
        custom
            .document
            .rules
            .iter()
            .map(|rule| (rule, "custom", Profile::Recommended))
    });
    executables
        .chain(
            rules
                .chain(custom)
                .flat_map(|(rule, owner, profile)| codex_prefixes(rule, owner, profile)),
        )
        .collect()
}
#[derive(Default)]
struct Programs {
    items: BTreeMap<String, Prepared>,
    bytes: usize,
}

struct CandidateRules {
    packs: Vec<(Pack, Profile)>,
    custom: Option<CustomRules>,
}
#[derive(Clone)]
enum Prepared {
    Pattern(Arc<PikeVM>),
    Graphql(Arc<serde_json::Value>),
}
fn encode_custom(
    encoding: &mut workspace::Encoding,
    owner: usize,
    mut custom: CustomRules,
) -> Result<CustomMetadata, Error> {
    encoding.patterns(std::mem::take(&mut custom.patterns))?;
    let mut expirations = Vec::new();
    for mut rule in std::mem::take(&mut custom.document.rules) {
        if let Some(expiry) = &rule.expires_at {
            expirations.push(canonic_registry_kit::timestamp::parse(expiry).ok_or(Error::Syntax)?);
        }
        encoding.detach(&mut rule.conditions)?;
        if let Some(requirements) = &mut rule.requirements {
            encoding.detach(requirements)?;
        }
        encoding.row(key(&rule, owner), &rule, owner)?;
    }
    expirations.sort_unstable();
    expirations.dedup();
    Ok(CustomMetadata {
        document: custom.document,
        digest: custom.digest,
        semantic: custom.semantic,
        expirations,
    })
}

fn argv_batch_fields(rule: &Rule, read_targets: bool) -> bool {
    rule.conditions.as_object().is_some_and(|fields| {
        fields
            .keys()
            .all(|key| ["domain", "executable", "cwd", "arguments"].contains(&key.as_str()))
    }) && rule.requirements.as_ref().is_none_or(|requirements| {
        read_targets
            && requirements
                .as_object()
                .is_some_and(|fields| fields.len() == 1)
            && requirements["targets"]
                .as_object()
                .is_some_and(|targets| targets.len() == 2)
            && requirements["targets"]["action"] == "read"
            && requirements["targets"]["all"].is_object()
    })
}

fn sole_regex(selector: &serde_json::Value) -> Option<&str> {
    if selector.as_object()?.len() != 1 {
        return None;
    }
    selector["regex"].as_str()
}

impl Plan {
    pub(crate) fn compile(
        packs: Vec<(Pack, Profile)>,
        custom: Option<CustomRules>,
        effective: serde_json::Value,
    ) -> Result<Self, Error> {
        let mut encoding = workspace::Encoding::new();
        let mut metadata = Metadata {
            engine: crate::policy::engine::current()
                .map_err(|_| Error::Syntax)?
                .to_string(),
            packs: vec![],
            custom: None,
            effective,
            historical_semantic: crate::policy::historical_semantic_selection(
                &packs
                    .iter()
                    .map(|(pack, profile)| (pack, *profile))
                    .collect::<Vec<_>>(),
                &custom.iter().collect::<Vec<_>>(),
            ),
            codex_prefixes: codex_prefixes(&packs, custom.as_ref()),
        };
        for (owner, (mut pack, profile)) in packs.into_iter().enumerate() {
            encoding.patterns(std::mem::take(&mut pack.patterns))?;
            for gate in &mut pack.document.preconditions {
                encoding.detach(&mut gate.conditions)?;
                for alternative in &mut gate.requires_any {
                    encoding.detach(alternative)?;
                }
            }
            for mut rule in std::mem::take(&mut pack.document.rules) {
                encoding.detach(&mut rule.conditions)?;
                if let Some(requirements) = &mut rule.requirements {
                    encoding.detach(requirements)?;
                }
                encoding.row(key(&rule, owner), &rule, owner)?;
            }
            metadata.packs.push(PackMetadata {
                retained_legacy: pack.document.retained_legacy,
                document: pack.document,
                digest: pack.digest,
                semantic: pack.semantic,
                profile,
                origins: pack.origins,
                baseline: pack.baseline,
            });
        }
        if let Some(custom) = custom {
            metadata.custom = Some(encode_custom(&mut encoding, metadata.packs.len(), custom)?);
        }
        encoding.finish_images()?;
        let encoded = encoding.metadata(&metadata)?;
        let length = encoding.wire_length();
        let mut rows = encoding.rows;
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(length).map_err(|_| Error::Limit)?;
        bytes.extend(MAGIC);
        number(&mut bytes, encoded.len())?;
        number(&mut bytes, rows.len())?;
        bytes.extend(encoded);
        let mut offset = bytes
            .len()
            .checked_add(rows.len() * ENTRY)
            .ok_or(Error::Limit)?;
        for (key, row, owner) in &rows {
            number(&mut bytes, offset)?;
            number(&mut bytes, key.len() + row.len())?;
            number(&mut bytes, key.len())?;
            number(&mut bytes, *owner)?;
            offset = offset
                .checked_add(key.len() + row.len())
                .ok_or(Error::Limit)?;
        }
        if offset > MAX_BYTES {
            return Err(Error::Limit);
        }
        if offset != length {
            return Err(Error::Syntax);
        }
        for (key, row, _) in rows {
            bytes.extend(key);
            bytes.extend(row);
        }
        // These postings and matcher images were encoded above from validated
        // typed owners. Keep structural/metadata admission without decoding and
        // validating every just-encoded rule and matcher a second time.
        let result = Self::load_authenticated(bytes)?;
        result.validate_rows(false)?;
        Ok(result)
    }
    #[cfg(test)]
    pub(crate) fn load(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::load_inner(bytes, true)
    }
    pub(crate) fn load_authenticated(bytes: Vec<u8>) -> Result<Self, Error> {
        Self::load_inner(bytes, false)
    }
    fn load_inner(bytes: Vec<u8>, full: bool) -> Result<Self, Error> {
        if bytes.len() < HEADER
            || bytes.len() > MAX_BYTES
            || bytes.get(..MAGIC.len()) != Some(MAGIC)
        {
            return Err(Error::Contract("invalid compiled policy format"));
        }
        let metadata_len = read_number(&bytes, 8)?;
        let count = read_number(&bytes, 12)?;
        if metadata_len > 4 * 1024 * 1024 || count > MAX_ROWS {
            return Err(Error::Limit);
        }
        let table = HEADER.checked_add(metadata_len).ok_or(Error::Limit)?;
        let body = table.checked_add(count * ENTRY).ok_or(Error::Limit)?;
        if body > bytes.len() {
            return Err(Error::Contract("truncated compiled plan"));
        }
        let mut metadata: Metadata =
            serde_json::from_slice(&bytes[HEADER..table]).map_err(|_| Error::Syntax)?;
        for pack in &mut metadata.packs {
            pack.document.retained_legacy = pack.retained_legacy;
        }
        if metadata.engine
            != crate::policy::engine::current()
                .map_err(|_| Error::Syntax)?
                .to_string()
            || metadata.packs.len() > 64
            || metadata.packs.iter().any(|p| !p.document.rules.is_empty())
            || metadata
                .custom
                .as_ref()
                .is_some_and(|c| !c.document.rules.is_empty())
        {
            return Err(Error::Contract("incompatible compiled metadata"));
        }
        metadata.validate()?;
        let directory_options = crate::policy::rules::directories::combine(
            metadata
                .packs
                .iter()
                .map(|pack| {
                    (
                        crate::policy::rules::directories::Source::Pack(&pack.document.id),
                        pack.document.directory_options.as_slice(),
                    )
                })
                .chain(metadata.custom.iter().map(|custom| {
                    (
                        crate::policy::rules::directories::Source::Project,
                        custom.document.directory_options.as_slice(),
                    )
                })),
        )?;
        let custom = metadata.custom.as_ref().map(|c| CustomRules {
            comparison_sources: None,
            document: model::CustomDocument::empty(),
            digest: c.digest.clone(),
            semantic: c.semantic,
            historical_semantic: metadata.historical_semantic,
            index: index::Index::new(std::iter::empty()),
            patterns: Arc::default(),
        });
        let result = Self {
            bytes,
            metadata,
            table,
            count,
            custom,
            programs: Mutex::default(),
            directory_options,
        };
        if full {
            result.validate_rows(true)?;
        }
        Ok(result)
    }

    /// Constructed images still check every encoded boundary, owner and order.
    /// Only untrusted images need to decode and validate the source records again.
    fn validate_rows(&self, full: bool) -> Result<(), Error> {
        shield_trace::count("policy.layout_checks", self.count as u64);
        if full {
            shield_trace::count("policy.posting_validations", self.count as u64);
        }
        let mut expected = self.table + self.count * ENTRY;
        let mut previous: &[u8] = &[];
        let mut historical_semantic = false;
        for position in 0..self.count {
            let entry = self.entry(position)?;
            let key = &self.bytes[entry.start..entry.key_end];
            if entry.start != expected || key < previous || std::str::from_utf8(&key[1..]).is_err()
            {
                return Err(Error::Contract("invalid compiled posting order"));
            }
            if full {
                let row = &self.bytes[entry.key_end..entry.end];
                if entry.owner == PATTERN_OWNER {
                    if key.get(1..).is_some_and(|k| k.starts_with(b"graphql:")) {
                        let model: serde_json::Value =
                            serde_json::from_slice(row).map_err(|_| Error::Syntax)?;
                        crate::graphql::validate_model(&model)?;
                    } else {
                        patterns::load(row)?;
                    }
                } else {
                    let mut rule: Rule = serde_json::from_slice(row).map_err(|_| Error::Syntax)?;
                    crate::graphql::descriptor(&mut rule.conditions)?;
                    if let Some(requirements) = &mut rule.requirements {
                        crate::graphql::descriptor(requirements)?;
                    }
                    rule.validate_for(entry.owner < self.metadata.packs.len())?;
                    historical_semantic |= (rule.legacy.is_some()
                        || rule.legacy_normalized.is_some())
                        && rule.semantic();
                    if let Some(pack) = self.metadata.packs.get(entry.owner) {
                        crate::policy::resolution::invocations::binding(&pack.document, &rule)?;
                    }
                    // Shared-body keys also carry dispatch bindings, so each
                    // must equal its rule's own key.
                    if self::key(&rule, entry.owner) != key {
                        return Err(Error::Contract("unsound compiled scope key"));
                    }
                }
            }
            expected = entry.end;
            previous = key;
        }
        if expected != self.bytes.len() {
            return Err(Error::Contract("trailing compiled data"));
        }
        if full && historical_semantic != self.metadata.historical_semantic {
            return Err(Error::Contract("inconsistent historical semantic coverage"));
        }
        Ok(())
    }
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub(crate) fn effective(&self) -> &serde_json::Value {
        &self.metadata.effective
    }
    pub(crate) fn codex_prefixes(&self) -> &[crate::policy::rules::agent_outputs::CodexPrefix] {
        &self.metadata.codex_prefixes
    }

    pub(crate) fn disable_legacy_node_prefix_trust(&mut self) {
        for prefix in &mut self.metadata.codex_prefixes {
            prefix.trust_project_node_scripts = false;
            prefix.trust_project_node_tests = false;
        }
    }

    pub(crate) fn disable_executable_prefixes(&mut self) {
        self.metadata
            .codex_prefixes
            .retain(|prefix| prefix.pattern.len() > 1);
    }

    /// Keep narrow rules for legacy policy and exact alternate spellings.
    /// A selected executable prefix replaces narrower patterns in this view.
    pub(crate) fn remove_covered_codex_prefixes(&mut self) {
        let executables: BTreeSet<_> = self
            .metadata
            .codex_prefixes
            .iter()
            .filter(|prefix| prefix.pattern.len() == 1)
            .flat_map(|prefix| prefix.pattern[0].iter().cloned())
            .collect();
        if executables.is_empty() {
            return;
        }
        self.metadata.codex_prefixes.retain_mut(|prefix| {
            let [head, _, ..] = prefix.pattern.as_mut_slice() else {
                return true;
            };
            head.retain(|name| !executables.contains(name));
            !head.is_empty()
        });
    }
    pub(crate) fn directory_options(
        &self,
    ) -> &[crate::policy::rules::directories::DirectoryOption] {
        &self.directory_options
    }
    /// Each selected pack's code variable declarations, in selection order.
    pub(crate) fn code_variables(
        &self,
    ) -> impl Iterator<Item = (&str, &[crate::policy::rules::code_variables::CodeVariable])> {
        self.metadata.packs.iter().map(|pack| {
            (
                pack.document.id.as_str(),
                pack.document.code_variables.as_slice(),
            )
        })
    }
    pub(crate) fn time_sensitive(&self) -> bool {
        self.metadata
            .custom
            .as_ref()
            .is_some_and(|c| !c.expirations.is_empty())
    }
    pub(crate) fn expiration_window(&self) -> Result<Option<ExpirationWindow>, Error> {
        let Some(custom) = self
            .metadata
            .custom
            .as_ref()
            .filter(|c| !c.expirations.is_empty())
        else {
            return Ok(None);
        };
        let now = policy_time()?;
        let (past, future) = custom
            .expirations
            .split_at(custom.expirations.partition_point(|expiry| *expiry <= now));
        Ok(Some(ExpirationWindow {
            since: past.last().copied(),
            until: future.first().copied(),
        }))
    }
    pub(crate) fn semantic(&self) -> bool {
        self.metadata.packs.iter().any(|p| p.semantic)
            || self.metadata.custom.as_ref().is_some_and(|c| c.semantic)
    }

    /// The observed files cover every possible nonempty batch. Refuse rules
    /// that could distinguish a smaller batch or a different operand order.
    pub(crate) fn find_batch_invariant(
        &self,
        executable: &str,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.argv_batch_invariant(executable, checkpoint, |rule, reviewed, profile| {
            // Every checked wc batch has only read targets. Rules requiring
            // at least one write or remove target cannot match any subset.
            if let Some(targets) = rule.conditions.get("targets")
                && matches!(targets["action"].as_str(), Some("write" | "remove"))
                && targets["any"].is_object()
            {
                return true;
            }
            if reviewed.contains(Behaviors::FIND_EXEC) {
                match rule.id.as_str() {
                    // Every possible invocation includes explicit file operands:
                    // the child is wc -l with only non-option paths, and the
                    // supplemental rules check every operand independently.
                    "stdin-wc" | "read-wc-checked-operands" | "block-wc-indirect-effect" => {
                        return true;
                    }
                    // Every operand has the same read requirement.
                    "read-wc" => {
                        return rule.decision.selected(profile) == crate::policy::Decision::Allow
                            && rule.on_unmet.as_ref().is_some_and(|unmet| {
                                unmet.decision.selected(profile) == crate::policy::Decision::Deny
                            });
                    }
                    _ => {}
                }
            }
            argv_batch_fields(rule, false)
                && rule
                    .conditions
                    .get("arguments")
                    .is_none_or(|grammar| grammar["kind"] == "any")
        })
    }

    pub(crate) fn reader_glob_order_invariant(
        &self,
        executable: &str,
        first_glob: usize,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        self.argv_batch_invariant(executable, checkpoint, |rule, reviewed, _| {
            // Glob expansion already requires portable reader argv, and every
            // expanded path starts with its directory, never `-`, so the
            // indirect-effect guards cannot match one. The supplemental
            // Baseline rules check each operand independently. An expansion
            // consumed by a preceding value option (`tail -n dir/*`) goes
            // unchecked, which is safe only because each of these rules'
            // value options takes a number or keyword that the reader
            // rejects before opening any file. A rule whose value option
            // takes a path must not join this list.
            if reviewed.contains(Behaviors::CONTAINER_READ)
                && matches!(
                    rule.id.as_str(),
                    "read-cat-checked-operands"
                        | "read-head-checked-operands"
                        | "read-tail-checked-operands"
                        | "read-wc-checked-operands"
                        | "block-tail-indirect-effect"
                        | "block-wc-indirect-effect"
                )
            {
                return true;
            }
            if !argv_batch_fields(rule, true) {
                return false;
            }
            let grammar = &rule.conditions["arguments"];
            if grammar.is_null() || grammar["kind"] == "any" {
                return true;
            }
            // Glob expansions emit non-option paths. Only a fixed prefix or
            // an option value could consume one positionally. Model prefixes
            // before expansion and values that cannot match file paths.
            grammar["kind"] == "options"
                && grammar.get("leading").is_none()
                && grammar
                    .get("optional_values")
                    .is_none_or(|values| values.as_array().is_some_and(Vec::is_empty))
                && grammar["prefix"].as_array().is_some_and(|prefix| {
                    prefix
                        .iter()
                        .skip(first_glob)
                        .all(|value| sole_regex(value) == Some("-[0-9]+"))
                })
                && grammar["values"].as_array().is_some_and(|values| {
                    values.iter().all(|value| {
                        matches!(sole_regex(&value["match"]), Some("[0-9]+" | "\\+?[0-9]+"))
                    })
                })
        })
    }

    fn argv_batch_invariant(
        &self,
        executable: &str,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        invariant: impl Fn(&Rule, Behaviors, Profile) -> bool,
    ) -> Result<bool, Error> {
        use crate::policy::rules::directories::Executable;
        if self.semantic()
            || self.metadata.historical_semantic
            || self
                .directory_options
                .iter()
                .any(|option| match &option.executable {
                    Executable::Name(name) => name == executable,
                    Executable::OneOf { one_of } => one_of.iter().any(|name| name == executable),
                })
        {
            return Ok(false);
        }
        for gate in self
            .metadata
            .packs
            .iter()
            .flat_map(|pack| &pack.document.preconditions)
        {
            checkpoint()?;
            if gate.conditions["domain"] == "argv"
                && self.could_match_executable(&gate.conditions, executable)?
            {
                return Ok(false);
            }
        }
        for prefix in (0..=4)
            .map(|kind| query(kind, executable))
            .chain([query(8, "argv"), query(8, "exact_request")])
        {
            let mut end = prefix.clone();
            *end.last_mut().ok_or(Error::Syntax)? = 1;
            for position in self.bound(&prefix, false)?..self.bound(&end, false)? {
                checkpoint()?;
                if (2..=4).contains(&prefix[0]) {
                    return Ok(false);
                }
                let entry = self.entry(position)?;
                let bytes = &self.bytes[entry.key_end..entry.end];
                if !executable_candidate(bytes, executable)? {
                    continue;
                }
                let rule: Rule = serde_json::from_slice(bytes).map_err(|_| Error::Syntax)?;
                let conditions = &rule.conditions;
                if conditions["domain"] == "exact_request" {
                    if conditions["input"]["kind"] == "argv"
                        && conditions["input"]["executable"] == executable
                    {
                        return Ok(false);
                    }
                    continue;
                }
                if !self.could_match_executable(conditions, executable)? {
                    continue;
                }
                // Custom rules own the index after the packs.
                let (reviewed, profile) = self
                    .metadata
                    .packs
                    .get(entry.owner)
                    .map_or((Behaviors::default(), Profile::Recommended), |pack| {
                        (pack.baseline.behaviors(&rule.id), pack.profile)
                    });
                if !invariant(&rule, reviewed, profile) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn could_match_executable(
        &self,
        conditions: &serde_json::Value,
        executable: &str,
    ) -> Result<bool, Error> {
        conditions.get("executable").map_or(Ok(true), |selector| {
            selectors::executable_matches(selector, executable, self)
        })
    }

    #[cfg(test)]
    pub(crate) fn evaluate(
        &self,
        request: &Request,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        known_cwd: bool,
        known_arguments: bool,
    ) -> Result<crate::policy::Evaluation, Error> {
        let input = normalized::Input::Argv {
            executable: request.executable.clone(),
            arguments: request.arguments.clone(),
            original_input: serde_json::json!({}),
        };
        let context = normalized::Context {
            working_files: None,
            cwd: request.cwd.clone(),
            environment: None,
        };
        let now = crate::evidence::now();
        let facts = Facts {
            input: &input,
            context: &context,
            executable: None,
            now: &now,
            known_cwd,
            known_arguments,
            command_environment: None,
            locations: Some(&crate::policy::rules::resources::Unavailable),
            container_read: None,
            effects: None,
        };
        self.evaluate_input(request, &facts, checkpoint)
    }
    #[cfg(test)]
    pub(crate) fn evaluate_input(
        &self,
        request: &Request,
        facts: &Facts<'_>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<crate::policy::Evaluation, Error> {
        self.evaluate_normalized_input(request, facts, None, true, checkpoint)
    }

    pub(crate) fn evaluate_normalized_input(
        &self,
        request: &Request,
        facts: &Facts<'_>,
        mcp: Option<&ResolvedMcp>,
        match_exact: bool,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<crate::policy::Evaluation, Error> {
        request.validate()?;
        let CandidateRules { mut packs, custom } =
            self.candidate_rules(request, facts, match_exact, checkpoint)?;
        self.bind_mcp_candidates(facts, mcp, &mut packs)?;
        let selected: Vec<_> = packs.iter().map(|(p, profile)| (p, *profile)).collect();
        let customs: Vec<_> = custom.as_ref().into_iter().collect();
        let mut evaluation = crate::policy::evaluate_facts(
            &selected,
            &customs,
            request,
            facts,
            false,
            checkpoint,
            if facts.known_arguments && self.semantic() {
                crate::effects::classify(request)
            } else {
                None
            },
            Some(self),
        )?;
        self.constrain_historical_effects(request, facts, &mut evaluation);
        if let Some(observer) = facts.locations {
            observer.ensure_budget()?;
        }
        checkpoint()?;
        Ok(evaluation)
    }

    fn candidate_rules(
        &self,
        request: &Request,
        facts: &Facts<'_>,
        match_exact: bool,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<CandidateRules, Error> {
        let mut packs = self
            .metadata
            .packs
            .iter()
            .map(|p| {
                (
                    Pack {
                        comparison_source: None,
                        document: p.document.descriptor(|gate| gate.candidate(facts)),
                        executable_path_variables: Vec::new(),
                        digest: p.digest.clone(),
                        semantic: p.semantic,
                        // These descriptors contain only query candidates; retain
                        // the full selection's historical coverage obligation.
                        historical_semantic: self.metadata.historical_semantic,
                        index: index::Index::new(std::iter::empty()),
                        patterns: Arc::default(),
                        resolution: Vec::new(),
                        origins: p.origins.clone(),
                        baseline: p.baseline.clone(),
                    },
                    p.profile,
                )
            })
            .collect::<Vec<_>>();
        let mut custom = self.custom.as_ref().map(|c| CustomRules {
            comparison_sources: None,
            document: model::CustomDocument::empty(),
            digest: c.digest.clone(),
            semantic: c.semantic,
            historical_semantic: c.historical_semantic,
            index: index::Index::new(std::iter::empty()),
            patterns: Arc::default(),
        });
        let argv = matches!(facts.input, normalized::Input::Argv { .. });
        if argv || crate::policy::rules::legacy_read(request, facts) {
            if argv {
                self.collect_invocations(request, &mut packs, checkpoint)?;
            }
            let mut q = query(0, &request.executable);
            for length in 0..=request.arguments.len() {
                self.collect(&q, &mut packs, &mut custom, checkpoint, None)?;
                if let Some(arg) = request.arguments.get(length) {
                    q.extend(arg.as_bytes());
                    q.push(0);
                }
            }
            q[0] = 1;
            self.collect(&q, &mut packs, &mut custom, checkpoint, None)?;
        }
        let domain = match facts.input {
            normalized::Input::Argv { .. } => "argv",
            normalized::Input::Shell { .. } => "shell",
            normalized::Input::File { .. } => "file",
            normalized::Input::Web { .. } => "web",
            normalized::Input::Mcp { .. } => "mcp",
            normalized::Input::Unknown { .. } => "unknown",
        };
        for domain in std::iter::once(domain).chain(match_exact.then_some("exact_request")) {
            self.collect(
                &query(8, domain),
                &mut packs,
                &mut custom,
                checkpoint,
                (domain == "argv").then_some(request.executable.as_str()),
            )?;
        }
        Ok(CandidateRules { packs, custom })
    }

    fn bind_mcp_candidates(
        &self,
        facts: &Facts<'_>,
        mcp: Option<&ResolvedMcp>,
        packs: &mut [(Pack, Profile)],
    ) -> Result<(), Error> {
        if matches!(facts.input, normalized::Input::Mcp { .. }) {
            let empty = BTreeMap::new();
            for (owner, (pack, _)) in packs.iter_mut().enumerate() {
                pack.bind_mcp_scopes(
                    mcp.and_then(|mcp| mcp.bindings.get(owner))
                        .unwrap_or(&empty),
                    self,
                )?;
            }
        }
        Ok(())
    }

    /// The candidate set uses literal argv, independent of cwd. Check even
    /// rules that did not match in the reported directory, since a narrower
    /// restriction might match at the actual launch directory.
    pub(crate) fn shell_policy_is_argv_only(
        &self,
        request: &Request,
        source: &str,
    ) -> Result<bool, Error> {
        use crate::policy::rules::directories::Executable;
        if self
            .directory_options
            .iter()
            .any(|option| match &option.executable {
                Executable::Name(name) => {
                    selectors::executable_literal_matches(name, &request.executable)
                }
                Executable::OneOf { one_of } => one_of
                    .iter()
                    .any(|name| selectors::executable_literal_matches(name, &request.executable)),
            })
        {
            return Ok(false);
        }
        let input = normalized::Input::Argv {
            executable: request.executable.clone(),
            arguments: request.arguments.clone(),
            original_input: serde_json::json!({}),
        };
        let context = normalized::Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        };
        let facts = Facts {
            input: &input,
            context: &context,
            executable: None,
            now: "",
            known_cwd: false,
            known_arguments: true,
            command_environment: None,
            locations: None,
            container_read: None,
            effects: None,
        };
        let CandidateRules { packs, custom } =
            self.candidate_rules(request, &facts, false, &|| Ok(()))?;
        let only_fields = |value: &serde_json::Value, fields: &[&str]| {
            value
                .as_object()
                .is_some_and(|object| object.keys().all(|key| fields.contains(&key.as_str())))
        };
        for (pack, _) in &packs {
            for gate in &pack.document.preconditions {
                if gate.domain() == "shell"
                    || gate.domain() == "argv"
                        && self.argv_could_match(&gate.conditions, request)?
                        && (!only_fields(&gate.conditions, &["domain", "executable", "arguments"])
                            || !gate.requires_any.iter().all(|alternative| {
                                only_fields(alternative, &["executable", "arguments"])
                            }))
                {
                    return Ok(false);
                }
            }
        }
        for rule in packs
            .iter()
            .flat_map(|(pack, _)| &pack.document.rules)
            .chain(custom.iter().flat_map(|rules| &rules.document.rules))
        {
            if self.argv_could_match(&rule.conditions, request)?
                && (rule.legacy.is_some()
                    || rule.legacy_normalized.is_some()
                    || !only_fields(&rule.conditions, &["domain", "executable", "arguments"])
                    || rule
                        .requirements
                        .as_ref()
                        .is_some_and(|requirements| !only_fields(requirements, &["arguments"])))
            {
                return Ok(false);
            }
        }
        let shell = query(8, "shell");
        Ok(self.bound(&shell, false)? == self.bound(&shell, true)?
            && !self.has_exact_shell_request(source, |_| true, &|| Ok(()))?)
    }

    pub(crate) fn has_exact_shell_request(
        &self,
        source: &str,
        could_match: impl Fn(&serde_json::Value) -> bool,
        checkpoint: &dyn Fn() -> Result<(), Error>,
    ) -> Result<bool, Error> {
        let exact = query(8, "exact_request");
        for position in self.bound(&exact, false)?..self.bound(&exact, true)? {
            checkpoint()?;
            let entry = self.entry(position)?;
            let rule: Rule = serde_json::from_slice(&self.bytes[entry.key_end..entry.end])
                .map_err(|_| Error::Syntax)?;
            let input = &rule.conditions["input"];
            if input["kind"] == "shell"
                && input["source"].as_str() == Some(source)
                && could_match(&rule.conditions)
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn argv_could_match(
        &self,
        conditions: &serde_json::Value,
        request: &Request,
    ) -> Result<bool, Error> {
        if !self.could_match_executable(conditions, &request.executable)? {
            return Ok(false);
        }
        conditions.get("arguments").map_or(Ok(true), |grammar| {
            Ok(
                crate::policy::rules::argument_rules::matches(grammar, &request.arguments, self)?
                    .failures
                    .is_empty(),
            )
        })
    }

    fn constrain_historical_effects(
        &self,
        request: &Request,
        facts: &Facts<'_>,
        evaluation: &mut crate::policy::Evaluation,
    ) {
        let argv = matches!(facts.input, normalized::Input::Argv { .. });
        if self.metadata.historical_semantic
            && (argv || crate::policy::rules::legacy_read(request, facts))
        {
            evaluation.semantic_coverage = Some("incomplete-possible-effects-v1");
            let exact = evaluation.matches.iter().any(|matched| {
                matched.exact_request
                    && matched.applied
                    && matched.decision == crate::policy::Decision::Allow
            });
            if !argv || !exact {
                evaluation.decision = evaluation.decision.max(crate::policy::Decision::Ask);
                if evaluation.decision == crate::policy::Decision::Ask {
                    evaluation.reason = "incomplete-effect-evidence";
                }
            }
        }
    }
    fn collect(
        &self,
        query: &[u8],
        packs: &mut [(Pack, Profile)],
        custom: &mut Option<CustomRules>,
        checkpoint: &dyn Fn() -> Result<(), Error>,
        executable: Option<&str>,
    ) -> Result<(), Error> {
        for position in self.bound(query, false)?..self.bound(query, true)? {
            checkpoint()?;
            let entry = self.entry(position)?;
            let bytes = &self.bytes[entry.key_end..entry.end];
            if let Some(executable) = executable
                && !executable_candidate(bytes, executable)?
            {
                continue;
            }
            shield_trace::count("policy.collected_rules", 1);
            shield_trace::count("policy.collected_bytes", (entry.end - entry.key_end) as u64);
            let mut rule: Rule = serde_json::from_slice(bytes).map_err(|_| Error::Syntax)?;
            rule.prepare();
            if let Some((pack, _)) = packs.get_mut(entry.owner) {
                pack.document.rules.push(rule);
            } else {
                custom
                    .as_mut()
                    .ok_or(Error::Contract("missing custom owner"))?
                    .document
                    .rules
                    .push(rule);
            }
        }
        Ok(())
    }
    fn entry(&self, position: usize) -> Result<Entry, Error> {
        if position >= self.count {
            return Err(Error::Syntax);
        }
        let at = self.table + position * ENTRY;
        let start = read_number(&self.bytes, at)?;
        let length = read_number(&self.bytes, at + 4)?;
        let key_len = read_number(&self.bytes, at + 8)?;
        let owner = read_number(&self.bytes, at + 12)?;
        let end = start.checked_add(length).ok_or(Error::Limit)?;
        let key_end = start.checked_add(key_len).ok_or(Error::Limit)?;
        if start < self.table + self.count * ENTRY
            || end > self.bytes.len()
            || key_len < 3
            || key_end >= end
            || key_len > 65536
            || self.bytes.get(key_end - 1) != Some(&0)
        {
            return Err(Error::Contract("invalid compiled posting bounds"));
        }
        let kind = self.bytes[start];
        if (owner == PATTERN_OWNER && (kind != 9 || length > patterns::MAX_PATTERN_BYTES + 65536))
            || (owner != PATTERN_OWNER
                && (kind > 8
                    || length > 2 * 1024 * 1024
                    || owner > self.metadata.packs.len()
                    || (owner == self.metadata.packs.len() && self.metadata.custom.is_none())))
        {
            return Err(Error::Contract("invalid compiled posting owner"));
        }
        Ok(Entry {
            start,
            end,
            key_end,
            owner,
        })
    }
    fn bound(&self, query: &[u8], inclusive: bool) -> Result<usize, Error> {
        let (mut low, mut high) = (0, self.count);
        while low < high {
            let mid = low + (high - low) / 2;
            let entry = self.entry(mid)?;
            let key = &self.bytes[entry.start..entry.key_end];
            if key < query || (inclusive && key == query) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        Ok(low)
    }
}
impl Plan {
    fn program(&self, key: &str) -> Result<Arc<PikeVM>, Error> {
        let existing = self
            .programs
            .lock()
            .map_err(|_| Error::Contract("pattern cache unavailable"))?
            .items
            .get(key)
            .cloned();
        let vm = if let Some(Prepared::Pattern(vm)) = existing {
            vm
        } else {
            let q = query(9, key);
            let entry = self.entry(self.bound(&q, false)?)?;
            if &self.bytes[entry.start..entry.key_end] != q.as_slice()
                || entry.owner != PATTERN_OWNER
            {
                return Err(Error::Contract("missing prepared pattern"));
            }
            let vm = Arc::new(patterns::load(&self.bytes[entry.key_end..entry.end])?);
            let mut cache = self
                .programs
                .lock()
                .map_err(|_| Error::Contract("pattern cache unavailable"))?;
            if let Some(Prepared::Pattern(existing)) = cache.items.get(key) {
                return Ok(existing.clone());
            }
            let bytes = cache
                .bytes
                .checked_add(vm.get_nfa().memory_usage())
                .ok_or(Error::Limit)?;
            if bytes > patterns::MAX_PREPARED_BYTES {
                return Err(Error::Limit);
            }
            cache.bytes = bytes;
            cache
                .items
                .insert(key.into(), Prepared::Pattern(vm.clone()));
            vm
        };
        Ok(vm)
    }
}
impl Provider for Plan {
    fn model(&self, key: &str) -> Result<Arc<serde_json::Value>, Error> {
        if !key.starts_with("graphql:") {
            return Err(Error::Contract("invalid GraphQL model key"));
        }
        if let Some(Prepared::Graphql(model)) = self
            .programs
            .lock()
            .map_err(|_| Error::Contract("prepared cache unavailable"))?
            .items
            .get(key)
        {
            return Ok(model.clone());
        }
        let q = query(9, key);
        let entry = self.entry(self.bound(&q, false)?)?;
        if self.bytes[entry.start..entry.key_end] != q || entry.owner != PATTERN_OWNER {
            return Err(Error::Contract("missing prepared GraphQL model"));
        }
        let row = &self.bytes[entry.key_end..entry.end];
        let model: Arc<serde_json::Value> =
            Arc::new(serde_json::from_slice(row).map_err(|_| Error::Syntax)?);
        let mut cache = self
            .programs
            .lock()
            .map_err(|_| Error::Contract("prepared cache unavailable"))?;
        if let Some(Prepared::Graphql(existing)) = cache.items.get(key) {
            return Ok(existing.clone());
        }
        let bytes = cache
            .bytes
            .checked_add(row.len().checked_mul(16).ok_or(Error::Limit)?)
            .ok_or(Error::Limit)?;
        if bytes > patterns::MAX_PREPARED_BYTES {
            return Err(Error::Limit);
        }
        cache.bytes = bytes;
        cache
            .items
            .insert(key.into(), Prepared::Graphql(model.clone()));
        crate::graphql::record("graphql.model_loaded");
        Ok(model)
    }
    fn matches(&self, key: &str, value: &str) -> Result<bool, Error> {
        patterns::run(self.program(key)?.as_ref(), value)
    }
    fn work(&self, key: &str, value: &str) -> Result<usize, Error> {
        patterns::work(self.program(key)?.as_ref(), value)
    }
}

fn query(kind: u8, name: &str) -> Vec<u8> {
    let mut q = vec![kind];
    q.extend(name.as_bytes());
    q.push(0);
    q
}
fn key(rule: &Rule, owner: usize) -> Vec<u8> {
    invocations::key(rule, scope_key(rule), owner)
}
fn scope_key(rule: &Rule) -> Vec<u8> {
    let c = &rule.conditions;
    if let Some(executable) = rule.executable() {
        let arguments = &c["arguments"];
        let kind = arguments["kind"].as_str().unwrap_or("any");
        let prefix: Vec<_> =
            if ["exact", "prefix"].contains(&kind) && arguments.get("leading").is_none() {
                arguments["values"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map_while(selectors::exact)
                    .collect()
            } else if ["sequence", "options", "risk_tokens"].contains(&kind)
                && arguments.get("leading").is_none()
            {
                arguments["prefix"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map_while(selectors::exact)
                    .collect()
            } else {
                vec![]
            };
        let exact = kind == "exact"
            && arguments["values"]
                .as_array()
                .is_some_and(|v| v.len() == prefix.len());
        // Location identity is observed per request. Its source spelling cannot
        // prune a rule before aliases and symlinks have been resolved.
        let length = executable.len().checked_add(2).and_then(|length| {
            prefix.iter().try_fold(length, |sum, value| {
                sum.checked_add(value.len())?.checked_add(1)
            })
        });
        if length.is_none_or(|length| length > 65_536) {
            return query(8, "argv");
        }
        let mut key = Vec::with_capacity(length.unwrap_or_default());
        key.push(u8::from(exact));
        key.extend(executable.as_bytes());
        key.push(0);
        for argument in prefix {
            key.extend(argument.as_bytes());
            key.push(0);
        }
        if key.len() > 65_536 {
            query(8, "argv")
        } else {
            key
        }
    } else {
        query(8, c["domain"].as_str().unwrap_or_default())
    }
}
/// Broad postings include finite executable choices. Decode only their small
/// selector before allocating the complete rule and its argument grammar.
/// Every unrecognized selector stays a candidate for the ordinary resolver.
fn executable_candidate(bytes: &[u8], executable: &str) -> Result<bool, Error> {
    #[derive(Deserialize)]
    struct Row {
        conditions: Conditions,
    }
    #[derive(Deserialize)]
    struct Conditions {
        #[serde(default)]
        domain: Option<String>,
        #[serde(default)]
        executable: serde_json::Value,
    }
    let row: Row = serde_json::from_slice(bytes).map_err(|_| Error::Syntax)?;
    if row.conditions.domain.as_deref() != Some("argv") {
        return Ok(true);
    }
    Ok(
        selectors::executable_literal_decision(&row.conditions.executable, executable)
            .unwrap_or(true),
    )
}

fn number(bytes: &mut Vec<u8>, value: usize) -> Result<(), Error> {
    bytes.extend(
        u32::try_from(value)
            .map_err(|_| Error::Limit)?
            .to_le_bytes(),
    );
    Ok(())
}
fn read_number(bytes: &[u8], at: usize) -> Result<usize, Error> {
    let value = bytes
        .get(at..at.checked_add(4).ok_or(Error::Limit)?)
        .ok_or(Error::Syntax)?;
    Ok(u32::from_le_bytes(value.try_into().map_err(|_| Error::Syntax)?) as usize)
}
#[cfg(test)]
mod tests;
