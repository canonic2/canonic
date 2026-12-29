use crate::State;
use canonic_driver_kit_core::{
    element::{Element, Kind, Part},
    error::{Error, Result},
};
use serde::Deserialize;

/// One preorder tree entry. The parent is an earlier index in this snapshot.
/// The adapter must omit protected values and derived labels before serialization.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Control {
    pub parent: Option<usize>,
    pub role: String,
    pub native_role: String,
    pub name: String,
    pub identifier: String,
    pub value: Option<String>,
    pub enabled: bool,
    pub protected: bool,
}

/// Window roots and their controls, including hidden but addressable controls.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub struct Snapshot {
    pub state: State,
    pub complete: bool,
    pub controls: Vec<Control>,
}

impl Snapshot {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.controls.len() > 4096
            || self.controls.iter().enumerate().any(|(i, c)| {
                c.parent.is_some_and(|parent| parent >= i)
                    || (c.protected && (c.value.is_some() || !c.name.is_empty()))
            })
        {
            return Err(Error::new("INVALID_OBSERVATION", "invalid desktop tree"));
        }
        Ok(())
    }

    /// # Errors
    /// Reject frame and pattern selectors, incomplete evidence and nonunique results.
    pub fn resolve(&self, element: &Element) -> Result<usize> {
        self.validate()?;
        self.resolve_validated(element)
    }

    pub(crate) fn resolve_validated(&self, element: &Element) -> Result<usize> {
        let (target, parents) = element.parts();
        if element.frame.is_some()
            || std::iter::once(target)
                .chain(parents)
                .any(|p| p.name.as_ref().is_some_and(|n| n.as_literal().is_none()))
        {
            return Err(Error::invalid(
                "desktop selectors require literal names and no frame",
            ));
        }
        if !self.complete {
            return Err(Error::new("INCONCLUSIVE", "desktop tree is incomplete"));
        }
        let mut matches = self.controls.iter().enumerate().filter(|(_, control)| {
            if !control.matches(target) {
                return false;
            }
            let mut next = control.parent;
            parents.iter().all(|part| {
                while let Some(i) = next {
                    next = self.controls[i].parent;
                    if self.controls[i].matches(part) {
                        return true;
                    }
                }
                false
            })
        });
        let index = matches
            .nth(element.nth().unwrap_or(1) as usize - 1)
            .ok_or_else(|| Error::new("ELEMENT_NOT_FOUND", "no matching desktop control"))?
            .0;
        if element.nth().is_none() && matches.next().is_some() {
            return Err(Error::new(
                "AMBIGUOUS_ELEMENT",
                "multiple desktop controls match",
            ));
        }
        Ok(index)
    }
}

impl Control {
    fn matches(&self, part: &Part) -> bool {
        let name = part.name.as_ref().and_then(|n| n.as_literal());
        match &part.kind {
            Kind::TestId => name == Some(self.identifier.as_str()),
            Kind::Text => name.is_some_and(|s| self.name.contains(s)),
            Kind::Own => name == Some(self.name.as_str()),
            Kind::Field => {
                matches!(self.role.as_str(), "textbox" | "searchbox" | "combobox")
                    && name == Some(self.name.as_str())
            }
            Kind::Role(role) => {
                *role == self.role
                    && name.is_none_or(|s| {
                        if matches!(role.as_str(), "row" | "listitem") {
                            self.name.contains(s)
                        } else {
                            self.name == s
                        }
                    })
            }
        }
    }
}
