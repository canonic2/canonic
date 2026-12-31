//! How a step names something on a page: `[KIND] NAME [in KIND NAME]…
//! [in frame NAME] [nth N]`.
//!
//! A kind is an ARIA role, `text`, `field` (a form label) or `testid`. A name
//! matches in full, with its capitals, and `/…/` is a JavaScript regular expression; `text`, and
//! the contents that name a `row` or `listitem`, match any part. Elements a
//! person cannot see do not match a visible locator. Desktop sessions can
//! select hidden accessible controls. `in`, `nth` and kinds are keywords only when
//! they are written without quotes, so an argument's value is always a name.
//!
//! On a phone the same names become accessibility queries (see
//! [`Element::mobile`]): a role is the platform's role, a name its label and
//! a container an element whose frame holds the target's.
use crate::locator::Locator;
use serde::Deserialize;
use serde_json::{Value, json};
use std::fmt::{self, Write};

/// Roles a step can name; a typo fails when the goal loads.
pub const ROLES: &[&str] = &[
    "alert",
    "alertdialog",
    "application",
    "article",
    "banner",
    "blockquote",
    "button",
    "caption",
    "cell",
    "checkbox",
    "code",
    "columnheader",
    "combobox",
    "complementary",
    "contentinfo",
    "definition",
    "dialog",
    "document",
    "feed",
    "figure",
    "form",
    "grid",
    "gridcell",
    "group",
    "heading",
    "img",
    "link",
    "list",
    "listbox",
    "listitem",
    "log",
    "main",
    "marquee",
    "math",
    "menu",
    "menubar",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "meter",
    "navigation",
    "note",
    "option",
    "paragraph",
    "progressbar",
    "radio",
    "radiogroup",
    "region",
    "row",
    "rowgroup",
    "rowheader",
    "scrollbar",
    "search",
    "searchbox",
    "separator",
    "slider",
    "spinbutton",
    "status",
    "switch",
    "tab",
    "table",
    "tablist",
    "tabpanel",
    "term",
    "textbox",
    "time",
    "timer",
    "toolbar",
    "tooltip",
    "tree",
    "treegrid",
    "treeitem",
];
/// Containers one step can name, which keeps its locator within the engine's
/// nesting limit.
const MAX_CONTAINERS: usize = 4;
/// Mobile roles a person can type into.
const EDITABLE: &[&str] = &["text_field", "text_area", "secure_text_field"];

/// The mobile roles an ARIA role names. Other roles are passed on as they
/// are, so a platform's own role still matches.
fn mobile_roles(role: &str) -> &[&str] {
    match role {
        "textbox" | "searchbox" => EDITABLE,
        // iOS reports a switch as a check box, reported here as a switch.
        "checkbox" => &["checkbox", "switch"],
        "radio" => &["radio_button"],
        "img" => &["image"],
        "alert" | "alertdialog" | "dialog" => &["alert"],
        // Table cells hold a list's rows on iOS.
        "row" | "listitem" => &["Cell"],
        _ => std::slice::from_ref(ROLES.iter().find(|known| **known == role).unwrap_or(&"")),
    }
}

/// An element as a phone finds it.
#[derive(Clone, Debug, PartialEq)]
pub struct MobileElement {
    /// Queries whose matches are the element; any of them may match.
    pub target: Vec<Value>,
    /// Queries for what holds it, the nearest first, by frame.
    pub containers: Vec<Vec<Value>>,
    pub nth: Option<u32>,
}

/// What a name is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Role(String),
    /// Text anywhere on the page.
    Text,
    /// The form control a label names.
    Field,
    TestId,
    /// A name without a kind: the element's whole text.
    Own,
}

/// A name as written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Name {
    text: String,
    pattern: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Part {
    pub kind: Kind,
    pub name: Option<Name>,
}

/// One element of a page, or the text a terminal shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Element {
    target: Part,
    /// What holds the target, the nearest first.
    containers: Vec<Part>,
    /// The title or name of the frame it is in.
    pub frame: Option<String>,
    nth: Option<u32>,
}

