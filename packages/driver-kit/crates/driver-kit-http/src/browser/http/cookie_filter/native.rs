//! Translate HTTP cookie criteria and failure codes at the native boundary.
use super::*;
use canonic_driver_kit_browser_regexp::cookies::{self, Failure, Predicate};

fn error(failure: Failure) -> Error {
    match failure {
        Failure::Cancelled => "CANCELLED",
        Failure::Deadline => "HTTP_DEADLINE",
        Failure::Invalid => "HTTP_COOKIE_REGEX_INVALID",
        Failure::Bounds => "HTTP_COOKIE_FILTER_BOUNDS",
        Failure::Failed => "HTTP_COOKIE_FILTER_FAILED",
    }
    .into()
}

pub(super) fn evaluate(
    attributes: Vec<[String; 3]>,
    filter: CookieFilter,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
) -> Result<Vec<usize>, Error> {
    let encoded = attributes
        .iter()
        .map(|fields| {
            fields
                .each_ref()
                .map(|value| value.encode_utf16().collect())
        })
        .collect();
    let criteria = [&filter.name, &filter.domain, &filter.path].map(|field| {
        field.as_ref().map(|value| match value {
            CookieMatch::Exact(value) => Predicate::Exact(value),
            CookieMatch::Regex(regex) => Predicate::Regex {
                pattern: &regex.regex,
                flags: &regex.flags,
            },
        })
    });
    Ok(
        cookies::evaluate(encoded, criteria, deadline.into_std(), cancelled)
            .map_err(error)?
            .into_iter()
            .enumerate()
            .filter_map(|(index, matched)| matched.then_some(index))
            .collect(),
    )
}

#[cfg(all(test, feature = "acceptance-browser-public"))]
pub(super) fn classify_codepoints(
    pattern: &str,
    flags: &str,
    deadline: Instant,
) -> Result<Vec<bool>, Error> {
    cookies::classify_codepoints(pattern, flags, deadline.into_std()).map_err(error)
}
