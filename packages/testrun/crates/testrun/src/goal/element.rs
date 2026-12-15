//! How a step names something on a page: `[KIND] NAME [in KIND NAME]…
//! [in frame NAME] [nth N]`.
//!
//! A kind is an ARIA role, `text`, `field` (a form label) or `testid`. A name
//! matches in full, with its capitals, and `/…/` is a JavaScript regular expression; `text`, and
//! the contents that name a `row` or `listitem`, match any part. Elements a
//! person cannot see never match. `in`, `nth` and kinds are keywords only when
//! they are written without quotes, so an argument's value is always a name.
//!
//! On a phone the same names become accessibility queries (see
//! [`Element::mobile`]): a role is the platform's role, a name its label and
//! a container an element whose frame holds the target's.

use super::syntax::{Word, quote_word};
use crate::browser::page::{Locator, valid_regex};
use serde_json::{Value, json};
use std::fmt;

/// Roles a step can name; a typo fails when the goal loads.
const ROLES: &[&str] = &[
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
        // iOS reports a switch as a check box, which Testrun calls a switch.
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
pub(crate) struct MobileElement {
    /// Queries whose matches are the element; any of them may match.
    pub(crate) target: Vec<Value>,
    /// Queries for what holds it, the nearest first, by frame.
    pub(crate) containers: Vec<Vec<Value>>,
    pub(crate) nth: Option<u32>,
}

/// What a name is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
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
struct Name {
    text: String,
    pattern: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Part {
    kind: Kind,
    name: Option<Name>,
}

/// One element of a page, or the text a terminal shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Element {
    target: Part,
    /// What holds the target, the nearest first.
    containers: Vec<Part>,
    /// The title or name of the frame it is in.
    pub(crate) frame: Option<String>,
    nth: Option<u32>,
}

impl Element {
    /// Parses an element; `bare` is the kind of a name written without one.
    pub(super) fn parse(words: &[Word], bare: Kind) -> Result<Self, String> {
        let (words, nth) = match words {
            [rest @ .., keyword, number] if keyword.is("nth") && !rest.is_empty() => {
                let number = number.text.parse().ok().filter(|n| *n > 0);
                (rest, Some(number.ok_or("`nth` takes a positive number")?))
            }
            _ => (words, None),
        };
        let mut segments: Vec<&[Word]> = words.split(|word| word.is("in")).collect();
        let frame = match segments.last() {
            Some([keyword, name]) if segments.len() > 1 && keyword.is("frame") => {
                let name = name.text.clone();
                segments.pop();
                Some(name)
            }
            _ => None,
        };
        let mut parts = segments
            .iter()
            .map(|segment| Part::parse(segment, &bare))
            .collect::<Result<Vec<_>, _>>()?;
        let containers = parts.split_off(1);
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
            target: parts.remove(0),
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
    pub(crate) fn plain(&self) -> Option<(&str, u32)> {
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

    pub(crate) fn nth(&self) -> Option<u32> {
        self.nth
    }

    /// Every visible match, before `nth` picks one.
    pub(crate) fn matches(&self) -> Locator {
        Locator::Visible {
            locator: Box::new(self.any()),
        }
    }

    /// The matches whether or not they are visible.
    pub(crate) fn any(&self) -> Locator {
        self.containers
            .iter()
            .fold(self.target.locator(), |child, container| Locator::Within {
                parent: Box::new(container.locator()),
                child: Box::new(child),
            })
    }

    /// The element the step acts on.
    pub(crate) fn locator(&self) -> Locator {
        match self.nth {
            Some(nth) => Self::pick(self.matches(), nth - 1),
            None => self.matches(),
        }
    }

    /// The element whether or not it is visible, such as a file input a page
    /// hides behind its own button.
    pub(crate) fn locator_any(&self) -> Locator {
        match self.nth {
            Some(nth) => Self::pick(self.any(), nth - 1),
            None => self.any(),
        }
    }

    /// Match `index` of `matches`, from 0.
    pub(crate) fn pick(matches: Locator, index: u32) -> Locator {
        Locator::Nth {
            locator: Box::new(matches),
            index,
        }
    }

    /// How a phone finds this element: queries for the target and for each
    /// container, the nearest first. A phone's screen has no frames.
    pub(crate) fn mobile(&self) -> Result<MobileElement, String> {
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
    pub(crate) fn frame_locator(name: &str) -> Locator {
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
    fn parse(words: &[Word], bare: &Kind) -> Result<Self, String> {
        match words {
            [word] => match Kind::keyword(word) {
                Some(kind @ Kind::Role(_)) => Ok(Self { kind, name: None }),
                Some(_) => Err(format!(
                    "`{0}` needs a name after it; write `'{0}'` to find that word",
                    word.text
                )),
                None => Ok(Self {
                    kind: bare.clone(),
                    name: Some(Name::parse(word)?),
                }),
            },
            [kind, name] => Ok(Self {
                kind: Kind::keyword(kind).ok_or_else(|| {
                    format!(
                        "`{}` is not a kind of element; use a role such as button, link, heading or textbox, or text, field or testid, and quote a name that contains spaces",
                        kind.text
                    )
                })?,
                name: Some(if kind.is("testid") {
                    Name::literal(name)?
                } else {
                    Name::parse(name)?
                }),
            }),
            [] => Err("name an element, such as `button 'Save'`".to_owned()),
            _ => Err(
                "an element is a kind and a name, such as `button 'Save changes'`; quote a name that contains spaces"
                    .to_owned(),
            ),
        }
    }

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
    fn keyword(word: &Word) -> Option<Self> {
        if !word.literal() {
            return None;
        }
        match word.text.as_str() {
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
    fn parse(word: &Word) -> Result<Self, String> {
        let source = word.pattern();
        if let Some(source) = source {
            check_pattern(source)?;
        }
        Ok(Self {
            pattern: source.is_some(),
            ..Self::literal(word)?
        })
    }

    fn literal(word: &Word) -> Result<Self, String> {
        if word.text.trim().is_empty() {
            return Err("an element's name cannot be empty".to_owned());
        }
        Ok(Self {
            text: word.text.clone(),
            pattern: false,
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

/// Refuses a pattern the browser's regular expressions would not accept.
pub(super) fn check_pattern(source: &str) -> Result<(), String> {
    valid_regex(source)
        .then_some(())
        .ok_or_else(|| format!("`/{source}/` is not a JavaScript regular expression"))
}

/// Quotes `text` for a CSS attribute, escaping what a selector could read as
/// its own syntax.
fn css_string(text: &str) -> String {
    let mut quoted = String::from("\"");
    for c in text.chars() {
        if matches!(c, '"' | '\\' | '>') || c.is_control() {
            quoted.push_str(&format!("\\{:x} ", u32::from(c)));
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

#[cfg(test)]
mod tests {
    use super::super::syntax::words;
    use super::*;

    fn parse(text: &str) -> Result<Element, String> {
        Element::parse(&words(text), Kind::Own)
    }

    fn selector(text: &str) -> String {
        parse(text).unwrap().locator().selector().unwrap()
    }

    #[test]
    fn compiles_kinds_names_containers_and_positions() {
        for (text, want) in [
            (
                "button 'Save changes'",
                r#"internal:role=button[name="Save changes"s] >> visible=true"#,
            ),
            ("Save", r#"internal:text="Save"s >> visible=true"#),
            (
                "text 'Settings saved'",
                r#"internal:text="Settings saved"i >> visible=true"#,
            ),
            (
                "tab '/^Members/'",
                "internal:role=tab[name=/^Members/] >> visible=true",
            ),
            (
                "field Password",
                r#"internal:label="Password"s >> visible=true"#,
            ),
            ("dialog", "internal:role=dialog >> visible=true"),
            (
                "button Actions in row 'Sam Rivera' in table Members nth 2",
                r#"internal:role=table[name="Members"s] >> internal:role=row >> internal:has-text="Sam Rivera"i >> internal:role=button[name="Actions"s] >> visible=true >> nth=1"#,
            ),
        ] {
            assert_eq!(selector(text), want, "{text}");
            let element = parse(text).unwrap();
            assert_eq!(parse(&element.to_string()).unwrap(), element, "{text}");
        }
        let framed = parse("text Hi in group Card in frame 'Sign in'").unwrap();
        assert_eq!(framed.frame.as_deref(), Some("Sign in"));
        assert_eq!(
            framed.to_string(),
            "text 'Hi' in group 'Card' in frame 'Sign in'"
        );
    }

    /// Quotes turn keywords back into names.
    #[test]
    fn quoted_words_are_names() {
        assert_eq!(
            selector("'button'"),
            r#"internal:text="button"s >> visible=true"#
        );
        assert_eq!(
            selector("link 'in'"),
            r#"internal:role=link[name="in"s] >> visible=true"#
        );
        assert_eq!(selector("'nth'"), r#"internal:text="nth"s >> visible=true"#);
    }

    #[test]
    fn refuses_elements_it_cannot_read() {
        for (text, needle) in [
            ("", "name an element"),
            ("buton Save", "not a kind"),
            ("button Save changes", "quote a name"),
            ("text", "needs a name"),
            ("button ''", "cannot be empty"),
            ("button Save nth 0", "positive"),
            ("button Save in", "name an element"),
            ("button Save in Billing", "what holds"),
            ("button Save in frame A in row B", "not a kind"),
            ("button '/(/'", "regular expression"),
            (
                "text a in row b in row c in row d in row e in row f",
                "at most",
            ),
        ] {
            let error = parse(text).unwrap_err();
            assert!(error.contains(needle), "{text}: {error}");
        }
    }

    #[test]
    fn a_terminal_clicks_plain_text_only() {
        let plain = |text: &str| {
            let element = parse(text).unwrap();
            element.plain().map(|(text, nth)| (text.to_owned(), nth))
        };
        assert_eq!(plain("Save"), Some(("Save".into(), 1)));
        assert_eq!(plain("'/a/' nth 2"), Some(("/a/".into(), 2)));
        assert_eq!(plain("button"), Some(("button".into(), 1)));
        assert_eq!(plain("button Save"), None);
        assert_eq!(plain("Save in dialog"), None);
    }

    #[test]
    fn frame_names_cannot_leave_their_selector() {
        let Locator::Css { selector } = Element::frame_locator("a\"] >> b\\") else {
            panic!("a frame is found by its attributes");
        };
        assert!(
            selector.starts_with(r#"iframe[title="a\22 ] \3e \3e  b\5c "],"#),
            "{selector}"
        );
        assert!(Element::frame_locator("a >> b").selector().is_ok());
    }
}
