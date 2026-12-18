//! One variable's setup question: its shape for the declared type, the pack's
//! wording and preselection, and turning the reply into a checked value.
use super::super::super::terminal::{Question, Reply, Step, Terminal};
use crate::{
    policy::model::settings::{Declaration, Kind, render},
    review::Error,
};
use serde_json::{Value, json};
use std::{fmt::Write, path::Path};

/// Choice ID for leaving the variable unset.
const UNSET: &str = "-";
/// Choice ID for keeping the preselected current, suggested or default value.
const KNOWN: &str = "=";

/// What a question knows before it is asked.
pub(super) struct Known<'a> {
    /// The variable's value before this walk.
    pub(super) current: Option<&'a Value>,
    /// This walk's earlier answer when the operator came back to the question.
    pub(super) answered: Option<&'a Option<Value>>,
    /// An earlier step exists, so Escape reads "back".
    pub(super) back: bool,
    /// This question's position among the questions that currently apply.
    pub(super) progress: Option<(usize, usize)>,
}

/// Ask for one variable; `Done(None)` leaves it unset.
pub(super) fn ask(
    tty: &mut Terminal,
    project: &Path,
    pack: &str,
    name: &str,
    declaration: &Declaration,
    known: &Known<'_>,
) -> Result<Step<Option<Value>>, Error> {
    let setup = declaration.setup.clone().unwrap_or_default();
    let current = known.current;
    let suggested = suggestion(project, declaration);
    let context = context(declaration, current, suggested.as_ref());
    let required = declaration.required();
    // A pack default is never preferred as a concrete value: the inherited row
    // stays selected, so Enter leaves the setting unbound.
    let preferred = match known.answered {
        Some(answer) => answer.clone(),
        None => current.or(suggested.as_ref()).cloned(),
    };
    let mut question = Question {
        title: title(pack, name, declaration, known.progress),
        prompt: setup
            .question
            .clone()
            .unwrap_or_else(|| declaration.description.clone()),
        context: context.trim().to_owned(),
        choices: Vec::new(),
        multiple: false,
        typed: None,
        default: None,
        back: known.back,
    };
    if !required {
        question.choices.push((
            UNSET.into(),
            unset_label(declaration),
            inherited(declaration),
        ));
        question.default = Some(UNSET.into());
    }
    match declaration.kind {
        Kind::Choice | Kind::Boolean => pick(tty, question, declaration, preferred.as_ref()),
        Kind::List if !declaration.typed() => {
            several(tty, &question, declaration, preferred.as_ref())
        }
        _ => {
            if let Some(value) = &preferred {
                let detail = if known.answered.is_some() {
                    "your answer"
                } else if current == Some(value) {
                    "current value"
                } else {
                    "suggested for this project"
                };
                question
                    .choices
                    .push((KNOWN.into(), render(value), detail.into()));
                question.default = Some(KNOWN.into());
            }
            typed(tty, question, declaration, preferred)
        }
    }
}

/// A choice or boolean: one of its values, after any unset answer.
fn pick(
    tty: &mut Terminal,
    mut question: Question,
    declaration: &Declaration,
    preferred: Option<&Value>,
) -> Result<Step<Option<Value>>, Error> {
    let values: Vec<(String, String)> = if declaration.kind == Kind::Boolean {
        vec![("true".into(), "Yes".into()), ("false".into(), "No".into())]
    } else {
        declaration
            .choices()
            .unwrap_or_default()
            .iter()
            .map(|v| (v.clone(), v.clone()))
            .collect()
    };
    for (id, label) in values {
        question.choices.push((id, label, String::new()));
    }
    if let Some(value) = preferred {
        question.default = Some(render(value));
    }
    Ok(match tty.question(&question, &mut |_| Ok(()))? {
        Step::Back => Step::Back,
        Step::Done(Reply::Choices(ids)) => match ids.first().map(String::as_str) {
            None | Some(UNSET) => Step::Done(None),
            Some(id) => Step::Done(Some(declaration.parse(id)?)),
        },
        Step::Done(Reply::Typed(_)) => {
            return Err(Error::Invalid("this question has no typed answer"));
        }
    })
}

