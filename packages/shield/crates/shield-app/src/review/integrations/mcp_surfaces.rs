//! Project-scope MCP-only registrations for `canonic-agent-kit` surfaces
//! without a native Shield hook adapter.
//!
//! These surfaces register Shield's MCP server using `canonic-agent-kit`'s
//! catalog, stdio entry encoder, and formatting-preserving document editor.
//! They never claim native hook enforcement or modify `Registration::agents`.
use super::{Error, IntegrationChoice, Registration, files};
use crate::agents;
use canonic_agent_kit::{Format, Scope, document};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::Path, sync::OnceLock};

/// Owned project MCP registration for one MCP-only surface.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::review) struct Installation {
    pub(in crate::review) path: String,
    pub(in crate::review) entry: String,
}

/// Alternate project configuration paths supported by specific surfaces.
const AMP_PATHS: &[&str] = &[".amp/settings.json", ".amp/settings.jsonc"];
const KILO_PATHS: &[&str] = &[
    ".kilo/kilo.jsonc",
    ".kilo/kilo.json",
    "kilo.jsonc",
    "kilo.json",
];

/// Whether `id` is a `canonic-agent-kit` surface without a native Shield hook adapter.
pub(crate) fn is_mcp_only(id: &str) -> bool {
    canonic_agent_kit::surface(id).is_some() && agents::find(id).is_none()
}

/// All project-relative configuration paths owned by MCP-only surfaces,
/// including supported JSONC and precedence alternates.
pub(crate) fn project_paths() -> &'static [&'static str] {
    static PATHS: OnceLock<Vec<&'static str>> = OnceLock::new();
    PATHS.get_or_init(|| {
        let mut paths = Vec::new();
        for surface in canonic_agent_kit::SURFACES {
            if agents::find(surface.id).is_some() {
                continue;
            }
            if let Ok(file) = surface.file(Scope::Project) {
                paths.push(file.path);
            }
        }
        for alternate in AMP_PATHS.iter().chain(KILO_PATHS.iter()) {
            if !paths.contains(alternate) {
                paths.push(alternate);
            }
        }
        paths
    })
}

/// Allowed project-relative configuration paths for one MCP-only surface ID.
pub(super) fn surface_paths(id: &str) -> &'static [&'static str] {
    if !is_mcp_only(id) {
        return &[];
    }
    match id {
        "amp" => AMP_PATHS,
        "kilo" => KILO_PATHS,
        _ => canonic_agent_kit::surface(id)
            .and_then(|surface| surface.file(Scope::Project).ok())
            .map_or(&[], |file| {
                project_paths()
                    .iter()
                    .position(|candidate| *candidate == file.path)
                    .map_or(&[], |idx| &project_paths()[idx..=idx])
            }),
    }
}

/// Whether `path` belongs to any MCP-only surface.
pub(super) fn is_allowed_path(path: &str) -> bool {
    project_paths().contains(&path)
}

/// Whether `installation` is valid for `id` in persisted ownership state.
pub(super) fn validate_owned(id: &str, installation: &Installation) -> Result<(), Error> {
    if !is_mcp_only(id) {
        return Err(Error::Invalid("unknown owned MCP surface"));
    }
    if !surface_paths(id).contains(&installation.path.as_str()) {
        return Err(Error::Invalid("invalid owned MCP surface path"));
    }
    let parsed = crate::json::parse(installation.entry.as_bytes())
        .map_err(|_| Error::Invalid("invalid owned MCP entry"))?;
    if !parsed.is_object() {
        return Err(Error::Invalid("invalid owned MCP entry"));
    }
    Ok(())
}

/// Human-readable description of an MCP-only surface's configuration file.
pub(crate) fn describe_path(path: &str) -> Option<String> {
    canonic_agent_kit::SURFACES.iter().find_map(|surface| {
        if !is_mcp_only(surface.id) {
            return None;
        }
        surface_paths(surface.id)
            .contains(&path)
            .then(|| format!("{} MCP server (MCP only)", surface.name))
    })
}