impl Element {
    /// Semantic target and nearest-first ancestors, before visibility filtering.
    #[must_use]
    pub fn parts(&self) -> (&Part, &[Part]) {
        (&self.target, &self.containers)
    }

    /// Build a selector from already separated parts. The first container
    /// is nearest the element. Positions start at one.
    ///
    /// # Errors
    /// Rejects an invalid position, role, missing required name, excessive
    /// nesting or a selector that cannot be compiled.
    pub fn new(
        target: Part,
        containers: Vec<Part>,
        frame: Option<String>,
        nth: Option<u32>,
    ) -> Result<Self, String> {
        if nth == Some(0) {
            return Err("`nth` takes a positive number".into());
        }
        for part in std::iter::once(&target).chain(&containers) {
            match &part.kind {
                Kind::Role(role) if !ROLES.contains(&role.as_str()) => {
                    return Err("unknown element role".into());
                }
                Kind::Role(_) => {}
                _ if part.name.is_none() => return Err("an element needs a name".into()),
                _ => {}
            }
        }
        if containers.len() > MAX_CONTAINERS {
            return Err(format!("a step names at most {MAX_CONTAINERS} containers"));
        }
        for container in &containers {
            if !matches!(container.kind, Kind::Role(_) | Kind::TestId) {
                return Err(format!(
                    "`in` needs what holds the element, such as `in row 'NAME'` or `in dialog`, not `in {container}`"
                ));
            }
        }
        let element = Self {
            target,
            containers,
            frame,
            nth,
        };
        element
            .locator()
            .selector()
            .map_err(|_| format!("`{element}` is too long or cannot be matched"))?;
        Ok(element)
    }

    /// The text and match number to click in a terminal, which has no roles,
    /// containers or frames.
    #[must_use]
    pub fn plain(&self) -> Option<(&str, u32)> {
        if !self.containers.is_empty() || self.frame.is_some() {
            return None;
        }
        let text = match (&self.target.kind, &self.target.name) {
            (Kind::Own, Some(name)) => &name.text,
            (Kind::Role(word), None) => word,
            _ => return None,
        };
        Some((text, self.nth.unwrap_or(1)))
    }

    #[must_use]
    pub fn nth(&self) -> Option<u32> {
        self.nth
    }

    /// Every visible match, before `nth` picks one.
    #[must_use]
    pub fn matches(&self) -> Locator {
        Locator::Visible {
            locator: Box::new(self.any()),
        }
    }

    /// The matches whether or not they are visible.
    #[must_use]
    pub fn any(&self) -> Locator {
        self.containers
            .iter()
            .fold(self.target.locator(), |child, container| Locator::Within {
                parent: Box::new(container.locator()),
                child: Box::new(child),
            })
    }

    /// The element the step acts on.
    #[must_use]
    pub fn locator(&self) -> Locator {
        match self.nth {
            Some(nth) => Self::pick(self.matches(), nth - 1),
            None => self.matches(),
        }
    }

    /// The element whether or not it is visible, such as a file input a page
    /// hides behind its own button.
    #[must_use]
    pub fn locator_any(&self) -> Locator {
        match self.nth {
            Some(nth) => Self::pick(self.any(), nth - 1),
            None => self.any(),
        }
    }

    /// Match `index` of `matches`, from 0.
    #[must_use]
    pub fn pick(matches: Locator, index: u32) -> Locator {
        Locator::Nth {
            locator: Box::new(matches),
            index,
        }
    }

    /// How a phone finds this element: queries for the target and for each
    /// container, the nearest first. A phone's screen has no frames.
    ///
    /// # Errors
    /// Rejects selectors scoped to a browser frame.
    pub fn mobile(&self) -> Result<MobileElement, String> {
        if self.frame.is_some() {
            return Err("a phone's screen has no frames; leave out `in frame`".to_owned());
        }
        Ok(MobileElement {
            target: self.target.mobile_queries(false),
            containers: self
                .containers
                .iter()
                .map(|container| container.mobile_queries(true))
                .collect(),
            nth: self.nth,
        })
    }

