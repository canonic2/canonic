//! Reverse routing for the unambiguous, single-segment subset of URI templates.

use super::{
    Resource, ResourceCatalog, ResourceError, ResourceTemplate, decode_segment, validate_uri,
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::Arc,
};

/// Why a route cannot be registered or resolved.
#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    /// The normal catalog or URI checks failed.
    #[error(transparent)]
    Resource(#[from] ResourceError),
    /// Unsupported operator, repeated name or non-segment variable.
    #[error("expected an absolute template with unique, whole path variables")]
    Template,
    /// Multiple equally specific templates matched the same URI.
    #[error("ambiguous resource route")]
    Ambiguous,
    /// A captured segment is unsafe or does not decode as UTF-8.
    #[error("invalid resource path variable")]
    Variable,
}

/// One matched application handler or routing key and its decoded variables.
pub struct ResourceMatch<'a, T> {
    /// Registered for the winning declaration.
    pub handler: &'a T,
    /// Each name occurs once. Never percent-decode these strings again.
    pub variables: BTreeMap<String, String>,
}

/// A resource catalog paired with consumer-defined handlers or routing keys.
/// Matching performs no I/O and does not grant access.
pub struct ResourceRouter<T> {
    catalog: Arc<ResourceCatalog>,
    fixed: HashMap<String, T>,
    templates: Vec<(Pattern, T)>,
}

impl<T> ResourceRouter<T> {
    /// Prepares a catalog and routes together. Each template is an absolute
    /// hierarchical URI with a literal authority and one or more whole
    /// path variables such as `acme://reports/{year}/{id}`. Use an ordinary
    /// [`ResourceCatalog`] for other RFC 6570 expressions.
    ///
    /// # Errors
    /// Refuses invalid declarations, duplicates and unsupported templates.
    pub fn new(
        resources: Vec<(Resource, T)>,
        templates: Vec<(ResourceTemplate, T)>,
    ) -> Result<Self, RouteError> {
        let (resources, fixed): (Vec<_>, Vec<_>) = resources.into_iter().unzip();
        let (templates, handlers): (Vec<_>, Vec<_>) = templates.into_iter().unzip();
        let catalog = Arc::new(ResourceCatalog::new(resources, templates)?);
        let fixed = catalog
            .resources
            .iter()
            .map(|r| r.uri.clone())
            .zip(fixed)
            .collect();
        let templates = catalog
            .templates
            .iter()
            .zip(handlers)
            .map(|(t, handler)| Ok((Pattern::parse(&t.uri_template)?, handler)))
            .collect::<Result<_, RouteError>>()?;
        Ok(Self {
            catalog,
            fixed,
            templates,
        })
    }

    /// The same declarations to install in [`crate::SessionOptions::resources`].
    #[must_use]
    pub fn catalog(&self) -> Arc<ResourceCatalog> {
        Arc::clone(&self.catalog)
    }

    /// Exact addresses win, then the template with the most literal segments.
    /// Returns `None` for an unknown address. Query and fragment suffixes
    /// participate only in exact matches.
    ///
    /// # Errors
    /// Refuses invalid URIs, tied matches, malformed UTF-8, control characters,
    /// dot segments and decoded path separators.
    pub fn resolve(&self, uri: &str) -> Result<Option<ResourceMatch<'_, T>>, RouteError> {
        validate_uri(uri)?;
        if let Some(handler) = self.fixed.get(uri) {
            return Ok(Some(ResourceMatch {
                handler,
                variables: BTreeMap::new(),
            }));
        }
        if uri.contains(['?', '#']) {
            return Ok(None);
        }
        let parts: Vec<_> = uri.split('/').collect();
        let mut winner = None;
        let mut best = 0;
        let mut tied = false;
        for (pattern, handler) in &self.templates {
            if pattern.literals < best || !pattern.matches(&parts) {
                continue;
            }
            tied = winner.is_some() && pattern.literals == best;
            best = pattern.literals;
            winner = Some((pattern, handler));
        }
        if tied {
            return Err(RouteError::Ambiguous);
        }
        let Some((pattern, handler)) = winner else {
            return Ok(None);
        };
        let mut variables = BTreeMap::new();
        for (segment, value) in pattern.segments.iter().zip(parts) {
            if let Segment::Variable(name) = segment {
                let value = decode_segment(value).ok_or(RouteError::Variable)?;
                if matches!(value.as_str(), "." | "..")
                    || value.contains(['/', '\\'])
                    || value.chars().any(char::is_control)
                {
                    return Err(RouteError::Variable);
                }
                variables.insert(name.clone(), value);
            }
        }
        Ok(Some(ResourceMatch { handler, variables }))
    }
}

enum Segment {
    Literal(String),
    Variable(String),
}

struct Pattern {
    segments: Vec<Segment>,
    literals: usize,
}

impl Pattern {
    fn parse(template: &str) -> Result<Self, RouteError> {
        if !template.contains("://") || template.contains(['?', '#']) {
            return Err(RouteError::Template);
        }
        let mut names = HashSet::new();
        let mut segments = Vec::new();
        let mut example = Vec::new();
        for (index, part) in template.split('/').enumerate() {
            let segment =
                if let Some(name) = part.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
                    if index < 3
                        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                        || !names.insert(name)
                    {
                        return Err(RouteError::Template);
                    }
                    example.push("x");
                    Segment::Variable(name.to_owned())
                } else {
                    example.push(part);
                    Segment::Literal(part.to_owned())
                };
            segments.push(segment);
        }
        if names.is_empty() || validate_uri(&example.join("/")).is_err() {
            return Err(RouteError::Template);
        }
        Ok(Self {
            literals: segments.len() - names.len(),
            segments,
        })
    }

    fn matches(&self, parts: &[&str]) -> bool {
        self.segments.len() == parts.len()
            && self
                .segments
                .iter()
                .zip(parts)
                .all(|(segment, part)| match segment {
                    Segment::Literal(literal) => literal == *part,
                    Segment::Variable(_) => !part.is_empty(),
                })
    }
}
