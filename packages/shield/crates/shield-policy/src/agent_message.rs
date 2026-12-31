//! Bounded rule feedback shared by native hooks, SDK receipts and MCP previews.
use serde_json::{Value, json};

pub fn cache_repair(project: &str) -> Option<String> {
    if !std::path::Path::new(project).is_absolute() || project.chars().any(char::is_control) {
        return None;
    }
    Some(format!(
        "shield doctor --project '{}'",
        if cfg!(windows) {
            project.replace('\'', "''")
        } else {
            project.replace('\'', "'\\''")
        }
    ))
}

/// The requirement checks that contributed to the decision. A check the
/// decision did not apply, such as one from a rule that yielded to the
/// fallback, does not explain it.
pub fn applied_checks(explanation: &Value) -> impl Iterator<Item = &Value> {
    explanation["requirement_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|check| check["applied"] != false)
}

/// An option, test or `-` operand that evidence and messages can name: short
/// ASCII without a value.
pub(crate) fn option_name(word: &str) -> Option<&str> {
    (word.starts_with('-')
        && word.len() <= 64
        && word
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
    .then_some(word)
}

/// Option failures [`failure`] can describe.
const OPTION_FAILURES: [&str; 7] = [
    "unknown_option",
    "ambiguous_option",
    "forbidden_option_present",
    "option_value_missing",
    "option_value_mismatch",
    "repeated_option",
    "required_option_missing",
];

/// Whether two diagnostic items come from the same rule and command.
fn same_source(left: &Value, right: &Value) -> bool {
    left["operation_ref"] == right["operation_ref"] && left["rule_ref"] == right["rule_ref"]
}

/// What the request can change to supply a missing fact: an option failure of
/// the same rule and command, or the word Shield does not model.
fn cause_of<'a>(explanation: &'a Value, missing: &'a Value) -> Option<&'a Value> {
    applied_checks(explanation)
        .find(|check| {
            same_source(check, missing) && OPTION_FAILURES.iter().any(|code| check["code"] == *code)
        })
        .or_else(|| {
            missing["evidence"]["unmodeled"]
                .is_string()
                .then_some(missing)
        })
}

fn missing_facts(explanation: &Value) -> impl Iterator<Item = &Value> {
    applied_checks(explanation).filter(|check| check["code"] == "evidence_unavailable")
}

/// The missing fact that decides the message: the one naming a path, as
/// [`resource_failure`] does, one whose working folder is unknown, as
/// [`cwd_failure`] does, or the first when no option or test explains any.
#[must_use]
pub fn unverified(explanation: &Value) -> Option<&Value> {
    if let Some(check) = unavailable_resource(explanation) {
        return Some(check);
    }
    if missing_facts(explanation).any(|check| cause_of(explanation, check).is_some()) {
        return None;
    }
    missing_facts(explanation)
        .find(|check| check["evidence"]["cwd_unknown"] == true)
        .or_else(|| missing_facts(explanation).next())
}

/// The check that best explains the decision.
fn explaining_check(explanation: &Value) -> Option<&Value> {
    missing_facts(explanation)
        .find_map(|check| cause_of(explanation, check))
        .or_else(|| applied_checks(explanation).find(|check| check["status"] != "met"))
}

/// The guidance its rule gives for a check, not for another command.
#[must_use]
pub fn check_guidance<'a>(explanation: &'a Value, check: &Value) -> Option<&'a Value> {
    explanation["guidance"]
        .as_array()?
        .iter()
        .find(|guidance| same_source(guidance, check))
}

/// The command a check belongs to, and whether it reads a pipe, so a refusal
/// identifies the stage. Accepts an evaluation or its receipt diagnostics.
#[must_use]
pub fn checked_command(explanation: &Value, check: &Value) -> Option<String> {
    let name = ["denied_commands", "matches"]
        .iter()
        .filter_map(|key| explanation[*key].as_array())
        .flatten()
        .find(|command| command["operation_ref"] == check["operation_ref"])
        .and_then(|command| identifier(&command["executable"], true))?;
    let input = if check["evidence"]["stdin"] == "pipe" {
        " (reading piped input)"
    } else {
        ""
    };
    Some(format!("`{name}`{input}"))
}

/// Names the option or test a rule or Shield's path model does not cover.
fn unsupported_word(explanation: &Value, check: &Value) -> Option<String> {
    if check["code"] == "unknown_option" {
        let name = option_name(check["evidence"]["unknown_option"].as_str()?)?;
        return Some(format!("The rule does not permit option `{name}`."));
    }
    let word = option_name(check["evidence"]["unmodeled"].as_str()?)?;
    let command = checked_command(explanation, check).unwrap_or_else(|| "this command".to_owned());
    Some(format!(
        "Shield cannot check which paths {command} uses with `{word}`."
    ))
}