    /// The frame element itself, by its title, name or label.
    #[must_use]
    pub fn frame_locator(name: &str) -> Locator {
        let name = css_string(name);
        let selector = ["title", "name", "aria-label"]
            .iter()
            .flat_map(|attribute| {
                ["iframe", "frame"].map(|tag| format!("{tag}[{attribute}={name}]"))
            })
            .collect::<Vec<_>>()
            .join(",");
        Locator::Css { selector }
    }
}

impl Part {
    /// `ui_find` queries whose matches are this part: one per mobile role it
    /// can be. A container's row or list item is named by any part of it.
    fn mobile_queries(&self, container: bool) -> Vec<Value> {
        let label = |contains: bool| {
            self.name.as_ref().map(|name| {
                let (mode, case) = if name.pattern {
                    ("regex", true)
                } else if contains {
                    ("substring", false)
                } else {
                    ("exact", true)
                };
                json!({"text":name.value(),"mode":mode,"caseSensitive":case})
            })
        };
        let with_roles = |roles: &[&str], label: Option<Value>| {
            roles
                .iter()
                .map(|role| {
                    let mut query = json!({"role":role});
                    if let Some(label) = &label {
                        query["label"] = label.clone();
                    }
                    query
                })
                .collect()
        };
        match &self.kind {
            Kind::Role(role) => {
                let contents = container && matches!(role.as_str(), "row" | "listitem");
                with_roles(mobile_roles(role), label(contents))
            }
            Kind::Field => with_roles(EDITABLE, label(false)),
            Kind::Text => vec![json!({"label":label(true)})],
            Kind::Own => vec![json!({"label":label(false)})],
            Kind::TestId => vec![json!({"identifier":self.name.as_ref().map(Name::value)})],
        }
    }

    fn locator(&self) -> Locator {
        let (text, regex) = self.name.as_ref().map_or_else(
            || (String::new(), false),
            |name| (name.value().to_owned(), name.pattern),
        );
        match &self.kind {
            // Their name comes from everything inside them, so a step tells
            // one from another by any part of it.
            Kind::Role(role) if matches!(role.as_str(), "row" | "listitem") && !text.is_empty() => {
                Locator::Filter {
                    locator: Box::new(Locator::Role {
                        role: role.clone(),
                        name: None,
                        exact: false,
                        regex: false,
                    }),
                    has_text: text,
                    regex,
                }
            }
            Kind::Role(role) => Locator::Role {
                role: role.clone(),
                name: self.name.is_some().then_some(text),
                exact: self.name.is_some() && !regex,
                regex,
            },
            Kind::Text => Locator::Text {
                text,
                exact: false,
                regex,
            },
            Kind::Own => Locator::Text {
                text,
                exact: !regex,
                regex,
            },
            Kind::Field => Locator::Label {
                text,
                exact: !regex,
                regex,
            },
            Kind::TestId => Locator::TestId { value: text },
        }
    }
}

impl Kind {
    /// The element kind specified by a literal keyword.
    #[must_use]
    pub fn keyword(keyword: &str) -> Option<Self> {
        match keyword {
            "text" => Some(Self::Text),
            "field" => Some(Self::Field),
            "testid" => Some(Self::TestId),
            role if ROLES.contains(&role) => Some(Self::Role(role.to_owned())),
            _ => None,
        }
    }

    fn word(&self) -> &str {
        match self {
            Self::Role(role) => role,
            Self::Text => "text",
            Self::Field => "field",
            Self::TestId => "testid",
            Self::Own => "",
        }
    }
}

impl Name {
    /// A literal name, or none for a regular expression.
    #[must_use]
    pub fn as_literal(&self) -> Option<&str> {
        (!self.pattern).then_some(self.text.as_str())
    }

    /// Build an exact, uninterpreted name. Slashes in a literal name
    /// never become a pattern.
    ///
    /// # Errors
    /// Rejects an empty or whitespace-only name.
    pub fn literal(text: &str) -> Result<Self, String> {
        if text.trim().is_empty() {
            return Err("an element's name cannot be empty".to_owned());
        }
        Ok(Self {
            text: text.to_owned(),
            pattern: false,
        })
    }

