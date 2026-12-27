//! Retained selections and reviewed acquisition; source aliases are discovery only.
pub(super) mod binding_advice;
pub(super) mod bootstrap;
mod closure;
mod connections;
pub(super) mod discovery;
pub(super) mod installation;
pub(super) mod settings;
use super::{project as state, registries};
use crate::review::inspection::Settings;
use crate::{
    configuration::Bundle,
    policy,
    review::{Context, Error},
};
use canonic_registry_kit::{
    acquisition::Fetcher,
    catalog::{Catalog, Entry, LookupError},
    names::{self, PackId},
    registrations::Effective,
    selector::{self, Installed, InstalledSelector, Reference, Selector, SelectorError},
    source::Source,
};
use serde_json::{Value, json};

pub(super) fn summaries(meta: &Value) -> Value {
    json!({"packs":meta["installed"]})
}
/// The alias, source and catalog reference an operator's pack argument names.
fn resolve(context: &Context, input: &str) -> Result<(String, Source, Reference), Error> {
    let effective = registries::effective(Some(context))?;
    resolve_effective(&effective, input)
}
fn resolve_effective(
    effective: &Effective,
    input: &str,
) -> Result<(String, Source, Reference), Error> {
    let reference = match selector::parse(input, |alias| effective.get(alias).is_some()) {
        Ok(Selector::Catalog(reference)) => reference,
        Err(SelectorError::Limit) => return Err(policy::Error::Limit.into()),
        Err(SelectorError::Version) => return Err(Error::Invalid("exact pack version required")),
        Ok(Selector::Installed(_)) => {
            return Err(Error::Invalid(
                "pack_info requires a catalog reference; use pack_show with reference=pack:<uuid> to inspect an installed pack",
            ));
        }
        Err(_) => {
            return Err(Error::Invalid("invalid pack reference"));
        }
    };
    let (alias, source) = registry(effective, reference.alias.as_deref())?;
    Ok((alias, source, reference))
}
/// The alias and source of an explicit alias, or of the default.
fn registry(effective: &Effective, alias: Option<&str>) -> Result<(String, Source), Error> {
    let alias = alias
        .unwrap_or_else(|| effective.default_alias())
        .to_owned();
    let source = effective
        .select(Some(&alias))
        .cloned()
        .map_err(|_| Error::Invalid("registry is not enrolled"))?;
    Ok((alias, source))
}
/// A search query's registry and substring. Segments are split like a
/// reference but not validated, so partial and empty names still match.
fn search_query(effective: &Effective, input: &str) -> Result<(Option<String>, String), Error> {
    if input.len() > names::MAX_TEXT {
        return Err(policy::Error::Limit.into());
    }
    let name = match input.rsplit_once('@') {
        Some((name, version)) => {
            semver::Version::parse(version)
                .map_err(|_| Error::Invalid("exact pack version required"))?;
            name
        }
        None => input,
    };
    Ok(match name.split('/').collect::<Vec<_>>().as_slice() {
        [name] => (None, (*name).to_owned()),
        [alias, name] if effective.get(alias).is_some() => {
            (Some((*alias).to_owned()), (*name).to_owned())
        }
        [publisher, name] => (None, format!("{publisher}/{name}")),
        [alias, publisher, name] => (Some((*alias).to_owned()), format!("{publisher}/{name}")),
        _ => return Err(Error::Invalid("invalid pack reference")),
    })
}
struct Acquired {
    source: Source,
    entry: Entry,
    bytes: String,
    alias: String,
    catalog: Catalog,
}
fn acquire(
    context: &Context,
    before: &crate::review::model::State,
    input: &str,
) -> Result<Acquired, Error> {
    // The proposal already owns a validated capture. Resolve its registrations
    // from that capture; final publication still checks the current metadata.
    let effective = registries::effective_from(&before.settings)?;
    let (alias, source, reference) = resolve_effective(&effective, input)?;
    let mut catalog = registries::checked_catalog(context, &source)?;
    let id = catalog
        .lookup(&reference.pack)
        .map_err(|error| match error {
            LookupError::Ambiguous(ids) => catalog_ambiguity(&alias, &ids),
            LookupError::Missing => Error::Missing,
        })?;
    let (entry, bytes) = if let Some(version) = reference.version.as_ref() {
        registries::checked_history(context, &source, &mut catalog, &id, Some(version))?;
        let entry = catalog.release(&id, version).ok_or(Error::Missing)?;
        context.progress.stage(super::progress::Stage::Artifact);
        (entry.clone(), artifact(&context.fetcher, &source, entry)?)
    } else {
        latest(context, &source, &mut catalog, &id)?
    };
    Ok(Acquired {
        source,
        entry,
        bytes,
        alias,
        catalog,
    })
}

