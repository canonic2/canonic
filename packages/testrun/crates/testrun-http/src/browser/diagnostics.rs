//! Bounded shared network evidence projection.
pub fn text(value: &str) -> (String, bool) {
    let mut end = value.len().min(2048);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    (value[..end].into(), end < value.len())
}

/// The network URL with its private query, without credentials or a fragment.
/// `None` when it has no query or no network scheme.
pub fn query_url(value: &str) -> Option<String> {
    let value = value.split('#').next()?;
    let (base, query) = value.split_once('?')?;
    let base = url(base);
    (base.contains("://") && !query.chars().any(char::is_control))
        .then(|| format!("{base}?{query}"))
}

/// Omit credentials, the entire query and fragment, and non-network payload URLs.
pub fn url(value: &str) -> String {
    let value = value.split(['?', '#']).next().unwrap_or("");
    let Some((scheme, remainder)) = value.split_once("://") else {
        return if value == "about:blank" {
            value.into()
        } else {
            "[non-network URL]".into()
        };
    };
    if !matches!(scheme, "http" | "https" | "ws" | "wss") || value.chars().any(char::is_control) {
        return "[non-network URL]".into();
    }
    let (authority, path) = remainder.split_once('/').unwrap_or((remainder, ""));
    let authority = authority.rsplit('@').next().unwrap_or("");
    text(&format!("{scheme}://{authority}/{path}")).0
}
