//! Typed page controls and bounded selector compilation for Firefox/WebKit.
//!
//! Selector spelling follows Playwright 1.64.1 locatorUtils/stringUtils,
//! Copyright Microsoft Corporation, Apache-2.0; see third-party/playwright.
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Selector engine used to resolve a retained snapshot element.
pub const ELEMENT_ENGINE: &str = "element";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Locator {
    Element {
        frame: crate::browser_reference::Reference,
        id: uuid::Uuid,
    },
    Css {
        selector: String,
    },
    Xpath {
        selector: String,
    },
    Role {
        role: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        exact: bool,
        /// `name` is a JavaScript regular expression.
        #[serde(default)]
        regex: bool,
    },
    Text {
        text: String,
        #[serde(default)]
        exact: bool,
        #[serde(default)]
        regex: bool,
    },
    Label {
        text: String,
        #[serde(default)]
        exact: bool,
        #[serde(default)]
        regex: bool,
    },
    Placeholder {
        text: String,
        #[serde(default)]
        exact: bool,
    },
    Alt {
        text: String,
        #[serde(default)]
        exact: bool,
    },
    Title {
        text: String,
        #[serde(default)]
        exact: bool,
    },
    TestId {
        value: String,
    },
    Within {
        parent: Box<Locator>,
        child: Box<Locator>,
    },
    Filter {
        locator: Box<Locator>,
        #[serde(rename = "hasText")]
        has_text: String,
        #[serde(default)]
        regex: bool,
    },
    /// Only the matches a person can see.
    Visible {
        locator: Box<Locator>,
    },
    Nth {
        locator: Box<Locator>,
        index: u32,
    },
}
impl Locator {
    /// # Errors
    /// Rejects invalid roles, malformed selectors and selectors exceeding
    /// the compiler's depth or size limits.
    pub fn selector(&self) -> Result<String, &'static str> {
        let result = self.compile(0)?;
        if result.len() > 8192 {
            return Err("SELECTOR_BOUNDS");
        }
        Ok(result)
    }
    fn compile(&self, depth: usize) -> Result<String, &'static str> {
        if depth > 8 {
            return Err("SELECTOR_BOUNDS");
        }
        let text = |value: &str, exact: bool, regex: bool| {
            if regex {
                return pattern(value, exact);
            }
            Ok(format!("{}{}", json!(value), if exact { "s" } else { "i" }))
        };
        let result = match self {
            Self::Element { frame, id } => {
                format!("{ELEMENT_ENGINE}={}.{}.{id}", frame.id, frame.generation)
            }
            Self::Css { selector } | Self::Xpath { selector } => {
                if selector.is_empty()
                    || selector.len() > 4096
                    || selector.contains(">>")
                    || selector.contains('\0')
                {
                    return Err("INVALID_SELECTOR");
                }
                format!(
                    "{}={selector}",
                    if matches!(self, Self::Css { .. }) {
                        "css"
                    } else {
                        "xpath"
                    }
                )
            }
            Self::Role {
                role,
                name,
                exact,
                regex,
            } => role_selector(role, name.as_deref(), *exact, *regex)?,
            Self::Text {
                text: value,
                exact,
                regex,
            } => format!("internal:text={}", text(value, *exact, *regex)?),
            Self::Label {
                text: value,
                exact,
                regex,
            } => format!("internal:label={}", text(value, *exact, *regex)?),
            Self::Placeholder { text: value, exact }
            | Self::Alt { text: value, exact }
            | Self::Title { text: value, exact } => {
                let name = match self {
                    Self::Placeholder { .. } => "placeholder",
                    Self::Alt { .. } => "alt",
                    _ => "title",
                };
                format!("internal:attr=[{name}={}]", attr(value, *exact))
            }
            Self::TestId { value } => {
                format!("internal:testid=[data-testid={}]", attr(value, true))
            }
            Self::Within { parent, child } => format!(
                "{} >> {}",
                parent.compile(depth + 1)?,
                child.compile(depth + 1)?
            ),
            Self::Filter {
                locator,
                has_text,
                regex,
            } => format!(
                "{} >> internal:has-text={}",
                locator.compile(depth + 1)?,
                text(has_text, false, *regex)?
            ),
            Self::Visible { locator } => {
                format!("{} >> visible=true", locator.compile(depth + 1)?)
            }
            Self::Nth { locator, index } => {
                if *index > 10000 {
                    return Err("SELECTOR_BOUNDS");
                }
                format!("{} >> nth={index}", locator.compile(depth + 1)?)
            }
        };
        if result.len() > 8192 {
            return Err("SELECTOR_BOUNDS");
        }
        Ok(result)
    }

    /// The selector of the `within` parent this locator searches.
    #[must_use]
    pub fn scope(&self) -> Option<String> {
        match self {
            Self::Within { parent, .. } => parent.selector().ok(),
            Self::Filter { locator, .. }
            | Self::Visible { locator }
            | Self::Nth { locator, .. } => locator.scope(),
            _ => None,
        }
    }

    /// Elements to suggest when nothing matched, and the text to rank them by.
    #[must_use]
    pub fn nearby(&self) -> Option<(String, &str)> {
        match self {
            Self::Role {
                role,
                name: Some(name),
                ..
            } => Some((role_selector(role, None, false, false).ok()?, name)),
            Self::Label { text, .. } => Some(("css=label".into(), text)),
            Self::Text {
                text, exact: true, ..
            } => Some((format!("internal:text={}i", json!(text)), text)),
            Self::Within { parent, child } => {
                let (selector, wanted) = child.nearby()?;
                Some((format!("{} >> {selector}", parent.selector().ok()?), wanted))
            }
            Self::Filter {
                locator, has_text, ..
            } => Some((locator.selector().ok()?, has_text)),
            Self::Visible { locator } | Self::Nth { locator, .. } => locator
                .nearby()
                .or_else(|| Some((locator.selector().ok()?, ""))),
            _ => None,
        }
    }

    /// # Errors
    /// Rejects references from another frame or document and selectors that
    /// cannot be compiled within the size bounds.
    pub fn scoped_selector(
        &self,
        frame: crate::browser_reference::Reference,
    ) -> Result<String, &'static str> {
        self.check_frame(frame)?;
        self.selector()
    }

    fn check_frame(
        &self,
        current: crate::browser_reference::Reference,
    ) -> Result<(), &'static str> {
        match self {
            Self::Element { frame, .. } if frame.connection_id != current.connection_id => {
                Err("FOREIGN_REFERENCE")
            }
            Self::Element { frame, .. } if *frame != current => Err("STALE_REFERENCE"),
            Self::Within { parent, child } => {
                parent.check_frame(current)?;
                child.check_frame(current)
            }
            Self::Filter { locator, .. }
            | Self::Visible { locator }
            | Self::Nth { locator, .. } => locator.check_frame(current),
            _ => Ok(()),
        }
    }
}