pub fn failure(explanation: &Value) -> Option<String> {
    if let Some(message) = resource_failure(explanation) {
        return Some(message);
    }
    if let Some(message) = location_failure(explanation) {
        return Some(message);
    }
    if let Some(message) = cwd_failure(explanation) {
        return Some(message);
    }
    let check = explaining_check(explanation)?;
    if let Some(message) = unsupported_word(explanation, check) {
        return Some(message);
    }
    if let Some(field) = check["evidence"]["fields"]
        .as_array()
        .and_then(|fields| fields.iter().find(|field| field["code"] == check["code"]))
        && let Some(pointer) = field["pointer"].as_str()
    {
        let pointer = field["evidence_pointer"].as_str().unwrap_or(pointer);
        if field["source"] == "reviewed-connection" {
            return Some(
                if ["field_missing", "evidence_unavailable"]
                    .iter()
                    .any(|code| check["code"] == *code)
                {
                    format!("Required connection evidence is unavailable: {pointer}.")
                } else {
                    format!("Connection setting {pointer} does not meet the rule.")
                },
            );
        }
        if check["code"] == "field_missing" {
            return Some(format!("Missing required field: {pointer}."));
        }
        let expected = &field["expected"]["text"];
        let expected = expected.get("ignore_case").unwrap_or(expected);
        if let Some(value) = expected
            .as_str()
            .or_else(|| expected.get("exact").and_then(Value::as_str))
        {
            return Some(format!("{pointer} must be {value}."));
        }
        return Some(format!("The value of {pointer} does not meet the rule."));
    }
    if check["code"] == "required_option_missing" {
        for (key, join) in [("missing_options", ", "), ("required_any", " or ")] {
            let names: Vec<_> = check["evidence"][key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            if !names.is_empty() {
                return Some(format!("Missing required option: {}.", names.join(join)));
            }
        }
    }
    if check["code"] == "option_value_mismatch"
        && let Some(option) = check["evidence"]["mismatched_options"][0].as_object()
        && let Some(name) = option.get("name").and_then(Value::as_str)
    {
        let listed = |key| -> Vec<&str> {
            option
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect()
        };
        let (expected, excluded) = (listed("expected"), listed("excluded"));
        return Some(match (expected.as_slice(), excluded.as_slice()) {
            ([one], _) => format!("{name} must be {one}."),
            ([_, _, ..], _) => format!("{name} must be one of {}.", expected.join(", ")),
            ([], [one]) => format!("{name} must not be {one}."),
            ([], [_, _, ..]) => format!("{name} must not be any of {}.", excluded.join(", ")),
            ([], []) => format!("The value of {name} does not meet the rule."),
        });
    }
    Some(
        match check["code"].as_str()? {
            "required_option_missing" => "A required option is missing.",
            "forbidden_option_present" => "A forbidden option is present.",
            "option_value_missing" => "An option requires a value.",
            "option_value_mismatch" => "An option value does not meet the rule.",
            "repeated_option" => "The rule forbids this repeated option.",
            "unknown_option" => "The rule does not permit this option.",
            "ambiguous_option" => {
                "An abbreviated option matches several options; spell it in full."
            }
            "location_excluded" => "An affected path is excluded by the rule.",
            "evidence_unavailable" => "A required fact could not be verified.",
            "field_missing" => "A required field is missing.",
            _ => return Some(unmet_requirement(check)),
        }
        .into(),
    )
}

/// Names the requirement and its rule, and where to read what it accepts.
/// The observed value stays out: it can be an argument or environment value.
fn unmet_requirement(check: &Value) -> String {
    let path = check["predicate_path"].as_str().unwrap_or_default();
    let requirement = path
        .strip_prefix("/requirements/")
        .or_else(|| {
            path.strip_prefix("/requires_any/")?
                .split_once('/')
                .map(|(_, key)| key)
        })
        .filter(|key| {
            !key.is_empty()
                && key.len() <= 64
                && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')
        })
        .map_or_else(
            || "A requirement".to_owned(),
            |key| format!("The `{key}` requirement"),
        );
    identifier(&check["rule_ref"]["rule_id"], false).map_or_else(
        || format!("{requirement} of the matching rule is unmet."),
        |rule| {
            format!(
                "{requirement} of rule `{rule}` is unmet.{INSPECT_RULE} with query `{rule}` to see what it accepts."
            )
        },
    )
}

/// Starts the agent's next step in [`unmet_requirement`].
const INSPECT_RULE: &str = " Call rule_list";

/// Whether `c` is a control character or can reorder the text around it.
#[must_use]
pub fn disguises_text(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

pub const LOCATION_PATH_BYTES: usize = 512;
pub(crate) const LOCATION_ROOT_BYTES: usize = 192;

/// `path` when it is at most `limit` bytes and safe to show in a message.
#[must_use]
pub fn display_location_path(path: &str, limit: usize) -> Option<&str> {
    if path.is_empty() || path.len() > limit || path.chars().any(|c| c == '`' || disguises_text(c))
    {
        return None;
    }
    // Test individual components too: a path prefix can hide a secret key
    // from the ordinary command/argument redactor.
    (!path
        .split(std::path::is_separator)
        .any(|part| crate::evidence::redact(&mut json!(part)))
        && !crate::evidence::redact(&mut json!(path)))
    .then_some(path)
}

/// The first location check contributing to the decision, unless an exclusion
/// or an unverified requirement takes precedence.
#[must_use]
pub fn location_check(explanation: &Value) -> Option<&Value> {
    if applied_checks(explanation).any(|check| {
        matches!(
            check["code"].as_str(),
            Some("location_excluded" | "evidence_unavailable")
        ) || crate::location::EXCLUSION_CODES
            .iter()
            .any(|code| check["code"] == *code)
    }) {
        return None;
    }
    applied_checks(explanation).find(|check| check["code"] == "location_outside")
}

/// Render only the operand and root evidence observed for that requirement.
#[must_use]
pub fn location_failure(explanation: &Value) -> Option<String> {
    let location = &location_check(explanation)?["evidence"]["location"];
    let subject = location["path"]
        .as_str()
        .and_then(|path| display_location_path(path, LOCATION_PATH_BYTES))
        .map_or_else(|| "An affected path".into(), |path| format!("`{path}`"));
    let designation = match location["root"].as_str() {
        Some("project") => "the rule's `project` root",
        Some("read") => "the rule's `read` roots",
        Some("write") => "the rule's `write` roots",
        Some("session_temp") => "the rule's verified session temporary folder",
        Some("absolute") => "the rule's configured absolute path",
        _ => {
            return Some(format!(
                "{subject} does not meet the rule's location requirement. Inspect the matching rule for the required root."
            ));
        }
    };
    let roots = location["roots"]
        .as_array()
        .filter(|roots| (1..=2).contains(&roots.len()))
        .and_then(|roots| {
            roots
                .iter()
                .map(|root| {
                    Some(format!(
                        "`{}`",
                        display_location_path(root.as_str()?, LOCATION_ROOT_BYTES)?
                    ))
                })
                .collect::<Option<Vec<_>>>()
        });
    let scope = roots.map(|roots| roots.join(" or "));
    let scope = scope
        .as_deref()
        .filter(|scope| subject.len() + scope.len() <= 810)
        .unwrap_or(designation);
    let requirement = match location["relation"].as_str() {
        Some("exact") => format!("must resolve to {scope}"),
        Some("outside") => format!("must be outside {scope}"),
        Some("reaches") => format!("must reach {scope}"),
        Some("within") => format!("is outside the location required by the rule ({scope})"),
        _ => return None,
    };
    if let Some(folder) = location["failed_cd_folder"].as_str() {
        let folder = display_location_path(folder, LOCATION_ROOT_BYTES)
            .map_or_else(|| "the original folder".into(), |path| format!("`{path}`"));
        return Some(format!(
            "If the earlier `cd` fails, this command runs in {folder}, where {subject} {requirement}. Join it to that `cd` with `&&`, or use an absolute path."
        ));
    }
    let settings = match location["root"].as_str() {
        Some("read") => {
            " See `access_paths.read` and `access_paths.write` for additional read roots."
        }
        Some("write") => " See `access_paths.write` for additional write roots.",
        _ => "",
    };
    Some(format!("{subject} {requirement}.{settings}"))
}

/// The missing fact that names a path Shield could not verify.
fn unavailable_resource(explanation: &Value) -> Option<&Value> {
    missing_facts(explanation).find(|check| check["evidence"]["resource"].is_object())
}

/// A short recovery step that remains useful when a host shows only its tool
/// error. Structured evidence retains the operand; raw OS errors are not echoed.
#[must_use]
pub fn resource_failure(explanation: &Value) -> Option<String> {
    describe_unavailable_resource(explanation, unavailable_resource(explanation)?)
}

fn cwd_check(explanation: &Value) -> Option<&Value> {
    unverified(explanation).filter(|check| check["evidence"]["cwd_unknown"] == true)
}

/// An executable's file name, when a diagnostic message can safely show it.
pub(crate) fn program_name(executable: &str) -> Option<&str> {
    let name = executable.rsplit('/').next()?;
    (!name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.+-".contains(&byte)))
    .then_some(name)
}

/// Explain a check that could not verify paths because the working folder is
/// unknown, such as after an earlier `cd` Shield could not resolve.
#[must_use]
pub fn cwd_failure(explanation: &Value) -> Option<String> {
    let check = cwd_check(explanation)?;
    let command = checked_command(explanation, check)
        .map_or_else(String::new, |command| format!(" for {command}"));
    Some(if check["evidence"]["cwd_cause"] == "cd" {
        match (
            check["evidence"]["cwd_blocker_kind"].as_str(),
            check["evidence"]["cwd_blocker"]
                .as_str()
                .and_then(program_name),
        ) {
            (Some("pipeline_stage"), Some(stage)) => format!(
                "Paths{command} could not be verified because the `{stage}` stage of its pipeline may move or link folders, so `cd` could not be resolved. Run the command on its own."
            ),
            (_, Some(blocker)) => format!(
                "Paths{command} could not be verified because an earlier `{blocker}` in this request may move or link folders, so the later `cd` could not be resolved. Run `{blocker}` separately first, or run the command on its own."
            ),
            _ => format!(
                "Paths{command} could not be verified because an earlier `cd` in this request could not be resolved. Check that the folder exists and use its absolute path in `cd`, or run the command separately with absolute paths."
            ),
        }
    } else {
        format!(
            "Paths{command} could not be verified because the shell's working directory is unknown. Run the command directly from a known working directory, without an unresolved folder change or wrapper."
        )
    })
}

fn describe_unavailable_resource(explanation: &Value, check: &Value) -> Option<String> {
    let resource = &check["evidence"]["resource"];
    let path = resource["path"].as_str()?;
    if path.is_empty() || path.len() > 512 || path.chars().any(|c| c == '`' || disguises_text(c)) {
        return None;
    }
    if resource["kind"] == "file" {
        let check = match resource["code"].as_str()? {
            "target_unresolved" => {
                "could not be resolved. Check that its parent components are directories and that any links resolve."
            }
            "roots_unverified" => {
                "could not be checked against the rule's allowed paths. Verify that the configured access paths can be resolved and inspected."
            }
            "exclusions_unverified" => {
                "could not be checked against the rule's excluded paths. Verify that those paths can be resolved and inspected."
            }
            "exclusion_identity_unverified" => {
                "could not be compared with the rule's excluded entries. Check filesystem access to the target and excluded paths."
            }
            _ => return None,
        };
        return Some(format!("File target `{path}` {check}"));
    }
    let detail: std::borrow::Cow<'_, str> = match resource["code"].as_str()? {
        "permission_denied" => {
            "cannot be inspected because filesystem access was denied. Use an accessible path."
                .into()
        }
        "not_directory" => {
            "contains a component that is not a directory. Correct the path and retry.".into()
        }
        "unsupported_file_type" => {
            "is not a regular file or directory. Use regular files or directories.".into()
        }
        "unresolved" => {
            "could not be resolved. Check its path and links before retrying, or drop it.".into()
        }
        "absence_unverified" => match (
            resource["blocker_kind"].as_str(),
            resource["blocker"].as_str().and_then(program_name),
        ) {
            (Some("earlier_command"), Some(blocker)) => format!(
                "does not exist, and an earlier `{blocker}` in this request could create it. If `{blocker}` creates it, run the read as its own command after that step. Otherwise correct or drop the path."
            )
            .into(),
            (Some("pipeline_stage"), Some(stage)) => format!(
                "does not exist, and the `{stage}` stage of its pipeline could create it. Run the read as its own command, or correct or drop the path."
            )
            .into(),
            (Some("output_redirection"), _) => "does not exist, and an output redirection in this request could create it. If it creates it, run the read as its own command after that step. Otherwise correct or drop the path.".into(),
            _ => "does not exist, and another operation in this request could create it. If an earlier step creates it, run the read as its own command after that step. Otherwise correct or drop the path.".into(),
        },
        "folder_uncertain" => {
            "does not exist in one of the folders this command may run in, because an earlier `cd` in this request can fail. Join the command to that `cd` with `&&`, use an absolute path, or run the read as its own command.".into()
        }
        "edit_input_absent" => {
            "does not exist, and this edit or another operation could create it before it is edited in place. Correct or drop the path.".into()
        }
        "directory" => {
            "is a directory, which Shield does not check for this command. Name the files to read instead.".into()
        }
        _ => return None,
    };
    let command = checked_command(explanation, check)
        .map_or_else(String::new, |command| format!(" of {command}"));
    Some(format!("Read operand `{path}`{command} {detail}"))
}

/// The alternative sharing the most options with the request, so `rg --files`
/// is offered the `--files` form; the rule's own order breaks ties.
fn closest<'a>(
    explanation: &Value,
    guidance: &'a Value,
    folder_alternatives: bool,
) -> Option<&'a str> {
    let used: Vec<&str> = explanation["requirement_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|check| check["operation_ref"] == guidance["operation_ref"])
        .flat_map(|check| {
            check["evidence"]["options"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter_map(|option| option["name"].as_str())
        .collect();
    let shared = |alternative: &str| {
        alternative
            .split_whitespace()
            .filter(|word| word.starts_with('-') && used.contains(word))
            .count()
    };
    guidance["alternatives"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .filter(|alternative| {
            // Adding an access root helps only a verified outside-location
            // failure, not unknown targets or unsupported argument syntax.
            !alternative.contains("access_path_add")
                || folder_alternatives
                    && location_check(explanation).is_some_and(|check| {
                        check["evidence"]["location"]["folder_access"].is_string()
                            && check["operation_ref"] == guidance["operation_ref"]
                            && check["rule_ref"] == guidance["rule_ref"]
                    })
        })
        .rev()
        .max_by_key(|alternative| shared(alternative))
}

/// The applied rule that produced the decision.
fn deciding_match(explanation: &Value) -> Option<&Value> {
    let decision = explanation["decision"].as_str()?;
    explanation["matches"]
        .as_array()?
        .iter()
        .find(|m| m["applied"] == true && m["decision"] == decision)
}

/// The most bytes of a rule's own reason one message quotes.
const RULE_REASON_BYTES: usize = 512;

/// The rule's own reason on one line, ending in a full stop or a marked cut.
fn rule_reason(rule: &Value) -> Option<String> {
    let words: Vec<_> = rule["reason"].as_str()?.split_whitespace().collect();
    let mut reason = words.join(" ").trim_end_matches('.').to_owned();
    if reason.is_empty() {
        return None;
    }
    reason.push('.');
    bound(&mut reason, RULE_REASON_BYTES);
    Some(reason)
}

/// Why policy asks, for the person who decides: the unmet requirement or the
/// matching rule's own reason. A rule's authored guidance comes before both.
#[must_use]
pub fn ask_reason(explanation: &Value) -> Option<String> {
    let Some(mut unmet) = failure(explanation) else {
        return rule_reason(deciding_match(explanation)?);
    };
    // Inspecting the rule is the agent's step, not the person's.
    if let Some(step) = unmet.find(INSPECT_RULE) {
        unmet.truncate(step);
    }
    Some(unmet)
}

/// Explain a matched Ask or Deny when the rule supplies no tailored guidance.
fn deciding_rule(explanation: &Value) -> Option<String> {
    let outcome = match explanation["decision"].as_str()? {
        "deny" => "denies this request",
        "ask" => "requires approval for this request",
        _ => return None,
    };
    let rule = deciding_match(explanation)?;
    let id = rule["rule_id"].as_str()?;
    Some(rule_reason(rule).map_or_else(
        || format!("Rule `{id}` {outcome}."),
        |reason| format!("Rule `{id}` {outcome}: {reason}"),
    ))
}

/// Rule guidance or a failed requirement, without the deciding rule fallback.
#[must_use]
pub fn guidance_detail(explanation: &Value) -> Option<String> {
    detail_from(explanation, false, true)
}

#[must_use]
pub fn detail(explanation: &Value) -> Option<String> {
    detail_from(explanation, true, true)
}

fn detail_from(
    explanation: &Value,
    rule_fallback: bool,
    folder_alternatives: bool,
) -> Option<String> {
    let resource = unavailable_resource(explanation);
    let first = explanation["guidance"].as_array().and_then(|v| v.first());
    let rewrite = first.is_some_and(|g| g["source"] == "shield");
    let cwd = (!rewrite && resource.is_none())
        .then(|| cwd_check(explanation))
        .flatten();
    let unsupported = explaining_check(explanation)
        .filter(|_| {
            !rewrite && resource.is_none() && cwd.is_none() && location_check(explanation).is_none()
        })
        .and_then(|check| Some((check, unsupported_word(explanation, check)?)));
    // Guidance for another command would not fix the word or folder named here.
    let guidance = unsupported
        .as_ref()
        .map(|(check, _)| *check)
        .or(cwd)
        .map_or(first, |check| check_guidance(explanation, check));
    let authored = guidance.and_then(|g| g["message"].as_str());
    let unverified_path =
        resource.and_then(|check| describe_unavailable_resource(explanation, check));
    // The message about an unverified path already gives the next step.
    let alternative = guidance
        .filter(|_| unverified_path.is_none())
        .and_then(|g| closest(explanation, g, folder_alternatives));
    let message = unverified_path
        .or_else(|| cwd.and_then(|_| cwd_failure(explanation)))
        .or_else(|| {
            if rewrite {
                return None;
            }
            let cause = location_failure(explanation)
                .or_else(|| unsupported.as_ref().map(|(_, cause)| cause.clone()))?;
            Some(match authored {
                Some(text) => format!("{cause} {text}"),
                None => cause,
            })
        })
        .or_else(|| authored.map(str::to_owned))
        .or_else(|| failure(explanation))
        .or_else(|| rule_fallback.then(|| deciding_rule(explanation)).flatten());
    let mut detail = message.unwrap_or_default();
    if let Some(alternative) = alternative {
        if !detail.is_empty() {
            detail.push(' ');
        }
        detail.push_str("Candidate: ");
        detail.push_str(alternative);
    }
    if detail.is_empty() {
        return None;
    }
    if !detail.ends_with(['.', '!', '?']) {
        detail.push('.');
    }
    bound(&mut detail, MAX_MESSAGE - RETRY.len());
    detail.push_str(RETRY);
    Some(detail)
}

/// The most bytes of one feedback message, as SDK receipt validation requires.
pub const MAX_MESSAGE: usize = 1024;
const RETRY: &str = " Revised requests receive a new policy evaluation.";
/// Redacting an already redacted message changes at most the word cut by
/// [`bound`], which then grows by no more than this marker.
const REDACTION: &str = "[REDACTED]";

/// Shortens `text` to at most `max` bytes on a character boundary, marking the cut.
fn bound(text: &mut String, max: usize) {
    if text.len() <= max {
        return;
    }
    let mut end = max - "...".len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str("...");
}

#[must_use]
pub fn diagnostics(explanation: &Value) -> Value {
    receipt_diagnostics(explanation, true)
}

/// Build bounded receipt diagnostics. Native callers omit authored folder alternatives
/// so the host's recovery checks own the offered folder.
#[must_use]
pub fn receipt_diagnostics(explanation: &Value, folder_alternatives: bool) -> Value {
    let checks = explanation["requirement_checks"]
        .as_array()
        .map_or_default(Vec::as_slice);
    let guidance = explanation["guidance"]
        .as_array()
        .map_or_default(Vec::as_slice);
    let denied: Vec<_> = explanation["matches"].as_array().into_iter().flatten()
        .filter(|matched| matched["applied"] == true && matched["decision"] == "deny")
        .map(|matched| json!({"executable":matched["executable"],"rule_id":matched["rule_id"],"operation_ref":matched["operation_ref"]}))
        .take(4).collect();
    // Receipts are redacted after this, which can lengthen the message.
    let mut message = json!(detail_from(explanation, true, folder_alternatives));
    crate::evidence::redact(&mut message);
    if let Value::String(text) = &mut message {
        // Bound the body so the retry instruction survives the cut.
        if let Some(body) = text.strip_suffix(RETRY) {
            let mut body = body.to_owned();
            bound(&mut body, MAX_MESSAGE - REDACTION.len() - RETRY.len());
            body.push_str(RETRY);
            *text = body;
        } else {
            bound(text, MAX_MESSAGE - REDACTION.len());
        }
    }
    json!({"message":message,"denied_commands":denied.iter().take(3).collect::<Vec<_>>(),"requirement_checks":checks.iter().take(32).collect::<Vec<_>>(),"guidance":guidance.iter().take(3).collect::<Vec<_>>(),"truncated":checks.len()>32 || guidance.len()>3 || denied.len()>3})
}

/// A rule ID, or an executable without its folder, when it is safe to show.
fn identifier(value: &Value, executable: bool) -> Option<&str> {
    let text = value.as_str()?;
    let name = if executable {
        text.rsplit('/').next()?
    } else {
        text
    };
    (!name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./:-".contains(&b)))
    .then_some(name)
}

/// Name denied command forms without echoing operands, paths or option values.
#[must_use]
pub fn denial_detail(diagnostics: &Value) -> Option<String> {
    let denied: Vec<_> = diagnostics["denied_commands"]
        .as_array()?
        .iter()
        .take(3)
        .filter_map(|command| {
            Some(format!(
                "`{}` (rule `{}`)",
                identifier(&command["executable"], true)?,
                identifier(&command["rule_id"], false)?
            ))
        })
        .collect();
    (!denied.is_empty()).then(|| format!("Active policy denies these command forms: {}. Call rule_list with a rule ID as query to see its supported arguments and requirements.", denied.join(", ")))
}

/// Analyzer guidance requires a revised request rather than host approval.
#[must_use]
pub fn rewrite_detail(diagnostics: &Value) -> Option<&str> {
    let detail = diagnostics["message"].as_str()?;
    diagnostics["guidance"]
        .as_array()?
        .iter()
        .any(|item| item["source"] == "shield")
        .then_some(detail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_operand_failures_give_bounded_recovery_without_raw_errors() {
        let mut explanation = json!({"requirement_checks":[{
            "code":"evidence_unavailable", "status":"unknown",
            "evidence":{"resource":{"path":".agents", "code":"unresolved"}}
        }],"guidance":[{"message":"Use approved paths."}]});
        assert_eq!(
            resource_failure(&explanation).as_deref(),
            Some(
                "Read operand `.agents` could not be resolved. Check its path and links before retrying, or drop it."
            )
        );
        assert!(
            detail(&explanation)
                .unwrap()
                .starts_with("Read operand `.agents`")
        );
        for (code, expected) in [
            ("permission_denied", "filesystem access was denied"),
            ("not_directory", "not a directory"),
            ("unsupported_file_type", "not a regular file or directory"),
            ("unresolved", "Check its path and links"),
            ("directory", "Name the files to read"),
        ] {
            explanation["requirement_checks"][0]["evidence"]["resource"]["code"] = json!(code);
            let message = resource_failure(&explanation).unwrap();
            assert!(message.contains(expected), "{message}");
            assert!(!message.contains("does not exist"), "{message}");
        }
        // Only an absence another operation could invalidate says so.
        explanation["requirement_checks"][0]["evidence"]["resource"]["code"] =
            json!("edit_input_absent");
        let message = resource_failure(&explanation).unwrap();
        assert!(message.contains("does not exist"), "{message}");
        assert!(message.contains("edited in place"), "{message}");
        explanation["requirement_checks"][0]["evidence"]["resource"]["code"] =
            json!("absence_unverified");
        let message = resource_failure(&explanation).unwrap();
        assert!(
            message.contains("another operation in this request could create it"),
            "{message}"
        );
        assert!(message.contains("does not exist"), "{message}");
        assert!(
            message.contains("run the read as its own command after that step"),
            "{message}"
        );
        explanation["requirement_checks"][0]["evidence"]["resource"]["code"] =
            json!("folder_uncertain");
        let message = resource_failure(&explanation).unwrap();
        assert!(message.contains("earlier `cd`"), "{message}");
        assert!(!message.contains("could create it"), "{message}");
        for path in ["\nforged", "`forged`", ""] {
            explanation["requirement_checks"][0]["evidence"]["resource"]["path"] = json!(path);
            assert!(resource_failure(&explanation).is_none());
        }
        explanation["requirement_checks"][0]["evidence"]["resource"]["path"] =
            json!("x".repeat(513));
        assert!(resource_failure(&explanation).is_none());
        explanation["requirement_checks"][0]["evidence"]["resource"]["path"] = json!(".agents");
        explanation["requirement_checks"][0]["code"] = json!("location_outside");
        assert!(resource_failure(&explanation).is_none());
    }

    #[test]
    fn absence_unverified_and_blocked_cd_name_their_blocker() {
        let mut explanation = json!({"requirement_checks":[{
            "code":"evidence_unavailable", "status":"unknown",
            "evidence":{"resource":{"path":".agents", "code":"absence_unverified"}}
        }]});
        for (kind, blocker, expected) in [
            (
                "earlier_command",
                Some("touch"),
                "an earlier `touch` in this request could create it",
            ),
            (
                "pipeline_stage",
                Some("ln"),
                "the `ln` stage of its pipeline could create it",
            ),
            (
                "output_redirection",
                None,
                "an output redirection in this request could create it",
            ),
            (
                "earlier_command",
                Some("bad`cmd"),
                "another operation in this request could create it",
            ),
        ] {
            explanation["requirement_checks"][0]["evidence"]["resource"]["blocker_kind"] =
                json!(kind);
            explanation["requirement_checks"][0]["evidence"]["resource"]["blocker"] =
                json!(blocker);
            let message = resource_failure(&explanation).unwrap();
            assert!(message.contains(expected), "{kind}/{blocker:?}: {message}");
            assert!(!message.contains("bad`cmd"), "{message}");
        }
        let blocked_cd = json!({"requirement_checks":[{
            "code":"evidence_unavailable", "status":"unknown",
            "evidence":{"cwd_unknown":true, "cwd_cause":"cd", "cwd_blocker":"cargo"}
        }]});
        let cd_message = cwd_failure(&blocked_cd).unwrap();
        assert!(
            cd_message.contains("an earlier `cargo` in this request may move or link folders"),
            "{cd_message}"
        );
        assert!(
            !cd_message.contains("Check that the folder exists"),
            "{cd_message}"
        );
    }

    #[test]
    fn field_mismatches_name_the_expected_text() {
        for expected in [
            json!("acme"),
            json!({"exact":"acme"}),
            json!({"ignore_case":"acme"}),
            json!({"ignore_case":{"exact":"acme"}}),
        ] {
            let explanation = json!({"requirement_checks":[{
                "code":"field_mismatch", "status":"unmet",
                "evidence":{"fields":[{"code":"field_mismatch", "pointer":"/owner",
                    "expected":{"text":expected}}]}
            }]});
            assert_eq!(failure(&explanation).unwrap(), "/owner must be acme.");
        }
    }

    #[test]
    fn a_requirement_without_its_own_message_is_named_with_its_rule() {
        let mut explanation = json!({"requirement_checks":[{
            "code":"predicate_mismatch", "status":"failed",
            "predicate_path":"/requirements/environment",
            "rule_ref":{"rule_id":"read-environment"},
            "evidence":{"environment":{"ACME_HOME":"PRIVATE"}}
        }]});
        assert_eq!(
            failure(&explanation).unwrap(),
            "The `environment` requirement of rule `read-environment` is unmet. Call rule_list with query `read-environment` to see what it accepts."
        );
        let check = &mut explanation["requirement_checks"][0];
        check["predicate_path"] = json!("/requires_any/1/arguments");
        check["rule_ref"] = Value::Null;
        assert_eq!(
            failure(&explanation).unwrap(),
            "The `arguments` requirement of the matching rule is unmet."
        );
        explanation["requirement_checks"][0]["predicate_path"] = json!("/requirements/PRIVATE`");
        assert_eq!(
            failure(&explanation).unwrap(),
            "A requirement of the matching rule is unmet."
        );
    }

    #[test]
    fn unsupported_words_outrank_the_missing_facts_they_cause() {
        let copy = json!({"rule_id":"copy-cp"});
        let search = json!({"rule_id":"read-rg"});
        let mut explanation = json!({"decision":"deny",
            "matches":[
                {"executable":"/bin/cp","operation_ref":"shell:0:0-9","rule_id":"copy-cp"},
                {"executable":"rg","operation_ref":"shell:0:12-20","rule_id":"read-rg"}],
            "guidance":[
                {"operation_ref":"shell:0:12-20","rule_ref":search,"message":"Search approved paths."},
                {"operation_ref":"shell:0:0-9","rule_ref":copy,"message":"Copy named files."}],
            "requirement_checks":[
                {"code":"unknown_option","status":"failed","operation_ref":"shell:0:0-9","rule_ref":copy,
                    "evidence":{"unknown_option":"-R"}},
                {"code":"evidence_unavailable","status":"unknown","operation_ref":"shell:0:0-9","rule_ref":copy}]});
        assert!(unverified(&explanation).is_none());
        let message = detail(&explanation).unwrap();
        assert!(
            message.starts_with("The rule does not permit option `-R`. Copy named files."),
            "{message}"
        );
        // A failure of another command does not explain the missing fact.
        explanation["requirement_checks"][1]["operation_ref"] = json!("shell:0:12-20");
        explanation["requirement_checks"][1]["rule_ref"] = search;
        let missing = unverified(&explanation).unwrap();
        assert_eq!(
            checked_command(&explanation, missing).as_deref(),
            Some("`rg`")
        );
        explanation["requirement_checks"][1]["evidence"] = json!({"unmodeled":"-L","stdin":"pipe"});
        assert!(unverified(&explanation).is_none());
        let expected = "Shield cannot check which paths `rg` (reading piped input) uses with `-L`.";
        assert_eq!(failure(&explanation).as_deref(), Some(expected));
        let message = detail(&explanation).unwrap();
        assert!(
            message.starts_with(&format!("{expected} Search approved paths.")),
            "{message}"
        );
        // Failures that say nothing about an option leave the fact unverified.
        let checks = &mut explanation["requirement_checks"];
        checks[0] = checks[1].clone();
        checks[0]["status"] = json!("failed");
        checks[1]["evidence"] = Value::Null;
        for code in ["location_outside", "predicate_mismatch"] {
            explanation["requirement_checks"][0]["code"] = json!(code);
            assert!(unverified(&explanation).is_some(), "{code}");
        }
        // A named path decides the message even beside an option failure.
        explanation["requirement_checks"][0]["code"] = json!("unknown_option");
        assert!(unverified(&explanation).is_none());
        explanation["requirement_checks"][1]["evidence"] =
            json!({"resource":{"path":"docs","code":"unresolved"}});
        assert!(unverified(&explanation).is_some());
        assert!(
            detail(&explanation)
                .unwrap()
                .starts_with("Read operand `docs`")
        );
    }

    #[test]
    fn plain_ask_and_deny_name_their_rule_and_reason() {
        let mut explanation = json!({"decision":"deny","guidance":[],"requirement_checks":[],
            "matches":[{"source":"pack","rule_id":"npm-config","decision":"deny","applied":true,
                "reason":"Configuration changes require explicit operator control."}]});
        assert_eq!(
            detail(&explanation).unwrap(),
            "Rule `npm-config` denies this request: Configuration changes require explicit operator control. Revised requests receive a new policy evaluation."
        );
        assert_eq!(guidance_detail(&explanation), None);
        explanation["decision"] = json!("ask");
        assert_eq!(detail(&explanation), None);
        explanation["matches"][0]["decision"] = json!("ask");
        assert_eq!(
            detail(&explanation).unwrap(),
            "Rule `npm-config` requires approval for this request: Configuration changes require explicit operator control. Revised requests receive a new policy evaluation."
        );
        assert_eq!(guidance_detail(&explanation), None);
    }

    #[test]
    fn an_ask_reason_is_the_unmet_requirement_or_the_rules_own_reason() {
        let mut explanation = json!({"decision":"ask","guidance":[],"requirement_checks":[],
            "matches":[{"rule_id":"acme-connect","decision":"ask","applied":true,
                "reason":"Review the program\nand the services it starts.\n"}]});
        assert_eq!(
            ask_reason(&explanation).as_deref(),
            Some("Review the program and the services it starts.")
        );
        explanation["requirement_checks"] = json!([{"code":"required_option_missing",
            "status":"failed","applied":true,"evidence":{"missing_options":["--read-only"]}}]);
        assert_eq!(
            ask_reason(&explanation).as_deref(),
            Some("Missing required option: --read-only.")
        );
        // The agent's next step stays in the agent's message.
        explanation["requirement_checks"] = json!([{"code":"predicate_mismatch",
            "status":"failed","applied":true,"predicate_path":"/requirements/arguments",
            "rule_ref":{"rule_id":"acme-connect"}}]);
        assert!(
            failure(&explanation)
                .unwrap()
                .contains("Call rule_list with query `acme-connect`")
        );
        assert_eq!(
            ask_reason(&explanation).as_deref(),
            Some("The `arguments` requirement of rule `acme-connect` is unmet.")
        );
        // A long reason shows where it was cut.
        let long = format!("Review {} only in staging.", "é".repeat(400));
        let shown = ask_reason(&json!({"decision":"ask",
            "matches":[{"decision":"ask","applied":true,"reason":long}]}))
        .unwrap();
        assert!(shown.len() <= RULE_REASON_BYTES, "{shown}");
        assert!(shown.ends_with("é..."), "{shown}");
        for matches in [
            json!([]),
            json!([{"rule_id":"acme-connect","decision":"ask","applied":true,"reason":""}]),
            json!([{"rule_id":"acme-read","decision":"ask","applied":false,"reason":"Yielded."}]),
        ] {
            assert_eq!(
                ask_reason(&json!({"decision":"ask","matches":matches})),
                None
            );
        }
    }

    #[test]
    fn checks_the_decision_did_not_apply_leave_the_deciding_rule_to_explain_it() {
        let mut explanation = json!({"decision":"deny","guidance":[],
            "requirement_checks":[{"code":"unverified-path-effects","status":"failed",
                "applied":false,"predicate_path":"access_paths.scope"}],
            "matches":[{"rule_id":"unclassified-argv","decision":"deny","applied":true,
                "fallback":true,"reason":"No installed rule classifies this command form."}]});
        assert_eq!(failure(&explanation), None);
        let message = detail(&explanation).unwrap();
        assert!(
            message.starts_with("Rule `unclassified-argv` denies this request"),
            "{message}"
        );
        // An applied check still explains the decision, after any that did not.
        explanation["requirement_checks"]
            .as_array_mut()
            .unwrap()
            .push(
                json!({"code":"required_option_missing","status":"failed","applied":true,
                "evidence":{"missing_options":["--read-only"]}}),
            );
        assert_eq!(
            failure(&explanation).as_deref(),
            Some("Missing required option: --read-only.")
        );
    }

    #[test]
    fn long_multibyte_feedback_stays_within_the_receipt_message_bound() {
        let reason = "𝄞".repeat(400);
        let mut explanation = json!({"decision":"deny","guidance":[],"requirement_checks":[],
            "matches":[{"rule_id":"acme-deny","decision":"deny","applied":true,"reason":reason}]});
        let text = detail(&explanation).unwrap();
        assert!(text.len() <= MAX_MESSAGE, "{}", text.len());
        assert!(text.ends_with(RETRY), "{text}");
        explanation["guidance"] = json!([{"message":"é".repeat(700),
            "alternatives":[format!("acme {}", "--token ü ".repeat(80))]}]);
        let mut diagnostics = diagnostics(&explanation);
        // The receipt is redacted again before it is sent.
        crate::evidence::redact(&mut diagnostics);
        let message = diagnostics["message"].as_str().unwrap();
        assert!(message.len() <= MAX_MESSAGE, "{}", message.len());
        assert!(message.starts_with("éé"), "{message}");
        // Redaction lengthens the message; the re-bound keeps the retry instruction.
        assert!(message.ends_with(RETRY), "{message}");
    }

    #[test]
    fn folder_alternatives_require_a_matching_outside_failure() {
        let rule = json!({"scope":"pack","pack_selector":"acme/baseline","rule_id":"read-cat"});
        let mut explanation = json!({
            "guidance":[{"message":"Use approved paths.","operation_ref":"shell:0:0-10","rule_ref":rule,
                "alternatives":["Propose the outside folder with policy_propose (access_path_add)."]}],
            "requirement_checks":[{"code":"evidence_unavailable","status":"unknown","operation_ref":"shell:0:0-10","rule_ref":rule}]
        });
        for code in [
            "evidence_unavailable",
            "unknown_option",
            "location_excluded",
        ] {
            explanation["requirement_checks"][0]["code"] = json!(code);
            assert!(!detail(&explanation).unwrap().contains("access_path_add"));
        }
        explanation["requirement_checks"][0]["code"] = json!("location_outside");
        assert!(!detail(&explanation).unwrap().contains("access_path_add"));
        explanation["requirement_checks"][0]["evidence"]["location"] =
            json!({"relation":"within","root":"read","folder_access":"read"});
        assert!(detail(&explanation).unwrap().contains("access_path_add"));
        assert!(
            !receipt_diagnostics(&explanation, false)["message"]
                .as_str()
                .unwrap()
                .contains("access_path_add")
        );
        explanation["requirement_checks"][0]["operation_ref"] = json!("shell:0:20-30");
        assert!(!detail(&explanation).unwrap().contains("access_path_add"));
        explanation["requirement_checks"][0]["operation_ref"] = json!("shell:0:0-10");
        explanation["requirement_checks"][0]["rule_ref"]["rule_id"] = json!("other-rule");
        assert!(!detail(&explanation).unwrap().contains("access_path_add"));
        explanation["guidance"][0]["alternatives"] = json!(["Use a literal file path."]);
        assert!(
            detail(&explanation)
                .unwrap()
                .contains("Use a literal file path.")
        );
    }

    #[test]
    fn location_feedback_uses_checked_roots_and_safe_designations() {
        let mut explanation = json!({"requirement_checks":[{
            "code":"location_outside","status":"failed","evidence":{"location":{
                "path":"/acme/actual.txt","relation":"within","root":"project",
                "roots":["/acme/docs"]
            }}
        }],"guidance":[{"message":"Use a supported form."}]});
        let message = detail(&explanation).unwrap();
        assert!(message.contains("`/acme/actual.txt`"), "{message}");
        assert!(message.contains("`/acme/docs`"), "{message}");
        assert!(message.contains("Use a supported form."), "{message}");
        assert!(!message.contains("access_paths"), "{message}");

        let location = &mut explanation["requirement_checks"][0]["evidence"]["location"];
        *location = json!({"path":"/acme/token=private","relation":"within","root":"read",
            "roots":["/acme/\u{202e}forged", "/acme/docs"]});
        let message = location_failure(&explanation).unwrap();
        assert!(message.contains("`read` roots") && message.contains("`access_paths.read`"));
        for omitted in ["private", "forged", "/acme/docs"] {
            assert!(!message.contains(omitted), "{message}");
        }
        explanation["requirement_checks"][0]["evidence"]["location"] = json!({"path":"/tmp/other.mjs","relation":"within","root":"session_temp",
            "roots":["/acme/scratch"]});
        let session_message = location_failure(&explanation).unwrap();
        assert!(
            session_message.contains("`/acme/scratch`"),
            "{session_message}"
        );
        assert!(
            !session_message.contains("access_paths"),
            "{session_message}"
        );
        explanation["requirement_checks"][0]["evidence"]["location"] = json!({"path":"/tmp/other.mjs","relation":"within","root":"session_temp",
            "roots":null});
        let session_fallback = location_failure(&explanation).unwrap();
        assert!(
            session_fallback.contains("verified session temporary folder"),
            "{session_fallback}"
        );
        explanation["requirement_checks"]
            .as_array_mut()
            .unwrap()
            .push(json!({"code":"location_excluded","status":"failed"}));
        assert!(location_failure(&explanation).is_none());
    }

    #[test]
    fn catch_all_denials_do_not_suggest_folder_access_without_location_evidence() {
        let mut explanation = json!({"decision":"deny","guidance":[{
            "message":"Use supported options and approved paths.",
            "alternatives":["Propose with access_path_add."]}]});
        for checks in [Value::Null, json!([])] {
            explanation["requirement_checks"] = checks;
            assert!(!detail(&explanation).unwrap().contains("access_path_add"));
        }
    }

    #[test]
    fn denied_command_diagnostics_are_bounded_and_omit_operands() {
        let explanation = json!({"decision":"deny","matches":(0..5).map(|index| json!({
            "applied":true,"decision":"deny","rule_id":"read-form",
            "executable":"/usr/bin/tail","operation_ref":format!("shell:0:{index}"),
            "arguments":["--token=PRIVATE_VALUE","/private/report"]})).collect::<Vec<_>>()});
        let diagnostics = diagnostics(&explanation);
        assert_eq!(diagnostics["denied_commands"].as_array().unwrap().len(), 3);
        assert_eq!(diagnostics["truncated"], true);
        let message = denial_detail(&diagnostics).unwrap();
        assert!(message.contains("`tail` (rule `read-form`)"));
        assert!(message.contains("Call rule_list with a rule ID as query"));
        assert!(!diagnostics.to_string().contains("PRIVATE_VALUE"));
        assert!(!message.contains("/usr/bin"));
        assert!(
            denial_detail(&json!({"denied_commands":[{"executable":"bad`name","rule_id":"read"}]}))
                .is_none()
        );
    }

    #[test]
    fn cwd_unknown_missing_facts_name_the_unresolved_cd_and_recovery() {
        let mut explanation = json!({
            "decision":"deny",
            "matches":[{"executable":"grep","rule_id":"read-grep","operation_ref":"shell:0:15-35","applied":true,"decision":"deny"}],
            "guidance":[{"message":"Search approved paths.","operation_ref":"shell:0:15-35","rule_ref":{"rule_id":"read-grep"}}],
            "requirement_checks":[{
                "code":"evidence_unavailable","status":"unknown","predicate_path":"/requirements/targets",
                "operation_ref":"shell:0:15-35","rule_ref":{"rule_id":"read-grep"},
                "evidence":{"cwd_unknown":true,"cwd_cause":"cd"}
            }]
        });
        let message = cwd_failure(&explanation).unwrap();
        assert!(message.contains("`grep`"), "{message}");
        assert!(message.contains("earlier `cd`"), "{message}");
        assert!(message.contains("absolute paths"), "{message}");
        assert_eq!(failure(&explanation).as_deref(), Some(message.as_str()));
        assert!(detail(&explanation).unwrap().starts_with(&message));

        // Without an earlier `cd`, the message names the unknown working directory.
        explanation["requirement_checks"][0]["evidence"] = json!({"cwd_unknown":true});
        let generic = cwd_failure(&explanation).unwrap();
        assert!(
            generic.contains("working directory is unknown"),
            "{generic}"
        );
        assert!(generic.contains("known working directory"), "{generic}");

        // Two denied operations: a cwd failure never borrows another command's alternative.
        let compound = json!({
            "decision":"deny",
            "matches":[
                {"executable":"cp","rule_id":"copy-cp","operation_ref":"shell:0:0-10","applied":true,"decision":"deny"},
                {"executable":"grep","rule_id":"read-grep","operation_ref":"shell:0:14-35","applied":true,"decision":"deny"}
            ],
            "guidance":[
                {"message":"Copy named files.","alternatives":["Use cp without -R."],"operation_ref":"shell:0:0-10","rule_ref":{"rule_id":"copy-cp"}},
                {"message":"Search approved paths.","operation_ref":"shell:0:14-35","rule_ref":{"rule_id":"read-grep"}}
            ],
            "requirement_checks":[{
                "code":"evidence_unavailable","status":"unknown","predicate_path":"/requirements/targets",
                "operation_ref":"shell:0:14-35","rule_ref":{"rule_id":"read-grep"},
                "evidence":{"cwd_unknown":true,"cwd_cause":"cd"}
            }]
        });
        let summary = detail(&compound).unwrap();
        let receipt = receipt_diagnostics(&compound, false)["message"]
            .as_str()
            .unwrap()
            .to_owned();
        for text in [&summary, &receipt] {
            assert!(text.contains("`grep`"), "{text}");
            assert!(text.contains("earlier `cd`"), "{text}");
            assert!(!text.contains("Use cp without -R."), "{text}");
        }

        // Shield rewrite guidance still takes precedence over cwd_failure in detail.
        explanation["guidance"] = json!([{"source":"shield","message":"`cd ./missing` changes to a folder Shield could not resolve."}]);
        assert!(
            detail(&explanation)
                .unwrap()
                .contains("folder Shield could not resolve")
        );

        // Blocker kind distinguishes an earlier command from a concurrent pipeline stage.
        explanation["guidance"] = json!([]);
        explanation["requirement_checks"][0]["evidence"] = json!({
            "cwd_unknown":true,"cwd_cause":"cd","cwd_blocker_kind":"earlier_command","cwd_blocker":"cargo"
        });
        let earlier = cwd_failure(&explanation).unwrap();
        assert!(
            earlier.contains("an earlier `cargo` in this request may move or link folders"),
            "{earlier}"
        );
        explanation["requirement_checks"][0]["evidence"] = json!({
            "cwd_unknown":true,"cwd_cause":"cd","cwd_blocker_kind":"pipeline_stage","cwd_blocker":"cargo"
        });
        let stage = cwd_failure(&explanation).unwrap();
        assert!(
            stage.contains("the `cargo` stage of its pipeline may move or link folders"),
            "{stage}"
        );
    }
}
