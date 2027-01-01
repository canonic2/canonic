//! Structured rule source, requirement branches and immutable preparation, with
//! the predicates they use: argv grammars, patterns, selectors, resource
//! evidence, directory options and agent outputs.
use super::{
    Decision, Error, Match, Mismatch,
    model::Matcher,
    resolution::{
        diagnostics::{RuleReference, TextField},
        normalized::{Context, Input},
    },
};
use patterns::Provider;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub mod agent_outputs;
pub(super) mod argument_rules;
pub(crate) mod code_variables;
pub(crate) mod command_environment;
pub(crate) mod directories;
pub(crate) mod executable_blake3;
pub(crate) mod git_fast_import_pipeline;
pub(crate) mod patterns;
pub(crate) mod resources;
pub(crate) mod selectors;

mod evidence;
mod preconditions;
mod predicates;
#[cfg(test)]
mod tests;
mod validation;
fn timestamp(value: &str) -> Option<canonic_registry_kit::timestamp::Parts> {
    canonic_registry_kit::timestamp::parse(value).filter(|parts| parts.0 > 0)
}
pub(crate) use preconditions::{MAX_ALTERNATIVES, Precondition};
use predicates::{Failure, checks, domain_matches};

/// Options grammars that pass over options they do not declare.
pub(crate) const UNKNOWN_OPTIONS: &str = "unknown-options-v1";
/// Option phases that accept unique prefixes of their long options.
pub(crate) const OPTION_ABBREVIATIONS: &str = "option-abbreviations-v1";
/// Text selectors of the form `{not: SELECTOR}`.
pub(crate) const NEGATED_SELECTORS: &str = "negated-selectors-v1";
/// Text selectors of the form `{ignore_case: SELECTOR}`.
pub(crate) const IGNORE_CASE_SELECTORS: &str = "ignore-case-selectors-v1";
/// Leading option phases also parsed between prefix words.
pub(crate) const INTERLEAVED_LEADING: &str = "interleaved-leading-v1";
pub(crate) const FIELD_NEGATION: &str = "field-negation-v1";
/// `field_paths` selections that accept a verified Gate main checkout.
pub(crate) const FIELD_PATH_MAIN_CHECKOUT: &str = "field-path-main-checkout-v1";
pub(crate) const VERIFIED_MAIN_CHECKOUT: &str = "verified_main_checkout";
/// `argument_paths` selections that resolve a linked worktree's Git file and
/// accept repository folders in a verified main checkout.
pub(crate) const ARGUMENT_PATH_GIT_FILE: &str = "argument-path-git-file-v1";
/// `argument_paths` selections that resolve from the folder another option names.
pub(crate) const ARGUMENT_PATH_FOLDER: &str = "argument-path-folder-v1";
/// Path references using `root: session_temp` or `argument_paths` selections
/// setting `accept: verified_session_temp`.
pub(crate) const SESSION_TEMP_ROOT: &str = "session-temp-root-v1";
pub(crate) const VERIFIED_SESSION_TEMP: &str = "verified_session_temp";
/// `executable_location` in an Allow rule, or with `resolve`.
pub(crate) const EXECUTABLE_LOCATION_V2: &str = "executable-location-v2";

/// An unmet requirement branch never grants what its requirement guards.
pub(crate) fn validate_unmet(decision: Decision) -> Result<(), Error> {
    if decision == Decision::Allow {
        return Err(Error::Contract("an unmet branch cannot allow"));
    }
    Ok(())
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Guidance {
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) message: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) alternatives: Option<Vec<String>>,
}
impl Guidance {
    fn validate(&self) -> Result<(), Error> {
        if self.message.is_none() && self.alternatives.is_none() {
            return Err(Error::Contract("empty guidance"));
        }
        if self
            .message
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 512)
            || self.alternatives.as_ref().is_some_and(|v| {
                v.is_empty() || v.len() > 3 || v.iter().any(|s| s.is_empty() || s.len() > 256)
            })
        {
            return Err(Error::Contract("invalid guidance bounds"));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unmet {
    pub decision: Decision,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) message: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) alternatives: Option<Vec<String>>,
}
impl Unmet {
    fn guidance(&self) -> Option<Guidance> {
        (self.message.is_some() || self.alternatives.is_some()).then(|| Guidance {
            message: self.message.clone(),
            alternatives: self.alternatives.clone(),
        })
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    /// Lossless historical argv matching, with no additional authority tiers.
    #[serde(
        default,
        rename = "historical_matcher",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) legacy: Option<super::legacy::Authority>,
    #[serde(
        default,
        rename = "historical_normalized",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) legacy_normalized: Option<super::legacy::NormalizedAuthority>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) invocation: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) command_set: Option<String>,
    pub decision: Decision,
    pub conditions: Value,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) requirements: Option<Value>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) on_unmet: Option<Unmet>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) reason: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) guidance: Option<Guidance>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) expires_at: Option<String>,
    /// A pack rule that applies only when no other pack decides with a regular rule.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) fallback: Option<bool>,
    /// Pack-only activation tests, removed when settings resolve.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) when: Option<Vec<super::settings::Test>>,
    /// Agent-specific outputs, such as a Codex prefix rule.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) agents: Option<agent_outputs::Agents>,
    /// Trust the code executed by the matched, standalone command.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) trust_execution: Option<bool>,
    /// Pre-evaluate the matched command and any referenced script with a configured reviewer agent.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) agent_review: Option<bool>,
    /// Trust directly supplied literal inline code executed by the matched command.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) trust_inline_code: Option<bool>,
    #[serde(skip)]
    pub(super) matcher: Option<Matcher>,
}
pub(crate) fn present<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    input: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

pub(super) fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:-".contains(&b))
}