/// Format and root collection key for a resolved project file of `id`.
fn file_spec(id: &str, path: &str) -> Result<(Format, &'static str), Error> {
    let surface =
        canonic_agent_kit::surface(id).ok_or(Error::Invalid("unknown owned MCP surface"))?;
    let file = surface.file(Scope::Project).map_err(Error::Invalid)?;
    let format = if Path::new(path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonc"))
    {
        Format::Jsonc
    } else if id == "kilo"
        && Path::new(path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        Format::Json
    } else {
        file.format
    };
    Ok((format, file.key))
}

/// Resolve the project configuration file for `id`, honoring existing JSONC
/// and Kilo alternates while validating every candidate through `files::read`.
fn resolve_file(
    root: &Path,
    id: &str,
    previous: Option<&str>,
) -> Result<(String, Format, &'static str), Error> {
    let surface =
        canonic_agent_kit::surface(id).ok_or(Error::Invalid("unknown owned MCP surface"))?;
    let file = surface.file(Scope::Project).map_err(Error::Invalid)?;
    let candidates = surface_paths(id);
    let chosen = if candidates.len() > 1 {
        let mut existing = Vec::new();
        for candidate in candidates {
            if files::read(root, candidate)?.is_some() {
                existing.push(*candidate);
            }
        }
        if existing.len() > 1 {
            return Err(Error::Invalid(match id {
                "amp" => {
                    "Both .amp/settings.json and .amp/settings.jsonc exist; choose one host configuration first"
                }
                _ => {
                    "Multiple Kilo project configurations exist; resolve their precedence before setup"
                }
            }));
        }
        existing
            .into_iter()
            .next()
            .or_else(|| previous.and_then(|path| candidates.iter().copied().find(|c| *c == path)))
            .unwrap_or(file.path)
    } else {
        file.path
    };
    let (format, key) = file_spec(id, chosen)?;
    Ok((chosen.to_owned(), format, key))
}

/// Encode Shield's project MCP entry for `id` using `canonic-agent-kit`.
pub(super) fn encode_entry(id: &str, root: &Path) -> String {
    agents::setup::stdio_mcp_entry(root, id)
}

/// Apply an exact owned update or removal to one MCP configuration document.
fn merge(
    before: Option<&str>,
    format: Format,
    key: &str,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<Option<String>, Error> {
    let decode = |source: &str| {
        crate::json::parse(source.as_bytes()).map_err(|_| Error::Invalid("invalid owned MCP entry"))
    };
    let old = old.map(decode).transpose()?;
    let new = new.map(decode).transpose()?;
    if before.is_none() && new.is_none() {
        return Ok(None);
    }
    let source = before.unwrap_or("{}\n");
    let (previous, updated) = document::edit(source, format, key, "shield", new.as_ref())
        .map_err(|_| Error::Invalid("invalid MCP configuration shape"))?;
    if let Some(actual) = previous.as_ref()
        && Some(actual) != old.as_ref()
    {
        return Err(Error::Invalid(
            "Shield MCP entry is unowned or manually changed",
        ));
    }
    if new.is_none() && is_empty_mcp_document(&updated, key) {
        return Ok(None);
    }
    Ok(Some(updated))
}

/// Whether `source` is strict JSON containing nothing other than an empty root
/// object or a single empty collection map at `key`, with no comments.
fn is_empty_mcp_document(source: &str, key: &str) -> bool {
    let Ok(Value::Object(root)) = crate::json::parse(source.as_bytes()) else {
        return false;
    };
    root.is_empty()
        || (root.len() == 1
            && root
                .get(key)
                .and_then(Value::as_object)
                .is_some_and(serde_json::Map::is_empty))
}

/// Resolve the `(format, key)` for any allowed MCP-only project path.
fn path_spec(path: &str) -> Result<(Format, &'static str), Error> {
    let surface = canonic_agent_kit::SURFACES
        .iter()
        .find(|surface| is_mcp_only(surface.id) && surface_paths(surface.id).contains(&path))
        .ok_or(Error::Invalid("invalid owned MCP surface path"))?;
    file_spec(surface.id, path)
}

/// Three-way fragment reconciliation for an MCP-only configuration file:
/// compares and splices only the `"shield"` entry so unrelated servers,
/// settings and JSONC comments stay intact during recovery or cancellation.
pub(super) fn reconcile_entry(
    path: &str,
    before: Option<&str>,
    after: Option<&str>,
    current: Option<&str>,
    conflict: super::reconcile::Conflict,
) -> Result<(Option<String>, bool), Error> {
    let (format, key) = path_spec(path)?;
    let read_entry = |source: Option<&str>| -> Result<Option<Value>, Error> {
        let Some(source) = source else {
            return Ok(None);
        };
        let (entry, _) = document::edit(source, format, key, "shield", None)
            .map_err(|_| Error::Invalid("invalid MCP configuration shape"))?;
        Ok(entry)
    };
    let before_entry = read_entry(before)?;
    let after_entry = read_entry(after)?;
    let current_entry = read_entry(current)?;
    if before_entry == after_entry || current_entry == after_entry {
        return Ok((current.map(str::to_owned), false));
    }
    let target = if current_entry == before_entry {
        after_entry
    } else {
        match conflict {
            super::reconcile::Conflict::Refuse => {
                return Err(Error::Invalid(
                    "integration configuration changed during confirmation; review again",
                ));
            }
            super::reconcile::Conflict::ReplaceOwned => after_entry,
            super::reconcile::Conflict::KeepCurrent => {
                return Ok((current.map(str::to_owned), true));
            }
        }
    };
    if current.is_none() && target.is_none() {
        return Ok((None, false));
    }
    let base = current.unwrap_or("{}\n");
    let (_, updated) = document::edit(base, format, key, "shield", target.as_ref())
        .map_err(|_| Error::Invalid("invalid MCP configuration shape"))?;
    if target.is_none() && is_empty_mcp_document(&updated, key) {
        return Ok((None, false));
    }
    Ok((Some(updated), false))
}

/// Add each selected MCP-only surface's project file change to `files`,
/// leaving omitted registrations intact.
pub(super) fn prepare(
    root: &Path,
    choice: IntegrationChoice,
    previous: Option<&Registration>,
    mut desired: Option<&mut Registration>,
    files_plan: &mut Vec<files::Change>,
) -> Result<(), Error> {
    let removing = matches!(choice, IntegrationChoice::RemoveAgents(_));
    for surface in canonic_agent_kit::SURFACES {
        let id = surface.id;
        if !is_mcp_only(id) || !choice.contains(id) {
            continue;
        }
        let old = previous.and_then(|r| r.mcp_surfaces.get(id));
        if removing {
            let Some(old) = old else {
                // Removing an unconfigured surface is a no-op, matching native::prepare.
                if let Some(r) = desired.as_deref_mut() {
                    r.mcp_surfaces.remove(id);
                }
                continue;
            };
            let (format, key) = file_spec(id, &old.path)?;
            files::edit_optional(root, files_plan, &old.path, |before| {
                merge(before, format, key, Some(&old.entry), None)
            })?;
            if let Some(r) = desired.as_deref_mut() {
                r.mcp_surfaces.remove(id);
            }
            continue;
        }
        let (path, format, key) = resolve_file(root, id, old.map(|i| i.path.as_str()))?;
        let entry = encode_entry(id, root);
        // If an owned file moved between alternates (e.g. amp json -> jsonc),
        // remove the old entry cleanly first.
        if let Some(old) = old.filter(|old| old.path != path) {
            let (old_format, old_key) = file_spec(id, &old.path)?;
            files::edit_optional(root, files_plan, &old.path, |before| {
                merge(before, old_format, old_key, Some(&old.entry), None)
            })?;
        }
        let old_entry = old.filter(|old| old.path == path).map(|i| i.entry.as_str());
        files::edit_optional(root, files_plan, &path, |before| {
            merge(before, format, key, old_entry, Some(&entry))
        })?;
        if let Some(r) = desired.as_deref_mut() {
            r.mcp_surfaces
                .insert(id.to_owned(), Installation { path, entry });
        }
    }
    Ok(())
}

/// Adopt an exact pre-existing matching Shield MCP entry during initial onboarding.
pub(super) fn capture_matching(root: &Path, id: &str) -> Result<Option<Installation>, Error> {
    if !is_mcp_only(id) {
        return Ok(None);
    }
    let Ok((path, format, key)) = resolve_file(root, id, None) else {
        return Ok(None);
    };
    let Some(source) = files::read(root, &path)? else {
        return Ok(None);
    };
    let desired = encode_entry(id, root);
    let desired_value = crate::json::parse(desired.as_bytes())
        .map_err(|_| Error::Invalid("invalid MCP entry encoding"))?;
    let Ok((Some(actual), _)) = document::edit(&source, format, key, "shield", None) else {
        return Ok(None);
    };
    Ok((actual == desired_value).then_some(Installation {
        path,
        entry: desired,
    }))
}

/// Inspect one owned MCP-only registration for missing, competing or modified entries.
pub(super) fn diagnose(
    root: &Path,
    id: &str,
    installation: &Installation,
    diagnostics: &mut Vec<&'static str>,
) -> Result<(), Error> {
    let Ok((resolved, format, key)) = resolve_file(root, id, Some(&installation.path)) else {
        diagnostics.push("owned MCP entry missing or changed");
        return Ok(());
    };
    if resolved != installation.path {
        diagnostics.push("owned MCP entry missing or changed");
        return Ok(());
    }
    let Some(source) = files::read(root, &installation.path)? else {
        diagnostics.push("owned MCP entry missing or changed");
        return Ok(());
    };
    let expected = crate::json::parse(installation.entry.as_bytes())
        .map_err(|_| Error::Invalid("invalid owned MCP entry"))?;
    match document::edit(&source, format, key, "shield", None) {
        Ok((Some(actual), _)) if actual == expected => Ok(()),
        _ => {
            diagnostics.push("owned MCP entry missing or changed");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn encodes_and_roundtrips_every_project_capable_mcp_only_surface() {
        let project_capable = [
            "copilot-vscode",
            "cursor",
            "kilo",
            "kiro",
            "kimi",
            "qwen",
            "amp",
            "droid",
            "augment-cli",
        ];
        for id in project_capable {
            assert!(is_mcp_only(id), "{id} should be MCP-only");
            let root = assert_fs::TempDir::new().unwrap();
            let (path, format, key) = resolve_file(root.path(), id, None).expect(id);
            let entry = encode_entry(id, root.path());
            let created = merge(None, format, key, None, Some(&entry))
                .expect(id)
                .expect("created document");
            let full = root.path().join(&path);
            fs::create_dir_all(full.parent().unwrap()).unwrap();
            fs::write(&full, &created).unwrap();

            let captured = capture_matching(root.path(), id)
                .expect(id)
                .expect("captured matching entry");
            assert_eq!(captured.path, path);
            assert_eq!(captured.entry, entry);

            let mut diagnostics = Vec::new();
            diagnose(root.path(), id, &captured, &mut diagnostics).expect(id);
            assert!(
                diagnostics.is_empty(),
                "unexpected diagnostics for {id}: {diagnostics:?}"
            );

            let removed = merge(Some(&created), format, key, Some(&entry), None).expect(id);
            assert_eq!(
                removed, None,
                "removing sole entry for {id} should delete empty file"
            );
        }
    }

    #[test]
    fn refuses_user_only_and_manual_surfaces_with_agent_kit_reason() {
        let root = assert_fs::TempDir::new().unwrap();
        for id in ["windsurf", "cline", "cline-cli", "augment", "goose"] {
            assert!(is_mcp_only(id), "{id} should be MCP-only");
            let expected = canonic_agent_kit::surface(id)
                .unwrap()
                .file(Scope::Project)
                .unwrap_err();
            let err = resolve_file(root.path(), id, None).unwrap_err();
            assert!(
                matches!(err, Error::Invalid(actual) if actual == expected),
                "{id}: unexpected error {err}"
            );
        }
    }

    #[test]
    fn preserves_jsonc_comments_and_sibling_servers_on_install_and_removal() {
        let root = assert_fs::TempDir::new().unwrap();
        let path = root.path().join(".vscode/mcp.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let initial = "// Team MCP config\n{\n  \"servers\": {\n    \"other\": { \"type\": \"stdio\", \"command\": \"other\" }\n  }\n}\n";
        fs::write(&path, initial).unwrap();

        let (_, format, key) = resolve_file(root.path(), "copilot-vscode", None).unwrap();
        let entry = encode_entry("copilot-vscode", root.path());
        let installed = merge(Some(initial), format, key, None, Some(&entry))
            .unwrap()
            .unwrap();
        assert!(installed.contains("// Team MCP config"));
        assert!(installed.contains("\"other\""));
        assert!(installed.contains("\"shield\""));

        let removed = merge(Some(&installed), format, key, Some(&entry), None)
            .unwrap()
            .unwrap();
        assert!(removed.contains("// Team MCP config"));
        assert!(removed.contains("\"other\""));
        assert!(!removed.contains("\"shield\""));
    }

    #[test]
    fn refuses_unowned_or_manually_modified_entries() {
        let root = assert_fs::TempDir::new().unwrap();
        let (_, format, key) = resolve_file(root.path(), "cursor", None).unwrap();
        let entry = encode_entry("cursor", root.path());
        let foreign =
            "{\n  \"mcpServers\": {\n    \"shield\": { \"command\": \"custom\" }\n  }\n}\n";
        assert!(merge(Some(foreign), format, key, None, Some(&entry)).is_err());
        assert!(merge(Some(foreign), format, key, Some(&entry), None).is_err());
    }

    #[test]
    fn resolves_amp_and_kilo_alternates_and_refuses_ambiguous_files() {
        let root = assert_fs::TempDir::new().unwrap();
        fs::create_dir_all(root.path().join(".amp")).unwrap();
        fs::write(root.path().join(".amp/settings.jsonc"), "{}\n").unwrap();
        let (path, format, key) = resolve_file(root.path(), "amp", None).unwrap();
        assert_eq!(path, ".amp/settings.jsonc");
        assert_eq!(format, Format::Jsonc);
        assert_eq!(key, "amp.mcpServers");

        fs::write(root.path().join(".amp/settings.json"), "{}\n").unwrap();
        assert!(resolve_file(root.path(), "amp", None).is_err());

        fs::write(root.path().join("kilo.json"), "{}\n").unwrap();
        let (path, format, key) = resolve_file(root.path(), "kilo", None).unwrap();
        assert_eq!(path, "kilo.json");
        assert_eq!(format, Format::Json);
        assert_eq!(key, "mcp");

        fs::create_dir_all(root.path().join(".kilo")).unwrap();
        fs::write(root.path().join(".kilo/kilo.jsonc"), "{}\n").unwrap();
        assert!(resolve_file(root.path(), "kilo", None).is_err());
    }

    #[test]
    fn reconcile_preserves_concurrent_sibling_edits_and_jsonc_comments() {
        let root = assert_fs::TempDir::new().unwrap();
        let entry = encode_entry("copilot-vscode", root.path());
        let before = "// Team config\n{\n  \"servers\": {\n    \"other\": { \"type\": \"stdio\", \"command\": \"other\" }\n  }\n}\n";
        let after = merge(Some(before), Format::Jsonc, "servers", None, Some(&entry))
            .unwrap()
            .unwrap();
        // Concurrent user edit adds a sibling server while setup is pending.
        let current = "// Team config\n{\n  \"servers\": {\n    \"other\": { \"type\": \"stdio\", \"command\": \"other\" },\n    \"team-db\": { \"type\": \"stdio\", \"command\": \"db\" }\n  }\n}\n";
        let (merged, kept) = reconcile_entry(
            ".vscode/mcp.json",
            Some(before),
            Some(&after),
            Some(current),
            super::super::reconcile::Conflict::ReplaceOwned,
        )
        .unwrap();
        assert!(!kept);
        let merged = merged.expect("merged jsonc");
        assert!(merged.contains("// Team config"));
        assert!(merged.contains("\"other\""));
        assert!(merged.contains("\"team-db\""));
        assert!(merged.contains("\"shield\""));

        // Conflicting edit to the shield entry itself refuses under Refuse and keeps under KeepCurrent.
        let conflicted = "// Team config\n{\n  \"servers\": {\n    \"shield\": { \"type\": \"stdio\", \"command\": \"custom\" }\n  }\n}\n";
        assert!(
            reconcile_entry(
                ".vscode/mcp.json",
                Some(before),
                Some(&after),
                Some(conflicted),
                super::super::reconcile::Conflict::Refuse,
            )
            .is_err()
        );
        let (preserved, kept) = reconcile_entry(
            ".vscode/mcp.json",
            Some(before),
            Some(&after),
            Some(conflicted),
            super::super::reconcile::Conflict::KeepCurrent,
        )
        .unwrap();
        assert!(kept);
        assert_eq!(preserved.as_deref(), Some(conflicted));
    }

    #[test]
    fn diagnose_flags_competing_alternate_and_validate_owned_requires_object() {
        let root = assert_fs::TempDir::new().unwrap();
        let entry = encode_entry("amp", root.path());
        let installed = Installation {
            path: ".amp/settings.json".into(),
            entry: entry.clone(),
        };
        let created = merge(None, Format::Json, "amp.mcpServers", None, Some(&entry))
            .unwrap()
            .unwrap();
        fs::create_dir_all(root.path().join(".amp")).unwrap();
        fs::write(root.path().join(".amp/settings.json"), &created).unwrap();
        let mut diagnostics = Vec::new();
        diagnose(root.path(), "amp", &installed, &mut diagnostics).unwrap();
        assert_eq!(diagnostics, [] as [&str; 0]);

        // Creating a competing .amp/settings.jsonc triggers drift diagnosis.
        fs::write(root.path().join(".amp/settings.jsonc"), "{}\n").unwrap();
        diagnose(root.path(), "amp", &installed, &mut diagnostics).unwrap();
        assert_ne!(diagnostics, [] as [&str; 0]);

        // Non-object entry payloads are refused in validate_owned.
        assert!(
            validate_owned(
                "cursor",
                &Installation {
                    path: ".cursor/mcp.json".into(),
                    entry: "null".into(),
                }
            )
            .is_err()
        );
    }
}
