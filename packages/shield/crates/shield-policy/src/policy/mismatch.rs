//! Where a document stops matching its schema, described without quoting it:
//! names from the schema or fixed text, and the position when it is known.
use std::{borrow::Cow, fmt};

/// One mismatch between a document and its schema.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    problem: Cow<'static, str>,
    /// One-based line and column.
    position: Option<(u64, u64)>,
}

const WRONG_TYPE: &str = "value of the wrong type";
const UNKNOWN_FIELD: &str = "unknown field";
const UNSUPPORTED: &str = "unsupported value";

impl Mismatch {
    pub(super) fn yaml(error: &serde_saphyr::Error) -> Self {
        use serde_saphyr::Error as Yaml;
        let problem = match error.original_error() {
            Yaml::SerdeMissingField { field, .. } => missing(field),
            Yaml::SerdeUnknownField { .. } => UNKNOWN_FIELD.into(),
            Yaml::SerdeUnknownVariant { expected, .. } => expecting(expected),
            Yaml::DuplicateMappingKey { .. } => "duplicate field".into(),
            Yaml::SerdeInvalidType { .. }
            | Yaml::SerdeInvalidValue { .. }
            | Yaml::SerdeInvalidLength { .. }
            | Yaml::InvalidScalar { .. }
            | Yaml::InvalidBooleanStrict { .. }
            | Yaml::NullIntoString { .. }
            | Yaml::Unexpected { .. } => WRONG_TYPE.into(),
            Yaml::Message { .. } => UNSUPPORTED.into(),
            _ => "malformed or unsupported YAML".into(),
        };
        Self {
            problem,
            position: error.location().and_then(position),
        }
    }

    /// `serde_json` describes a mismatch only as text, which can quote the
    /// document. This reads the schema's own names from it and nothing else.
    pub(super) fn json(error: &serde_json::Error) -> Self {
        let text = error.to_string();
        let problem = if let Some(rest) = text.strip_prefix("missing field `") {
            missing(rest.split('`').next().unwrap_or_default())
        } else if text.starts_with("unknown field `") {
            UNKNOWN_FIELD.into()
        } else if text.starts_with("unknown variant `")
            && let Some((_, expected)) = text.rsplit_once(", expected ")
        {
            let names: Vec<_> = expected.split('`').skip(1).step_by(2).collect();
            expecting(&names)
        } else if text.starts_with("invalid ") {
            WRONG_TYPE.into()
        } else {
            UNSUPPORTED.into()
        };
        Self {
            problem,
            // An error from a decoded value has no line.
            position: (error.line() > 0).then_some((error.line() as u64, error.column() as u64)),
        }
    }

    pub(super) fn tag(at: granit_parser::Marker) -> Self {
        Self {
            problem: "YAML tags are not supported".into(),
            position: Some((at.line() as u64, at.col() as u64 + 1)),
        }
    }

    /// A rule whose conditions or requirements hold a value they do not accept.
    pub(super) fn rule() -> Self {
        Self {
            problem: "unsupported value in the rule".into(),
            position: None,
        }
    }

    /// Conditions or requirements holding a field they do not have.
    pub(super) fn unknown_field() -> Self {
        Self {
            problem: "unknown field in the rule".into(),
            position: None,
        }
    }

    /// Conditions without `field`, a name from the schema.
    pub(super) fn missing_field(field: &'static str) -> Self {
        Self {
            problem: missing(field),
            position: None,
        }
    }

    /// The same mismatch in the rule that starts at `rule`, unless its own
    /// position is known.
    pub(super) fn within(self, rule: serde_saphyr::Location) -> Self {
        Self {
            position: self.position.or_else(|| position(rule)),
            ..self
        }
    }

    /// The same mismatch in a document whose lines are no file's lines.
    #[must_use]
    pub fn unplaced(self) -> Self {
        Self {
            position: None,
            ..self
        }
    }

    /// Whether both can be one mismatch: a position only one of them knows does
    /// not tell them apart.
    pub(super) fn same_problem(&self, other: &Self) -> bool {
        self.problem == other.problem
            && (self.position == other.position
                || self.position.is_none()
                || other.position.is_none())
    }
}

fn position(at: serde_saphyr::Location) -> Option<(u64, u64)> {
    (at != serde_saphyr::Location::UNKNOWN).then_some((at.line(), at.column()))
}

fn missing(field: &str) -> Cow<'static, str> {
    format!("missing field `{field}`").into()
}

fn expecting(names: &[&str]) -> Cow<'static, str> {
    format!("{UNSUPPORTED}, expected {}", names.join(", ")).into()
}

impl fmt::Display for Mismatch {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.problem)?;
        match self.position {
            Some((line, column)) => write!(formatter, " (line {line}, column {column})"),
            None => Ok(()),
        }
    }
}