impl Rule {
    ///
    /// # Errors
    /// Returns an error for an invalid rule document entry.
    pub fn validate(&self) -> Result<(), Error> {
        self.validate_for(false)
    }
    /// Compiles the rule's own regex and glob patterns, as loading a rules
    /// document that holds it would.
    ///
    /// # Errors
    /// Returns an error if a rule pattern fails validation.
    pub fn validate_patterns(&self) -> Result<(), Error> {
        super::model::prepare_patterns(std::slice::from_ref(self), &[]).map(drop)
    }
    /// Whether the rule sets Node trust that only legacy policy reads, in
    /// `agents.codex`. Explicit policy uses `trust_execution` instead.
    #[must_use]
    pub fn sets_legacy_node_trust(&self) -> bool {
        self.agents.as_ref().is_some_and(|agents| {
            agents.trusts_project_node_scripts() || agents.trusts_project_node_tests()
        })
    }
    pub(super) fn validate_for(&self, pack: bool) -> Result<(), Error> {
        super::legacy::validate_authority(self, pack)?;
        super::legacy::validate_normalized_authority(self, pack)?;
        if self.legacy.is_some() || self.legacy_normalized.is_some() {
            return Ok(());
        }
        if pack
            && self.conditions["domain"] == "exact_request"
            && self.conditions["input"]["kind"] == "mcp"
        {
            return Err(Error::Contract(
                "pack MCP rules require integration-scoped mcp conditions",
            ));
        }
        if !pack && (self.invocation.is_some() || self.command_set.is_some()) {
            return Err(Error::Contract("shared invocation bindings are pack-only"));
        }
        if !valid_id(&self.id) {
            return Err(Error::Contract("invalid rule identity"));
        }
        if self.when.is_some() {
            return Err(Error::Contract("when is resolved from pack settings"));
        }
        if crate::json::encoded_len(self).map_err(|_| Error::Syntax)? > 2 * 1024 * 1024 {
            return Err(Error::Limit);
        }
        if self
            .reason
            .as_ref()
            .is_some_and(|s| s.is_empty() || s.len() > 4096)
        {
            return Err(Error::Contract("invalid rule reason"));
        }
        if let Some(guidance) = &self.guidance {
            guidance.validate()?;
        }
        if self.requirements.is_some() != self.on_unmet.is_some() {
            return Err(Error::Contract("requirements require on_unmet"));
        }
        if let Some(unmet) = &self.on_unmet {
            validate_unmet(unmet.decision)?;
            if let Some(guidance) = unmet.guidance() {
                guidance.validate()?;
            }
        }
        if let Some(expiry) = &self.expires_at
            && (pack || timestamp(expiry).is_none())
        {
            return Err(Error::Contract("invalid custom expiration"));
        }
        if self.fallback.is_some_and(|fallback| !fallback || !pack) {
            return Err(Error::Contract("fallback is true on pack rules only"));
        }
        self.validate_conditions()?;
        if self.trust_execution.is_some() {
            self.validate_execution_trust()?;
        }
        if self.agent_review.is_some() {
            self.validate_agent_review()?;
        }
        if self.trust_inline_code.is_some() {
            self.validate_inline_code_trust()?;
        }
        if let Some(agents) = &self.agents {
            agents.validate(self)?;
        }
        let mut value = json!(self);
        if crate::json::contains_nul(&value) || crate::evidence::redact(&mut value) {
            return Err(Error::Contract("NUL or credentials in rule"));
        }
        Ok(())
    }

    /// The rule's options grammar ends at its first operand, where the program
    /// its invocation launches starts. Effect hints own that boundary, so
    /// trust from such a rule covers only the launched program.
    fn launches_program(&self) -> bool {
        let arguments = &self.conditions["arguments"];
        arguments["kind"] == "options"
            && arguments["operands"] == true
            && arguments["parse"] == "stop_at_operand"
    }

    /// Whether the rule checks which folder its executable is in. In an Allow
    /// rule, that folder is in the project or an approved write folder.
    fn checks_executable_location(&self) -> bool {
        std::iter::once(&self.conditions)
            .chain(self.requirements.as_ref())
            .any(|predicates| predicates.get("executable_location").is_some())
    }

    /// Trust in the code a site serves, for a shell that runs it directly.
    fn validate_download_trust(&self) -> Result<(), Error> {
        let names_host = std::iter::once(&self.conditions)
            .chain(self.requirements.as_ref())
            .any(|predicates| {
                predicates["url"]["hosts"]
                    .as_array()
                    .is_some_and(|hosts| !hosts.is_empty())
            });
        if self.trust_execution != Some(true)
            || self.decision != Decision::Allow
            || self.fallback.is_some()
            || self.conditions["action"] != "fetch"
            || !names_host
        {
            return Err(Error::Contract(
                "trust_execution on a web rule requires an Allow fetch rule that names its hosts",
            ));
        }
        Ok(())
    }

    fn validate_execution_trust(&self) -> Result<(), Error> {
        if self.conditions["domain"] == "web" {
            return self.validate_download_trust();
        }
        self.execution_trust_scope()?;
        let arguments = &self.conditions["arguments"];
        let operands = &arguments["operands"];
        let launches_program = self.launches_program();
        let bounded_operands = arguments["kind"] == "options" && operands.is_object();
        // With only flags before it, the first operand is the tool's first
        // word. The rule's path check must exclude words the tool reads as a
        // subcommand, such as `inspect` for Node. An option that takes a value
        // could carry code of its own past a check of that operand alone.
        let first_operand_runs = ["prefix", "values"]
            .iter()
            .all(|key| arguments[*key] == json!([]))
            && arguments["optional_values"]
                .as_array()
                .is_none_or(Vec::is_empty)
            && arguments.get("leading").is_none()
            && arguments["parse"] == "stop_at_operand";
        let file_layouts: Vec<bool> = std::iter::once(&self.conditions)
            .chain(self.requirements.as_ref())
            .filter_map(|predicates| {
                let paths = &predicates["argument_paths"];
                let operand = &paths["operands"];
                (operand["kind"] == "file"
                    && in_writable_scope(&operand["path"])
                    && (paths.get("operand_indices").is_none()
                        || paths["operand_indices"] == json!([0]) && first_operand_runs))
                    .then(|| argument_rules::same_operand_layout(arguments, &paths["grammar"]))
            })
            .collect();
        let checked_file_operands = bounded_operands && file_layouts.contains(&true);
        let operation = match arguments["kind"].as_str() {
            Some("exact") => arguments["values"].as_array(),
            Some("sequence")
                if matches!(arguments["rest"]["kind"].as_str(), Some("none" | "each")) =>
            {
                arguments["prefix"].as_array()
            }
            Some("options")
                if arguments["unknown_options"] != "skip"
                    && (operands == false || bounded_operands || launches_program) =>
            {
                arguments["prefix"].as_array()
            }
            _ => None,
        };
        let operand_matcher = operands
            .get("match")
            .or_else(|| arguments["rest"].get("match"));
        // An option-only prefix such as -c can leave the code itself in the
        // operand. Require a fixed operation token or check the operand as a file.
        // Only here does a file check's layout matter: a rule bounded some other
        // way can keep a file check with its own grammar, as earlier versions allowed.
        if let Some(tokens) = operation
            && operand_matcher.is_some_and(|matcher| agent_outputs::literals(matcher).is_none())
            && !checked_file_operands
            && !tokens
                .iter()
                .filter_map(agent_outputs::literals)
                .any(|names| {
                    !names.is_empty()
                        && names
                            .iter()
                            .all(|name| !name.is_empty() && !name.starts_with('-'))
                })
        {
            return Err(Error::Contract(
                if bounded_operands && !file_layouts.is_empty() {
                    "trust_execution argument_paths need the same prefix and option parsing as the rule's arguments"
                } else {
                    "trust_execution with nonliteral operands needs a literal script or subcommand, or a matching argument_paths check with operands.kind: file and a path inside the project or an approved write folder; operand_indices can only be [0], with parse: stop_at_operand, no prefix and no options other than flags"
                },
            ));
        }
        let names_operation = operation
            .and_then(|tokens| {
                let (first, rest) = tokens.split_first()?;
                let names = agent_outputs::literals(first)?;
                if names.iter().all(|name| name == "--") {
                    rest.first().and_then(agent_outputs::literals)
                } else {
                    Some(names)
                }
            })
            .is_some_and(|names| {
                !names.is_empty() && names.iter().all(|name| !name.is_empty() && name != "--")
            });
        let scoped_operand = checked_file_operands && operands["min"].as_u64().unwrap_or(0) > 0;
        let Some(tokens) = operation else {
            return Err(Error::Contract(unbounded_grammar(arguments)));
        };
        if !tokens
            .iter()
            .all(|token| agent_outputs::literals(token).is_some())
        {
            return Err(Error::Contract(
                "trust_execution requires literal arguments.prefix tokens: use strings, exact or one_of, not a pattern",
            ));
        }
        if !(names_operation || scoped_operand) {
            return Err(Error::Contract(
                "trust_execution requires arguments.values or arguments.prefix to start with a nonempty literal that names the operation, such as a subcommand or script, or a matching argument_paths file check with operands.min of at least 1",
            ));
        }
        Ok(())
    }

