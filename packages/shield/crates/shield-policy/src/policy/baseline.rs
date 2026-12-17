//! Reviewed Canonic Baseline rules that Shield's own models build on.
//!
//! Some checks yield to Baseline rules: the catch-all refusal of unclassified
//! commands and the `find` action review. A rule earns these behaviors by what it is, not by the
//! release that carries it. It must come from a pack that declares itself
//! `canonic/baseline` at a release reviewed for the behavior, be unchanged by
//! overrides, and either match the catch-all's structure or the
//! decision-bearing content of a rule Shield reviewed. A Baseline release
//! that adds unrelated rules keeps the behaviors; another pack, a lookalike
//! rule or a changed rule does not get them.
//!
//! Content is the trust boundary. Each behavior follows from the reviewed
//! rule's own conditions and decision, and every check that uses one requires
//! all its matched rules to qualify, so a reviewed rule copied into another
//! artifact cannot widen what that artifact's other rules decide. None of the
//! behaviors grants more than a project rule could allow outright.

use super::model::PackDocument;
use super::rules::Rule;
use semver::Version;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::Arc;

#[cfg(test)]
pub(crate) mod tests;

/// The Baseline pack's declared identity.
const PACK: &str = "canonic/baseline";
/// The catch-all that refuses commands no other rule classifies.
const CATCH_ALL: &str = "unclassified-argv";

/// Behaviors Shield's models build on a reviewed Baseline rule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub(crate) struct Behaviors(u8);

impl Behaviors {
    /// The catch-all Deny that stands in for the unmatched outcome.
    pub(crate) const UNMATCHED_DENY: Self = Self(1 << 3);
    /// The checked `find -exec` launch and its `wc` child rules.
    pub(crate) const FIND_EXEC: Self = Self(1 << 4);

    pub(crate) const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0 && other.0 != 0
    }

    const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl std::ops::BitOr for Behaviors {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        self.union(other)
    }
}

/// Releases in which each behavior was reviewed, inclusive; `None` is open.
/// Later releases keep a behavior while its rules still match.
const RELEASES: &[(Behaviors, Version, Option<Version>)] = &[
    (Behaviors::UNMATCHED_DENY, Version::new(0, 21, 3), None),
    (Behaviors::FIND_EXEC, Version::new(0, 20, 0), None),
];

/// SHA-256 of each reviewed rule's decision-bearing JSON (see [`fingerprint`]),
/// in pack format 2: a reviewed rule's decision is the Recommended decision of
/// the published format-1 release Shield reviewed.
#[rustfmt::skip]
const REVIEWED: &[(&str, &str, Behaviors)] = {
    const FIND: Behaviors = Behaviors::FIND_EXEC;
    &[
        ("block-wc-indirect-effect", "c1e3e22ae84da4fcc42f3a9861fe3c068b6a52f89bd50e70649bd4cbc60ba770", FIND),
        ("read-find", "7e447bfbe8f39f5e2ac678bd81f90e8172f4a215e22d6b65adc7b84e56d2ab51", FIND),
        ("read-wc", "6249eea8ba21e53e2c7e0e1b787f3bef0ff2f6faf99135012b6276a87729cba6", FIND),
        ("read-wc-checked-operands", "f8e6de45b85bfa39c28b19f13be286eda53b78f80f98997f4c82cb9e1d155e6f", FIND),
        ("review-find-actions", "189489de8395b569059a287112909b792891b888eef1fc546c078a376888869e", FIND),
        ("stdin-wc", "7d2b257de2ae319a692052078b3ba88dad0127ca4d0df653e51c18ef8ce4c5c9", FIND),
    ]
};

/// Reviewed rules of one Baseline artifact, by rule ID. Shared by every plan
/// and request that uses the artifact.
#[derive(Clone, Debug, Default)]
pub(crate) struct Recognized(Arc<BTreeMap<String, Behaviors>>);