    /// Build a pattern after the host has validated the regular expression.
    ///
    /// # Errors
    /// Rejects an empty pattern.
    pub fn pattern(source: &str) -> Result<Self, String> {
        if source.is_empty() {
            return Err("a pattern cannot be empty".to_owned());
        }
        Ok(Self {
            text: format!("/{source}/"),
            pattern: true,
        })
    }

    /// The text to compare with, or the pattern's source.
    fn value(&self) -> &str {
        if self.pattern {
            &self.text[1..self.text.len() - 1]
        } else {
            &self.text
        }
    }
}

/// Quotes `text` for a CSS attribute, escaping what a selector could read as
/// its own syntax.
fn css_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '\\' | '>') || c.is_control() {
            let _ = write!(quoted, "\\{:x} ", u32::from(c));
        } else {
            quoted.push(c);
        }
    }
    quoted.push('"');
    quoted
}

impl fmt::Display for Part {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = self.kind.word();
        formatter.write_str(kind)?;
        if let Some(name) = &self.name {
            if !kind.is_empty() {
                formatter.write_str(" ")?;
            }
            formatter.write_str(&quoted(&name.text))?;
        }
        Ok(())
    }
}

impl fmt::Display for Element {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.target)?;
        for container in &self.containers {
            write!(formatter, " in {container}")?;
        }
        if let Some(frame) = &self.frame {
            write!(formatter, " in frame {}", quoted(frame))?;
        }
        if let Some(nth) = self.nth {
            write!(formatter, " nth {nth}")?;
        }
        Ok(())
    }
}

/// A name in quotes, which separate it from the kind before it.
fn quoted(name: &str) -> String {
    let word = quote_word(name);
    if word.starts_with(['\'', '"']) {
        word
    } else {
        format!("'{word}'")
    }
}

/// Quotes one word so a step reads it back unchanged.
pub fn quote_word(word: &str) -> String {
    // Only double quotes can escape the `$` that would open an argument.
    let reference = word.contains("${{");
    let plain = !word.is_empty()
        && !reference
        && word
            .chars()
            .all(|c| !c.is_whitespace() && !matches!(c, '\'' | '"' | '[' | '#') && !c.is_control());
    if plain && word != "!" {
        return word.to_owned();
    }
    if !reference && !word.chars().any(char::is_control) {
        return format!("'{}'", word.replace('\'', "''"));
    }
    let mut quoted = String::from("\"");
    for c in word.chars() {
        match c {
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            '\u{1b}' => quoted.push_str("\\e"),
            '\\' => quoted.push_str("\\\\"),
            '"' => quoted.push_str("\\\""),
            '$' if reference => quoted.push_str("\\$"),
            c if c.is_control() && (c as u32) < 0x80 => {
                let _ = write!(quoted, "\\x{:02x}", u32::from(c));
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// A literal selector. `role` also accepts `text`, `field` and `testid`.
/// The first container is nearest the element. Positions start at one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    role: String,
    name: Option<String>,
    #[serde(default)]
    within: Vec<Container>,
    frame: Option<String>,
    nth: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Container {
    role: String,
    name: Option<String>,
}

fn selector_part(role: &str, name: Option<&str>) -> Result<Part, String> {
    let kind = Kind::keyword(role).ok_or("unknown role")?;
    Ok(Part {
        kind,
        name: name.map(Name::literal).transpose()?,
    })
}

impl Selector {
    /// # Errors
    /// Checks the names, roles, position and the resulting locator.
    pub fn element(self) -> Result<Element, String> {
        let target = selector_part(&self.role, self.name.as_deref())?;
        let within = self
            .within
            .iter()
            .map(|c| selector_part(&c.role, c.name.as_deref()))
            .collect::<Result<_, _>>()?;
        Element::new(target, within, self.frame, self.nth)
    }
}

#[derive(Clone, Debug, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Visible,
    Gone,
    Enabled,
    Disabled,
    On,
    Off,
    Value(String),
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Up,
    Down,
    Left,
    Right,
}