/// A list of declared values: marks start on the current or earlier answer, and
/// confirming nothing marked keeps the pack default or leaves it unset.
fn several(
    tty: &mut Terminal,
    question: &Question,
    declaration: &Declaration,
    preferred: Option<&Value>,
) -> Result<Step<Option<Value>>, Error> {
    let declared = declaration.choices().unwrap_or_default();
    let rows: Vec<(&str, &str, &str)> = declared
        .iter()
        .map(|v| (v.as_str(), v.as_str(), ""))
        .collect();
    let mut marked: Vec<String> = preferred
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let empty = if declaration.required() {
        "nothing marked".to_owned()
    } else {
        unset_label(declaration).to_lowercase()
    };
    let context = [question.prompt.as_str(), question.context.as_str()]
        .iter()
        .filter(|text| !text.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
    loop {
        let marked_refs: Vec<&str> = marked.iter().map(String::as_str).collect();
        let Step::Done(ids) = tty.choose_many_step(
            &question.title,
            &context,
            &rows,
            &marked_refs,
            &empty,
            question.back,
        )?
        else {
            return Ok(Step::Back);
        };
        if ids.is_empty() && !declaration.required() {
            return Ok(Step::Done(None));
        }
        let value = json!(ids);
        match declaration.check(&value) {
            Ok(()) => return Ok(Step::Done(Some(value))),
            Err(error) => {
                // Validation may require more items; preserve those already
                // selected instead of making the person start again.
                marked = ids;
                tty.note("Check your selection", &error.to_string())?;
            }
        }
    }
}

/// The page title: pack, optional group and the applicable position.
fn title(
    pack: &str,
    name: &str,
    declaration: &Declaration,
    progress: Option<(usize, usize)>,
) -> String {
    let mut title = pack.to_owned();
    if let Some(group) = &declaration.group {
        let _ = write!(title, " · {group}");
    }
    match progress {
        Some((position, total)) => {
            let _ = write!(title, " · setting {position} of {total}");
        }
        None => {
            let _ = write!(title, " · {name}");
        }
    }
    title
}

/// What the unset row leads to: the inherited default's value, or no check.
fn inherited(declaration: &Declaration) -> String {
    declaration
        .default
        .as_ref()
        .map_or_else(|| "rules that use it stay off".into(), render)
}

/// A string, path or free-text list: listed answers plus the typed row.
fn typed(
    tty: &mut Terminal,
    mut question: Question,
    declaration: &Declaration,
    preferred: Option<Value>,
) -> Result<Step<Option<Value>>, Error> {
    let setup = declaration.setup.clone().unwrap_or_default();
    let label = match declaration.kind {
        Kind::Path => "Enter a project-relative path",
        Kind::List => "Enter comma-separated items",
        _ => "Enter a value",
    };
    question.typed = Some((
        setup.value.unwrap_or_else(|| label.into()),
        setup.placeholder,
    ));
    let mut check = |reply: &Reply| match reply {
        Reply::Typed(text) => declaration
            .parse(text)
            .map(|_| ())
            .map_err(|e| e.to_string()),
        Reply::Choices(_) => Ok(()),
    };
    Ok(match tty.question(&question, &mut check)? {
        Step::Back => Step::Back,
        Step::Done(Reply::Typed(text)) => Step::Done(Some(declaration.parse(&text)?)),
        Step::Done(Reply::Choices(ids)) if ids.first().map(String::as_str) == Some(KNOWN) => {
            Step::Done(preferred)
        }
        Step::Done(Reply::Choices(_)) => Step::Done(None),
    })
}

/// The description under a pack-written question, then the known values.
fn context(
    declaration: &Declaration,
    current: Option<&Value>,
    suggested: Option<&Value>,
) -> String {
    let mut context = if declaration
        .setup
        .as_ref()
        .is_some_and(|s| s.question.is_some())
    {
        declaration.description.clone()
    } else {
        String::new()
    };
    // Multiple selections have no inherited row: make their effective default
    // visible without marking it and turning inheritance into an explicit value.
    if declaration.kind == Kind::List
        && !declaration.typed()
        && let Some(default) = &declaration.default
    {
        let _ = write!(
            context,
            "\nPack default: {}. Leave everything unmarked to inherit it.",
            render(default)
        );
    }
    // Other setting types show their default on the inherited row.
    for (label, value) in [
        ("Current", current),
        ("Suggested for this project", suggested),
    ] {
        if let Some(value) = value {
            let _ = write!(context, "\n{label}: {}", render(value));
        }
    }
    context
}

/// How a value reads in the setup review: the effective value, then where it
/// comes from. An unbound setting shows the default it inherits.
pub(super) fn describe(declaration: &Declaration, value: Option<&Value>, origin: &str) -> String {
    match (value, &declaration.default) {
        (Some(value), _) => format!("{} · {origin}", render(value)),
        (None, Some(default)) => format!("{} · pack default", render(default)),
        (None, None) => format!("{} · unset", unset_label(declaration)),
    }
}

fn unset_label(declaration: &Declaration) -> String {
    declaration
        .setup
        .as_ref()
        .and_then(|s| s.unset.clone())
        .unwrap_or_else(|| {
            if declaration.default.is_some() {
                "Use pack default".into()
            } else {
                "No check".into()
            }
        })
}

fn suggestion(project: &Path, declaration: &Declaration) -> Option<Value> {
    declaration
        .suggest
        .iter()
        .flatten()
        .find(|s| project.join(&s.file).is_file())
        .map(|s| s.value.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn declaration(value: Value) -> Declaration {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn titles_show_applicable_progress_or_the_setting_when_reopened() {
        let grouped =
            declaration(json!({"type":"string","description":"Region","group":"AWS access"}));
        assert_eq!(
            title("acme/aws", "region", &grouped, Some((2, 3))),
            "acme/aws · AWS access · setting 2 of 3"
        );
        assert_eq!(
            title("acme/aws", "region", &grouped, None),
            "acme/aws · AWS access · region"
        );
    }

    #[test]
    fn multiple_choices_show_the_default_that_empty_marks_inherit() {
        let branches = declaration(json!({"type":"list","description":"Protected branches",
            "items":{"type":"choice","values":["main","release"]},"default":["main"]}));
        let shown = context(&branches, None, None);
        assert!(
            shown.contains("main"),
            "inherited value is missing: {shown}"
        );
    }

    #[test]
    fn the_inherited_row_and_review_show_the_effective_default() {
        let defaulted = declaration(json!({"type":"list","description":"Protected",
            "items":{"type":"string"},"default":["main","master"]}));
        let open = declaration(json!({"type":"string","description":"Remote",
            "setup":{"unset":"Any bound remote"}}));
        assert_eq!(unset_label(&defaulted), "Use pack default");
        assert_eq!(inherited(&defaulted), "main, master");
        assert_eq!(unset_label(&open), "Any bound remote");
        assert_eq!(inherited(&open), "rules that use it stay off");
        assert_eq!(
            describe(&defaulted, None, "your choice"),
            "main, master · pack default"
        );
        assert_eq!(
            describe(&defaulted, Some(&json!(["trunk"])), "from acme/git"),
            "trunk · from acme/git"
        );
        assert_eq!(
            describe(&open, None, "your choice"),
            "Any bound remote · unset"
        );
        // The default is never written into the question's context as a value.
        assert!(!context(&defaulted, None, None).contains("main"));
    }
}
