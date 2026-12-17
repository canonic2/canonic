//! Reviewed Canonic Baseline rules that Shield's own models build on.
//!
//! Some checks yield to Baseline rules: the catch-all refusal of unclassified
//! commands, the `find` action review and the reader rules that may use
//! container evidence. A rule earns these behaviors by what it is, not by the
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
    /// Stock `curl` review that a container fetch can retain.
    pub(crate) const CONTAINER_FETCH: Self = Self(1);
    /// Stock reader rules that can use container read evidence.
    pub(crate) const CONTAINER_READ: Self = Self(1 << 1);
    /// The stock `grep` reader for nonrecursive container searches.
    pub(crate) const CONTAINER_GREP: Self = Self(1 << 2);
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
    (
        Behaviors::CONTAINER_FETCH.union(Behaviors::CONTAINER_READ),
        Version::new(0, 16, 0),
        Some(Version::new(0, 17, 0)),
    ),
    (
        Behaviors::CONTAINER_READ.union(Behaviors::CONTAINER_GREP),
        Version::new(0, 21, 1),
        None,
    ),
    (Behaviors::UNMATCHED_DENY, Version::new(0, 21, 3), None),
    (Behaviors::FIND_EXEC, Version::new(0, 20, 0), None),
];

/// SHA-256 of each reviewed rule's decision-bearing JSON (see [`fingerprint`]),
/// in pack format 2: a reviewed rule's decision is the Recommended decision of
/// the published format-1 release Shield reviewed.
#[rustfmt::skip]
const REVIEWED: &[(&str, &str, Behaviors)] = {
    const READ: Behaviors = Behaviors::CONTAINER_READ;
    const FIND: Behaviors = Behaviors::FIND_EXEC;
    const READ_FIND: Behaviors = READ.union(FIND);
    &[
        ("block-tail-indirect-effect", "312824670a899926bf91063c6c68921d753f11b056fc47b3bb3bed1c282cff20", READ),
        ("block-wc-indirect-effect", "c1e3e22ae84da4fcc42f3a9861fe3c068b6a52f89bd50e70649bd4cbc60ba770", READ_FIND),
        ("read-awk", "282382480300c34961c75cb9aff4a3832530b895043be11ec3b5895abf94e805", READ),
        ("read-cat", "333b1d8d530964bad864547fc99b33052b0c80cc53f847225ee6b2ad4118b68f", READ),
        ("read-cat-checked-operands", "74885412ea2d2fae783670b52568581c900ac533a1e72c6490c7108dfc30635b", READ),
        ("read-cmp", "5ab93e20ab4b203fdc10d6ab349013f50e39895e6bc942a1a3c6ca892409c17a", READ),
        ("read-column", "9703cc6e62e5801aaa8c75873de3ec27136326cf7a6fae99b5ba5cb08a2ac562", READ),
        ("read-comm", "0368526de906ba06969d4ddbe9e99857d41a331f9306e7d61cd9a05422ca5b44", READ),
        ("read-cut", "d775cab20c3461d24b9803467005567cb2e1c3b94a9fdf2b588a0572add052fa", READ),
        ("read-cut-checked-operands", "ca4be2797e8669168d91a0496a40be7f58e19665a44d2724c20d86e7f51ad3e4", READ),
        ("read-diff", "c8581519df07b6a07888b3aa8639166c5c7d97978b99255eb3389170ec859466", READ),
        ("read-digest", "2b6d6cc8cfc8cbd0c1189d8c503a94a0f8a1ef4f5d08de63bedc1c640c7482fb", READ),
        ("read-find", "7e447bfbe8f39f5e2ac678bd81f90e8172f4a215e22d6b65adc7b84e56d2ab51", READ_FIND),
        ("read-grep", "a2854c042a581760f4253a6bebc65f885d092b6da96e8f5637280ee6a8726297", Behaviors::CONTAINER_GREP),
        ("read-head", "952d6034af1c3e2572d56ad945963cbec3e78f8bc5cdc6021684e632b394c68e", READ),
        ("read-head-checked-operands", "f3e7b94ac793d30b22135d75c8c7d9744abf490181f7a1884da038a66f38a25b", READ),
        ("read-head-count", "e0bf7f5f2c1f2caa7439f5616045c2dd2addf8133eef5fe8c94dfeae03afe194", READ),
        ("read-jq", "0c555447a5e495c3e46e946b193821595c376f4fa39e4e858795ec62a1d09c32", READ),
        ("read-jq-filters", "770038ffb9acf34db9feebd250cf76ed1f7881db9772fde756a2bdbb70619c78", READ),
        ("read-less", "652dc3602ff33f30641fbe165c6690636a1aac91a18d59a7f09d3831cc2a24a4", READ),
        ("read-ls", "28f4ce38ffe54a03e0990a2c0bfa7227b311144327f0ffe6a6a167b82fb60e6c", READ),
        ("read-ls", "b26e73ec57070544236dc0550ede5f0ee10a21dd1bd57d880b53c91824987f56", READ),
        ("read-ls", "ea880acad775524ebfadeab08346d543d3467b58f616b3bf2673a424080f33b1", READ),
        ("read-more", "ea6e3ed345c2e3a045baba555fb4aed87e27a716ce81444e5124f1671127a97d", READ),
        ("read-nl", "54e1e467237dabadf76c824403100a0899beba7edcc1e69d98a356b38c2de8af", READ),
        ("read-paste", "64fd37cedbae4e79d010136620afa0ef3fbcdc95016ddd89d2611fdbec162334", READ),
        ("read-rg", "6cb422b4a0c5fa49f6a4b3cb9d56ff7c7fc37e2d26ea2f1361610155d9f95a77", READ),
        ("read-sed", "ed0adba5c22f6e010ffc46934bb23beacde9f4d356ac15c0373aa7d4ed8a0782", READ),
        ("read-sed-expressions", "c5295d38b216ab596fedac8f7913f56e2e6d8a19d2e9d0f3e40248a9254297c3", READ),
        ("read-shasum-artifact", "0faac406ceeee0e8b64f6b550506ac1e1bf42b1e25f435caa8daebb0e4007dc8", READ),
        ("read-sort", "4e795136c3c12226adde7a7ab736860216c298d941b5b4a2d4976871cb8a9197", READ),
        ("read-sort-checked-operands", "ff8686e22ad7c394b2a14c69e63b20649ed62320b3530493a97585a5c227e19a", READ),
        ("read-tail", "8815b783ecef99e70a037c22f4022673fbe117b24603ccda0c7e27bf3074e4bd", READ),
        ("read-tail-checked-operands", "25099dc40c5d8eb00174c40f2090c166ab2abdb1f3ddd0798b45f936b6dbd478", READ),
        ("read-tail-count", "f78c859724ad75acd73d11e91f5977322c35405edbb202c65ec0ca735e838864", READ),
        ("read-uniq", "cb3689dff7af9a61221d6e07432b271c05450a0224a0455fa08864b884a6c82d", READ),
        ("read-wc", "6249eea8ba21e53e2c7e0e1b787f3bef0ff2f6faf99135012b6276a87729cba6", READ_FIND),
        ("read-wc-checked-operands", "f8e6de45b85bfa39c28b19f13be286eda53b78f80f98997f4c82cb9e1d155e6f", READ_FIND),
        ("read-xxd-artifact", "20433ae59c6446116523145ac43ba8095a48ddadfe6a25d31b4696d98ad12c7d", READ),
        ("review-find-actions", "189489de8395b569059a287112909b792891b888eef1fc546c078a376888869e", FIND),
        ("shared-review-curl", "b644740948188c09c6c15192ab85b0284cc6f96cebdc0b7aaff758ae3fc916b8", Behaviors::CONTAINER_FETCH),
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