    /// Validate `trust_inline_code: true` on a bounded Allow argv rule.
    fn validate_inline_code_trust(&self) -> Result<(), Error> {
        if self.trust_execution.is_some() {
            return Err(Error::Contract(
                "trust_inline_code cannot be combined with trust_execution",
            ));
        }
        if self.agent_review.is_some() {
            return Err(Error::Contract(
                "trust_inline_code cannot be combined with agent_review",
            ));
        }
        self.argv_trust_scope(self.trust_inline_code, true)?;
        validate_inline_code_arguments(&self.conditions["arguments"])
    }

    /// The first requirement outside the argument grammar that keeps a rule
    /// from trusting execution.
    fn execution_trust_scope(&self) -> Result<(), Error> {
        self.argv_trust_scope(self.trust_execution, false)
    }

    fn argv_trust_scope(&self, field: Option<bool>, inline: bool) -> Result<(), Error> {
        macro_rules! msg {
            ($exec:literal, $inline_msg:literal) => {
                if inline { $inline_msg } else { $exec }
            };
        }
        let pattern = agent_outputs::literals(&self.conditions["executable"]).is_none();
        let gap = if field != Some(true) {
            msg!(
                "trust_execution can only be true; omit it otherwise",
                "trust_inline_code can only be true; omit it otherwise"
            )
        } else if self.conditions["domain"] != "argv" {
            msg!(
                "trust_execution applies only to argv rules and web fetch rules",
                "trust_inline_code applies only to argv rules"
            )
        } else if self.decision != Decision::Allow {
            msg!(
                "trust_execution requires decision: allow",
                "trust_inline_code requires decision: allow"
            )
        } else if self.fallback.is_some() {
            msg!(
                "trust_execution cannot be used on a fallback rule",
                "trust_inline_code cannot be used on a fallback rule"
            )
        } else if pattern && (inline || self.launches_program()) {
            msg!(
                "trust_execution requires a literal conditions.executable to trust the program a command launches: use a string, exact or one_of, not a pattern",
                "trust_inline_code requires a literal conditions.executable: use a string, exact or one_of, not a pattern"
            )
        } else if pattern && !self.checks_executable_location() {
            "trust_execution requires a literal conditions.executable: use a string, exact or one_of, or add an executable_location check to match a pattern"
        } else if !in_writable_scope(&self.conditions["cwd"]) {
            msg!(
                "trust_execution requires conditions.cwd to be exact or within the project or write root",
                "trust_inline_code requires conditions.cwd to be exact or within the project or write root"
            )
        } else {
            return Ok(());
        };
        Err(Error::Contract(gap))
    }

    fn validate_agent_review(&self) -> Result<(), Error> {
        let gap = if self.agent_review != Some(true) {
            "agent_review can only be true; omit it otherwise"
        } else if self.trust_execution.is_some() {
            "agent_review cannot be combined with trust_execution"
        } else if self.trust_inline_code.is_some() {
            "agent_review cannot be combined with trust_inline_code"
        } else if self.agents.is_some() {
            "agent_review cannot be combined with agents outputs such as Codex prefixes"
        } else if self.conditions["domain"] != "argv" {
            "agent_review applies only to argv rules"
        } else if self.decision != Decision::Allow {
            "agent_review requires decision: allow"
        } else if self.fallback.is_some() {
            "agent_review cannot be used on a fallback rule"
        } else if agent_outputs::literals(&self.conditions["executable"]).is_none() {
            "agent_review requires a literal conditions.executable: use a string, exact or one_of, not a pattern"
        } else if !in_writable_scope(&self.conditions["cwd"]) {
            "agent_review requires conditions.cwd to be exact or within the project or write root"
        } else {
            return Ok(());
        };
        Err(Error::Contract(gap))
    }

    fn validate_conditions(&self) -> Result<(), Error> {
        let domain = self
            .conditions
            .get("domain")
            .ok_or_else(|| Error::Schema(Mismatch::missing_field("domain")))?
            .as_str()
            .ok_or(Error::Syntax)?;
        if domain == "exact_request" {
            selectors::fields(
                &self.conditions,
                &["domain", "input", "context", "executable"],
            )?;
            if self.requirements.is_some() {
                return Err(Error::Contract("exact request has no requirements"));
            }
            let input: Input = serde_json::from_value(self.conditions["input"].clone())
                .map_err(|_| Error::Syntax)?;
            let context: Context = serde_json::from_value(self.conditions["context"].clone())
                .map_err(|_| Error::Syntax)?;
            input.validate(&context, &context.cwd)?;
            if json!(input) != self.conditions["input"]
                || json!(context) != self.conditions["context"]
            {
                return Err(Error::Contract(
                    "exact binding requires complete normalized input and context",
                ));
            }
            if !canonical(&context.cwd)
                || !self
                    .conditions
                    .get("executable")
                    .is_some_and(|p| p.is_null() || p.as_str().is_some_and(canonical))
            {
                return Err(Error::Contract("exact context must be canonical"));
            }
        } else {
            validation::validate_predicates(
                &self.conditions,
                domain,
                false,
                self.decision == Decision::Allow,
            )?;
            if let Some(requirements) = &self.requirements {
                if requirements
                    .as_object()
                    .is_none_or(serde_json::Map::is_empty)
                {
                    return Err(Error::Contract("requirements must be nonempty"));
                }
                validation::validate_predicates(
                    requirements,
                    domain,
                    true,
                    self.decision == Decision::Allow,
                )?;
                if requirements.get(executable_blake3::KEY).is_some() {
                    executable_blake3::validate_rule(&self.conditions)?;
                }
            }
            let has = |key| {
                self.conditions.get(key).is_some()
                    || self
                        .requirements
                        .as_ref()
                        .is_some_and(|r| r.get(key).is_some())
            };
            if domain == "argv" && !has("arguments") {
                return Err(Error::Contract("argument selector required"));
            }
            if domain == "web"
                && ((self.conditions["action"] == "search" && !has("query"))
                    || (self.conditions["action"] == "fetch" && !has("url"))
                    || (self.conditions["action"] == "request" && (!has("url") || !has("method"))))
            {
                return Err(Error::Contract("web action selector required"));
            }
            if domain == "web" && !self.conditions["action"].is_string() {
                return Err(Error::Contract("web action must be literal"));
            }
            if self.decision == Decision::Allow && accepts_hostname_resolution(&self.conditions) {
                validation::validate_hostname_request(&self.conditions)?;
            }
            if domain == "shell" && self.decision == Decision::Allow {
                let exact = |field: &str| {
                    self.conditions[field].get("exact").is_some()
                        || self
                            .requirements
                            .as_ref()
                            .is_some_and(|r| r[field].get("exact").is_some())
                };
                if !exact("cwd") || !exact("environment") {
                    return Err(Error::Contract(
                        "whole-shell Allow requires complete exact context",
                    ));
                }
            }
            if domain == "file" && self.decision == Decision::Allow {
                self.validate_file_coverage()?;
            }
        }
        Ok(())
    }

