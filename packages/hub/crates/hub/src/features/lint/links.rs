//! Pure Markdown link and `@[label](path)` include validation and expansion.
//!
//! Performs no direct filesystem I/O; target lookup is supplied by `discover`.

use super::{
    Asset, AssetKind, Category, Finding, Host, Severity,
    discover::{IncludeText, ResolvedTarget},
    frontmatter::{ParsedDoc, line_at},
};
use percent_encoding::percent_decode_str;
use pulldown_cmark::{Event, Options, Parser, Tag};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

const MAX_INCLUDE_DEPTH: usize = 8;
const MAX_EXPANDED_BYTES: usize = 512_000;

#[derive(Clone, Debug)]
struct Link {
    dest: String,
    is_include: bool,
    line: usize,
}

/// Validate local links/includes across all Markdown assets and return each asset's
/// effective byte size after expanding `@[label](path)` includes.
pub(crate) fn check(
    assets: &[Asset],
    docs: &[ParsedDoc],
    resolve: &impl Fn(&Path, &str, bool) -> ResolvedTarget,
    findings: &mut Vec<Finding>,
) -> Vec<usize> {
    assets
        .iter()
        .zip(docs)
        .map(|(asset, doc)| check_one(asset, doc.body_offset, resolve, findings))
        .collect()
}

fn check_one(
    asset: &Asset,
    body_offset: usize,
    resolve: &impl Fn(&Path, &str, bool) -> ResolvedTarget,
    findings: &mut Vec<Finding>,
) -> usize {
    if matches!(asset.kind, AssetKind::AgentToml | AssetKind::BundleFile) {
        return 0;
    }
    let Some(text) = asset.text() else {
        return 0;
    };

    // Parse only the Markdown body after YAML frontmatter so `[label](target)` inside
    // YAML strings (e.g. skill descriptions) is never mistaken for a Markdown link.
    let parsed = extract_links(text, body_offset);
    for link in &parsed {
        let Some(target) = clean_local_target(&link.dest) else {
            continue;
        };
        let resolved = resolve(&asset.abs_path, &target, false);
        report_link_status(
            &resolved,
            link,
            asset.host_hint,
            &asset.display_path,
            findings,
        );
    }

    if !parsed.iter().any(|l| l.is_include) {
        return text.len();
    }

    let mut visited = BTreeSet::new();
    visited.insert(asset.abs_path.clone());
    let mut expanded = text.len().min(MAX_EXPANDED_BYTES);
    expand_includes(
        &asset.abs_path,
        &asset.display_path,
        &parsed,
        resolve,
        &mut visited,
        0,
        &mut expanded,
        findings,
    );
    expanded
}

