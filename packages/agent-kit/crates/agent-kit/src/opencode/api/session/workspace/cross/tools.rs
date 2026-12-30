use super::{Error, Value, field, json, segment};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Create,
    Prompt,
    Interrupt,
}

impl Tool {
    pub const ALL: [Self; 3] = [Self::Create, Self::Prompt, Self::Interrupt];

    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Create => "opencode.session.create",
            Self::Prompt => "opencode.session.prompt",
            Self::Interrupt => "opencode.session.interrupt",
        }
    }

    #[must_use]
    pub fn direct(self) -> String {
        self.path().replace('.', "_")
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let text = json!({"type":"string","minLength":1});
        let (properties, required) = match self {
            Self::Create => (
                json!({"title":text,"directory":text,"agent":text,"model":text,"prompt":text}),
                vec![],
            ),
            Self::Prompt => (
                json!({"sessionID":text,"text":text,"queue":{"type":"boolean"}}),
                vec!["sessionID", "text"],
            ),
            Self::Interrupt => (json!({"sessionID":text}), vec!["sessionID"]),
        };
        json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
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

    pub(super) fn parse(name: &str, args: &Value) -> Result<Self, Error> {
        let tool = Self::ALL
            .into_iter()
            .find(|tool| tool.path() == name || tool.direct() == name)
            .ok_or(Error::Parameters)?;
        super::super::tools::validate(&tool.schema(), args)?;
        if tool != Self::Create {
            let id = field(args, "sessionID")?;
            if !id.starts_with("ses") || !segment(id) {
                return Err(Error::Parameters);
            }
        }
        Ok(tool)
    }
}