    fn validate_file_coverage(&self) -> Result<(), Error> {
        let predicates = [
            &self.conditions,
            self.requirements.as_ref().unwrap_or(&Value::Null),
        ];
        let source = predicates.iter().any(|p| p["sources"].get("all").is_some());
        let destination = predicates.iter().any(|p| p.get("destination").is_some());
        let covers = |action: &str| {
            predicates.iter().any(|p| {
                let targets = &p["targets"];
                std::iter::once(targets)
                    .chain(targets.as_array().into_iter().flatten())
                    .any(|t| t["action"] == action && t.get("all").is_some())
            })
        };
        let action = &self.conditions["action"];
        let actions = action.as_str().map_or_else(
            || {
                action["one_of"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
            },
            |a| vec![a],
        );
        for action in actions {
            let sources = match action {
                "read" | "copy" => source || covers("read"),
                "remove" | "move" => source || covers("remove"),
                _ => true,
            };
            let destinations =
                !["write", "copy", "move"].contains(&action) || destination || covers("write");
            let replacements = action != "move" || destination || covers("remove");
            if !sources || !destinations || !replacements {
                return Err(Error::Contract(
                    "file Allow must cover every affected resource role",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn prepare(&mut self) {
        self.matcher = if self.legacy_normalized.is_some() {
            // Literal normalized rules have different effect and environment
            // semantics; they cannot use the matcher comparison projection.
            None
        } else {
            self.legacy
                .as_ref()
                .map(|legacy| legacy.matcher.clone())
                .or_else(|| self.projection())
        };
    }
    fn projection(&self) -> Option<Matcher> {
        if self.invocation.is_some()
            || self.command_set.is_some()
            || self.conditions["domain"] != "argv"
            || self.requirements.is_some()
            || self.expires_at.is_some()
            // Comparisons assume most-restrictive composition across packs.
            || self.fallback.is_some()
            || self.conditions.get("environment").is_some()
            || self.conditions.get("targets").is_some()
            || self.conditions.get("argument_paths").is_some()
            || self.conditions.get("executable_location").is_some()
            || self.conditions.get("graphql").is_some()
            || self.conditions.get("cwd").is_some()
        {
            return None;
        }
        self.comparison_example()
    }
    /// A written argv shape for incomplete witness search only. Requirements,
    /// activation and resource facts still come from full policy evaluation;
    /// this must never be used to declare a complete matching partition.
    pub(super) fn comparison_example(&self) -> Option<Matcher> {
        if self.conditions["domain"] != "argv" {
            return None;
        }
        let executable = self.executable()?;
        let arguments = &self.conditions["arguments"];
        if !matches!(arguments["kind"].as_str(), Some("exact" | "prefix" | "any"))
            || arguments.get("leading").is_some()
            || arguments["values"]
                .as_array()
                .is_some_and(|v| v.iter().any(|s| !s.is_string()))
        {
            return None;
        }
        let mut projection = json!({"executable":executable,"arguments":arguments});
        if let Some(effects) = self.conditions.get("possible_effects") {
            projection["possible_effects"] = effects.clone();
        }
        let matcher: Matcher = serde_json::from_value(projection).ok()?;
        matcher.validate().ok()?;
        Some(matcher)
    }
    pub(crate) fn semantic(&self) -> bool {
        self.conditions.get("possible_effects").is_some()
            || self
                .requirements
                .as_ref()
                .is_some_and(|r| r.get("possible_effects").is_some())
    }
    pub(super) fn executable(&self) -> Option<&str> {
        if self.conditions["domain"] == "argv" {
            selectors::exact(&self.conditions["executable"])
                .filter(|executable| selectors::home_executable_suffix(executable).is_none())
        } else {
            None
        }
    }
    pub(super) fn capabilities(&self, result: &mut BTreeSet<String>) {
        if self.legacy.is_some() {
            result.insert("historical-matchers-v1".into());
        }
        if self.legacy_normalized.is_some() {
            result.insert("historical-normalized-v1".into());
        }
        if self.invocation.is_some() {
            result.insert("invocation-groups-v1".into());
        }
        if self.command_set.is_some() {
            result.insert("command-sets-v1".into());
        }
        let domain = self.conditions["domain"].as_str().unwrap_or_default();
        if domain == "argv" {
            result.insert("argument-rules-v1".into());
        }
        if domain == "file" {
            result.insert("location-v1".into());
        }
        if self.requirements.is_some() {
            result.insert("requirements-v1".into());
        }
        if self.fallback.is_some() {
            result.insert("fallback-rules-v1".into());
        }
        if self.trust_execution.is_some() {
            result.insert(
                if domain == "web" {
                    "trust-downloaded-code-v1"
                } else {
                    "trust-execution-v1"
                }
                .into(),
            );
        }
        if self.agent_review.is_some() {
            result.insert("agent-review-v1".into());
        }
        if self.trust_inline_code.is_some() {
            result.insert("trust-inline-code-v1".into());
        }
        if let Some(agents) = &self.agents {
            result.insert("agent-outputs-v1".into());
            if agents.has_executable_prefix() {
                result.insert(agent_outputs::CODEX_RULE_EXECUTABLE_PREFIXES.into());
            }
            if agents.trusts_project_node_tests() {
                result.insert("project-node-tests-v1".into());
            }
            if agents.trusts_project_node_scripts() {
                result.insert("project-node-scripts-v1".into());
            }
        }
        for value in std::iter::once(&self.conditions).chain(self.requirements.as_ref()) {
            if value["url"].get("subdomains").is_some() {
                result.insert("url-subdomains-v1".into());
            }
            if let Some(location) = value.get("executable_location")
                && (self.decision == Decision::Allow || location.get("resolve").is_some())
            {
                result.insert(EXECUTABLE_LOCATION_V2.into());
            }
            capabilities(value, domain, result);
        }
        if accepts_hostname_resolution(&self.conditions) {
            result.insert(crate::http_client::local::HOSTNAME_RESOLUTION_CAPABILITY.into());
        }
    }
}

fn accepts_hostname_resolution(conditions: &Value) -> bool {
    use crate::http_client::local::{HOSTNAME_RESOLUTION, SYSTEM_RESOLUTION};
    conditions["domain"] == "web"
        && conditions["action"] == "request"
        && conditions["request_fields"][HOSTNAME_RESOLUTION]["exact"] == SYSTEM_RESOLUTION
}

/// Why one custom rules document row is refused on its own, as a custom rule,
/// with its ID when that is a valid rule identity. Diagnosis uses this to name
/// the rule an invalid rules file fails on; a valid row gives `None`.
pub fn invalid_row(row: &Value) -> Option<(Option<String>, Error)> {
    let checked = serde_json::from_value::<Rule>(row.clone())
        .map_err(|error| Error::Schema(Mismatch::json(&error)))
        .and_then(|rule| {
            rule.validate().map_err(|error| match error {
                Error::Syntax => Error::Schema(Mismatch::rule()),
                error => error,
            })?;
            rule.validate_patterns()
        });
    let error = checked.err()?;
    let id = row["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .map(str::to_owned);
    Some((id, error))
}

///
/// # Errors
/// Returns an error if the supplied rows do not form a valid rule document.
pub fn document(rows: &[Value]) -> Result<Value, Error> {
    document_with(rows, &[])
}

/// A custom rules document holding `rows` and the directory option
/// declarations of `directory_options`, with the capabilities they use.
///
/// # Errors
/// Returns an error if the rules or directory options fail validation.
pub fn document_with(rows: &[Value], directory_options: &[Value]) -> Result<Value, Error> {
    let mut capabilities = BTreeSet::from(["structured-rules-v1".to_owned()]);
    for row in rows {
        let rule: Rule = serde_json::from_value(row.clone()).map_err(|_| Error::Syntax)?;
        rule.validate()?;
        rule.capabilities(&mut capabilities);
    }
    let mut document =
        json!({"schema_version":1,"kind":"custom","capabilities":capabilities,"rules":rows});
    if !directory_options.is_empty() {
        let declarations: Vec<super::directories::DirectoryOption> =
            serde_json::from_value(json!(directory_options)).map_err(|_| Error::Syntax)?;
        super::directories::validate(&declarations)?;
        capabilities.insert(super::model::DIRECTORY_OPTIONS.into());
        document["capabilities"] = json!(capabilities);
        document["directory_options"] = json!(directory_options);
    }
    Ok(document)
}

pub(super) fn capabilities(value: &Value, domain: &str, result: &mut BTreeSet<String>) {
    match value {
        Value::Object(fields) => {
            argument_capabilities(value, result);
            for (key, v) in fields {
                if key == "graphql" {
                    graphql_capabilities(v, domain, result);
                    continue;
                }
                if matches!(
                    key.as_str(),
                    "cwd"
                        | "sources"
                        | "destination"
                        | "targets"
                        | "argument_paths"
                        | "field_paths"
                ) {
                    if root_reference(v, &["read", "write"]) {
                        result.insert("access-paths-v1".into());
                    }
                    if root_reference(v, &["session_temp"]) {
                        result.insert(SESSION_TEMP_ROOT.into());
                    }
                }
                if key == "argument_paths" {
                    result.insert("location-v1".into());
                    argument_path_capabilities(v, result);
                } else if key == "field_paths" {
                    result.insert("location-v1".into());
                    field_path_capabilities(v, result);
                }
                if ["fields", "request_fields", "connection"].contains(&key.as_str())
                    && any_child_has_key(v, "not")
                {
                    result.insert(FIELD_NEGATION.into());
                }
                if ["exact", "input", "context"].contains(&key.as_str()) {
                    continue;
                }
                if key == "environment" {
                    if v.get("unset_or_empty").is_some() {
                        result.insert("environment-unset-or-empty-v1".into());
                    }
                    for selector in selectors::environment_selectors(v) {
                        capabilities(selector, domain, result);
                    }
                    continue;
                }
                if key == command_environment::KEY {
                    result.insert(command_environment::CAPABILITY.into());
                    if any_child_has_key(v, "within") {
                        result.extend(["location-v1".into(), "access-paths-v1".into()]);
                    }
                    continue;
                }
                if key == executable_blake3::KEY {
                    result.extend([executable_blake3::CAPABILITY.into(), "location-v1".into()]);
                    continue;
                }
                let capability = match key.as_str() {
                    "action" if domain == "web" && v == "request" => Some("local-http-requests-v1"),
                    "connection" if domain == "mcp" => Some("mcp-connection-facts-v1"),
                    "argument_paths" => Some("argument-paths-v1"),
                    "executable_location" => Some("executable-location-v1"),
                    "docker_isolated_bind" => Some("docker-isolated-bind-v1"),
                    "git_fast_import_pipeline" => Some(git_fast_import_pipeline::CAPABILITY),
                    "field_paths" => Some("field-paths-v1"),
                    "glob" => Some("glob-v1"),
                    "regex" => Some("regex-v1"),
                    "not" => Some(NEGATED_SELECTORS),
                    "ignore_case" => Some(IGNORE_CASE_SELECTORS),
                    "reaches" => Some("path-reaches-v1"),
                    "root" | "cwd" | "sources" | "destination" | "targets" | "within"
                    | "outside" => Some("location-v1"),
                    "possible_effects" => Some("possible-effects-v1"),
                    _ => None,
                };
                result.extend(capability.map(str::to_owned));
                if key == "root" && matches!(v.as_str(), Some("read" | "write")) {
                    result.insert("access-paths-v1".into());
                } else if key == "root" && v == "session_temp" {
                    result.insert(SESSION_TEMP_ROOT.into());
                }
                if !(domain == "mcp" && key == "arguments") {
                    capabilities(v, domain, result);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                capabilities(item, domain, result);
            }
        }
        _ => {}
    }
}

fn graphql_capabilities(v: &Value, domain: &str, result: &mut BTreeSet<String>) {
    result.insert("graphql-v1".into());
    if v["operation"] == "mutation" {
        result.insert("graphql-mutations-v1".into());
    }
    if crate::graphql::has_subtree(v) {
        result.insert("graphql-subtree-v1".into());
    }
    for selector in crate::graphql::selectors(v) {
        capabilities(selector, domain, result);
    }
}

/// The capabilities an `argument_paths` predicate's operand and option
/// selections need beyond `argument-paths-v1`.
fn argument_path_capabilities(value: &Value, result: &mut BTreeSet<String>) {
    if value.get("operand_indices").is_some() {
        result.insert("argument-path-indices-v1".into());
    }
    let (operands, options) = (&value["operands"], &value["options"]);
    if operands.get("kind").is_some() || any_child_has_key(options, "kind") {
        result.insert("argument-path-file-kind-v1".into());
    }
    let accepts = |expected: &str| {
        operands["accept"] == expected
            || options.as_object().is_some_and(|map| {
                map.values()
                    .any(|selection| selection["accept"] == expected)
            })
    };
    if accepts(VERIFIED_MAIN_CHECKOUT) {
        result.insert(ARGUMENT_PATH_GIT_FILE.into());
    }
    if accepts(VERIFIED_SESSION_TEMP) {
        result.insert(SESSION_TEMP_ROOT.into());
    }
    if operands.get("relative_to").is_some() || any_child_has_key(options, "relative_to") {
        result.insert(ARGUMENT_PATH_FOLDER.into());
    }
}

fn argument_capabilities(value: &Value, result: &mut BTreeSet<String>) {
    if value["kind"] == "risk_tokens" && value.get("except_options").is_some() {
        result.insert("risk-token-exceptions-v1".into());
    }
    if value["kind"] == "prefix" && value.get("leading").is_some() {
        result.insert("prefix-leading-v1".into());
    }
    if matches!(value["kind"].as_str(), Some("prefix" | "options"))
        && value["leading"]["interleaved"] == true
    {
        result.insert(INTERLEAVED_LEADING.into());
    }
    if value["kind"] == "options" && value["unknown_options"] == "skip" {
        result.insert(UNKNOWN_OPTIONS.into());
    }
    if value["long_abbreviations"] == true {
        result.insert(OPTION_ABBREVIATIONS.into());
    }
}

/// Capabilities a `field_paths` map needs beyond `field-paths-v1`.
fn field_path_capabilities(paths: &Value, result: &mut BTreeSet<String>) {
    for (key, capability) in [
        ("each", "field-path-arrays-v1"),
        ("accept", FIELD_PATH_MAIN_CHECKOUT),
    ] {
        if any_child_has_key(paths, key) {
            result.insert(capability.into());
        }
    }
}

fn any_child_has_key(value: &Value, key: &str) -> bool {
    value
        .as_object()
        .is_some_and(|fields| fields.values().any(|child| child.get(key).is_some()))
}

fn root_reference(value: &Value, names: &[&str]) -> bool {
    match value {
        Value::Object(fields) => {
            fields
                .get("root")
                .and_then(Value::as_str)
                .is_some_and(|root| names.contains(&root))
                || fields.values().any(|child| root_reference(child, names))
        }
        Value::Array(items) => items.iter().any(|item| root_reference(item, names)),
        _ => false,
    }
}

fn canonical(value: &str) -> bool {
    std::path::Path::new(value).is_absolute()
        && !value.contains('\0')
        && !value.split('/').any(|p| p == "." || p == "..")
}
#[derive(Clone, Debug)]
pub struct Check {
    pub(crate) rule_ref: RuleReference,
    pub(crate) operation_ref: String,
    pub predicate_path: String,
    pub(crate) status: &'static str,
    pub code: &'static str,
    pub(crate) branch: &'static str,
    pub(crate) applied: bool,
    pub(crate) evidence: Option<Value>,
    pub(crate) private_input: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Facts<'a> {
    pub(crate) input: &'a Input,
    pub(crate) context: &'a Context,
    pub(crate) executable: Option<&'a str>,
    pub(crate) now: &'a str,
    pub(crate) known_cwd: bool,
    pub(crate) known_arguments: bool,
    pub(crate) command_environment: Option<command_environment::Assignments<'a>>,
    pub(crate) locations: Option<&'a dyn super::resources::Resources>,
    pub(crate) effects: Option<&'a crate::effects::Hints>,
}

/// Advisory identity for requests modeled by the same closed operation grammar.
/// This carries no permission and does not replace full request evaluation.
#[derive(Clone, Debug, Serialize)]
pub(crate) struct OperationFamily {
    operation: Vec<String>,
    cwd: String,
    scope: String,
}

fn operation_family(
    conditions: &Value,
    requirements: &Value,
    facts: &Facts<'_>,
    patterns: &dyn Provider,
) -> Result<Option<OperationFamily>, Error> {
    let Input::Argv { arguments, .. } = facts.input else {
        return Ok(None);
    };
    if !facts.known_arguments || !facts.known_cwd {
        return Ok(None);
    }
    let grammar = conditions
        .get("arguments")
        .unwrap_or(&requirements["arguments"]);
    if grammar["kind"] != "options" || grammar["unknown_options"] == "skip" {
        return Ok(None);
    }
    let Some(operation) = grammar["prefix"].as_array().and_then(|words| {
        words
            .iter()
            .map(|word| selectors::exact(word).map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    }) else {
        return Ok(None);
    };
    if operation.is_empty() {
        return Ok(None);
    }
    let parsed = argument_rules::matches(grammar, arguments, patterns)?;
    if !parsed.failures.is_empty() {
        return Ok(None);
    }
    let paths = [
        &conditions["argument_paths"],
        &requirements["argument_paths"],
    ];
    let path_values: Vec<_> = parsed
        .records
        .iter()
        .filter(|record| {
            paths
                .iter()
                .any(|paths| paths["options"].get(&record.name).is_some())
        })
        .map(|record| (&record.name, &record.value))
        .collect();
    let path_operands = paths
        .iter()
        .any(|paths| paths.get("operands").is_some())
        .then_some(&parsed.operands);
    let scope = super::fingerprint(
        json!([
            conditions,
            requirements,
            facts.context.cwd,
            path_values,
            path_operands,
            facts.effects.map(crate::effects::Hints::review_scope)
        ])
        .to_string()
        .as_bytes(),
    );
    Ok(Some(OperationFamily {
        operation,
        cwd: facts.context.cwd.clone(),
        scope,
    }))
}

/// Historical SDK reads used this exact argv identity. Only the matching
/// historical rule sees argv; current file rules retain the original facts.
pub(super) fn legacy_read(request: &super::Request, facts: &Facts<'_>) -> bool {
    request.executable == "shield:read-text"
        && request.cwd == facts.context.cwd
        && matches!(facts.input, Input::File { action, sources, destination: None, recursive: false, .. }
            if action == "read" && sources.len() == 1 && request.arguments.first() == sources.first())
}

impl Rule {
    fn exact_matches(&self, facts: &Facts<'_>) -> Result<bool, Error> {
        if self.decision == Decision::Allow && (!facts.known_cwd || !facts.known_arguments) {
            return Ok(false);
        }
        // Connection facts are evaluator evidence, not submitted input.
        let mut submitted = json!(facts.input);
        if matches!(facts.input, Input::Mcp { .. }) {
            submitted
                .as_object_mut()
                .ok_or(Error::Syntax)?
                .remove("connection");
        }
        Ok(self.conditions["input"] == submitted
            && self.conditions["context"] == json!(facts.context)
            && self.conditions["executable"] == json!(facts.executable))
    }
    pub(super) fn matching(
        &self,
        request: &super::Request,
        facts: &Facts<'_>,
        patterns: &dyn Provider,
        source: &str,
        tier: u8,
    ) -> Result<Option<Match>, Error> {
        if matches!(facts.input, Input::Web {action, conditions, ..}
            if action == "request" && crate::http_client::local::uses_hostname_resolution(conditions))
            && self.decision == Decision::Allow
            && self.conditions["domain"] != "exact_request"
            && !accepts_hostname_resolution(&self.conditions)
        {
            return Ok(None);
        }
        let original;
        let bound;
        let historical_read = legacy_read(request, facts);
        let facts =
            if (self.legacy.is_some() || self.legacy_normalized.is_some()) && historical_read {
                original = Input::Argv {
                    executable: request.executable.clone(),
                    arguments: request.arguments.clone(),
                    original_input: json!({}),
                };
                bound = Facts {
                    input: &original,
                    ..*facts
                };
                &bound
            } else {
                facts
            };
        if let Some(legacy) = &self.legacy_normalized {
            if !facts.known_cwd || !facts.known_arguments {
                return Ok(None);
            }
            return Ok(legacy
                .matching(request, facts, historical_read)
                .map(|specificity| Match {
                    source: source.into(),
                    rule_id: self.id.clone(),
                    decision: self.decision,
                    reason: self.reason.clone().unwrap_or_default(),
                    specificity,
                    applied: false,
                    yielded_reason: None,
                    tier,
                    branch: "met",
                    requirement_checks: Vec::new(),
                    guidance: None,
                    exact_request: self.conditions["domain"] == "exact_request",
                    trust_execution: false,
                    trust_inline_code: false,
                    trust_launched: false,
                    agent_review: false,
                    covers_command_environment: false,
                    legacy: true,
                    fallback: false,
                    precondition: false,
                    mapped_command: false,
                    decision_provenance: None,
                    operation_ref: None,
                    executable: TextField::Absent,
                    rule_ref: None,
                    operation_family: None,
                    private_input: false,
                    baseline: super::baseline::Behaviors::default(),
                }));
        }
        if let Some(legacy) = &self.legacy
            && (!matches!(facts.input, Input::Argv { .. })
                || !facts.known_cwd
                || !facts.known_arguments
                || !legacy.matcher.matches_evidence(request, facts.effects))
        {
            return Ok(None);
        }
        self.matching_current(facts, patterns, source, tier)
    }

    fn targets_unverified(&self, requirements: &Value, facts: &Facts<'_>) -> bool {
        self.decision == Decision::Allow
            && self.conditions["domain"] == "argv"
            && (self.conditions.get("targets").is_some() || requirements.get("targets").is_some())
            && (!facts.known_arguments
                || facts
                    .locations
                    .is_none_or(|location| !location.coverage(&[&self.conditions, requirements])))
    }

    fn matching_current(
        &self,
        facts: &Facts<'_>,
        patterns: &dyn Provider,
        source: &str,
        tier: u8,
    ) -> Result<Option<Match>, Error> {
        if let Some(expiry) = &self.expires_at {
            let now = timestamp(facts.now).ok_or(Error::Contract("current clock unavailable"))?;
            if timestamp(expiry).ok_or(Error::Syntax)? <= now {
                return Ok(None);
            }
        }
        if self.conditions["domain"] == "exact_request" {
            if !self.exact_matches(facts)? {
                return Ok(None);
            }
        } else if !domain_matches(&self.conditions, facts.input, patterns)?
            || !checks(&self.conditions, facts, patterns, false)?.is_empty()
        {
            return Ok(None);
        }
        let mut failures = self
            .requirements
            .as_ref()
            .map_or(Ok(vec![]), |r| checks(r, facts, patterns, true))?;
        let requirements = self.requirements.as_ref().unwrap_or(&Value::Null);
        if !facts.known_arguments && requirements.get("arguments").is_some() {
            failures.push(Failure::new("arguments", "evidence_unavailable"));
        }
        if self.targets_unverified(requirements, facts) {
            if self.requirements.is_none() {
                return Ok(None);
            }
            failures.push(Failure::new("targets", "evidence_unavailable"));
        }
        let met = failures.is_empty();
        let branch = if met { "met" } else { "unmet" };
        let decision = if met {
            self.decision
        } else {
            self.on_unmet.as_ref().ok_or(Error::Syntax)?.decision
        };
        if decision == Decision::Allow && !facts.known_arguments {
            return Ok(None);
        }
        let guidance = if met {
            self.guidance.clone()
        } else {
            self.on_unmet.as_ref().and_then(Unmet::guidance)
        };
        let rule_ref = RuleReference::for_rule(source, &self.id, tier);
        let requirement_checks =
            self.requirement_evidence(facts, patterns, &failures, &rule_ref, branch)?;
        let rank = if met {
            self.legacy.as_ref().map_or_else(
                || self.rank(),
                |legacy| legacy.matcher.historical_specificity(),
            )
        } else {
            rank(&self.conditions).max(2)
        };
        let trusted = self.trust_execution == Some(true) && met && decision == Decision::Allow;
        let agent_review = self.agent_review == Some(true) && met && decision == Decision::Allow;
        let trusted_inline =
            self.trust_inline_code == Some(true) && met && decision == Decision::Allow;
        Ok(Some(Match {
            source: source.into(),
            rule_id: self.id.clone(),
            decision,
            reason: self.reason.clone().unwrap_or_default(),
            specificity: rank,
            applied: false,
            yielded_reason: None,
            tier,
            legacy: self.legacy.is_some(),
            branch,
            requirement_checks,
            guidance,
            exact_request: self.conditions["domain"] == "exact_request",
            trust_execution: trusted && !self.launches_program(),
            trust_inline_code: trusted_inline,
            trust_launched: trusted,
            agent_review,
            covers_command_environment: met
                && decision == Decision::Allow
                && facts.command_environment.is_some()
                && requirements.get(command_environment::KEY).is_some(),
            fallback: self.fallback == Some(true),
            precondition: false,
            mapped_command: false,
            decision_provenance: None,
            operation_ref: None,
            executable: TextField::Absent,
            rule_ref: None,
            operation_family: if met && decision == Decision::Ask && self.legacy.is_none() {
                operation_family(&self.conditions, requirements, facts, patterns)?
            } else {
                None
            },
            private_input: false,
            baseline: super::baseline::Behaviors::default(),
        }))
    }
    fn requirement_evidence(
        &self,
        facts: &Facts<'_>,
        patterns: &dyn Provider,
        failures: &[Failure<'_>],
        rule_ref: &RuleReference,
        branch: &'static str,
    ) -> Result<Vec<Check>, Error> {
        let mut requirement_checks = Vec::new();
        if let Some(requirements) = &self.requirements {
            let keys: BTreeSet<_> = requirements
                .as_object()
                .ok_or(Error::Syntax)?
                .keys()
                .chain(failures.iter().map(|failure| &failure.key))
                .collect();
            for key in keys {
                let path = format!(
                    "/requirements/{}",
                    key.replace('~', "~0").replace('/', "~1")
                );
                let path = if requirements.get(key).is_some() {
                    path
                } else {
                    "/requirements".into()
                };
                let failed: Vec<_> = failures
                    .iter()
                    .filter(|failure| &failure.key == key)
                    .collect();
                let evidence = evidence::collect(
                    &requirements[key],
                    key,
                    facts,
                    patterns,
                    failed
                        .iter()
                        .any(|failure| failure.code == "evidence_unavailable"),
                )?;
                if failed.is_empty() {
                    requirement_checks.push(Check {
                        rule_ref: rule_ref.clone(),
                        operation_ref: "request".into(),
                        predicate_path: path.clone(),
                        status: "met",
                        code: "requirement_met",
                        branch,
                        applied: false,
                        evidence: evidence.clone(),
                        private_input: false,
                    });
                }
                for failure in failed {
                    requirement_checks.push(Check {
                        rule_ref: rule_ref.clone(),
                        operation_ref: "request".into(),
                        predicate_path: path.clone(),
                        status: if failure.code == "evidence_unavailable" {
                            "unknown"
                        } else {
                            "failed"
                        },
                        code: failure.code,
                        branch,
                        applied: false,
                        evidence: failure.assignment.map_or_else(
                            || evidence::with_location(evidence.clone(), failure.evidence.as_ref()),
                            |name| {
                                Some(command_environment::evidence(
                                    &requirements[key],
                                    facts,
                                    name,
                                    failure.code,
                                ))
                            },
                        ),
                        private_input: false,
                    });
                }
            }
        }
        Ok(requirement_checks)
    }
    /// The met branch ranks conditions and requirements together, since both
    /// were verified; each side's predicates fill keys the other lacks. A
    /// fallback ranks by its conditions alone: its requirements check the
    /// default it supplies and never make it outrank its pack's regular rules.
    fn rank(&self) -> u8 {
        let Some(requirements) = self
            .requirements
            .as_ref()
            .filter(|_| self.fallback != Some(true))
        else {
            return rank(&self.conditions);
        };
        let merged = |first: &Value, second: &Value| {
            let mut merged = first.clone();
            if let (Some(merged), Some(second)) = (merged.as_object_mut(), second.as_object()) {
                for (key, value) in second {
                    merged.entry(key.clone()).or_insert_with(|| value.clone());
                }
            }
            merged
        };
        rank(&merged(&self.conditions, requirements))
            .max(rank(&merged(requirements, &self.conditions)))
    }
}

fn validate_inline_code_arguments(arguments: &Value) -> Result<(), Error> {
    let first_literal_nonempty = |tokens: &[Value]| {
        tokens
            .first()
            .and_then(agent_outputs::literals)
            .is_some_and(|names| {
                !names.is_empty()
                    && names
                        .iter()
                        .all(|name| !name.is_empty() && !matches!(name.as_str(), "-" | "--"))
            })
    };
    match arguments["kind"].as_str() {
        Some("exact") => {
            if arguments["values"]
                .as_array()
                .is_some_and(|values| first_literal_nonempty(values))
            {
                Ok(())
            } else {
                Err(Error::Contract(
                    "trust_inline_code with exact arguments requires a nonempty first token",
                ))
            }
        }
        Some("sequence") if matches!(arguments["rest"]["kind"].as_str(), Some("none" | "each")) => {
            if arguments["prefix"]
                .as_array()
                .is_some_and(|tokens| first_literal_nonempty(tokens))
            {
                Ok(())
            } else {
                Err(Error::Contract(
                    "trust_inline_code with sequence arguments requires arguments.prefix to start with a nonempty literal token such as -c or -e",
                ))
            }
        }
        Some("options")
            if arguments["unknown_options"] != "skip" && arguments["operands"] != true =>
        {
            let prefix = arguments["prefix"]
                .as_array()
                .map_or(&[][..], Vec::as_slice);
            if !prefix
                .iter()
                .all(|token| agent_outputs::literals(token).is_some())
            {
                return Err(Error::Contract(
                    "trust_inline_code requires literal arguments.prefix tokens: use strings, exact or one_of, not a pattern",
                ));
            }
            let value_names: BTreeSet<&str> = arguments["values"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| item.as_str().or_else(|| item["name"].as_str()))
                .collect();
            let requires_value_all = arguments["require_all"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .any(|name| value_names.contains(name));
            let require_any: Vec<&str> = arguments["require_any"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let requires_value_any = !require_any.is_empty()
                && require_any.iter().all(|name| value_names.contains(name));
            if first_literal_nonempty(prefix) || requires_value_all || requires_value_any {
                Ok(())
            } else {
                Err(Error::Contract(
                    "trust_inline_code with options arguments requires a nonempty literal prefix or a required value option in require_all or require_any (such as values: [-c], require_all: [-c])",
                ))
            }
        }
        _ => Err(Error::Contract(
            "trust_inline_code requires bounded arguments: use kind exact, sequence with rest.kind none or each, or options with operands false or a matcher and without unknown_options: skip",
        )),
    }
}

/// Names the selector that leaves a trusted rule's arguments open, then the
/// grammars `trust_execution` accepts.
fn unbounded_grammar(arguments: &Value) -> &'static str {
    macro_rules! unbounded {
        ($cause:literal) => {
            concat!(
                "trust_execution requires bounded arguments, and ",
                $cause,
                ". Use kind exact, sequence with rest.kind none or each, or options with operands false or a matcher and without unknown_options: skip. Or omit trust_execution, which only adds trust in the code the command runs"
            )
        };
    }
    match arguments["kind"].as_str() {
        Some("prefix") => unbounded!("arguments.kind: prefix accepts any trailing arguments"),
        Some("any") => unbounded!("arguments.kind: any accepts every argument"),
        Some("risk_tokens") => {
            unbounded!("arguments.kind: risk_tokens does not check every argument")
        }
        Some("sequence") => unbounded!("arguments.rest accepts any trailing arguments"),
        // Skipping unknown options is only valid with open operands.
        Some("options") if arguments["unknown_options"] == "skip" => {
            unbounded!(
                "arguments.operands: true and arguments.unknown_options: skip accept any operands and options"
            )
        }
        Some("options") => unbounded!("arguments.operands: true accepts any operands"),
        _ => unbounded!("conditions.arguments has no argument grammar"),
    }
}

/// Whether a path predicate stays in the project or an approved write folder. An
/// agent can already change and run the project's code, so a script in another
/// folder it may write, such as its scratch folder, adds nothing.
fn in_writable_scope(path: &Value) -> bool {
    ["project", "write", "session_temp"]
        .iter()
        .any(|root| path["within"]["root"] == *root || path["exact"]["root"] == *root)
}

fn rank(value: &Value) -> u8 {
    if value["domain"] == "exact_request" {
        return 4;
    }
    let mut rank = 0;
    let exact =
        value["arguments"]["kind"] == "exact" || selectors::exact(&value["source"]).is_some();
    if exact {
        rank = 3;
    }
    if value["domain"] == "mcp" && value.get("arguments").is_some() {
        rank = 3;
    }
    if value["arguments"]["kind"] == "risk_tokens" {
        rank = 3;
    }
    if exact && value["cwd"].get("exact").is_some() && value["environment"].get("exact").is_some() {
        return 4;
    }
    for key in [
        "cwd",
        "environment",
        "targets",
        "argument_paths",
        "executable_location",
        "executable_blake3",
        "docker_isolated_bind",
        "git_fast_import_pipeline",
        "graphql",
        "field_paths",
        "sources",
        "destination",
        "fields",
        "request_fields",
        "url",
    ] {
        if value.get(key).is_some() {
            rank = rank.max(2);
        }
    }
    if value["executable"].get("root").is_some() {
        rank = rank.max(2);
    }
    match value["arguments"]["kind"].as_str() {
        Some("options") => rank = rank.max(2),
        Some("sequence")
            if !(value["arguments"]["prefix"]
                .as_array()
                .is_some_and(Vec::is_empty)
                && value["arguments"]["rest"]["kind"] == "any") =>
        {
            rank = rank.max(2);
        }
        Some("prefix") => rank = rank.max(1),
        _ => {}
    }
    if value.get("query").is_some()
        || value.get("method").is_some()
        || value.get("dialect_version").is_some()
        || (value.get("source").is_some() && !exact)
    {
        rank = rank.max(1);
    }
    rank
}
