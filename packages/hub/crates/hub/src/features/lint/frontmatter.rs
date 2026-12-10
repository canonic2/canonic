//! Pure YAML frontmatter and TOML schema validation for skills, rules, and agent definitions.

use super::{Asset, AssetKind, Category, Finding, Host, Severity};
use serde_json::{Map, Value};

const SKILL_DESCRIPTION_MAX_CHARS: usize = 1_024;

/// Parsed metadata extracted from one asset for downstream checks.
#[derive(Clone, Debug, Default)]
pub(crate) struct ParsedDoc {
    pub(crate) frontmatter: Option<Map<String, Value>>,
    /// Byte offset where the Markdown body begins after any YAML frontmatter block.
    pub(crate) body_offset: usize,
    pub(crate) body_bytes: usize,
    pub(crate) body_lines: usize,
    pub(crate) declared_name: Option<String>,
}

enum Header {
    Absent,
    Invalid,
    Mapping(Map<String, Value>),
}

/// Validate frontmatter/TOML across all discovered assets and return parsed metadata per asset.
pub(crate) fn check(assets: &[Asset], findings: &mut Vec<Finding>) -> Vec<ParsedDoc> {
    assets
        .iter()
        .map(|asset| check_one(asset, findings))
        .collect()
}

fn check_one(asset: &Asset, findings: &mut Vec<Finding>) -> ParsedDoc {
    let Some(text) = asset.text() else {
        return ParsedDoc::default();
    };
    if asset.kind == AssetKind::AgentToml {
        return validate_agent_toml(asset, text, findings);
    }

    let is_template = asset
        .abs_path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("tftpl"));
    if is_template {
        return ParsedDoc {
            frontmatter: None,
            body_offset: 0,
            body_bytes: text.len(),
            body_lines: text.lines().count(),
            declared_name: None,
        };
    }

    let (header, body_offset) = parse_yaml_header(text, asset, findings);
    let body = &text[body_offset..];
    let declared_name = match asset.kind {
        AssetKind::Skill => validate_skill(asset, &header, findings),
        AssetKind::AgentMarkdown => validate_agent(asset, &header, findings),
        AssetKind::Rule => {
            if let Header::Mapping(map) = &header {
                validate_rule(asset, map, findings);
            }
            None
        }
        _ => None,
    };

    ParsedDoc {
        frontmatter: match header {
            Header::Mapping(map) => Some(map),
            Header::Absent | Header::Invalid => None,
        },
        body_offset,
        body_bytes: body.len(),
        body_lines: body.lines().count(),
        declared_name,
    }
}

/// Validate Codex custom agent TOML syntax and required fields (`name`, `description`, `developer_instructions`).
fn validate_agent_toml(asset: &Asset, text: &str, findings: &mut Vec<Finding>) -> ParsedDoc {
    let doc = match text.parse::<toml_edit::DocumentMut>() {
        Ok(doc) => doc,
        Err(err) => {
            findings.push(Finding {
                severity: Severity::Error,
                category: Category::Frontmatter,
                code: "agent_invalid_toml",
                agent: Some(Host::Codex),
                path: asset.display_path.clone(),
                line: err.span().map(|span| line_at(text, span.start)),
                message: format!("invalid TOML agent definition: {}", err.message()),
            });
            return ParsedDoc::default();
        }
    };

    let required_string = |key: &str| -> Option<String> {
        doc.get(key)
            .and_then(|item| item.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
    };
    let name = required_string("name");
    if name.is_none() {
        push_codex_toml_finding(
            findings,
            asset,
            "agent_missing_name",
            "Codex agent TOML is missing a non-empty string 'name' field",
        );
    }
    if required_string("description").is_none() {
        push_codex_toml_finding(
            findings,
            asset,
            "agent_missing_description",
            "Codex agent TOML is missing a non-empty string 'description' field",
        );
    }
    if required_string("developer_instructions").is_none() {
        push_codex_toml_finding(
            findings,
            asset,
            "agent_missing_developer_instructions",
            "Codex agent TOML is missing a non-empty string 'developer_instructions' field",
        );
    }
    ParsedDoc {
        declared_name: name,
        ..ParsedDoc::default()
    }
}

fn push_codex_toml_finding(
    findings: &mut Vec<Finding>,
    asset: &Asset,
    code: &'static str,
    message: &str,
) {
    findings.push(Finding {
        severity: Severity::Error,
        category: Category::Frontmatter,
        code,
        agent: Some(Host::Codex),
        path: asset.display_path.clone(),
        line: Some(1),
        message: message.to_owned(),
    });
}

fn push_finding(
    findings: &mut Vec<Finding>,
    asset: &Asset,
    severity: Severity,
    code: &'static str,
    message: impl Into<String>,
) {
    findings.push(Finding {
        severity,
        category: Category::Frontmatter,
        code,
        agent: asset.host_hint,
        path: asset.display_path.clone(),
        line: Some(1),
        message: message.into(),
    });
}

fn parse_yaml_header(text: &str, asset: &Asset, findings: &mut Vec<Finding>) -> (Header, usize) {
    let Some(rest) = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))
    else {
        return (Header::Absent, 0);
    };
    let prefix_len = text.len() - rest.len();
    let mut offset = 0usize;
    let mut closing = None;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']) == "---" {
            closing = Some((offset, offset + line.len()));
            break;
        }
        offset += line.len();
    }
    let Some((yaml_end, body_rel_start)) = closing else {
        push_finding(
            findings,
            asset,
            Severity::Error,
            "frontmatter_unclosed",
            "YAML frontmatter opens with '---' but has no closing '---' delimiter",
        );
        return (Header::Invalid, 0);
    };
    match serde_saphyr::from_str::<Value>(&rest[..yaml_end]) {
        Ok(Value::Object(map)) => (Header::Mapping(map), prefix_len + body_rel_start),
        Ok(_) => {
            push_finding(
                findings,
                asset,
                Severity::Error,
                "frontmatter_not_mapping",
                "YAML frontmatter must be a key-value mapping",
            );
            (Header::Invalid, prefix_len + body_rel_start)
        }
        Err(err) => {
            push_finding(
                findings,
                asset,
                Severity::Error,
                "frontmatter_invalid_yaml",
                format!("invalid YAML frontmatter: {err}"),
            );
            (Header::Invalid, prefix_len + body_rel_start)
        }
    }
}

