//! Exact native file plans, resource closure and output admission.
use super::{
    File, Skill,
    adapters::Adapter,
    invalid,
    model::{ArgumentMode, Copy},
    render::{self, Budget, Variables},
    safe_path,
};
use crate::integrations::agent_config::Result;
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
};

#[derive(Default)]
pub(super) struct Output {
    pub(super) files: BTreeMap<String, File>,
    paths: BTreeSet<String>,
}

impl Output {
    pub(super) fn remove(&mut self, path: &str) {
        self.files.remove(path);
        self.paths.remove(&super::path_key(path));
    }
}

pub(super) fn insert(output: &mut Output, path: &str, file: File, id: &str) -> Result<()> {
    safe_path(path)?;
    let normalized = super::path_key(path);
    if normalized
        .rsplit_once('.')
        .is_some_and(|(_, ext)| ext == "TFTPL")
        || normalized == "SKILL.YML"
        || normalized.starts_with("CUSTOM/")
        || normalized
            .split('/')
            .any(|p| p.starts_with('.') || p == "AGENTS.MD" || p == "CLAUDE.MD")
    {
        return Err(invalid(id, path, "reserved native output path"));
    }
    let prefix = format!("{normalized}/");
    let mut parent = normalized.as_str();
    let mut ancestor = false;
    while let Some((path, _)) = parent.rsplit_once('/') {
        ancestor |= output.paths.contains(path);
        parent = path;
    }
    if ancestor
        || output.paths.contains(&normalized)
        || output
            .paths
            .range(prefix.clone()..)
            .next()
            .is_some_and(|path| path.starts_with(&prefix))
    {
        return Err(invalid(
            id,
            path,
            "duplicate, nonportable or overlapping native output path",
        ));
    }
    output.paths.insert(normalized);
    output.files.insert(path.to_owned(), file);
    Ok(())
}

fn selected_path(skill: &Skill, path: &str) -> Result<()> {
    safe_path(path)?;
    if path.split('/').any(|p| p.starts_with('.')) {
        return Err(invalid(
            &skill.manifest.name,
            path,
            "source control paths cannot be selected",
        ));
    }
    if !skill.bundle.files.contains_key(path) {
        return Err(invalid(
            &skill.manifest.name,
            path,
            "selected source is missing",
        ));
    }
    Ok(())
}

pub(super) fn bundle(
    skill: &Skill,
    adapter: Adapter,
    host: &str,
    vars: &Variables,
    budget: &mut Budget<'_>,
) -> Result<(BTreeMap<String, File>, Vec<String>)> {
    let id = &skill.manifest.name;
    for name in skill.manifest.variables.keys() {
        if !skill.values.contains_key(name) {
            return Err(invalid(
                id,
                &format!("values.{name}"),
                "required propagation value is absent",
            ));
        }
    }
    let mut output = Output::default();
    if !skill.templated {
        let body = adapter.literal(&skill.body, skill, true, "SKILL.md")?;
        insert(
            &mut output,
            "SKILL.md",
            File {
                bytes: body.into_bytes(),
                execute_bits: 0,
            },
            id,
        )?;
    }
    copy_files(skill, vars, budget, &mut output)?;
    render_files(skill, adapter, vars, budget, &mut output)?;
    let entry = output.files.get("SKILL.md").expect("entry validated");
    let body = std::str::from_utf8(&entry.bytes)
        .map_err(|_| invalid(id, "SKILL.md", "entry body must be UTF-8"))?;
    if body.trim().is_empty() {
        return Err(invalid(
            id,
            "SKILL.md",
            "effective entry body is empty or whitespace",
        ));
    }
    let mut notes = Vec::new();
    let header = adapter.metadata(skill, host, &mut output, &mut notes)?;
    let contract = adapter.literal(&input_contract(skill), skill, true, "input contract")?;
    let entry = output.files.get_mut("SKILL.md").expect("entry validated");
    let header = serde_saphyr::to_string(&header)
        .map_err(|_| invalid(id, "metadata", "cannot serialize native metadata"))?;
    let mut bytes = format!("---\n{header}---\n").into_bytes();
    bytes.extend_from_slice(&entry.bytes);
    bytes.extend_from_slice(contract.as_bytes());
    entry.bytes = bytes;
    let total: usize = output.files.values().map(|f| f.bytes.len()).sum();
    if total > 64 * 1024 * 1024
        || output
            .files
            .values()
            .any(|f| f.bytes.len() > super::capture::FILE_LIMIT)
    {
        return Err(invalid(id, "output", "native bundle size limit exceeded"));
    }
    links(&output.files, id)?;
    Ok((output.files, notes))
}

