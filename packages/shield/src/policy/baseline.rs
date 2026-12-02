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

/// SHA-256 of each reviewed rule's decision-bearing JSON (see [`fingerprint`]).
#[rustfmt::skip]
const REVIEWED: &[(&str, &str, Behaviors)] = {
    const READ: Behaviors = Behaviors::CONTAINER_READ;
    const FIND: Behaviors = Behaviors::FIND_EXEC;
    const READ_FIND: Behaviors = READ.union(FIND);
    &[
        ("block-tail-indirect-effect", "312824670a899926bf91063c6c68921d753f11b056fc47b3bb3bed1c282cff20", READ),
        ("block-wc-indirect-effect", "c1e3e22ae84da4fcc42f3a9861fe3c068b6a52f89bd50e70649bd4cbc60ba770", READ_FIND),
        ("read-awk", "72e9fc9bb2f17e7b4a2d068de33db77882c5f9d2a2615a3a235c683336fcbedb", READ),
        ("read-cat", "7246a0ab0aa1cf79bc8762d623c22cbfeb2f7a25466c357ff046df9192883027", READ),
        ("read-cat-checked-operands", "74885412ea2d2fae783670b52568581c900ac533a1e72c6490c7108dfc30635b", READ),
        ("read-cmp", "d48795dbebb7341fbb1aa3832be0e469daf210d254e9ee1c2537a9e7aa637d87", READ),
        ("read-column", "d09af7eb1c40e7bbe758bd77ca91bf10b01e75f3738e09da20aba97f6cd55b0a", READ),
        ("read-comm", "398be60702a5acd82e061531e387f688a6fc568007ee80ecb04902eeccc7e818", READ),
        ("read-cut", "e3ac3c7b09947b6052b9cd2a5783516376f38184b667f7fd4e930a9e645dd73b", READ),
        ("read-cut-checked-operands", "ca4be2797e8669168d91a0496a40be7f58e19665a44d2724c20d86e7f51ad3e4", READ),
        ("read-diff", "1d0262d6c825fee2b1a2a787380e8d6f8a139c1de76959cd66fab092a11a5086", READ),
        ("read-digest", "2b6d6cc8cfc8cbd0c1189d8c503a94a0f8a1ef4f5d08de63bedc1c640c7482fb", READ),
        ("read-find", "8f8076ed181a11d606c81289344f0acc7e71c024f4e0971bb11af677f07df9b2", READ_FIND),
        ("read-grep", "df063e28ecd3e262b8ec017caae531203e886e07dcfdfd6d5736c3a861963ec2", Behaviors::CONTAINER_GREP),
        ("read-head", "b9374c8ea665b6da366e53c4ffd036fa5af1bc954083cb36ed91e2707846970e", READ),
        ("read-head-checked-operands", "f3e7b94ac793d30b22135d75c8c7d9744abf490181f7a1884da038a66f38a25b", READ),
        ("read-head-count", "b956877e878bdce8d966e921045bee8f933cebf0e9a899444b508087f42fa14a", READ),
        ("read-jq", "2ac7cb01a1b5eb094f763c267dc134691e13ac46798d8602fa64ef2aac146a1f", READ),
        ("read-jq-filters", "6de1e86226f3504f5d565bf45e4374d05ffeaf20d7c41be20409193f2e3ef49b", READ),
        ("read-less", "93453c780ba2414a47bb0fd9f66f995414c1d9d2485f9c5b446c21b3c5529b30", READ),
        ("read-ls", "255fc5983e80faaf8f440d4f44c5d201bbac586d5e95f09e0484c75f759b5b88", READ),
        ("read-ls", "6d1a0af2f21d04028662f544a937d4dddb12904811b68b658754c86512899ac2", READ),
        ("read-ls", "cb7256183b683f7642a5abfc964b7c312a6d187cfaf460585fcb016000775fc5", READ),
        ("read-more", "8f601ce34b696f9c08ef5fd1c29c807862c5fdf5a8a807b78d8ba9042d0d82e6", READ),
        ("read-nl", "437b8fb00b31961ced3f13425b85b4474c77b4fa89912aab107e9e2f7e698d21", READ),
        ("read-paste", "0386a7275b426b0200ae0913a729d0abbcc60226e8644394a038c557c306a293", READ),
        ("read-rg", "38d56ce907b6c9b3f0167dc1f77a5356377b6deea0693e93f4866fcfa680e85d", READ),
        ("read-sed", "476a37279498ba20ab391dea61a8b6c0c58b18f48c38c4b91c5b9fe70a9b74d8", READ),
        ("read-sed-expressions", "60a60003f5475cb31c7c9fa49bf6fa81e130f9f0e66aa9b70684cf621c942ae7", READ),
        ("read-shasum-artifact", "0faac406ceeee0e8b64f6b550506ac1e1bf42b1e25f435caa8daebb0e4007dc8", READ),
        ("read-sort", "cc59c5a11e1b44d5aa5e8cb10f85de0e424ab6a429cf5826d3d7ef158df7320b", READ),
        ("read-sort-checked-operands", "ff8686e22ad7c394b2a14c69e63b20649ed62320b3530493a97585a5c227e19a", READ),
        ("read-tail", "94bf3c811ec9886a8e9163c40f4a802ef39d8b17997659a92a7e563f544362cf", READ),
        ("read-tail-checked-operands", "25099dc40c5d8eb00174c40f2090c166ab2abdb1f3ddd0798b45f936b6dbd478", READ),
        ("read-tail-count", "71b20f0f3869bd9c6b100601b9886269350b5083b00c36410de76d5016849410", READ),
        ("read-uniq", "c510c32aea3c7fef124c065fcc2c513ed7a6bd88364297d11ebd3cc1dd686ff2", READ),
        ("read-wc", "cc464ba32ff0cab8f9414345048915ef721597dcbad0059dad896e3a6e089223", READ_FIND),
        ("read-wc-checked-operands", "f8e6de45b85bfa39c28b19f13be286eda53b78f80f98997f4c82cb9e1d155e6f", READ_FIND),
        ("read-xxd-artifact", "20433ae59c6446116523145ac43ba8095a48ddadfe6a25d31b4696d98ad12c7d", READ),
        ("review-find-actions", "d486e64cf4295ac458fceaeac74cd0829dcaaf18c6d5621d88d0372b11080f67", FIND),
        ("shared-review-curl", "a95d135b7ddaa05b46bba79936ed92417b8c9c16af68c8a6384614ad12135843", Behaviors::CONTAINER_FETCH),
        ("stdin-wc", "93468ab5f6b63b923639fd27b6a2e496a379f2ef20d1edab906e38cc1c84563c", FIND),
    ]
};

/// Reviewed rules of one Baseline artifact, by rule ID. Shared by every plan
/// and request that uses the artifact.
#[derive(Clone, Debug, Default)]
pub(crate) struct Recognized(Arc<BTreeMap<String, Behaviors>>);

impl Recognized {
    /// Recognize the rules of a Baseline document before variables or overrides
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
