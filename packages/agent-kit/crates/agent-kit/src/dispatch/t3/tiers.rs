//! Opt-in T3 Code rules for a new Codex task. The host authenticates
//! the caller, resolves the target model and authorizes any extra cost.
//! Ordinary catalog selection and ongoing turns are unaffected.
use super::{Result, invalid};
use crate::codex::models::{Model, ThreadTier, Tier};

#[derive(Clone, Copy)]
pub enum Choice<'a> {
    Id(&'a str),
    FastMode(bool),
}

/// Use the resolved instance and model slug, never the display label.
#[derive(Clone, Copy)]
pub struct Saved<'a> {
    pub instance: &'a str,
    pub model: &'a str,
    pub choice: Option<Choice<'a>>,
}

#[derive(Clone, Copy)]
pub enum Caller<'a> {
    /// A human, CLI or outside application acting for the user.
    Direct,
    /// A local child that can inherit its parent's exact model selection.
    Child(Saved<'a>),
    /// Other agent launches, including schedules.
    Agent,
    /// Always evaluate defaults at the destination.
    Linked,
}

#[derive(Clone, Copy)]
pub enum Request<'a> {
    Omitted,
    /// An explicitly emptied options block skips retained choices.
    Reset,
    Set(Choice<'a>),
}

/// One resolved destination. Supply its effective configured tier if
/// known. Otherwise the advertised model default is used.
pub struct Target<'a> {
    pub instance: &'a str,
    pub model: &'a Model,
    pub configured: Option<&'a str>,
}

/// Result bound to the model listing. An omitted option lets Codex use
/// its configured speed. Standard is explicit even when not listed.
#[derive(Clone, Copy)]
pub struct Resolution<'a> {
    stored: Option<&'a str>,
    effective: Option<&'a str>,
}

impl<'a> Resolution<'a> {
    /// Effective choice for display. Resolve with `Request::Omitted` to
    /// advertise the default to this particular caller.
    #[must_use]
    pub fn effective(self) -> Option<&'a str> {
        self.effective
    }

    /// Option to persist or send via [`super::Selection`].
    #[must_use]
    pub fn option(self) -> Option<(&'static str, &'a str)> {
        self.stored.map(|id| ("serviceTier", id))
    }

    /// Persistent override for a fresh native thread.
    #[must_use]
    pub fn native(self) -> ThreadTier {
        match self.stored {
            None => ThreadTier::Inherit,
            Some("default") => ThreadTier::Clear,
            Some(id) => ThreadTier::Named(id.to_owned()),
        }
    }
}

fn accelerated(tier: &Tier) -> bool {
    tier.id != "default"
        && (matches!(tier.id.as_str(), "fast" | "priority" | "ultrafast")
            || matches!(tier.name.as_str(), "Fast" | "Ultrafast"))
}

impl<'a> Target<'a> {
    fn listed(&self, choice: Choice<'_>) -> Result<&'a str> {
        let id = match choice {
            Choice::Id("default") | Choice::FastMode(false) => return Ok("default"),
            Choice::FastMode(true) => "fast",
            Choice::Id(id) => id,
        };
        let tiers = self.model.service_tiers();
        let find = |key: &str| tiers.iter().find(|t| t.id == key);
        find(id)
            .or_else(|| match id {
                "fast" => find("priority"),
                "priority" => find("fast"),
                _ => None,
            })
            .map(|t| t.id.as_str())
            .ok_or_else(invalid)
    }

    fn matches(&self, saved: Saved<'_>) -> bool {
        self.instance == saved.instance && self.model.slug() == saved.model
    }

    /// Pass the destination's saved default and fallback in priority
    /// order. A local same-model child inherits even an omitted tier.
    /// Other agent requests opt out of implicit acceleration.
    ///
    /// # Errors
    /// Rejects an absent instance identity or a selected tier that cannot
    /// be mapped to the target. Refresh an obsolete selection explicitly.
    pub fn resolve(
        &self,
        caller: Caller<'_>,
        saved: &[Saved<'_>],
        request: Request<'_>,
    ) -> Result<Resolution<'a>> {
        if self.instance.trim().is_empty() {
            return Err(invalid());
        }
        let parent = match caller {
            Caller::Child(parent) if self.matches(parent) => Some(parent),
            _ => None,
        };
        let choice = match request {
            Request::Set(choice) => Some(choice),
            Request::Reset => None,
            Request::Omitted => match parent {
                Some(parent) => parent.choice,
                None => saved
                    .iter()
                    .copied()
                    .filter(|s| self.matches(*s))
                    .find_map(|s| s.choice),
            },
        };
        if let Some(choice) = choice {
            let tier = self.listed(choice)?;
            return Ok(Resolution {
                stored: Some(tier),
                effective: Some(tier),
            });
        }
        let configured = match self.configured {
            Some(id) => Some(self.listed(Choice::Id(id))?),
            // A legacy catalog may name priority but list it as fast.
            None => self.model.raw()["defaultServiceTier"]
                .as_str()
                .and_then(|id| self.listed(Choice::Id(id)).ok()),
        };
        let inherit = matches!(caller, Caller::Direct)
            || (parent.is_some() && matches!(request, Request::Omitted));
        let fast = self
            .model
            .service_tiers()
            .iter()
            .any(|tier| Some(tier.id.as_str()) == configured && accelerated(tier));
        let stored = (!inherit && fast).then_some("default");
        Ok(Resolution {
            stored,
            effective: stored.or(configured),
        })
    }
}
