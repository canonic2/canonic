//! npm selectors used in plugin package requests. Keep tag and branch
//! resolution with the host. Version matching never consults a registry.
use super::{Invalid, exact};
use semver::{Version, VersionReq};

/// Alternatives are disjunctions of comparator sets. Prerelease admission
/// applies separately to each set.
pub struct Range(Vec<VersionReq>);

fn version(raw: &str) -> Result<Option<String>, Invalid> {
    let raw = raw.strip_prefix('v').unwrap_or(raw);
    if raw.is_empty() {
        return Err(Invalid);
    }
    let mut fields = Vec::new();
    let mut wildcard = false;
    for part in raw.splitn(3, '.') {
        if matches!(part, "*" | "x" | "X") {
            wildcard = true;
        } else if wildcard || part.is_empty() {
            return Err(Invalid);
        } else {
            fields.push(part);
        }
    }
    Ok((!fields.is_empty()).then(|| fields.join(".")))
}

fn clause(text: &str) -> Result<VersionReq, Invalid> {
    let mut tokens = text.split_ascii_whitespace();
    let mut tests = Vec::new();
    if let Some((left, right)) = text.split_once(" - ") {
        if let Some(lower) = version(left.trim())? {
            tests.push(format!(">={lower}"));
        }
        if let Some(upper) = version(right.trim())? {
            tests.push(format!("<={upper}"));
        }
    } else {
        while let Some(token) = tokens.next() {
            let op = [">=", "<=", "~>", ">", "<", "=", "^", "~"]
                .into_iter()
                .find(|op| token.starts_with(op))
                .unwrap_or("");
            let tail = &token[op.len()..];
            let operand = if tail.is_empty() {
                tokens.next().ok_or(Invalid)?
            } else {
                tail
            };
            let op = match op {
                "" => "=",
                "~>" => "~",
                _ => op,
            };
            if let Some(value) = version(operand)? {
                tests.push(format!("{op}{value}"));
            } else if matches!(op, "<" | ">") {
                tests.push("<0.0.0-0".into());
            }
        }
    }
    if tests.is_empty() {
        return Ok(VersionReq::STAR);
    }
    VersionReq::parse(&tests.join(", ")).map_err(|_| Invalid)
}

impl Range {
    /// Parse numeric partials, wildcards, comparisons, carets, tildes,
    /// inclusive hyphen ranges and alternatives. Bare versions have npm
    /// equality semantics. Inputs are bounded by package selector limits.
    ///
    /// # Errors
    /// Rejects malformed and unsupported selectors.
    pub fn parse(text: &str) -> Result<Self, Invalid> {
        if text.len() > 8192
            || !text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"~^>=<.|*+ -".contains(&b))
        {
            return Err(Invalid);
        }
        let mut groups = Vec::new();
        for choice in text.split("||") {
            if choice.trim().is_empty() || groups.len() >= 128 {
                return Err(Invalid);
            }
            groups.push(clause(choice.trim())?);
        }
        Ok(Self(groups))
    }

    #[must_use]
    pub fn matches(&self, version: &Version) -> bool {
        self.0.iter().any(|req| req.matches(version))
    }

    /// Choose the newest matching version or v-prefixed tag in a reviewed
    /// list. Keep the first name for versions tied on semantic precedence.
    pub fn latest<'a>(&self, tags: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
        let mut best: Option<(&str, Version)> = None;
        for tag in tags {
            if let Some(revision) = exact(tag)
                && self.matches(&revision)
                && best
                    .as_ref()
                    .is_none_or(|(_, old)| revision.cmp_precedence(old).is_gt())
            {
                best = Some((tag, revision));
            }
        }
        best.map(|(tag, _)| tag)
    }
}
