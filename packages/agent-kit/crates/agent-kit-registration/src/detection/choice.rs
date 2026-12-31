//! Choose from an application-supplied set of CLI observations.
use super::Unavailable;
use std::collections::BTreeSet;

/// A borrowed provider and the host's verified launch context.
/// No variant formats or logs paths, arguments or profile data.
#[derive(PartialEq, Eq)]
pub enum Choice<'a, T> {
    /// The explicit choice, or the only eligible candidate.
    Selected { id: &'a str, launch: &'a T },
    /// More than one provider is eligible, in the order the host supplied.
    /// Ask only if the host can actually present and receive a choice.
    Required(Vec<&'a str>),
    /// The requested provider was inspected but is unavailable.
    Unavailable(Unavailable),
    /// An explicit request did not match any supplied ID.
    Unknown,
    /// No request and no eligible launch. The host decides any fallback.
    None,
    /// Empty or duplicate IDs make the catalog ambiguous.
    InvalidCatalog,
}

/// Select one launch with no implicit fallback on an explicit refusal.
/// The host supplies unique IDs and may first replace the result of
/// [`super::locate`] with an independently verified compatibility decision.
/// This function performs no I/O, launches no process and adds no text.
#[must_use]
pub fn choose<'a, T: 'a>(
    candidates: impl IntoIterator<Item = (&'a str, &'a Result<T, Unavailable>)>,
    requested: Option<&str>,
) -> Choice<'a, T> {
    let mut seen = BTreeSet::new();
    let mut eligible = Vec::new();
    let mut selection = Choice::Unknown;
    for (id, entry) in candidates {
        if id.trim().is_empty() || id.chars().any(char::is_control) || !seen.insert(id) {
            return Choice::InvalidCatalog;
        }
        if let Some(wanted) = requested {
            if wanted == id {
                selection = match entry {
                    Ok(launch) => Choice::Selected { id, launch },
                    Err(reason) => Choice::Unavailable(*reason),
                };
            }
        } else if let Ok(launch) = entry {
            eligible.push((id, launch));
        }
    }
    if requested.is_some() {
        return selection;
    }
    match eligible.as_slice() {
        [] => Choice::None,
        [(id, launch)] => Choice::Selected { id, launch },
        _ => Choice::Required(eligible.into_iter().map(|(id, _)| id).collect()),
    }
}