impl Recognized {
    /// Recognize the rules of a Baseline document before settings or overrides
    /// apply, leaving out the `overridden` ones. Any other pack recognizes
    /// nothing.
    pub(super) fn of<T>(document: &PackDocument, overridden: &BTreeMap<String, T>) -> Self {
        let Some(allowed) = released(document) else {
            return Self::default();
        };
        let rules = document
            .rules
            .iter()
            .filter(|rule| !overridden.contains_key(&rule.id))
            .filter_map(|rule| {
                let behaviors = reviewed(rule).intersection(allowed);
                (!behaviors.is_empty()).then(|| (rule.id.clone(), behaviors))
            })
            .collect();
        Self(Arc::new(rules))
    }

    /// The reviewed behaviors of `rule`. The selection's registry is not
    /// consulted: it is text the project configuration declares, which no
    /// evaluation can authenticate. The artifact digests Shield used before
    /// applied under any selection identity too.
    pub(crate) fn behaviors(&self, rule: &str) -> Behaviors {
        self.0.get(rule).copied().unwrap_or_default()
    }
}

impl Serialize for Recognized {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Recognized {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        BTreeMap::deserialize(input).map(|rules| Self(Arc::new(rules)))
    }
}

/// The behaviors reviewed for this Baseline document's release.
fn released(document: &PackDocument) -> Option<Behaviors> {
    if document.id != PACK {
        return None;
    }
    let version = Version::parse(&document.version).ok()?;
    let behaviors = RELEASES
        .iter()
        .filter(|(_, first, last)| {
            version >= *first && last.as_ref().is_none_or(|last| version <= *last)
        })
        .fold(Behaviors::default(), |all, (behavior, _, _)| {
            all | *behavior
        });
    (!behaviors.is_empty()).then_some(behaviors)
}

fn reviewed(rule: &Rule) -> Behaviors {
    if rule.id == CATCH_ALL {
        return if catch_all(rule) {
            Behaviors::UNMATCHED_DENY | Behaviors::FIND_EXEC
        } else {
            Behaviors::default()
        };
    }
    let mut candidates = REVIEWED
        .iter()
        .filter(|(id, _, _)| *id == rule.id)
        .peekable();
    if candidates.peek().is_none() {
        return Behaviors::default();
    }
    let Ok(digest) = fingerprint(rule) else {
        return Behaviors::default();
    };
    candidates
        .filter(|(_, reviewed, _)| *reviewed == digest)
        .fold(Behaviors::default(), |all, (_, _, behaviors)| {
            all | *behaviors
        })
}

/// The catch-all refuses every argv that names no excluded executable and
/// needs nothing else. Baseline grows its exclusions as it classifies more
/// tools, so only this shape is reviewed, not the list.
fn catch_all(rule: &Rule) -> bool {
    use serde_json::{Value, json};
    let Ok(Value::Object(mut fields)) = serde_json::to_value(rule) else {
        return false;
    };
    let Some(names) = fields
        .get_mut("conditions")
        .and_then(|conditions| conditions.pointer_mut("/executable/not/one_of"))
        .and_then(Value::as_array_mut)
    else {
        return false;
    };
    if !names.iter().all(Value::is_string) {
        return false;
    }
    names.clear();
    for text in ["id", "reason", "guidance"] {
        fields.remove(text);
    }
    Value::Object(fields)
        == json!({
            "conditions": {
                "domain": "argv",
                "arguments": {"kind": "any"},
                "executable": {"not": {"one_of": []}},
            },
            "decision": "deny",
            "fallback": true,
        })
}

/// SHA-256 of the rule's canonical JSON without its explanatory text, so a
/// reworded reason or message keeps a reviewed rule recognized.
fn fingerprint(rule: &Rule) -> Result<String, serde_json::Error> {
    let mut value = serde_json::to_value(rule)?;
    if let Some(fields) = value.as_object_mut() {
        fields.remove("reason");
        fields.remove("guidance");
        if let Some(unmet) = fields.get_mut("on_unmet").and_then(|v| v.as_object_mut()) {
            unmet.remove("message");
            unmet.remove("alternatives");
        }
    }
    crate::json::fingerprint(&value)
}
