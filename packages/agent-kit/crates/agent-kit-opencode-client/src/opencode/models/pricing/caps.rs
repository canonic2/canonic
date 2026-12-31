//! Optional input limits for a resolved server model.
use super::{Invalid, MissingCache, Prices, Value, positive};

pub(super) const LEGACY: u64 = 272_000;
pub(super) const EXTENDED: u64 = 500_000;

fn candidates(id: &str) -> impl Iterator<Item = &str> {
    id.match_indices("gpt-")
        .filter(|&(at, _)| at == 0 || id[..at].ends_with(['/', '.']))
        .map(|(at, token)| &id[at + token.len()..])
}

fn digits(input: &str) -> Option<(u64, &str)> {
    let length = input.bytes().take_while(u8::is_ascii_digit).count();
    let (number, rest) = input.split_at(length);
    (!number.is_empty()).then(|| (number.parse().unwrap_or(u64::MAX), rest))
}

fn versions(id: &str) -> impl Iterator<Item = (u64, u64, &str)> {
    candidates(id).filter_map(|input| {
        let (major, rest) = digits(input)?;
        let (minor, suffix) = rest.strip_prefix('.').and_then(digits).unwrap_or((0, rest));
        Some((major, minor, suffix))
    })
}

fn sol_or_terra(id: &str) -> bool {
    versions(id).any(|(_, _, suffix)| {
        ["-sol", "-terra"].iter().any(|name| {
            suffix.strip_prefix(name).is_some_and(|tail| {
                tail.bytes()
                    .next()
                    .is_none_or(|c| !c.is_ascii_alphanumeric() && c != b'_')
            })
        })
    })
}

fn signed_in_limit(id: &str) -> u64 {
    match versions(id).next() {
        Some((major, minor, _)) if id.contains("-astra") || (major, minor) < (6, 1) => LEGACY,
        _ => EXTENDED,
    }
}

fn cap(model: &Value, oauth: Option<&str>) -> Result<Option<u64>, Invalid> {
    let provider = super::super::id(&model["providerID"])?;
    let alias = super::super::id(&model["id"])?;
    let api = match model.get("modelID") {
        None | Some(Value::Null) => alias,
        Some(id) => super::super::id(id)?,
    };
    if provider == "openai"
        && matches!(
            oauth,
            Some("chatgpt-browser" | "chatgpt-headless" | "chatgpt-token-sharing")
        )
    {
        return Ok(Some(signed_in_limit(api)));
    }
    if [api, alias]
        .into_iter()
        .find(|id| sol_or_terra(id))
        .is_some_and(|id| signed_in_limit(id) == EXTENDED)
    {
        return Ok(Some(EXTENDED));
    }
    let gpt = model["family"]
        .as_str()
        .is_some_and(|family| family == "gpt" || family.starts_with("gpt-"))
        || [api, alias]
            .into_iter()
            .any(|id| candidates(id).next().is_some());
    if !gpt || model["cost"].is_null() || model["cost"].as_array().is_some_and(Vec::is_empty) {
        return Ok(None);
    }
    // Compare each tier to the base, even after a temporary discount.
    let prices = Prices::parse(&model["cost"], MissingCache::Unknown)?;
    Ok(prices
        .tiers
        .iter()
        .find_map(|(&size, &rates)| rates.higher(prices.base).then_some(size)))
}

/// Return a private copy of a server model's limits using the optional
/// `OpenCode` context policy. Supply the current OAuth method ID only,
/// or `None` for other credential types. Recompute on account switches.
/// Use [`super::Window::budget`] separately to reserve actual output.
///
/// # Errors
/// Rejects invalid model identities, limits or applicable pricing tiers.
pub fn opencode_limits(model: &Value, oauth_method: Option<&str>) -> Result<Value, Invalid> {
    apply_cap(model, oauth_method, model["limit"].clone())
}

fn apply_cap(
    model: &Value,
    oauth_method: Option<&str>,
    mut limits: Value,
) -> Result<Value, Invalid> {
    let context = positive(&limits["context"])?;
    let output = positive(&limits["output"])?;
    let input = limits
        .get("input")
        .map(positive)
        .transpose()?
        .unwrap_or(context);
    if let Some(ceiling) = cap(model, oauth_method)?
        && input.min(context) > ceiling
    {
        limits["input"] = ceiling.into();
        limits["context"] = context.min(ceiling.saturating_add(output)).into();
    }
    Ok(limits)
}

/// Apply the provider policy with the selected model's explicit limit
/// overrides. Configuration contributes to the initial model, then its
/// explicit keys take precedence over the plugin result. A separate host
/// ceiling can still be imposed with [`super::Window::Cap`].
///
/// # Errors
/// Refuses invalid limits, unrecognized keys or an invalid model.
pub fn configured_limits(
    model: &Value,
    oauth_method: Option<&str>,
    overrides: &Value,
) -> Result<Value, Invalid> {
    let fields = overrides.as_object().ok_or(Invalid)?;
    let mut configured = model["limit"].clone();
    let limits = configured.as_object_mut().ok_or(Invalid)?;
    for (name, value) in fields {
        if !matches!(name.as_str(), "context" | "input" | "output") {
            return Err(Invalid);
        }
        positive(value)?;
        limits.insert(name.clone(), value.clone());
    }
    let mut result = apply_cap(model, oauth_method, configured)?;
    result
        .as_object_mut()
        .ok_or(Invalid)?
        .extend(fields.clone());
    Ok(result)
}
