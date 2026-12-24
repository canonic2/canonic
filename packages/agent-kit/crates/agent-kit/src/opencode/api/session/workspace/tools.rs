use super::{Error, Value, field, json};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Rename,
    Move,
    Create,
    List,
    Remove,
}

impl Tool {
    pub const ALL: [Self; 5] = [
        Self::Rename,
        Self::Move,
        Self::Create,
        Self::List,
        Self::Remove,
    ];

    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Rename => "opencode.session.rename",
            Self::Move => "opencode.session.move",
            Self::Create => "opencode.worktree_create",
            Self::List => "opencode.worktree_list",
            Self::Remove => "opencode.worktree_remove",
        }
    }

    #[must_use]
    pub fn direct(self) -> String {
        self.path().replace('.', "_")
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let text = json!({"type":"string","minLength":1});
        let mut properties = json!({});
        if matches!(self, Self::Rename | Self::Move) {
            properties["sessionID"].clone_from(&text);
        }
        if self == Self::Remove {
            properties["force"] = json!({"type":"boolean"});
        }
        let mut required = Vec::new();
        let key = match self {
            Self::Rename => Some("title"),
            Self::Move | Self::Remove => Some("directory"),
            Self::Create => Some("name"),
            Self::List => None,
        };
        if let Some(key) = key {
            properties[key] = text;
            required.push(key);
        }
        json!({"type":"object","properties":properties,"additionalProperties":false,"required":required})
    }

    /// Expose exactly the selected utilities. The application supplies
    /// descriptions and decides whether to offer direct or nested tools.
    #[cfg(feature = "opencode-execute")]
    #[must_use]
    pub fn definition(self, description: String) -> crate::opencode::tools::execute::Tool {
        crate::opencode::tools::execute::Tool {
            path: Some(self.path().into()),
            direct: self.direct(),
            input_schema: self.schema(),
            description,
        }
    }

    pub(super) fn parse(name: &str, args: &Value) -> Result<Self, Error> {
        let tool = Self::ALL
            .into_iter()
            .find(|tool| tool.path() == name || tool.direct() == name)
            .ok_or(Error::Parameters)?;
        validate(&tool.schema(), args)?;
        Ok(tool)
    }
}

pub(super) fn validate(schema: &Value, args: &Value) -> Result<(), Error> {
    let fields = args.as_object().ok_or(Error::Parameters)?;
    for key in schema["required"].as_array().ok_or(Error::Parameters)? {
        if !fields.contains_key(key.as_str().ok_or(Error::Parameters)?) {
            return Err(Error::Parameters);
        }
    }
    for (key, value) in fields {
        match schema["properties"][key]["type"].as_str() {
            Some("string") if matches!(key.as_str(), "text" | "prompt") => {
                if value
                    .as_str()
                    .is_none_or(|s| s.is_empty() || s.contains('\0'))
                {
                    return Err(Error::Parameters);
                }
            }
            Some("string") => {
                field(args, key)?;
            }
            Some("boolean") if value.is_boolean() => {}
            _ => return Err(Error::Parameters),
        }
    }
    Ok(())
}
