use super::{Tool, Value, json};

fn object(properties: Value, required: &[&str]) -> Value {
    let mut object = json!({"type":"object","required":required,"additionalProperties":false});
    object["properties"] = properties;
    object
}

fn trigger() -> Value {
    let text = json!({"type":"string","minLength":1});
    let mut choices = Vec::new();
    for kind in ["at", "every", "cron"] {
        let mut fields = json!({"type":{"const":kind},"tz":text});
        fields[kind].clone_from(&text);
        choices.push(object(fields, &["type", kind]));
    }
    choices.push(object(
        json!({"type":{"const":"event"},"server":text,"event":text,"args":{"type":"object"}}),
        &["type", "server", "event"],
    ));
    json!({"oneOf":choices})
}

fn child_target() -> Value {
    object(
        json!({"subagent":{"type":"string","pattern":r"\S"},
                  "model":{"type":"string","pattern":"^[^/#]+/[^#]+(?:#[^#]+)?$"}}),
        &["subagent"],
    )
}

pub(in super::super) fn valid_result(value: &Value) -> Result<bool, super::Error> {
    let send = object(
        json!({"prompt":{"type":"string","pattern":r"\S"},"to":child_target()}),
        &["prompt"],
    );
    let spec = object(
        json!({"state":{},"done":{"type":"boolean"},"send":send}),
        &[],
    );
    let validator = super::PreparedSchema::new(&spec).map_err(|_| super::Error::Catalog)?;
    Ok(validator.validate(value).is_ok())
}

fn action() -> Value {
    let text = json!({"type":"string","minLength":1});
    let existing = object(
        json!({"session":{"type":"string","pattern":"^ses"}}),
        &["session"],
    );
    let prompt = object(
        json!({"type":{"const":"prompt"},"prompt":text,"to":{"oneOf":[existing,child_target()]}}),
        &["type", "prompt"],
    );
    let code = object(
        json!({"type":{"const":"code"},"code":text,"args":{}}),
        &["type", "code"],
    );
    let shell = object(
        json!({"type":{"const":"shell"},"command":text}),
        &["type", "command"],
    );
    json!({"oneOf":[prompt,code,shell]})
}

impl Tool {
    pub const ALL: [Self; 6] = [
        Self::Create,
        Self::Update,
        Self::List,
        Self::Pause,
        Self::Resume,
        Self::Delete,
    ];

    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Create => "automation.create",
            Self::Update => "automation.update",
            Self::List => "automation.list",
            Self::Pause => "automation.pause",
            Self::Resume => "automation.resume",
            Self::Delete => "automation.delete",
        }
    }

    #[must_use]
    pub fn direct(self) -> String {
        self.path().replace('.', "_")
    }

    #[must_use]
    pub fn idempotent(self) -> bool {
        self == Self::List
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let mut fields = json!({});
        let required: &[&str] = match self {
            Self::List => &[],
            Self::Create => &["name", "trigger", "action"],
            _ => {
                fields["id"] = json!({"type":"string","pattern":"^aut_.+"});
                &["id"]
            }
        };
        if matches!(self, Self::Create | Self::Update) {
            fields["name"] = json!({"type":"string","minLength":1});
            fields["action"] = action();
            fields["trigger"] = trigger();
            fields["state"] = json!({});
            for key in ["timeout", "expires"] {
                let text = json!({"type":"string","minLength":1});
                fields[key] = if self == Self::Update {
                    json!({"anyOf":[text,{"const":false}]})
                } else {
                    text
                };
            }
        }
        let mut schema = object(fields, required);
        if self == Self::Update {
            schema["minProperties"] = json!(2);
        }
        schema
    }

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
}