fn report_link_status(
    resolved: &ResolvedTarget,
    link: &Link,
    agent: Option<Host>,
    report_path: &str,
    findings: &mut Vec<Finding>,
) -> bool {
    let issue = match resolved {
        ResolvedTarget::Found { is_file: false, .. } if link.is_include => Some((
            "invalid_include_target",
            format!("include target '{}' is not a regular file", link.dest),
        )),
        ResolvedTarget::Found { .. } => None,
        ResolvedTarget::EscapesRoot => Some((
            "link_escapes_root",
            format!("relative path '{}' escapes the project root", link.dest),
        )),
        ResolvedTarget::Missing if link.is_include => Some((
            "broken_include",
            format!("broken include target '{}'", link.dest),
        )),
        ResolvedTarget::Missing => {
            Some(("broken_link", format!("broken link target '{}'", link.dest)))
        }
    };
    if let Some((code, message)) = issue {
        findings.push(Finding {
            severity: Severity::Error,
            category: Category::Links,
            code,
            agent,
            path: report_path.to_owned(),
            line: Some(link.line),
            message,
        });
        false
    } else {
        true
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Recursive include expansion threads read budget, cycle set, and actual file attribution cleanly without heap wrapper structs"
)]
fn expand_includes(
    from_file: &Path,
    from_display: &str,
    parsed: &[Link],
    resolve: &impl Fn(&Path, &str, bool) -> ResolvedTarget,
    visited: &mut BTreeSet<PathBuf>,
    depth: usize,
    total_bytes: &mut usize,
    findings: &mut Vec<Finding>,
) {
    if depth >= MAX_INCLUDE_DEPTH || *total_bytes >= MAX_EXPANDED_BYTES {
        return;
    }
    for link in parsed.iter().filter(|l| l.is_include) {
        if *total_bytes >= MAX_EXPANDED_BYTES {
            break;
        }
        let Some(target) = clean_local_target(&link.dest) else {
            continue;
        };
        let resolved = resolve(from_file, &target, true);
        // Validate nested includes too (depth > 0) so broken/escaping includes inside
        // included fragments are reported against the actual fragment file and line.
        if depth > 0
            && !report_link_status(&resolved, link, Some(Host::Agy), from_display, findings)
        {
            continue;
        }
        let ResolvedTarget::Found {
            canonical,
            display,
            is_file: true,
            text,
        } = resolved
        else {
            continue;
        };
        if !visited.insert(canonical.clone()) {
            findings.push(Finding {
                severity: Severity::Error,
                category: Category::Links,
                code: "cyclic_include",
                agent: Some(Host::Agy),
                path: from_display.to_owned(),
                line: Some(link.line),
                message: format!("circular include detected for '{}'", link.dest),
            });
            continue;
        }
        match text {
            IncludeText::Text(content) => {
                *total_bytes = total_bytes
                    .saturating_add(content.len())
                    .min(MAX_EXPANDED_BYTES);
                if *total_bytes < MAX_EXPANDED_BYTES {
                    let nested = extract_links(&content, 0);
                    expand_includes(
                        &canonical,
                        &display,
                        &nested,
                        resolve,
                        visited,
                        depth + 1,
                        total_bytes,
                        findings,
                    );
                }
            }
            IncludeText::TooLarge(bytes) => {
                *total_bytes = MAX_EXPANDED_BYTES;
                findings.push(Finding {
                    severity: Severity::Error,
                    category: Category::Links,
                    code: "include_too_large",
                    agent: Some(Host::Agy),
                    path: from_display.to_owned(),
                    line: Some(link.line),
                    message: format!(
                        "include target '{}' is {bytes} bytes, exceeding the lint read cap",
                        link.dest
                    ),
                });
            }
            IncludeText::Unreadable => findings.push(Finding {
                severity: Severity::Error,
                category: Category::Links,
                code: "unreadable_include",
                agent: Some(Host::Agy),
                path: from_display.to_owned(),
                line: Some(link.line),
                message: format!("include target '{}' could not be read as UTF-8", link.dest),
            }),
            IncludeText::NotRequested => {}
        }
        visited.remove(&canonical);
    }
}

fn extract_links(text: &str, start_offset: usize) -> Vec<Link> {
    let slice = text.get(start_offset..).unwrap_or_default();
    let mut out = Vec::new();
    let mut prev_ended_with_at = false;
    for (event, range) in Parser::new_ext(slice, Options::empty()).into_offset_iter() {
        match event {
            Event::Text(segment) => prev_ended_with_at = segment.ends_with('@'),
            Event::Start(Tag::Link { dest_url, .. }) => {
                out.push(Link {
                    dest: dest_url.into_string(),
                    is_include: prev_ended_with_at,
                    line: line_at(text, start_offset + range.start),
                });
                prev_ended_with_at = false;
            }
            _ => prev_ended_with_at = false,
        }
    }
    out
}

fn clean_local_target(dest: &str) -> Option<String> {
    let trimmed = dest.trim();
    if trimmed.is_empty()
        || trimmed.starts_with(['#', '?'])
        || trimmed.starts_with("//")
        || has_uri_scheme(trimmed)
        || trimmed.contains("{{")
        || trimmed.contains("}}")
        || trimmed.contains("${")
        || trimmed.contains(['<', '>', '*'])
    {
        return None;
    }
    let path_part = trimmed.split(['#', '?']).next().unwrap_or(trimmed);
    let decoded = percent_decode_str(path_part).decode_utf8_lossy();
    let cleaned = decoded.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

fn has_uri_scheme(value: &str) -> bool {
    let Some((scheme, _)) = value.split_once(':') else {
        return false;
    };
    scheme.len() > 1
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}
