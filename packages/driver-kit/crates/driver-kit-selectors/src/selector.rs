//! Literal selectors built in Rust or decoded from structured requests.
use crate::element::{Element, Kind, Name, Part};
use serde::{Deserialize, Serialize};

/// A literal selector. `role` also accepts `text`, `field` and `testid`.
/// The first container is nearest the element. Positions start at one.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    within: Vec<Container>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nth: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Container {
    role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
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
    /// Start a literal selector. [`Self::element`] validates the complete selection.
    #[must_use]
    pub fn new(role: impl Into<String>) -> Self {
        Self {
            role: role.into(),
            name: None,
            within: Vec::new(),
            frame: None,
            nth: None,
        }
    }

    /// Match a literal name, including any slashes.
    #[must_use]
    pub fn named(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// Add an enclosing role or test ID. Add the nearest container first.
    #[must_use]
    pub fn within(mut self, role: impl Into<String>, name: Option<&str>) -> Self {
        self.within.push(Container {
            role: role.into(),
            name: name.map(str::to_owned),
        });
        self
    }

    /// Scope this selector to a named browser frame.
    #[must_use]
    pub fn in_frame(mut self, name: impl Into<String>) -> Self {
        self.frame = Some(name.into());
        self
    }

    /// Select a position, starting at one.
    #[must_use]
    pub fn nth(mut self, position: u32) -> Self {
        self.nth = Some(position);
        self
    }

    /// Compile the target and its enclosing selectors.
    ///
    /// # Errors
    /// Rejects invalid names, roles, positions, frames or locators.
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
