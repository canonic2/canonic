//! Correlate every answer with its original, typed question.
use super::{Error, Value};
use std::collections::BTreeSet;

pub(super) fn prepare(body: &Value) -> Result<Vec<Value>, Error> {
    body["input"].as_array().ok_or(Error::Parameters)?;
    let questions = body["questions"].as_array().ok_or(Error::Parameters)?;
    let mut names = BTreeSet::new();
    for question in questions {
        if !names.insert(question["name"].as_str().ok_or(Error::Parameters)?)
            || !question["instructions"].is_string()
        {
            return Err(Error::Parameters);
        }
        match question["type"].as_str() {
            Some("predicate") => {}
            Some("score") => {
                let levels = question["levels"].as_array().ok_or(Error::Parameters)?;
                if levels.iter().any(|level| !level["label"].is_string()) {
                    return Err(Error::Parameters);
                }
            }
            Some("choice") => {
                let values = question["choices"].as_array().ok_or(Error::Parameters)?;
                let mut choices = BTreeSet::new();
                for choice in values {
                    let value = &choice["value"];
                    if !(value.is_string() || value.is_boolean())
                        || !choices.insert(value.to_string())
                    {
                        return Err(Error::Parameters);
                    }
                }
            }
            _ => return Err(Error::Parameters),
        }
    }
    Ok(questions.clone())
}

fn probability(value: &Value) -> bool {
    value.as_f64().is_some_and(|p| (0.0..=1.0).contains(&p))
}

pub(super) fn check(questions: &[Value], data: &Value) -> Result<(), Error> {
    let answers = data["answers"].as_array().ok_or(Error::Response)?;
    if answers.len() != questions.len() {
        return Err(Error::Response);
    }
    for (question, answer) in questions.iter().zip(answers) {
        if question["name"] != answer["name"] {
            return Err(Error::Response);
        }
        if answer["type"] == "error" && answer["reason"].is_string() {
            continue;
        }
        if question["type"] != answer["type"] {
            return Err(Error::Response);
        }
        if answer["type"] == "predicate" {
            if !probability(&answer["probability"]) {
                return Err(Error::Response);
            }
            continue;
        }
        let distribution = answer["probabilities"].as_array().ok_or(Error::Response)?;
        if !probability(&answer["confidence"])
            || distribution.iter().any(|p| !probability(&p["probability"]))
        {
            return Err(Error::Response);
        }
        if answer["type"] == "choice" {
            let choices = question["choices"].as_array().ok_or(Error::Response)?;
            let allowed = |v: &Value| choices.iter().any(|c| c["value"] == *v);
            if !allowed(&answer["choice"]) || distribution.iter().any(|p| !allowed(&p["value"])) {
                return Err(Error::Response);
            }
        } else {
            let levels = question["levels"].as_array().ok_or(Error::Response)?;
            if !answer["score"].is_number()
                || distribution.iter().any(|p| {
                    !p["value"].is_i64() || !levels.iter().any(|level| level["label"] == p["label"])
                })
            {
                return Err(Error::Response);
            }
        }
    }
    Ok(())
}
