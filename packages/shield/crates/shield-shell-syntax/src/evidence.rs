//! Preserve raw serialization and expose explicit sensitive fields to diagnostic encoders.
use super::{HereDoc, Span, Word};
use serde::{Serialize, ser::SerializeSeq};

/// Serde newtype name reserved for typed sensitive evidence.
pub const SENSITIVE_EVIDENCE_TAG: &str = "ShieldOwnedSensitiveEvidence";

/// A typed field that a diagnostic serializer can discard before visiting it.
pub struct Sensitive<T>(pub T);

impl<T: Serialize> Serialize for Sensitive<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_newtype_struct(SENSITIVE_EVIDENCE_TAG, &self.0)
    }
}

fn protect<T: Serialize + ?Sized, S: serde::Serializer>(
    value: &T,
    private: bool,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if private {
        Sensitive(value).serialize(serializer)
    } else {
        value.serialize(serializer)
    }
}
struct Text<'a> {
    value: &'a str,
    private: bool,
}
impl Serialize for Text<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        protect(self.value, self.private, serializer)
    }
}
impl Serialize for Word {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Evidence<'a> {
            span: Span,
            raw: Text<'a>,
            literal: Option<Text<'a>>,
            substitutions: Substitutions<'a>,
            fragments: Fragments<'a>,
        }
        let private = self.private_evidence;
        Evidence {
            span: self.span,
            raw: Text {
                value: &self.raw,
                private,
            },
            literal: self.literal.as_deref().map(|value| Text { value, private }),
            substitutions: Substitutions {
                items: &self.substitutions,
                private,
            },
            fragments: Fragments {
                items: &self.fragments,
                private,
            },
        }
        .serialize(serializer)
    }
}
#[derive(Serialize)]
struct Fragment<'a> {
    kind: &'static str,
    span: Span,
    raw: Text<'a>,
}
#[derive(Serialize)]
struct Substitution<'a> {
    span: Span,
    source: Text<'a>,
    kind: &'static str,
}
struct Fragments<'a> {
    items: &'a [super::Fragment],
    private: bool,
}
impl Serialize for Fragments<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.items.len()))?;
        for item in self.items {
            sequence.serialize_element(&Fragment {
                kind: item.kind,
                span: item.span,
                raw: Text {
                    value: &item.raw,
                    private: self.private,
                },
            })?;
        }
        sequence.end()
    }
}
struct Substitutions<'a> {
    items: &'a [super::Substitution],
    private: bool,
}
impl Serialize for Substitutions<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.items.len()))?;
        for item in self.items {
            sequence.serialize_element(&Substitution {
                span: item.span,
                source: Text {
                    value: &item.source,
                    private: self.private,
                },
                kind: item.kind,
            })?;
        }
        sequence.end()
    }
}
impl Serialize for HereDoc {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Evidence<'a> {
            span: Span,
            source: Text<'a>,
            raw_source: Text<'a>,
            expand: bool,
            source_map: &'a [super::SourceMapping],
        }
        Evidence {
            span: self.span,
            source: Text {
                value: &self.source,
                private: self.private_evidence,
            },
            raw_source: Text {
                value: &self.raw_source,
                private: self.private_evidence,
            },
            expand: self.expand,
            source_map: &self.source_map,
        }
        .serialize(serializer)
    }
}
