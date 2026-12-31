use super::{Value, json};

/// Optional tool definitions for direct dispatch or a Code Mode catalog.
/// The application reviews each request and supplies the selected index,
/// project, detail policy and model-facing description.
#[derive(Clone, Copy)]
pub enum Tool {
    Search,
    Read,
}

impl Tool {
    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Search => "opencode.session.search",
            Self::Read => "opencode.session.read",
        }
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let text = json!({"type":"string"});
        let integer = json!({"type":"integer"});
        let flag = json!({"type":"boolean"});
        match self {
            Self::Search => json!({"type":"object","additionalProperties":false,"properties":{
                "query":text,"sessionID":text,"directory":text,"scope":{"enum":["all","project"]},
                "sort":{"enum":["recent","relevance"]},"limit":integer,"offset":{"type":"integer","minimum":0},
                "since":text,"until":text,"subagents":flag
            }}),
            Self::Read => {
                json!({"type":"object","additionalProperties":false,"required":["sessionID"],"properties":{
                    "sessionID":text,"messageID":text,"direction":{"enum":["around","before","after"]},"limit":integer,"full":flag
                }})
            }
        }
    }

    #[cfg(feature = "opencode-execute")]
    #[must_use]
    pub fn definition(self, description: String) -> crate::opencode::tools::execute::Tool {
        crate::opencode::tools::execute::Tool {
            direct: self.path().replace('.', "_"),
            path: Some(self.path().into()),
            description,
            input_schema: self.schema(),
        }
    }
}