fn validate_skill(asset: &Asset, header: &Header, findings: &mut Vec<Finding>) -> Option<String> {
    let map = match header {
        Header::Mapping(map) => map,
        Header::Absent => {
            push_finding(
                findings,
                asset,
                Severity::Error,
                "skill_missing_frontmatter",
                "SKILL.md requires YAML frontmatter with 'name' and 'description'",
            );
            return None;
        }
        Header::Invalid => return None,
    };

    let name = non_empty_str(map, "name");
    match name {
        None => push_finding(
            findings,
            asset,
            Severity::Error,
            "skill_missing_name",
            "skill frontmatter is missing a non-empty 'name' field",
        ),
        Some(skill_name) => {
            if !is_valid_skill_id(skill_name) {
                push_finding(
                    findings,
                    asset,
                    Severity::Error,
                    "skill_invalid_name",
                    format!(
                        "skill name '{skill_name}' must be 1-64 lowercase ASCII letters, digits, or single hyphens"
                    ),
                );
            }
            if let Some(folder) = asset
                .abs_path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                && folder != skill_name
            {
                push_finding(
                    findings,
                    asset,
                    Severity::Warning,
                    "skill_name_folder_mismatch",
                    format!("skill name '{skill_name}' does not match parent directory '{folder}'"),
                );
            }
        }
    }

    match non_empty_str(map, "description") {
        None => push_finding(
            findings,
            asset,
            Severity::Error,
            "skill_missing_description",
            "skill frontmatter is missing a non-empty 'description' field",
        ),
        Some(desc) => {
            let char_count = desc.chars().count();
            if char_count > SKILL_DESCRIPTION_MAX_CHARS {
                push_finding(
                    findings,
                    asset,
                    Severity::Warning,
                    "skill_description_too_long",
                    format!(
                        "skill description is {char_count} characters (Agent Skills spec recommends <= {SKILL_DESCRIPTION_MAX_CHARS})"
                    ),
                );
            }
        }
    }

    name.map(ToOwned::to_owned)
}

fn validate_agent(asset: &Asset, header: &Header, findings: &mut Vec<Finding>) -> Option<String> {
    let map = match header {
        Header::Mapping(map) => map,
        Header::Absent => {
            push_finding(
                findings,
                asset,
                Severity::Warning,
                "agent_missing_frontmatter",
                "agent definition has no YAML frontmatter",
            );
            return None;
        }
        Header::Invalid => return None,
    };

    let name = non_empty_str(map, "name");
    if name.is_none() {
        push_finding(
            findings,
            asset,
            Severity::Error,
            "agent_missing_name",
            "agent definition frontmatter is missing a non-empty 'name' field",
        );
    }
    if non_empty_str(map, "description").is_none() {
        push_finding(
            findings,
            asset,
            Severity::Error,
            "agent_missing_description",
            "agent definition frontmatter is missing a non-empty 'description' field",
        );
    }
    name.map(ToOwned::to_owned)
}

fn validate_rule(asset: &Asset, map: &Map<String, Value>, findings: &mut Vec<Finding>) {
    let Some(trigger) = map.get("trigger").and_then(Value::as_str) else {
        return;
    };
    if !matches!(trigger, "always_on" | "model_decision" | "glob" | "manual") {
        findings.push(Finding {
            severity: Severity::Warning,
            category: Category::Frontmatter,
            code: "rule_unknown_trigger",
            agent: asset.host_hint.or(Some(Host::Agy)),
            path: asset.display_path.clone(),
            line: Some(1),
            message: format!(
                "unknown rule trigger '{trigger}'; expected always_on, model_decision, glob or manual"
            ),
        });
    }
}

fn non_empty_str<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Self-contained skill ID check (kept independent from `integrations::agent_config::skills`).
fn is_valid_skill_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn line_at(text: &str, byte_offset: usize) -> usize {
    let clamped = byte_offset.min(text.len());
    memchr::memchr_iter(b'\n', &text.as_bytes()[..clamped]).count() + 1
}