/// Quotes an attribute's value for a selector.
fn attr(value: &str, exact: bool) -> String {
    format!(
        "\"{}\"{}",
        value.replace('\\', "\\\\").replace('"', "\\\""),
        if exact { "s" } else { "i" }
    )
}

fn role_selector(
    role: &str,
    name: Option<&str>,
    exact: bool,
    regex: bool,
) -> Result<String, &'static str> {
    if role.is_empty() || role.len() > 64 || !role.bytes().all(|c| c.is_ascii_lowercase()) {
        return Err("INVALID_ROLE");
    }
    let name = match name {
        Some(name) if regex => format!("[name={}]", pattern(name, exact)?),
        Some(name) => format!("[name={}]", attr(name, exact)),
        None if regex => return Err("INVALID_SELECTOR"),
        None => String::new(),
    };
    Ok(format!("internal:role={role}{name}"))
}

/// Writes a JavaScript regular expression the way Playwright's
/// `escapeRegexForSelector` does, so it can neither end its literal nor start
/// another selector part.
fn pattern(source: &str, exact: bool) -> Result<String, &'static str> {
    if exact || source.is_empty() || source.contains(['\n', '\r', '\u{2028}', '\u{2029}', '\0']) {
        return Err("INVALID_SELECTOR");
    }
    let mut out = String::from("/");
    let mut escaped = false;
    for c in source.chars() {
        if !escaped && matches!(c, '/' | '"' | '\'' | '`' | '>') {
            out.push('\\');
        }
        escaped = !escaped && c == '\\';
        out.push(c);
    }
    if escaped {
        return Err("INVALID_SELECTOR");
    }
    out.push('/');
    Ok(out)
}
