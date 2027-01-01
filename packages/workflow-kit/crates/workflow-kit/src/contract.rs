//! What a step's result must look like. `returns` and `output` both become
//! one contract, written in a bounded subset of JSON Schema.
use crate::plan::{Type, present};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

/// Enough to explain a mistake without repeating it for every list item.
const MAX_PROBLEMS: usize = 8;
/// Schemas and `enum` entries in one contract. Each can apply to every item of
/// a result, so together with the result's own limit this bounds a check.
const MAX_PARTS: usize = 2_000;
/// Larger whole numbers cannot be compared exactly.
const MAX_BOUND: f64 = 9_007_199_254_740_991.0;

/// A validated result schema. Hosts can show it to whatever produces the
/// result. The run checks every successful result itself.
#[derive(Debug)]
pub struct Contract {
    schema: Value,
    root: Node,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Node {
    #[serde(rename = "title")]
    _title: String,
    #[serde(rename = "description")]
    _description: String,
    // A blank keyword must be an error, never a check that isn't there.
    #[serde(rename = "type", deserialize_with = "present")]
    kinds: Option<Kinds>,
    #[serde(rename = "enum", deserialize_with = "present")]
    choices: Option<Vec<Value>>,
    #[serde(rename = "const", deserialize_with = "present")]
    constant: Option<Value>,
    #[serde(deserialize_with = "present")]
    any_of: Option<Vec<Node>>,
    properties: BTreeMap<String, Node>,
    required: BTreeSet<String>,
    #[serde(deserialize_with = "present")]
    additional_properties: Option<Additional>,
    #[serde(deserialize_with = "present")]
    items: Option<Box<Node>>,
    #[serde(deserialize_with = "present")]
    min_items: Option<usize>,
    #[serde(deserialize_with = "present")]
    max_items: Option<usize>,
    #[serde(deserialize_with = "present")]
    min_length: Option<usize>,
    #[serde(deserialize_with = "present")]
    max_length: Option<usize>,
    #[serde(deserialize_with = "present")]
    minimum: Option<f64>,
    #[serde(deserialize_with = "present")]
    maximum: Option<f64>,
    #[serde(deserialize_with = "present")]
    exclusive_minimum: Option<f64>,
    #[serde(deserialize_with = "present")]
    exclusive_maximum: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Kinds {
    One(Type),
    Many(Vec<Type>),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Additional {
    Allowed(bool),
    Each(Box<Node>),
}

impl Kinds {
    fn list(&self) -> &[Type] {
        match self {
            Self::One(kind) => std::slice::from_ref(kind),
            Self::Many(kinds) => kinds,
        }
    }
}

impl From<Type> for Contract {
    fn from(kind: Type) -> Self {
        let (schema, kinds) = match kind {
            Type::Any => (json!({}), None),
            kind => (json!({"type": kind.name()}), Some(Kinds::One(kind))),
        };
        Self {
            schema,
            root: Node {
                kinds,
                ..Node::default()
            },
        }
    }
}

impl Contract {
    pub(crate) fn parse(schema: Value) -> Result<Self, String> {
        if !schema.is_object() {
            return Err("`output` expects a JSON Schema object".into());
        }
        if schema.to_string().contains("${{") {
            return Err("`output` is literal; check computed values in a later step".into());
        }
        let root = Node::deserialize(&schema).map_err(|e| format!("invalid output schema: {e}"))?;
        let mut left = MAX_PARTS;
        root.validate(&mut left)
            .map_err(|e| format!("invalid output schema: {e}"))?;
        Ok(Self { schema, root })
    }

    /// The schema as the author wrote it.
    #[must_use]
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// Only text can satisfy this contract, so a producer need not quote it.
    #[must_use]
    pub fn is_text(&self) -> bool {
        self.root
            .kinds
            .as_ref()
            .is_some_and(|kinds| matches!(kinds.list(), [Type::String]))
    }

    /// Check a result without reproducing its values in the explanation.
    ///
    /// # Errors
    /// Lists where the value differs and what was expected there.
    pub fn check(&self, value: &Value) -> Result<(), Vec<String>> {
        let mut problems = Vec::new();
        self.root
            .check(value, &mut "result".to_owned(), &mut problems);
        problems.truncate(MAX_PROBLEMS);
        if problems.is_empty() {
            Ok(())
        } else {
            Err(problems)
        }
    }
}

fn ordered<T: PartialOrd>(low: Option<T>, high: Option<T>) -> bool {
    low.zip(high).is_none_or(|(low, high)| low <= high)
}

fn apart(low: Option<f64>, high: Option<f64>) -> bool {
    low.zip(high).is_none_or(|(low, high)| low < high)
}

impl Node {
    /// Refuse schemas that no value can satisfy or that hide a typing error.
    fn validate(&self, left: &mut usize) -> Result<(), String> {
        *left = left
            .checked_sub(1 + self.choices.as_ref().map_or(0, Vec::len))
            .ok_or("it has more than 2,000 schemas and `enum` entries")?;
        if let Some(kinds) = &self.kinds
            && (kinds.list().is_empty() || kinds.list().contains(&Type::Any))
        {
            return Err("`type` needs JSON type names; omit it to accept any value".into());
        }
        if self.choices.as_ref().is_some_and(Vec::is_empty)
            || self.any_of.as_ref().is_some_and(Vec::is_empty)
        {
            return Err("`enum` and `anyOf` need at least one entry".into());
        }
        if !ordered(self.min_items, self.max_items)
            || !ordered(self.min_length, self.max_length)
            || !ordered(self.minimum, self.maximum)
            || !apart(self.minimum, self.exclusive_maximum)
            || !apart(self.exclusive_minimum, self.maximum)
            || !apart(self.exclusive_minimum, self.exclusive_maximum)
        {
            return Err("no value fits between a minimum and its maximum".into());
        }
        let bounds = [
            self.minimum,
            self.maximum,
            self.exclusive_minimum,
            self.exclusive_maximum,
        ];
        if bounds.iter().flatten().any(|n| n.abs() > MAX_BOUND) {
            return Err("number limits go up to 9007199254740991".into());
        }
        if let Some(name) = self
            .required
            .iter()
            .find(|name| !self.properties.contains_key(*name))
        {
            return Err(format!("`required` names undeclared property `{name}`"));
        }
        let additional = match &self.additional_properties {
            Some(Additional::Each(node)) => Some(node.as_ref()),
            _ => None,
        };
        self.properties
            .values()
            .chain(self.any_of.iter().flatten())
            .chain(self.items.as_deref())
            .chain(additional)
            .try_for_each(|node| node.validate(left))
    }

    fn check(&self, value: &Value, path: &mut String, problems: &mut Vec<String>) {
        if problems.len() >= MAX_PROBLEMS {
            return;
        }
        if let Some(kinds) = &self.kinds
            && !kinds.list().iter().any(|kind| kind.accepts(value))
        {
            let names: Vec<_> = kinds.list().iter().map(|kind| kind.name()).collect();
            // Other keywords would only repeat that this is the wrong type.
            problems.push(format!("{path}: expected {}", names.join(" or ")));
            return;
        }
        if let Some(choices) = &self.choices
            && !choices.contains(value)
        {
            problems.push(format!(
                "{path}: expected one of {}",
                Value::from(choices.clone())
            ));
        }
        if let Some(constant) = &self.constant
            && constant != value
        {
            problems.push(format!("{path}: expected {constant}"));
        }
        if let Some(options) = &self.any_of
            && !options.iter().any(|node| {
                let mut ignored = Vec::new();
                node.check(value, path, &mut ignored);
                ignored.is_empty()
            })
        {
            problems.push(format!("{path}: matches none of the `anyOf` schemas"));
        }
        match value {
            Value::Object(fields) => self.object(fields, path, problems),
            Value::Array(items) => self.array(items, path, problems),
            Value::String(text) => {
                let length = text.chars().count();
                if self.min_length.is_some_and(|min| length < min) {
                    problems.push(format!("{path}: text is too short"));
                }
                if self.max_length.is_some_and(|max| length > max) {
                    problems.push(format!("{path}: text is too long"));
                }
            }
            Value::Number(number) => {
                let number = number.as_f64().unwrap_or(f64::NAN);
                if self.minimum.is_some_and(|min| number < min)
                    || self.exclusive_minimum.is_some_and(|min| number <= min)
                {
                    problems.push(format!("{path}: number is too small"));
                }
                if self.maximum.is_some_and(|max| number > max)
                    || self.exclusive_maximum.is_some_and(|max| number >= max)
                {
                    problems.push(format!("{path}: number is too large"));
                }
            }
            Value::Null | Value::Bool(_) => {}
        }
    }

    fn object(
        &self,
        fields: &serde_json::Map<String, Value>,
        path: &mut String,
        problems: &mut Vec<String>,
    ) {
        for name in &self.required {
            if !fields.contains_key(name) {
                problems.push(format!("{path}: missing property `{name}`"));
            }
        }
        // An undeclared name is the result's own text, so it isn't repeated.
        if matches!(self.additional_properties, Some(Additional::Allowed(false)))
            && fields
                .keys()
                .any(|name| !self.properties.contains_key(name))
        {
            problems.push(format!("{path}: has properties the schema doesn't list"));
        }
        for (name, value) in fields {
            let (name, node): (&str, &Node) =
                match (self.properties.get(name), &self.additional_properties) {
                    (Some(node), _) => (name, node),
                    (None, Some(Additional::Each(node))) => ("*", node),
                    (None, _) => continue,
                };
            let length = path.len();
            path.push('.');
            path.extend(name.chars().take(80));
            node.check(value, path, problems);
            path.truncate(length);
            if problems.len() >= MAX_PROBLEMS {
                return;
            }
        }
    }

    fn array(&self, items: &[Value], path: &mut String, problems: &mut Vec<String>) {
        if self.min_items.is_some_and(|min| items.len() < min) {
            problems.push(format!("{path}: too few items"));
        }
        if self.max_items.is_some_and(|max| items.len() > max) {
            problems.push(format!("{path}: too many items"));
        }
        let Some(node) = &self.items else { return };
        for (index, item) in items.iter().enumerate() {
            let length = path.len();
            let _ = write!(path, "[{index}]");
            node.check(item, path, problems);
            path.truncate(length);
            if problems.len() >= MAX_PROBLEMS {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> Contract {
        Contract::parse(json!({
            "type": "object", "required": ["labels"], "additionalProperties": false,
            "properties": {"labels": {"type": "array", "minItems": 1, "maxItems": 2, "items": {
                "type": "object", "required": ["id", "category"], "properties": {
                    "id": {"type": "string", "minLength": 1, "maxLength": 3},
                    "category": {"enum": ["food", "other"]},
                    "score": {"type": ["number", "null"], "minimum": 0, "exclusiveMaximum": 1}
                }
            }}}
        }))
        .unwrap()
    }

    #[test]
    fn a_contract_reports_where_a_result_differs() {
        let contract = labels();
        let item = json!({"id":"a","category":"food","score":null,"note":"kept"});
        assert_eq!(contract.check(&json!({"labels": [item]})), Ok(()));
        for (value, expected) in [
            (json!([]), "result: expected object"),
            (json!({}), "result: missing property `labels`"),
            (json!({"labels": []}), "result.labels: too few items"),
            (
                json!({"labels": [{"id":"a","category":"rent"}]}),
                "result.labels[0].category: expected one of [\"food\",\"other\"]",
            ),
            (
                json!({"labels": [{"id":"","category":"food"}]}),
                "result.labels[0].id: text is too short",
            ),
            (
                json!({"labels": [{"id":"a","category":"food","score":1}]}),
                "result.labels[0].score: number is too large",
            ),
            (
                json!({"labels": [{"id":"a","category":"food"}], "extra": 1}),
                "result: has properties the schema doesn't list",
            ),
        ] {
            let problems = contract.check(&value).unwrap_err();
            assert!(problems.contains(&expected.to_owned()), "{problems:?}");
        }
    }

    #[test]
    fn a_contract_never_repeats_a_rejected_value_and_bounds_its_report() {
        let contract = Contract::parse(json!({"items": {"type": "integer"}})).unwrap();
        let problems = contract.check(&json!(vec!["hunter2"; 100])).unwrap_err();
        assert_eq!(problems.len(), MAX_PROBLEMS);
        assert!(!problems.concat().contains("hunter2"));

        for additional in [json!(false), json!({"type": "integer"})] {
            let contract = Contract::parse(json!({"additionalProperties": additional})).unwrap();
            let problems = contract.check(&json!({"hunter2": "x"})).unwrap_err();
            assert!(!problems.concat().contains("hunter2"), "{problems:?}");
        }

        let names: Vec<_> = (0..100).map(|n| format!("field{n}")).collect();
        let fields: serde_json::Map<_, _> =
            names.iter().map(|name| (name.clone(), json!({}))).collect();
        let contract = Contract::parse(json!({"required": names, "properties": fields})).unwrap();
        assert_eq!(contract.check(&json!({})).unwrap_err().len(), MAX_PROBLEMS);
    }

    #[test]
    fn alternatives_and_constants_are_checked() {
        let contract = Contract::parse(json!({"anyOf": [
            {"type": "string"}, {"const": null}, {"additionalProperties": {"type": "integer"}, "type": "object"}
        ]}))
        .unwrap();
        for value in [json!("x"), json!(null), json!({"a": 1})] {
            assert_eq!(contract.check(&value), Ok(()));
        }
        assert!(contract.check(&json!({"a": "1"})).is_err());
        assert!(contract.check(&json!(2)).is_err());
    }

    #[test]
    fn unsupported_or_contradictory_schemas_are_refused() {
        for schema in [
            json!("string"),
            json!({"type": "any"}),
            json!({"type": []}),
            json!({"pattern": "^a"}),
            json!({"properties": {"a": {"$ref": "#"}}}),
            json!({"required": ["missing"]}),
            json!({"enum": []}),
            json!({"items": {"minLength": 3, "maxLength": 2}}),
            json!({"type": null}),
            json!({"properties": {"a": {"items": null}}}),
            json!({"minimum": 5, "exclusiveMaximum": 5}),
            json!({"minimum": 9_007_199_254_740_993_u64}),
            json!({"enum": ["${{ inputs.topic }}"]}),
            json!({"enum": vec![1; MAX_PARTS]}),
        ] {
            assert!(Contract::parse(schema.clone()).is_err(), "{schema}");
        }
    }
}
