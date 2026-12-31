//! Choosing an option on a rendered terminal screen.
use crate::storage::hex;
use serde_json::json;
use sha2::{Digest, Sha256};

/// A question an agent asks with numbered options, as its screen shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Question {
    pub text: String,
    pub options: Vec<Choice>,
    /// The index of the option Enter would choose.
    pub highlighted: usize,
    /// Several options can be chosen before submitting.
    pub multi_select: bool,
}

/// One option of a [`Question`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub description: String,
    /// Choosing it opens a text field instead of answering.
    pub free_text: bool,
}

/// Why a named choice cannot be submitted safely.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AnswerError {
    #[error("the question has changed")]
    Changed,
    #[error("the question accepts multiple selections")]
    Multiple,
    #[error("several options have the same label")]
    Ambiguous,
    #[error("no selectable option has that label")]
    Missing,
}

/// A single choice bound to its question. Hold exclusive input across all steps.
#[derive(Debug)]
pub struct Answer {
    id: String,
    target: usize,
    previous: Option<usize>,
    remaining: usize,
}

/// One authorized key. After a move, observe the next highlight before continuing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKey {
    Move(&'static [u8]),
    Submit(&'static [u8]),
}

const LABEL_CHARS: usize = 200;

impl Choice {
    /// The label used for named answers. Preserve the original for question identity.
    #[must_use]
    pub fn display_label(&self) -> &str {
        let end = self
            .label
            .char_indices()
            .nth(LABEL_CHARS)
            .map_or(self.label.len(), |(i, _)| i);
        &self.label[..end]
    }
}

impl Question {
    /// Stable across redraws and highlight changes. Includes all unabridged labels.
    #[must_use]
    pub fn id(&self) -> String {
        let labels: Vec<_> = self.options.iter().map(|option| &option.label).collect();
        let digest = Sha256::digest(json!([self.text, labels]).to_string().as_bytes());
        hex(&digest[..8])
    }

    /// Choices that submit directly instead of opening a text field.
    pub fn choices(&self) -> impl Iterator<Item = &Choice> {
        self.options.iter().filter(|choice| !choice.free_text)
    }

    /// Prepare a single choice by the exact displayed label.
    ///
    /// # Errors
    /// Refuses stale questions, multiple selections, missing and ambiguous labels.
    pub fn answer(&self, id: &str, label: &str) -> Result<Answer, AnswerError> {
        if self.id() != id {
            return Err(AnswerError::Changed);
        }
        if self.multi_select {
            return Err(AnswerError::Multiple);
        }
        let mut matches = self
            .options
            .iter()
            .enumerate()
            .filter(|(_, option)| !option.free_text && option.display_label() == label.trim());
        let (target, _) = matches.next().ok_or(AnswerError::Missing)?;
        if matches.next().is_some() {
            return Err(AnswerError::Ambiguous);
        }
        Ok(Answer {
            id: id.to_owned(),
            target,
            previous: None,
            remaining: self.options.len(),
        })
    }
}

impl Answer {
    /// Reconfirm the original question before each key. Stop on a stale screen,
    /// a stuck highlight, exhausted moves or a prior submission. Never replay a key.
    pub fn step(&mut self, shown: &Question) -> Option<AnswerKey> {
        let at = shown.highlighted;
        if self.remaining == 0
            || at >= shown.options.len()
            || self.previous == Some(at)
            || shown.multi_select
            || shown.id() != self.id
            || shown.options.get(self.target)?.free_text
        {
            self.remaining = 0;
            return None;
        }
        self.previous = Some(at);
        self.remaining -= 1;
        Some(match at.cmp(&self.target) {
            std::cmp::Ordering::Less => AnswerKey::Move(b"\x1b[B"),
            std::cmp::Ordering::Greater => AnswerKey::Move(b"\x1b[A"),
            std::cmp::Ordering::Equal => {
                self.remaining = 0;
                AnswerKey::Submit(b"\r")
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dialog() -> Question {
        Question {
            text: "Which format?".to_owned(),
            options: ["CSV", "Type something", "JSON"]
                .map(|label| Choice {
                    label: label.to_owned(),
                    description: String::new(),
                    free_text: label == "Type something",
                })
                .to_vec(),
            highlighted: 0,
            multi_select: false,
        }
    }

    #[test]
    fn a_choice_waits_for_the_correct_highlight_and_submits_once() {
        let mut shown = dialog();
        let id = shown.id();
        let mut answer = shown.answer(&id, "JSON").unwrap();
        assert_eq!(answer.step(&shown), Some(AnswerKey::Move(b"\x1b[B")));
        shown.highlighted = 1;
        assert_eq!(answer.step(&shown), Some(AnswerKey::Move(b"\x1b[B")));
        shown.highlighted = 2;
        assert_eq!(answer.step(&shown), Some(AnswerKey::Submit(b"\r")));
        assert_eq!(answer.step(&shown), None);
    }

    #[test]
    fn choices_are_ambiguous_when_only_hidden_suffixes_differ() {
        let mut shown = dialog();
        let prefix = "é".repeat(200);
        shown.options[0].label = format!("{prefix}a");
        shown.options[2].label = format!("{prefix}b");
        assert_eq!(shown.options[0].display_label(), prefix);
        assert_eq!(
            shown.answer(&shown.id(), &prefix).unwrap_err(),
            AnswerError::Ambiguous
        );
    }

    #[test]
    fn stale_ambiguous_and_free_text_choices_cannot_submit() {
        let mut shown = dialog();
        let id = shown.id();
        assert_eq!(
            shown.answer(&id, "Type something").unwrap_err(),
            AnswerError::Missing
        );
        let mut answer = shown.answer(&id, "JSON").unwrap();
        shown.highlighted = 2;
        shown.text.push('?');
        assert_eq!(answer.step(&shown), None);
        assert_eq!(shown.answer(&id, "JSON").unwrap_err(), AnswerError::Changed);
        shown.options[0].label = "JSON".into();
        assert_eq!(
            shown.answer(&shown.id(), "JSON").unwrap_err(),
            AnswerError::Ambiguous
        );
    }
}