fn copy_files(
    skill: &Skill,
    vars: &Variables,
    budget: &mut Budget<'_>,
    output: &mut Output,
) -> Result<()> {
    let id = &skill.manifest.name;
    let copies: Vec<_> = if skill.explicit_files {
        skill
            .manifest
            .files
            .copy
            .iter()
            .map(|v| match v {
                Copy::Path(p) => (p.clone(), p.clone(), None),
                Copy::Plan(p) => (
                    p.source.clone(),
                    p.destination.clone().unwrap_or_else(|| p.source.clone()),
                    p.when.as_ref(),
                ),
            })
            .collect()
    } else {
        skill
            .bundle
            .files
            .keys()
            .filter(|p| p.as_str() != "SKILL.md" && !p.split('/').any(|part| part.starts_with('.')))
            .map(|p| (p.clone(), p.clone(), None))
            .collect()
    };
    for (source, destination, when) in copies {
        selected_path(skill, &source)?;
        safe_path(&destination)?;
        let source_key = super::path_key(&source);
        let destination_key = super::path_key(&destination);
        if source_key == "SKILL.MD"
            || source_key
                .rsplit_once('.')
                .is_some_and(|(_, ext)| ext == "TFTPL")
            || source_key == "SKILL.YML"
            || source_key.starts_with("CUSTOM/")
            || destination_key == "SKILL.MD"
            || destination_key == "AGENTS/OPENAI.YAML"
        {
            return Err(invalid(
                id,
                &source,
                "entry, native control sidecar or authoring source cannot be copied",
            ));
        }
        if let Some(expr) = when
            && !render::condition(expr, vars, budget, &source)?
        {
            continue;
        }
        insert(
            output,
            &destination,
            skill.bundle.files[&source].clone(),
            id,
        )?;
    }
    Ok(())
}

fn render_files(
    skill: &Skill,
    adapter: Adapter,
    vars: &Variables,
    budget: &mut Budget<'_>,
    output: &mut Output,
) -> Result<()> {
    let id = &skill.manifest.name;
    let mut entry_count = 0;
    for plan in &skill.manifest.files.render {
        selected_path(skill, &plan.source)?;
        let destination = plan
            .destination
            .as_deref()
            .ok_or_else(|| invalid(id, &plan.source, "render destination is required"))?;
        safe_path(destination)?;
        let destination_key = super::path_key(destination);
        if destination_key == "AGENTS/OPENAI.YAML" {
            return Err(invalid(
                id,
                destination,
                "native control sidecars belong to the adapter",
            ));
        }
        if plan
            .source
            .rsplit_once('.')
            .is_none_or(|(_, ext)| ext != "tftpl")
        {
            return Err(invalid(
                id,
                &plan.source,
                "render source must have .tftpl suffix",
            ));
        }
        let entry = plan.source == "SKILL.md.tftpl";
        if entry {
            entry_count += 1;
            if destination != "SKILL.md" || plan.when.is_some() {
                return Err(invalid(
                    id,
                    &plan.source,
                    "SKILL.md must be unconditional and use its reserved destination",
                ));
            }
        } else if destination_key == "SKILL.MD" {
            return Err(invalid(
                id,
                destination,
                "supporting files cannot claim the entry",
            ));
        }
        let source = &skill.bundle.files[&plan.source];
        let text = std::str::from_utf8(&source.bytes)
            .map_err(|_| invalid(id, &plan.source, "render source must be UTF-8"))?;
        // Parse even omitted sources; their runtime expressions remain inactive.
        let template = render::parse(skill, text, budget, &plan.source)?;
        if let Some(expr) = &plan.when
            && !render::condition(expr, vars, budget, &plan.source)?
        {
            continue;
        }
        let segments = render::render_parsed(skill, &template, vars, budget, &plan.source)?;
        let text = adapter.segments(skill, segments, entry, &plan.source)?;
        insert(
            output,
            destination,
            File {
                bytes: text.into_bytes(),
                execute_bits: source.execute_bits,
            },
            id,
        )?;
    }
    if skill.templated && entry_count != 1 {
        return Err(invalid(
            id,
            "files.render",
            "select SKILL.md.tftpl exactly once",
        ));
    }
    Ok(())
}