fn latest(
    context: &Context,
    source: &Source,
    catalog: &mut Catalog,
    id: &PackId,
) -> Result<(Entry, String), Error> {
    let head = catalog.select(id, None).cloned();
    if let Some(entry) = &head
        && let Some(bytes) = candidate_artifact_for(context, source, entry)?
    {
        return Ok((entry.clone(), bytes));
    }
    registries::checked_history(context, source, catalog, id, None)?;
    let mut published = head.is_some();
    for entry in catalog
        .releases(id)
        .into_iter()
        .filter(|entry| entry.version.pre.is_empty())
    {
        published = true;
        if head
            .as_ref()
            .is_some_and(|head| head.version == entry.version)
        {
            continue;
        }
        if let Some(bytes) = candidate_artifact_for(context, source, entry)? {
            return Ok((entry.clone(), bytes));
        }
    }
    Err(if published {
        Error::UnsupportedReleases(id.to_string())
    } else {
        Error::Missing
    })
}
fn artifact(fetcher: &Fetcher, source: &Source, entry: &Entry) -> Result<String, Error> {
    let bytes = registries::artifact(fetcher, source, entry)?;
    matches_entry(&policy::Pack::from_yaml(&bytes)?, entry)?;
    Ok(bytes)
}
/// A candidate release's verified bytes, or `None` when this Shield version
/// cannot read the release's policy format or is outside its engine range.
/// Acquisition, digest, malformed content and identity failures still refuse.
fn candidate_artifact(
    fetcher: &Fetcher,
    source: &Source,
    entry: &Entry,
) -> Result<Option<String>, Error> {
    let bytes = registries::artifact(fetcher, source, entry)?;
    match policy::Pack::from_yaml(&bytes) {
        Ok(pack) => {
            matches_entry(&pack, entry)?;
            Ok(Some(bytes))
        }
        Err(
            policy::Error::Syntax
            | policy::Error::Schema(_)
            | policy::Error::Contract(_)
            | policy::Error::Capabilities(_)
            | policy::Error::Engine { .. }
            | policy::Error::Format { .. },
        ) if unsupported_release(&bytes) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn candidate_artifact_for(
    context: &Context,
    source: &Source,
    entry: &Entry,
) -> Result<Option<String>, Error> {
    context.progress.stage(super::progress::Stage::Artifact);
    candidate_artifact(&context.fetcher, source, entry)
}
/// The header fields that decide whether this engine admits a release at all,
/// read without the version-1 schema's field and content rules.
#[derive(serde::Deserialize)]
struct ReleaseHeader {
    schema_version: Value,
    kind: Value,
    #[serde(default)]
    engines: Value,
    /// The single engine range of releases published before `engines`.
    #[serde(default)]
    engine: Value,
    #[serde(default)]
    capabilities: Value,
}
/// Whether a release that failed validation declares a policy schema or kind
/// this engine does not read, a capability it does not implement, or an engine
/// range excluding this Shield version, in `engines.shield` or the older single
/// `engine` field. Any other failure is malformed content, not an unsupported
/// release.
fn unsupported_release(bytes: &str) -> bool {
    let Ok(header) = policy::parse::<ReleaseHeader>(bytes) else {
        return false;
    };
    if header.schema_version != json!(policy::PACK_FORMAT) || header.kind != json!("pack") {
        return true;
    }
    let unknown_capability = header
        .capabilities
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .any(|name| !policy::CAPABILITIES.contains(&name));
    if unknown_capability {
        return true;
    }
    let current = policy::engine::current();
    header.engines["shield"]
        .as_str()
        .or_else(|| header.engine.as_str())
        .and_then(|range| semver::VersionReq::parse(range).ok())
        .zip(current.ok())
        .is_some_and(|(range, current)| !policy::engine::supports(&range, &current))
}
fn matches_entry(pack: &policy::Pack, entry: &Entry) -> Result<(), Error> {
    if pack.id() != entry.id.to_string() || pack.version() != entry.version.to_string() {
        return Err(Error::Invalid("registry artifact identity mismatch"));
    }
    Ok(())
}
/// A new installed instance's stable `pack:` selector.
fn new_selector(
    before: &crate::review::model::State,
    identity: &str,
    id: &impl std::fmt::Display,
) -> Value {
    // Publication advances the retained sequence even when policy returns to
    // identical bytes. Removed selectors therefore cannot become new instances.
    let seed = json!([
        "installed-pack",
        before.project_id,
        before.sequence,
        identity,
        id.to_string()
    ]);
    json!(InstalledSelector::from_seed(seed.to_string().as_bytes()).as_str())
}
/// Current aliases and the source identity each is bound to, from captured
/// project metadata and the global registrations. Installed lookups need no
/// registry access, so registrations that do not resolve leave only the
/// retained aliases; acquisition still refuses them.
fn current_aliases(settings: &crate::configuration::settings::Values) -> Vec<(String, String)> {
    registries::effective_from(settings).map_or_else(
        |_| Vec::new(),
        |effective| {
            effective
                .iter()
                .map(|(alias, source, _)| (alias.to_owned(), source.identity().to_owned()))
                .collect()
        },
    )
}
/// The source identity a catalog-shaped `reference` names through the
/// captured registrations, or `None` for a `pack:` selector or a reference
/// those registrations cannot resolve, which match installed rows directly.
fn named_source(
    settings: &crate::configuration::settings::Values,
    reference: &str,
) -> Option<String> {
    if reference.starts_with("pack:") {
        return None;
    }
    let effective = registries::effective_from(settings).ok()?;
    let (_, source, _) = resolve_effective(&effective, reference).ok()?;
    Some(source.identity().to_owned())
}
/// The installed row `reference` names. A row answers to its retained source
/// alias and to every current alias bound to its exact source identity.
fn selection(
    rows: &[Value],
    aliases: &[(String, String)],
    reference: &str,
) -> Result<usize, Error> {
    let ids = rows
        .iter()
        .map(|row| {
            row["id"]
                .as_str()
                .and_then(|id| id.parse::<PackId>().ok())
                .ok_or(Error::Invalid("pack identity missing"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut entries = Vec::new();
    for (index, (row, id)) in rows.iter().zip(&ids).enumerate() {
        let selector = row["selector"].as_str().unwrap_or_default();
        let retained = row["source_alias"].as_str();
        entries.push((
            index,
            Installed {
                selector,
                alias: retained,
                id,
            },
        ));
        for (alias, identity) in aliases {
            if row["source_identity"] == identity.as_str() && retained != Some(alias.as_str()) {
                entries.push((
                    index,
                    Installed {
                        selector,
                        alias: Some(alias.as_str()),
                        id,
                    },
                ));
            }
        }
    }
    let matched = matching_rows(&entries, reference);
    match matched.as_slice() {
        [index] => Ok(*index),
        [] => Err(Error::Missing),
        _ => Err(Error::ambiguous(
            "installed reference is ambiguous",
            installed_alternatives(&entries, &matched),
        )),
    }
}
/// The `publisher/name` of the one installed pack `reference` selects, by the
/// same lookup preparation uses, so every reference form for an installed pack
/// (bare name, alias, `pack:` selector) gets one supersession target. `None`
/// when it selects no single installed pack.
pub(super) fn installed_id(
    before: &crate::review::model::State,
    reference: &str,
) -> Option<String> {
    let meta = state::metadata(before);
    let rows = meta["installed"].as_array()?;
    let index = selection(rows, &current_aliases(&before.settings), reference).ok()?;
    rows[index]["id"].as_str().map(str::to_owned)
}
/// Locate an added pack within the source its acquisition reference resolves to.
/// Installed selectors retain their source-independent lookup behavior.
pub(super) fn addition_selection(
    meta: &Value,
    settings: &crate::configuration::settings::Values,
    reference: &str,
) -> Result<usize, Error> {
    let rows = meta["installed"]
        .as_array()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let named = named_source(settings, reference);
    let candidates: Vec<usize> = (0..rows.len())
        .filter(|index| {
            named
                .as_deref()
                .is_none_or(|identity| rows[*index]["source_identity"] == identity)
        })
        .collect();
    let scoped: Vec<Value> = candidates
        .iter()
        .map(|index| rows[*index].clone())
        .collect();
    selection(&scoped, &current_aliases(settings), reference).map(|index| candidates[index])
}
/// The distinct rows whose installed entries `reference` matches. A leading
/// alias of any entry scopes the match to that alias.
fn matching_rows(entries: &[(usize, Installed<'_>)], reference: &str) -> Vec<usize> {
    let name = reference.split('@').next().unwrap_or_default();
    let scope = name
        .split_once('/')
        .map(|(alias, _)| alias)
        .filter(|alias| entries.iter().any(|(_, i)| i.alias == Some(*alias)));
    let mut rows: Vec<usize> = entries
        .iter()
        .filter(|(_, item)| scope.is_none_or(|alias| item.alias == Some(alias)))
        .filter(|(_, item)| selector::find_installed([*item], reference).is_ok())
        .map(|(row, _)| *row)
        .collect();
    rows.dedup();
    rows
}
/// References naming exactly one of the matched rows: an alias-qualified name
/// when it is unique, else the row's selector.
fn installed_alternatives(entries: &[(usize, Installed<'_>)], matched: &[usize]) -> Vec<String> {
    matched
        .iter()
        .map(|row| {
            let own = || entries.iter().filter(|(index, _)| index == row);
            own()
                .filter_map(|(_, item)| item.alias.map(|alias| format!("{alias}/{}", item.id)))
                .find(|qualified| matching_rows(entries, qualified) == [*row])
                .or_else(|| own().next().map(|(_, item)| item.selector.to_owned()))
                .unwrap_or_default()
        })
        .collect()
}
/// Fully qualified catalog references for an ambiguous short name.
fn catalog_ambiguity(alias: &str, ids: &[PackId]) -> Error {
    Error::ambiguous(
        "pack name is ambiguous",
        ids.iter().map(|id| format!("{alias}/{id}")).collect(),
    )
}
pub(super) fn list(context: &Context) -> Result<Value, Error> {
    let current = state::checkpoint(context)?;
    let mut value = summaries(&state::metadata(&current));
    value["policy_revision"] = json!(current.policy_revision);
    value["pack_updates"] = super::pack_updates::inspect(context, &current, None);
    Ok(value)
}

/// Full retained artifact for configuration consumers, before display previews.
pub(super) fn installed(context: &Context, reference: &str) -> Result<Value, Error> {
    let current = state::checkpoint(context)?;
    installed_in(&current, reference)
}

fn installed_in(current: &crate::review::model::State, reference: &str) -> Result<Value, Error> {
    let meta = state::metadata(current);
    let rows = meta["installed"]
        .as_array()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let index = selection(rows, &current_aliases(&current.settings), reference)?;
    let artifact: Value = crate::policy::parse(
        current.candidates["project"]["packs"][index]
            .as_str()
            .ok_or(Error::Invalid("pack bytes missing"))?,
    )?;
    Ok(json!({"policy_revision":current.policy_revision,"pack":rows[index],"artifact":artifact}))
}

pub(super) fn show(context: &Context, reference: &str) -> Result<Value, Error> {
    let current = state::checkpoint(context)?;
    let mut value = installed_in(&current, reference)?;
    let pack = value["pack"].clone();
    value["pack_updates"] =
        super::pack_updates::inspect(context, &current, pack["selector"].as_str());
    value["artifact"]["command_set_members_total"] = json!(
        value["artifact"]["command_sets"]
            .as_object()
            .into_iter()
            .flat_map(serde_json::Map::values)
            .filter_map(Value::as_object)
            .map(serde_json::Map::len)
            .sum::<usize>()
    );
    for field in [
        "rules",
        "settings",
        "preconditions",
        "dependencies",
        "mcp_integrations",
        "invocations",
        "command_sets",
    ] {
        let mut route = json!({"tool":"pack_info","reference":format!("{}{}@{}",pack["source_alias"].as_str().map_or_default(|alias|format!("{alias}/")),pack["id"].as_str().unwrap_or(reference),pack["version"].as_str().unwrap_or_default()),"view":"settings","section":field});
        if field == "rules" {
            route = json!({"tool":"rule_list"});
        }
        super::page::preview(&mut value["artifact"], field, route);
    }
    Ok(value)
}
pub(super) fn search(context: &Context, query: &str) -> Result<Value, Error> {
    let effective = registries::effective(Some(context))?;
    let (alias, name) = search_query(&effective, query)?;
    let (alias, source) = registry(&effective, alias.as_deref())?;
    let catalog = registries::checked_catalog(context, &source)?;
    Ok(json!({"source":alias,"source_identity":source.identity(),"packs":catalog.search(&name)}))
}

pub(super) fn info(context: &Context, query: &str) -> Result<Value, Error> {
    let (alias, source, reference) = resolve(context, query)?;
    let mut catalog = registries::checked_catalog(context, &source)?;
    let version = reference.version.as_ref();
    let mut result = json!({"source":alias,"source_identity":source.identity(),"packs":[]});
    let id = match catalog.lookup(&reference.pack) {
        Ok(id) => id,
        Err(LookupError::Missing) => return Err(Error::Missing),
        // An exact version can name the one publisher that lists it.
        Err(LookupError::Ambiguous(ids)) => {
            if let Some(version) = version {
                for id in &ids {
                    registries::checked_history(context, &source, &mut catalog, id, Some(version))?;
                }
            }
            let ids_all = ids.clone();
            let listed: Vec<_> = ids
                .into_iter()
                .filter(|id| version.is_some_and(|v| catalog.release(id, v).is_some()))
                .collect();
            match <[PackId; 1]>::try_from(listed) {
                Ok([id]) => id,
                Err(listed) if listed.is_empty() && version.is_some() => {
                    return Err(Error::Missing);
                }
                Err(listed) => {
                    // Without a listing version, every publisher is an alternative.
                    let ids = if listed.is_empty() { &ids_all } else { &listed };
                    return Err(catalog_ambiguity(&alias, ids));
                }
            }
        }
    };
    registries::checked_history(context, &source, &mut catalog, &id, version)?;
    let entries: Vec<_> = catalog
        .entries()
        .iter()
        .filter(|e| e.id == id && version.is_none_or(|v| e.version == *v))
        .collect();
    result["packs"] = json!(entries);
    let selected = catalog.select(&id, version).ok_or(Error::Missing)?;
    result["selected_release"] = json!(selected);
    context.progress.stage(super::progress::Stage::Artifact);
    let bytes = registries::artifact(&context.fetcher, &source, selected)?;
    match policy::Pack::from_yaml(&bytes) {
        Ok(pack) => matches_entry(&pack, selected)?,
        Err(
            policy::Error::Syntax
            | policy::Error::Schema(_)
            | policy::Error::Contract(_)
            | policy::Error::Capabilities(_)
            | policy::Error::Engine { .. }
            | policy::Error::Format { .. },
        ) if unsupported_release(&bytes) => {
            // A release this Shield cannot read reports only what it requires.
            let header = policy::parse::<ReleaseHeader>(&bytes)?;
            let engines = if header.engines.is_null() {
                json!({"shield":header.engine})
            } else {
                header.engines
            };
            result["compatibility"] =
                json!({"engines":engines,"supported":false,"capabilities":header.capabilities});
            return Ok(result);
        }
        Err(error) => return Err(error.into()),
    }
    let document: Value = crate::policy::parse(&bytes)?;
    result["description"] = document["description"].clone();
    for field in [
        "invocations",
        "command_sets",
        "settings",
        "preconditions",
        "dependencies",
        "mcp_integrations",
    ] {
        if let Some(value) = document.get(field) {
            result[field] = value.clone();
        }
    }
    result["compatibility"] = json!({"engines":document["engines"],"supported":true,"capabilities":document["capabilities"]});
    result["rules"] = document["rules"].clone();
    Ok(result)
}

pub(super) fn rule_view(row: &Value) -> Value {
    crate::review::inspection::public_pack_rule(row)
}
pub(super) fn rebuild(
    candidate: &Value,
    rows: &mut [Value],
    bytes: &[String],
    rules: Option<&str>,
) -> Result<Value, Error> {
    if rows.len() != bytes.len() {
        return Err(policy::Error::ArtifactMismatch.into());
    }
    let previous = crate::configuration::layers::merged(candidate)?;
    let selections = rebuilt_selections(&previous, rows, bytes)?;
    rebuild_layers(candidate, rows, bytes, rules, &previous, &selections)
}

fn rebuilt_selections(
    previous: &Value,
    rows: &[Value],
    bytes: &[String],
) -> Result<Vec<Value>, Error> {
    let mut selections = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let artifact = bytes.get(index).map(String::as_str);
        let earlier = earlier(row, previous);
        let path = earlier
            .filter(|entry| entry["version"] == row["version"])
            .and_then(|entry| entry["path"].as_str())
            .map_or_else(
                || format!("cache/{}.yml", row["digest"].as_str().unwrap_or_default()),
                str::to_owned,
            );
        let mut selection = json!({"id":row["id"],"registry_identity":row["source_identity"],"version":row["version"],"path":path});
        let mut binding = binding(row, earlier, artifact)?;
        let local = local_selection(row, previous);
        let mut overlay = if local {
            None
        } else {
            overlay(row, earlier, artifact)?
        };
        if !local
            && let (Some(earlier), Some(artifact)) = (earlier, artifact)
            && earlier["version"] != row["version"]
            && row.get("settings").is_none()
            && !binding.settings.is_empty()
        {
            // A pack can replace a scalar setting with a local path list.
            // Move carried-forward values in the same reviewed pack update.
            for (name, declaration) in policy::declarations(artifact)? {
                if declaration.executable_paths()
                    && let Some(value) = binding.settings.remove(&name)
                {
                    let overlay = overlay.get_or_insert_with(Default::default);
                    if !overlay.unset.contains(&name) {
                        overlay.settings.entry(name).or_insert(value);
                    }
                }
            }
        }
        if !binding.settings.is_empty() {
            selection["settings"] = json!(binding.settings);
        }
        if !binding.overrides.is_empty() {
            selection["overrides"] = json!(binding.overrides);
        }
        if local {
            selection["layer"] = json!("local");
        } else if let Some(overlay) = overlay.filter(|overlay| !overlay.is_empty()) {
            selection["local"] = json!(overlay);
        }
        selections.push(selection);
    }
    Ok(selections)
}

fn rebuild_layers(
    candidate: &Value,
    rows: &mut [Value],
    bytes: &[String],
    rules: Option<&str>,
    previous: &Value,
    selections: &[Value],
) -> Result<Value, Error> {
    // Shared selections re-enable disabled rows; local replacements retain them.
    let mut disabled = Vec::new();
    let mut retained = Vec::new();
    for (index, entry) in previous["disabled"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if !rows
            .iter()
            .any(|row| same_selection(entry, row) && !local_selection(row, previous))
        {
            disabled.push(entry.clone());
            retained.push(
                candidate["disabled"][index]
                    .as_str()
                    .ok_or(Error::Invalid("disabled pack bytes missing"))?
                    .to_owned(),
            );
        }
    }
    for (index, entry) in previous["packs"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if entry["layer"] == "local"
            || !rows
                .iter()
                .any(|row| same_selection(entry, row) && local_selection(row, previous))
        {
            continue;
        }
        let mut shared = entry.clone();
        shared
            .as_object_mut()
            .ok_or(Error::Invalid("invalid pack selection"))?
            .remove("local");
        disabled.push(shared);
        retained.push(
            candidate["packs"][index]
                .as_str()
                .ok_or(Error::Invalid("pack bytes missing"))?
                .to_owned(),
        );
    }
    let mut config = json!({"schema_version":previous["schema_version"],"packs":selections});
    // Settings keys ride along with the configuration a pack change rebuilds.
    for field in [
        "access_paths",
        "local_access_paths",
        "local_rules",
        "mcp",
        "local_mcp",
    ]
    .into_iter()
    .chain(crate::configuration::settings::KEYS)
    {
        if let Some(value) = previous.get(field) {
            config[field] = value.clone();
        }
    }
    connections::retain(candidate, &mut config)?;
    if !disabled.is_empty() {
        config["disabled"] = json!(disabled);
    }
    let rules = rules.or_else(|| candidate["rules"].as_str());
    if rules.is_some() {
        config["rules"] = json!("rules.yml");
    }
    // Splitting preserves the existing local file's order and merging puts
    // shared selections first. Apply that exact permutation to both artifacts
    // and installed metadata before capturing any candidate.
    let order = rebuild_order(candidate, &config, rows)?;
    if order.len() != rows.len() {
        return Err(policy::Error::ArtifactMismatch.into());
    }
    let ordered_bytes: Vec<_> = order.iter().map(|&index| bytes[index].clone()).collect();
    let rebuilt = json!(Bundle::revise(
        candidate,
        &config,
        &ordered_bytes,
        rules,
        candidate["local_rules"].as_str(),
        &retained,
    )?);
    let ordered_rows: Vec<_> = order.iter().map(|&index| rows[index].clone()).collect();
    rows.clone_from_slice(&ordered_rows);
    Ok(rebuilt)
}

/// The file-layer round trip owns selection order, including retained local order.
fn rebuild_order(candidate: &Value, config: &Value, rows: &[Value]) -> Result<Vec<usize>, Error> {
    let (shared, local) = crate::configuration::layers::split(
        &config.to_string(),
        (
            candidate["config"].as_str(),
            candidate["local_config"].as_str(),
        ),
    )?;
    let merged: Value = policy::parse(&crate::configuration::layers::merge(
        &shared,
        local.as_deref(),
    )?)?;
    let selections = match merged.get("packs") {
        None => &[][..],
        Some(value) => value
            .as_array()
            .ok_or(Error::Invalid("configuration packs must be an array"))?
            .as_slice(),
    };
    selections
        .iter()
        .map(|selection| {
            rows.iter()
                .position(|row| same_selection(selection, row))
                .ok_or_else(|| policy::Error::ArtifactMismatch.into())
        })
        .collect()
}

fn same_selection(entry: &Value, row: &Value) -> bool {
    entry["id"] == row["id"]
        && (entry["registry_identity"].is_null()
            || entry["registry_identity"] == row["source_identity"])
}

fn local_selection(row: &Value, previous: &Value) -> bool {
    row["layer"] == "local"
        || (row.get("layer").is_none()
            && earlier(row, previous).is_some_and(|entry| entry["layer"] == "local"))
}

/// The previous configuration's entry for a row's selection.
fn earlier<'a>(row: &Value, previous: &'a Value) -> Option<&'a Value> {
    previous["packs"]
        .as_array()
        .and_then(|packs| packs.iter().find(|p| same_selection(p, row)))
}

/// A shared selection's local overlay: the row's own when present, otherwise
/// the previous one, without names and IDs the artifact no longer declares.
fn overlay(
    row: &Value,
    earlier: Option<&Value>,
    artifact: Option<&str>,
) -> Result<Option<crate::configuration::layers::Overlay>, Error> {
    let source = match row.get("local") {
        Some(value) => value.clone(),
        None => earlier.map_or(Value::Null, |e| e["local"].clone()),
    };
    if source.is_null() {
        return Ok(None);
    }
    let mut overlay: crate::configuration::layers::Overlay = serde_json::from_value(source)
        .map_err(|_| Error::Invalid("invalid local settings or overrides"))?;
    if row.get("local").is_none()
        && let Some(artifact) = artifact
    {
        let mut kept = policy::Binding {
            settings: overlay.settings.clone(),
            overrides: overlay.overrides.clone(),
        };
        policy::retain_declared(artifact, &mut kept)?;
        let declared = policy::declarations(artifact)?;
        overlay.settings = kept.settings;
        overlay.overrides = kept.overrides;
        overlay.unset.retain(|name| declared.contains_key(name));
    }
    Ok((!overlay.is_empty()).then_some(overlay))
}
/// A row's setting values and overrides: its own when present, otherwise the
/// previous configuration's for the same selection. Names and IDs the pack
/// artifact no longer declares are dropped; review reports the difference.
fn binding(
    row: &Value,
    earlier: Option<&Value>,
    artifact: Option<&str>,
) -> Result<policy::Binding, Error> {
    let fields = |from: &Value| {
        let mut source = json!({});
        for field in ["settings", "overrides"] {
            if !from[field].is_null() {
                source[field] = from[field].clone();
            }
        }
        serde_json::from_value::<policy::Binding>(source)
            .map_err(|_| Error::Invalid("invalid pack settings or overrides"))
    };
    // The operator's own values stay as given, so capture reports invalid ones.
    if row.get("settings").is_some() || row.get("overrides").is_some() {
        return fields(row);
    }
    let mut binding = earlier.map_or_else(|| Ok(policy::Binding::default()), fields)?;
    if (!binding.settings.is_empty() || !binding.overrides.is_empty())
        && let Some(artifact) = artifact
    {
        policy::retain_declared(artifact, &mut binding)?;
    }
    Ok(binding)
}
/// A candidate whose selection `reference` has the binding `change` makes.
pub(super) fn prepare_configure(
    before: &crate::review::model::State,
    reference: &str,
    change: impl FnOnce(&str, &mut Settings) -> Result<(), Error>,
) -> Result<(Value, Value), Error> {
    let mut meta = state::metadata(before);
    let aliases = current_aliases(&before.settings);
    let candidate = &before.candidates["project"];
    let artifacts: Vec<String> = serde_json::from_value(candidate["packs"].clone())
        .map_err(|_| Error::Invalid("pack artifacts missing"))?;
    let rows = meta["installed"]
        .as_array_mut()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let index = selection(rows, &aliases, reference)?;
    let mut settings = crate::review::inspection::selection_settings(candidate, index)?;
    change(&artifacts[index], &mut settings)?;
    bind(&mut rows[index], &settings);
    let candidate = rebuild(candidate, rows, &artifacts, None)?;
    unbind(rows);
    Ok((candidate, meta))
}

/// Carry a selection's values and overrides, by layer, into the next rebuild.
pub(super) fn bind(row: &mut Value, settings: &Settings) {
    row["settings"] = json!(settings.shared.settings);
    row["overrides"] = json!(settings.shared.overrides);
    if let Some(overlay) = &settings.local {
        row["local"] = json!(overlay);
    }
}

/// Configuration owns bindings after a rebuild; rows never retain them, so a
/// reviewed manual edit of config.yml stays authoritative.
pub(super) fn unbind(rows: &mut [Value]) {
    for row in rows {
        if let Some(fields) = row.as_object_mut() {
            fields.remove("settings");
            fields.remove("overrides");
            fields.remove("local");
        }
    }
}

/// Add a selection; with `local`, the selection and dependencies it newly
/// brings in belong to the local layer.
pub(super) fn prepare_add(
    context: &Context,
    before: &crate::review::model::State,
    reference: &str,
    local: bool,
) -> Result<(Value, Value), Error> {
    let (candidate, meta) = prepare_add_unconfigured(context, before, reference, local)?;
    let selected = addition_selection(&meta, &before.settings, reference)?;
    let (candidate, mut meta) =
        discovery::candidate(&state::root(context), candidate, meta, Some(selected))?;
    refresh_after_mutation(before, &candidate, &mut meta)?;
    Ok((candidate, meta))
}

/// Capture acquisition before callers apply explicit settings and discovery.
pub(super) fn prepare_add_unconfigured(
    context: &Context,
    before: &crate::review::model::State,
    reference: &str,
    local: bool,
) -> Result<(Value, Value), Error> {
    let (candidate, meta) = prepare_shared_add(context, before, reference)?;
    add_layer(before, candidate, meta, local)
}

/// Assign newly acquired selections to the requested layer after a complete add.
pub(super) fn add_layer(
    before: &crate::review::model::State,
    candidate: Value,
    mut meta: Value,
    local: bool,
) -> Result<(Value, Value), Error> {
    if !local {
        refresh_after_mutation(before, &candidate, &mut meta)?;
        return Ok((candidate, meta));
    }
    let known: Vec<Value> = state::metadata(before)["installed"]
        .as_array()
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    let rows = meta["installed"]
        .as_array_mut()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let mut added = false;
    for row in rows.iter_mut() {
        if known
            .iter()
            .find(|old| old["selector"] == row["selector"])
            .is_none_or(|old| {
                old["version"] != row["version"]
                    || old["direct"] != row["direct"]
                    || old["pinned"] != row["pinned"]
            })
        {
            row["layer"] = json!("local");
            added = true;
        }
    }
    if !added {
        return Ok((
            before.candidates["project"].clone(),
            before.operator.clone(),
        ));
    }
    let artifacts: Vec<String> = serde_json::from_value(candidate["packs"].clone())
        .map_err(|_| Error::Invalid("pack artifacts missing"))?;
    let candidate = rebuild(&before.candidates["project"], rows, &artifacts, None)?;
    retain_disabled_metadata(before, &candidate, &mut meta)?;
    meta["shared_installed"] = json!(crate::review::publication::projections::shared_rows(
        &before.candidates["project"],
        &before.operator
    )?);
    Ok((candidate, meta))
}

/// Disabled releases keep the shared lock's original source and selection metadata.
/// Older source-only states retained their bytes without an operator row. Recover
/// only that missing description, without assigning registry signing provenance.
pub(in crate::review) fn repair_disabled_metadata(
    candidate: &Value,
    meta: &mut Value,
) -> Result<(), Error> {
    let config = crate::configuration::layers::merged(candidate)?;
    let selections = config["disabled"].as_array().cloned().unwrap_or_default();
    let artifacts = candidate["disabled"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if selections.len() != artifacts.len() {
        return Err(Error::Invalid("disabled pack bytes missing"));
    }
    let known: Vec<Value> = meta["disabled"]
        .as_array()
        .into_iter()
        .chain(meta["installed"].as_array())
        .chain(meta["shared_installed"].as_array())
        .flatten()
        .cloned()
        .collect();
    let mut recovered_rows = None;
    let mut rows = Vec::new();
    for (index, entry) in selections.iter().enumerate() {
        let bytes = artifacts[index]
            .as_str()
            .ok_or(Error::Invalid("disabled pack bytes missing"))?;
        let digest = policy::fingerprint(bytes.as_bytes());
        if let Some(row) = known
            .iter()
            .find(|row| same_selection(entry, row) && row["version"] == entry["version"])
        {
            if row["digest"] != digest {
                return Err(policy::Error::ArtifactMismatch.into());
            }
            let mut row = row.clone();
            row.as_object_mut()
                .ok_or(Error::Invalid("invalid pack metadata"))?
                .remove("layer");
            rows.push(row);
            continue;
        }
        let pack: closure::Metadata = policy::parse(bytes)?;
        if entry["id"] != pack.id || entry["version"] != pack.version {
            return Err(policy::Error::ArtifactMismatch.into());
        }
        if recovered_rows.is_none() {
            recovered_rows = Some(crate::review::integrations::project_sources::disabled(
                &config, candidate,
            )?);
        }
        let mut recovered = recovered_rows.as_ref().expect("recovered rows")[index].clone();
        recovered["recovered_project_files"] = json!(true);
        recovered["trust"] = json!("unverified");
        rows.push(recovered);
    }
    if !rows.is_empty() {
        meta["disabled"] = json!(rows);
    }
    Ok(())
}

fn retain_disabled_metadata(
    before: &crate::review::model::State,
    candidate: &Value,
    meta: &mut Value,
) -> Result<(), Error> {
    let config = crate::configuration::layers::merged(candidate)?;
    let mut original = before.operator.clone();
    repair_disabled_metadata(&before.candidates["project"], &mut original)?;
    let known: Vec<_> = original["disabled"]
        .as_array()
        .into_iter()
        .chain(original["installed"].as_array())
        .flatten()
        .collect();
    let mut disabled = Vec::new();
    for entry in config["disabled"].as_array().into_iter().flatten() {
        let mut row = (**known
            .iter()
            .find(|row| same_selection(entry, row) && row["version"] == entry["version"])
            .ok_or(Error::Invalid("disabled pack metadata missing"))?)
        .clone();
        row.as_object_mut()
            .ok_or(Error::Invalid("invalid pack metadata"))?
            .remove("layer");
        disabled.push(row);
    }
    if disabled.is_empty() {
        meta.as_object_mut()
            .ok_or(Error::Invalid("invalid operator metadata"))?
            .remove("disabled");
    } else {
        meta["disabled"] = json!(disabled);
    }
    Ok(())
}

/// Refresh shared dependency provenance after a shared graph mutation.
pub(in crate::review) fn refresh_shared_metadata(
    candidate: &Value,
    meta: &mut Value,
) -> Result<(), Error> {
    repair_disabled_metadata(candidate, meta)?;
    meta.as_object_mut()
        .ok_or(Error::Invalid("invalid operator metadata"))?
        .remove("shared_installed");
    let mut rows = crate::review::publication::projections::shared_rows(candidate, meta)?;
    let effective = crate::configuration::layers::merged(candidate)?;
    let mut declarations = Vec::new();
    for (field, artifacts) in [("packs", "packs"), ("disabled", "disabled")] {
        for (index, selection) in effective[field]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            if selection["layer"] == "local" {
                continue;
            }
            let bytes = candidate[artifacts][index]
                .as_str()
                .ok_or(Error::Invalid("pack bytes missing"))?;
            let parent = rows
                .iter()
                .find(|row| same_selection(selection, row))
                .ok_or(Error::Invalid("shared pack metadata missing"))?
                .clone();
            let pack: closure::Metadata = policy::parse(bytes)?;
            declarations.push((parent, pack.dependencies));
        }
    }
    for row in &mut rows {
        row["incoming"] = json!(declarations.iter().flat_map(|(parent, edges)| edges.iter().filter(|edge| {
            row["id"] == edge.pack
                && edge.registry.as_deref().or_else(|| parent["source_identity"].as_str()) == row["source_identity"].as_str()
        }).map(|edge| json!({"parent":parent["id"],"registry_identity":parent["source_identity"],"requirement":edge.requirement}))).collect::<Vec<_>>());
    }
    meta["shared_installed"] = json!(rows);
    Ok(())
}

fn refresh_after_mutation(
    before: &crate::review::model::State,
    candidate: &Value,
    meta: &mut Value,
) -> Result<(), Error> {
    let previous = crate::review::publication::projections::shared_rows(
        &before.candidates["project"],
        &before.operator,
    )?;
    repair_disabled_metadata(candidate, meta)?;
    let mut actual = meta.clone();
    actual
        .as_object_mut()
        .ok_or(Error::Invalid("invalid operator metadata"))?
        .remove("shared_installed");
    let current: Vec<_> = crate::review::publication::projections::shared_rows(candidate, &actual)?
        .into_iter()
        .filter(|row| {
            row["recovered_project_files"] != true
                || previous.iter().any(|old| {
                    old["id"] == row["id"]
                        && old["source_identity"] == row["source_identity"]
                        && old["version"] == row["version"]
                })
        })
        .collect();
    let identities = |rows: &[Value]| {
        rows.iter()
            .map(|row| {
                let mut row = row.clone();
                if let Some(fields) = row.as_object_mut() {
                    for field in ["incoming", "dependencies", "settings", "overrides", "local"] {
                        fields.remove(field);
                    }
                }
                row
            })
            .collect::<Vec<_>>()
    };
    let shared = |bundle: &Value| -> Result<Value, Error> {
        Ok(policy::parse(
            bundle["config"]
                .as_str()
                .ok_or(Error::Invalid("candidate config missing"))?,
        )?)
    };
    if shared(candidate)? == shared(&before.candidates["project"])?
        && identities(&previous) == identities(&current)
    {
        meta["shared_installed"] = json!(previous);
        Ok(())
    } else {
        refresh_shared_metadata(candidate, meta)
    }
}

fn prepare_shared_add(
    context: &Context,
    before: &crate::review::model::State,
    reference: &str,
) -> Result<(Value, Value), Error> {
    let mut meta = state::metadata(before);
    let pinned = reference.contains('@');
    if !pinned {
        // A catalog reference names one source: the default for a bare name,
        // else its alias's. Only rows retained from that source answer to it,
        // so another source's same-named row is never re-rooted in its place.
        let selected = match addition_selection(&meta, &before.settings, reference) {
            Ok(index) => Some(index),
            Err(Error::Missing) => None,
            Err(error) => return Err(error),
        };
        if let Some(index) = selected {
            let rows = meta["installed"]
                .as_array_mut()
                .ok_or(Error::Invalid("installed packs missing"))?;
            let artifacts: Vec<String> =
                serde_json::from_value(before.candidates["project"]["packs"].clone())
                    .map_err(|_| Error::Invalid("pack artifacts missing"))?;
            rows[index]["direct"] = json!(true);
            return closure::prepare(context, before, meta, &artifacts, index, false, None);
        }
        if reference.starts_with("pack:") {
            return Err(Error::Missing);
        }
    }
    let Acquired {
        source,
        entry,
        bytes,
        alias,
        catalog,
    } = acquire(context, before, reference)?;
    let rows = meta["installed"]
        .as_array_mut()
        .ok_or(Error::Invalid("installed packs missing"))?;
    let mut artifacts: Vec<String> =
        serde_json::from_value(before.candidates["project"]["packs"].clone())
            .map_err(|_| Error::Invalid("pack artifacts missing"))?;
    let index = rows
        .iter()
        .position(|r| r["source_identity"] == source.identity() && r["id"] == json!(entry.id));
    if let Some(index) = index.filter(|_| !pinned) {
        // An installed selection added without a version keeps its version and pin mode.
        rows[index]["direct"] = json!(true);
        return closure::prepare(context, before, meta, &artifacts, index, false, None);
    }
    let selector = if let Some(index) = index {
        if rows[index]["version"] == json!(entry.version) && artifacts[index] != bytes {
            return Err(Error::Invalid("same pack release has different bytes"));
        }
        rows[index]["selector"].clone()
    } else {
        new_selector(before, source.identity(), &entry.id)
    };
    let row = json!({"selector":selector,"id":entry.id,"version":entry.version,"source_alias":alias,"source_identity":source.identity(),"source":source,"digest":entry.sha256,"pinned":pinned,"direct":true});
    let target = index.unwrap_or(rows.len());
    let floating = index.is_none() && !pinned;
    if let Some(index) = index {
        rows[index] = row;
        artifacts[index] = bytes;
    } else {
        rows.push(row);
        artifacts.push(bytes);
    }
    closure::prepare(
        context,
        before,
        meta,
        &artifacts,
        target,
        floating,
        Some(catalog),
    )
}
pub(super) fn prepare_remove(
    before: &crate::review::model::State,
    reference: &str,
) -> Result<(Value, Value), Error> {
    let (candidate, mut meta) = closure::mutations::remove(before, reference)?;
    refresh_after_mutation(before, &candidate, &mut meta)?;
    Ok((candidate, meta))
}

/// Remove effective selections locally, retaining every shared definition.
pub(super) fn prepare_remove_local(
    before: &crate::review::model::State,
    reference: &str,
) -> Result<(Value, Value), Error> {
    prepare_remove_many_local(before, &[reference.to_owned()])
}

/// Remove multiple effective selections locally, retaining every shared definition.
pub(super) fn prepare_remove_many_local(
    before: &crate::review::model::State,
    references: &[String],
) -> Result<(Value, Value), Error> {
    let (candidate, mut meta) = prepare_remove_many(before, references)?;
    let source = &before.candidates["project"];
    let previous = crate::configuration::layers::merged(source)?;
    let mut config = crate::configuration::layers::merged(&candidate)?;
    let mut disabled = config["disabled"].as_array().cloned().unwrap_or_default();
    let mut retained: Vec<String> = candidate
        .get("disabled")
        .map(|value| serde_json::from_value(value.clone()))
        .transpose()
        .map_err(|_| Error::Invalid("disabled pack bytes missing"))?
        .unwrap_or_default();
    for (index, entry) in previous["packs"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
    {
        if entry["layer"] == "local"
            || config["packs"].as_array().into_iter().flatten().any(|row| {
                row["id"] == entry["id"] && row["registry_identity"] == entry["registry_identity"]
            })
        {
            continue;
        }
        let mut shared = entry.clone();
        shared
            .as_object_mut()
            .ok_or(Error::Invalid("invalid pack selection"))?
            .remove("local");
        disabled.push(shared);
        retained.push(
            source["packs"][index]
                .as_str()
                .ok_or(Error::Invalid("pack bytes missing"))?
                .to_owned(),
        );
    }
    config["disabled"] = json!(disabled);
    let bytes: Vec<String> = serde_json::from_value(candidate["packs"].clone())
        .map_err(|_| Error::Invalid("pack bytes missing"))?;
    let candidate = json!(Bundle::revise(
        source,
        &config,
        &bytes,
        candidate["rules"].as_str(),
        candidate["local_rules"].as_str(),
        &retained,
    )?);
    retain_disabled_metadata(before, &candidate, &mut meta)?;
    meta["shared_installed"] = json!(crate::review::publication::projections::shared_rows(
        source,
        &before.operator
    )?);
    Ok((candidate, meta))
}

pub(super) fn prepare_remove_many(
    before: &super::model::State,
    references: &[String],
) -> Result<(Value, Value), Error> {
    let (candidate, mut meta) = closure::mutations::remove_many(before, references)?;
    refresh_after_mutation(before, &candidate, &mut meta)?;
    Ok((candidate, meta))
}
pub(super) fn prepare_update(
    context: &Context,
    before: &crate::review::model::State,
    reference: Option<&str>,
) -> Result<(Value, Value), Error> {
    let refs: Vec<String> = reference.map_or_default(|r| vec![r.to_owned()]);
    prepare_update_many(context, before, &refs)
}
pub(super) fn prepare_update_many(
    context: &Context,
    before: &crate::review::model::State,
    references: &[String],
) -> Result<(Value, Value), Error> {
    let (candidate, meta, selected) = closure::mutations::update_many(context, before, references)?;
    let (candidate, mut meta) =
        discovery::candidate(&state::root(context), candidate, meta, selected)?;
    // An update that selects the same releases changes nothing. Refreshing only
    // the derived records would ask for a review that has nothing to show.
    if candidate == before.candidates["project"] && meta == before.operator {
        return Ok((candidate, meta));
    }
    refresh_after_mutation(before, &candidate, &mut meta)?;
    Ok((candidate, meta))
}
/// Add to an update's unchanged `result` the availability of the packs it
/// selected, all of them without `references`, and why none changed.
pub(super) fn explain_unchanged_update(
    context: &Context,
    state: &crate::review::model::State,
    references: &[impl AsRef<str>],
    retry: &str,
    result: &mut Value,
) {
    let rows = state.operator["installed"]
        .as_array()
        .map_or_default(Vec::as_slice);
    let updates = if references.is_empty() {
        super::pack_updates::inspect(context, state, None)
    } else {
        let aliases = current_aliases(&state.settings);
        let selected: Vec<_> = references
            .iter()
            .filter_map(|reference| selection(rows, &aliases, reference.as_ref()).ok())
            .map(|index| &rows[index]["selector"])
            .collect();
        super::pack_updates::inspect_selected(context, state, |row| {
            selected.contains(&&row["selector"])
        })
    };
    result["summary"] = json!(super::pack_updates::unchanged_summary(
        &updates, rows, retry
    ));
    result["pack_updates"] = updates;
}
pub(super) fn prepare_change(
    context: &Context,
    before: &super::model::State,
    change: &super::changes::Change,
) -> Result<(Value, Value), Error> {
    match change {
        super::changes::Change::PackAdd { reference, layer } => prepare_add(
            context,
            before,
            reference,
            *layer == Some(super::changes::Layer::Local),
        ),
        super::changes::Change::PackUpdate { reference } => {
            prepare_update(context, before, reference.as_deref())
        }
        super::changes::Change::PackRemove { reference, layer } => {
            if *layer == Some(super::changes::Layer::Local) {
                prepare_remove_local(before, reference)
            } else {
                prepare_remove(before, reference)
            }
        }
        super::changes::Change::PackConfigure {
            reference,
            set,
            unset,
            overrides,
            clear_override,
            layer,
        } => {
            let local = *layer == Some(super::changes::Layer::Local);
            let no_edits = set.is_empty()
                && unset.is_empty()
                && overrides.is_empty()
                && clear_override.is_empty();
            prepare_configure(before, reference, |artifact, settings| {
                if no_edits {
                    if !policy::declarations(artifact)?
                        .values()
                        .any(|declaration| declaration.discover.is_some())
                    {
                        return Err(Error::Invalid("pack_configure names at least one change"));
                    }
                    let scope = discovery::Scope::for_candidate(
                        &state::root(context),
                        &before.candidates["project"],
                    )?;
                    discovery::settings(artifact, settings, &scope)?;
                    return Ok(());
                }
                settings.edit(local, |binding| {
                    settings::assign(artifact, binding, set, unset)?;
                    binding.overrides.extend(overrides.clone());
                    for id in clear_override {
                        binding.overrides.remove(id);
                    }
                    Ok(())
                })
            })
        }
        _ => Err(Error::Invalid("pack change required")),
    }
}
