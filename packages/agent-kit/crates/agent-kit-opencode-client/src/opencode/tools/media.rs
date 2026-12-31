//! Model arguments for optional image and video generation. Paths are
//! proposals. The application resolves, reviews and opens each separately.
use super::Error;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Video,
}

impl Kind {
    #[must_use]
    pub fn action(self) -> &'static str {
        match self {
            Self::Image => "generate_image",
            Self::Video => "generate_video",
        }
    }

    #[must_use]
    pub fn modality(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
        }
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let text = json!({"type":"string","minLength":1});
        let paths = json!({"type":"array","items":text});
        let mut fields = json!({"prompt":text,"model":text,"path":text});
        match self {
            Self::Image => fields["images"] = paths,
            Self::Video => {
                fields["references"] = paths;
                for key in ["start", "end", "aspect", "resolution"] {
                    fields[key].clone_from(&text);
                }
                fields["sound"] = json!({"type":"boolean"});
                fields["duration"] = json!({"type":"integer","minimum":1});
            }
        }
        json!({"type":"object","additionalProperties":false,"required":["prompt"],"properties":fields})
    }
}

fn valid(s: &str) -> bool {
    !s.trim().is_empty() && !s.contains('\0')
}

pub struct Input {
    kind: Kind,
    value: Value,
}

/// The original source of a reference controls its native request field.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Image,
    Reference,
    Start,
    End,
}

impl Role {
    #[must_use]
    pub fn field(self) -> &'static str {
        match self {
            Self::Image => "images",
            Self::Reference => "references",
            Self::Start => "start",
            Self::End => "end",
        }
    }
}

impl Input {
    /// # Errors
    /// Refuses missing prompts, invalid paths, native body overrides,
    /// provider credentials and options for another modality.
    pub fn parse(kind: Kind, value: Value) -> Result<Self, Error> {
        let fields = value.as_object().ok_or(Error::Input)?;
        let schema = kind.schema();
        if !fields.contains_key("prompt") {
            return Err(Error::Input);
        }
        for (key, item) in fields {
            let ok = match schema["properties"][key]["type"].as_str() {
                Some("array") => item
                    .as_array()
                    .is_some_and(|items| items.iter().all(|s| s.as_str().is_some_and(valid))),
                Some("string") => item.as_str().is_some_and(valid),
                Some("boolean") => item.is_boolean(),
                Some("integer") => item.as_u64().is_some_and(|n| n > 0),
                _ => false,
            };
            if !ok {
                return Err(Error::Input);
            }
        }
        Ok(Self { kind, value })
    }

    #[must_use]
    pub fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn value(&self) -> &Value {
        &self.value
    }

    #[must_use]
    pub fn model(&self) -> Option<&str> {
        self.value["model"].as_str()
    }

    #[must_use]
    pub fn output(&self) -> Option<&Path> {
        self.value["path"].as_str().map(Path::new)
    }

    pub fn references(&self) -> impl Iterator<Item = (Role, &Path)> {
        [Role::Image, Role::Reference, Role::Start, Role::End]
            .into_iter()
            .flat_map(move |role| {
                let entry = &self.value[role.field()];
                entry
                    .as_str()
                    .into_iter()
                    .chain(
                        entry
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str),
                    )
                    .map(move |s| (role, Path::new(s)))
            })
    }
}
