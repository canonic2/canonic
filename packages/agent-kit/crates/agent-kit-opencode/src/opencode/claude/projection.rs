//! Build the same model records as the Claude Agent editor transform.
use super::{Binding, ID, Model, Registration};
use serde_json::{Value, json};

fn family(text: &str) -> Option<&'static str> {
    let word = text
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .next()?;
    ["Opus", "Sonnet", "Haiku", "Fable", "Mythos"]
        .into_iter()
        .find(|s| s.eq_ignore_ascii_case(word))
}

fn family_name(id: &str, alias: &str) -> Option<String> {
    let mut name = id
        .rmatch_indices("claude-")
        .find(|(pos, _)| {
            *pos == 0 || !matches!(id.as_bytes()[pos-1],b'a'..=b'z'|b'A'..=b'Z'|b'0'..=b'9'|b'_')
        })
        .map_or(id, |(pos, _)| &id[pos + 7..]);
    while let Some((prefix, tail)) = name.split_once('-') {
        if prefix.is_empty() || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            break;
        }
        name = tail;
    }
    family(name)
        .or_else(|| family(alias))
        .map(|s| format!("claude-{}", s.to_ascii_lowercase()))
}

impl Model {
    fn project(
        &self,
        source: Option<&str>,
        lookup: &mut impl FnMut(&str, &str) -> Option<Value>,
    ) -> Value {
        let raw = self.resolved_model.as_ref().unwrap_or(&self.id);
        let id = raw.strip_suffix("[1m]").unwrap_or(raw);
        let mut read = |id: &str| lookup(source.unwrap_or("anthropic"), id);
        let listed = read(id)
            .or_else(|| id.strip_prefix("anthropic.").and_then(&mut read))
            .or_else(|| read(&format!("{id}@default")))
            .unwrap_or_default();
        let name = if family(&self.name).is_some_and(|s| self.name.starts_with(s)) {
            format!("Claude {}", self.name)
        } else {
            self.name.clone()
        };
        let variants: Vec<_> = self
            .efforts
            .iter()
            .map(|level| json!({"id":level,"settings":{"effort":level}}))
            .collect();
        let mut model = json!({
            "id":self.id,"modelID":self.id,"providerID":ID,"name":name,"enabled":true,
            "capabilities":{"tools":true,"input":["text","image","pdf"],"output":["text"]},
            "variants":variants,"time":{"released":0},"cost":[],
            "status":if self.hidden {"deprecated"} else {"active"},
            "limit":{"context":self.context_window.unwrap_or(1_000_000),"output":0},
        });
        if let Some(family) = listed["family"]
            .as_str()
            .map(str::to_owned)
            .or_else(|| family_name(id, &self.id))
        {
            model["family"] = Value::String(family);
        }
        if source.is_some() && listed["cost"].is_array() {
            model["cost"].clone_from(&listed["cost"]);
        }
        if let Some(preferred) = listed["experimental"]["defaultVariant"].as_str()
            && self.efforts.iter().any(|v| v == preferred)
        {
            model["experimental"] = json!({"defaultVariant":preferred});
        }
        model
    }
}

impl Registration<'_> {
    /// Project a candidate inventory for `opencode::models::Selection`.
    /// Return trusted catalog metadata by price provider and model ID.
    /// Only cost, family and a supported default variant can carry over.
    /// Review active and deprecated models against current application
    /// policy before use. No launch settings or credentials are applied.
    #[must_use]
    pub fn inventory(&self, mut lookup: impl FnMut(&str, &str) -> Option<Value>) -> Value {
        let mut provider = json!({"info":{"id":ID,"name":"Claude Agent","activation":"auto","package":"aisdk:@opencode/claude-agent"}});
        let mut models = Vec::new();
        let mut active = Vec::new();
        if self.scope.binding != Binding::Anonymous {
            provider["sourceConnection"] = match self.scope.binding {
                Binding::Credential(id) => json!({"type":"credential","id":id}),
                Binding::Environment(name) => json!({"type":"env","name":name}),
                Binding::Anonymous => Value::Null,
            };
            active.push(ID);
            for model in &self.catalog.models {
                models.push(model.project(self.catalog.price_source.as_deref(), &mut lookup));
            }
        }
        json!({"providers":[provider],"models":models,"active":active})
    }
}
