use super::{Error, Value, json};

/// A host may offer any subset. Names belong to the tool catalog, never
/// to the browser backend. Keep page scripts and developer transports private.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Open,
    List,
    Focus,
    Close,
    Navigate,
    Back,
    Forward,
    Reload,
    Snapshot,
    Search,
    Click,
    Fill,
    Press,
    Upload,
    Download,
    Screenshot,
    Console,
    Network,
    Request,
    TraceStart,
    TraceStop,
    Heap,
    Lighthouse,
}

impl Action {
    pub const ALL: [Self; 23] = [
        Self::Open,
        Self::List,
        Self::Focus,
        Self::Close,
        Self::Navigate,
        Self::Back,
        Self::Forward,
        Self::Reload,
        Self::Snapshot,
        Self::Search,
        Self::Click,
        Self::Fill,
        Self::Press,
        Self::Upload,
        Self::Download,
        Self::Screenshot,
        Self::Console,
        Self::Network,
        Self::Request,
        Self::TraceStart,
        Self::TraceStop,
        Self::Heap,
        Self::Lighthouse,
    ];

    #[must_use]
    pub fn path(self) -> &'static str {
        match self {
            Self::Open => "browser.open",
            Self::List => "browser.list",
            Self::Focus => "browser.focus",
            Self::Close => "browser.close",
            Self::Navigate => "browser.navigate",
            Self::Back => "browser.back",
            Self::Forward => "browser.forward",
            Self::Reload => "browser.reload",
            Self::Snapshot => "browser.snapshot",
            Self::Search => "browser.search",
            Self::Click => "browser.click",
            Self::Fill => "browser.fill",
            Self::Press => "browser.press",
            Self::Upload => "browser.upload",
            Self::Download => "browser.download",
            Self::Screenshot => "browser.screenshot",
            Self::Console => "browser.console",
            Self::Network => "browser.network",
            Self::Request => "browser.request",
            Self::TraceStart => "browser.trace_start",
            Self::TraceStop => "browser.trace_stop",
            Self::Heap => "browser.heap",
            Self::Lighthouse => "browser.lighthouse",
        }
    }

    #[must_use]
    pub fn direct(self) -> String {
        self.path().replace('.', "_")
    }

    pub(super) fn scoped(self) -> bool {
        !matches!(self, Self::Open | Self::List)
    }

    pub(super) fn element(self) -> bool {
        matches!(
            self,
            Self::Click | Self::Fill | Self::Upload | Self::Download
        )
    }

    pub(super) fn capture(self) -> bool {
        matches!(
            self,
            Self::Screenshot | Self::Download | Self::TraceStop | Self::Heap
        )
    }

    fn fields(self) -> Vec<(&'static str, &'static str)> {
        let mut fields = Vec::new();
        if self.scoped() {
            fields.push(("tabID", "string"));
        }
        if self.element() {
            fields.push(("element", "object"));
        }
        match self {
            Self::Open | Self::Navigate => fields.push(("url", "string")),
            Self::Fill => fields.push(("value", "string")),
            Self::Press => fields.push(("keys", "array")),
            Self::Search => fields.push(("query", "string")),
            Self::Request => fields.push(("requestID", "string")),
            Self::Upload => fields.push(("path", "string")),
            _ => {}
        }
        fields
    }

    #[must_use]
    pub fn schema(self) -> Value {
        let mut keys = Vec::new();
        let mut fields = json!({});
        for (name, kind) in self.fields() {
            keys.push(name);
            fields[name] = match kind {
                "array" => {
                    json!({"type":"array","minItems":1,"items":{"type":"string","minLength":1}})
                }
                "string" if name != "value" => json!({"type":"string","minLength":1}),
                _ => json!({"type":kind}),
            };
        }
        json!({"type":"object","required":keys,"properties":fields,"additionalProperties":false})
    }

    pub(super) fn validate(self, input: &Value) -> Result<(), Error> {
        let fields = self.fields();
        if input
            .as_object()
            .is_none_or(|args| args.len() != fields.len())
        {
            return Err(Error::Input);
        }
        for (name, kind) in fields {
            let value = &input[name];
            let valid = match kind {
                "string" if name == "value" => value.is_string(),
                "string" => super::text(value).is_ok(),
                "object" => value.as_object().is_some_and(|obj| !obj.is_empty()),
                "array" => value
                    .as_array()
                    .is_some_and(|a| !a.is_empty() && a.iter().all(|s| super::text(s).is_ok())),
                _ => false,
            };
            if !valid {
                return Err(Error::Input);
            }
        }
        Ok(())
    }

    /// Convert to the shared browser action vocabulary. Only hand this
    /// to a driver after resolving the attached page. Handle transfers
    /// through the capped byte channel on the server.
    #[must_use]
    pub fn driver(self, input: &Value) -> Option<(&'static str, Value)> {
        self.validate(input).ok()?;
        let command = match self {
            Self::Open => "open",
            Self::Navigate => "goto",
            Self::Close => "close",
            Self::Click => "click",
            Self::Fill => "fill",
            Self::Press => "press",
            Self::Reload => "reload",
            _ => return None,
        };
        let mut args = input.as_object()?.clone();
        args.remove("tabID");
        Some((command, Value::Object(args)))
    }

    #[cfg(feature = "opencode-execute")]
    #[must_use]
    pub fn definition(self, description: String) -> crate::opencode::tools::execute::Tool {
        crate::opencode::tools::execute::Tool {
            direct: self.direct(),
            path: Some(self.path().into()),
            description,
            input_schema: self.schema(),
        }
    }
}