fn input_contract(skill: &Skill) -> String {
    if skill.manifest.arguments.items.is_empty() {
        String::new()
    } else {
        let mode = if skill.manifest.arguments.mode == ArgumentMode::Context {
            "Interpret the invocation task/context as these ordered inputs; this is prompt-level handling, not native substitution."
        } else {
            "Use these ordered invocation inputs. Required input handling depends on agent behavior."
        };
        let mut text = format!("\n\n<!-- Hub input contract -->\n{mode}\n");
        for arg in &skill.manifest.arguments.items {
            writeln!(
                text,
                "- {}: {} {}",
                arg.name,
                arg.description,
                if arg.required {
                    "Ask for this input before proceeding if it is missing."
                } else {
                    "If omitted, proceed without it."
                }
            )
            .expect("writing to a String cannot fail");
        }
        text.push_str("<!-- End Hub input contract -->\n");
        text
    }
}

fn links(output: &BTreeMap<String, File>, id: &str) -> Result<()> {
    for (path, file) in output
        .iter()
        .filter(|(p, _)| p.rsplit_once('.').is_some_and(|(_, ext)| ext == "md"))
    {
        let text = std::str::from_utf8(&file.bytes)
            .map_err(|_| invalid(id, path, "Markdown must be UTF-8"))?;
        for event in pulldown_cmark::Parser::new(text) {
            let pulldown_cmark::Event::Start(
                pulldown_cmark::Tag::Link { dest_url, .. }
                | pulldown_cmark::Tag::Image { dest_url, .. },
            ) = event
            else {
                continue;
            };
            let target = dest_url.split(['#', '?']).next().unwrap_or_default();
            if target.is_empty() || url::Url::parse(target).is_ok() {
                continue;
            }
            let target = percent_encoding::percent_decode_str(target)
                .decode_utf8()
                .map_err(|_| invalid(id, path, "Markdown target must decode as UTF-8"))?;
            let mut parts: Vec<_> = path.split('/').collect();
            parts.pop();
            if target.starts_with('/')
                || target.contains('\\')
                || target.chars().any(char::is_control)
            {
                return Err(invalid(id, path, "unsafe bundle-relative Markdown target"));
            }
            for part in target.split('/') {
                match part {
                    "." | "" => {}
                    ".." => {
                        if parts.pop().is_none() {
                            return Err(invalid(id, path, "Markdown target escapes bundle"));
                        }
                    }
                    p => parts.push(p),
                }
            }
            let target = parts.join("/");
            let prefix = if target.is_empty() {
                String::new()
            } else {
                format!("{target}/")
            };
            if !output.contains_key(&target) && !output.keys().any(|path| path.starts_with(&prefix))
            {
                return Err(invalid(
                    id,
                    path,
                    "Markdown target is absent from selected output",
                ));
            }
        }
    }
    Ok(())
}
