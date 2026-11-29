//! Spec Kit's published filesystem layout and explicit feature environment.

use super::{
    Adapter,
    catalog::Plugin,
    files::Files,
    model::{Artifact, Context, Detection, Invocation, Outcome, Verb, Work},
};
use crate::workspaces::{Error, Result};
use std::{collections::BTreeMap, path::Path};

const MAX_CONTEXT_ARTIFACT: u64 = 512 * 1024;

pub(super) struct SpecKit;
mod detection;

impl Plugin for SpecKit {
    fn id(&self) -> &'static str {
        "speckit"
    }
}

impl Adapter for SpecKit {
    fn supports_launch(&self) -> bool {
        true
    }
    fn launch_providers(&self) -> &'static [&'static str] {
        &["git", "directory", "gate"]
    }
    fn supports_workflows(&self) -> bool {
        true
    }

    fn validate_options(&self, options: &BTreeMap<String, String>) -> Result<()> {
        for (key, value) in options {
            if key != "executable"
                || value.trim().is_empty()
                || value.len() > 4096
                || value.chars().any(char::is_control)
            {
                return Err(Error::new(
                    "plugin_configuration",
                    "Spec Kit accepts only a nonempty literal executable option",
                ));
            }
        }
        Ok(())
    }

    fn workflow(
        &self,
        files: &Files<'_>,
        request: &Invocation,
        options: &BTreeMap<String, String>,
    ) -> Result<Vec<String>> {
        self.validate_options(options)?;
        let executable = options
            .get("executable")
            .cloned()
            .unwrap_or_else(|| "specify".into());
        let verb = match request.verb {
            Verb::Run => "run",
            Verb::Resume => "resume",
            Verb::Status => "status",
        };
        let selected = if request.verb == Verb::Run {
            if super::model::valid_id(&request.workflow) {
                request.workflow.clone()
            } else if Path::new(&request.workflow).extension().is_some_and(|ext| {
                ext.eq_ignore_ascii_case("yml") || ext.eq_ignore_ascii_case("yaml")
            }) {
                if files.read_limit(&request.workflow, 65536)?.is_none() {
                    return Err(Error::new(
                        "plugin_workflow",
                        "selected local workflow is absent",
                    ));
                }
                files
                    .path(&request.workflow)?
                    .to_string_lossy()
                    .into_owned()
            } else {
                return Err(Error::new(
                    "plugin_workflow",
                    "select an installed workflow ID or a tool-relative YAML file",
                ));
            }
        } else {
            let id = request.external_run.as_deref().ok_or_else(|| {
                Error::new(
                    "plugin_workflow",
                    "resume/status requires an external run ID",
                )
            })?;
            if !external_id(id) {
                return Err(Error::new("plugin_workflow", "invalid external run ID"));
            }
            id.into()
        };
        let mut argv = vec![
            executable,
            "workflow".into(),
            verb.into(),
            selected,
            "--json".into(),
        ];
        if request.inputs.len() > 32
            || request
                .inputs
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
                > 16384
        {
            return Err(Error::new(
                "plugin_workflow",
                "workflow inputs exceed their bounds",
            ));
        }
        for (key, value) in &request.inputs {
            if key.is_empty()
                || key.len() > 128
                || key.contains('=')
                || key.chars().any(char::is_control)
                || value.contains('\0')
            {
                return Err(Error::new("plugin_workflow", "invalid workflow input"));
            }
            argv.extend(["--input".into(), format!("{key}={value}")]);
        }
        Ok(argv)
    }

    fn outcome(&self, bytes: &[u8], request: &Invocation) -> Result<Outcome> {
        let value: serde_json::Value = serde_json::from_slice(bytes).map_err(|_| {
            Error::new(
                "plugin_outcome_unknown",
                "Spec Kit did not return a complete JSON outcome; inspect its execution logs",
            )
        })?;
        let text = |key: &str| {
            value[key].as_str().map(str::to_owned).ok_or_else(|| {
                Error::new(
                    "plugin_outcome_unknown",
                    "Spec Kit outcome is missing its identity or status",
                )
            })
        };
        let run_id = text("run_id")?;
        let workflow_id = text("workflow_id")?;
        let status = text("status")?;
        if !external_id(&run_id)
            || !super::model::valid_id(&workflow_id)
            || request
                .external_run
                .as_ref()
                .is_some_and(|expected| expected != &run_id)
            || super::model::valid_id(&request.workflow) && request.workflow != workflow_id
            || ![
                "created",
                "running",
                "paused",
                "completed",
                "failed",
                "aborted",
            ]
            .contains(&status.as_str())
        {
            return Err(Error::new(
                "plugin_outcome_unknown",
                "Spec Kit outcome identity/status does not match the accepted request",
            ));
        }
        let gate = value.get("gate").filter(|gate| !gate.is_null()).cloned();
        let error = value
            .get("error")
            .filter(|error| !error.is_null())
            .map(|error| {
                error
                    .as_str()
                    .unwrap_or("Spec Kit reported an execution error")
                    .chars()
                    .take(2048)
                    .collect()
            });
        let outcome = Outcome {
            run_id,
            workflow_id,
            status,
            gate,
            error,
        };
        if serde_json::to_vec(&outcome)?.len() > 8192 {
            return Err(Error::new(
                "plugin_capacity",
                "Spec Kit outcome exceeds 8 KiB",
            ));
        }
        Ok(outcome)
    }

    fn discover(&self, files: &Files<'_>) -> Result<Detection> {
        let detected = files.directory(".specify")?;
        // Discover the explicit-context interface without pinning publisher bytes.
        // Discovery reads project code; it never executes it to probe support.
        let compatible_script = |path: &str, bytes: Vec<u8>| {
            std::str::from_utf8(&bytes).is_ok_and(|text| detection::explicit_context(text, path))
        };
        let bash = ".specify/scripts/bash/common.sh";
        let compatible = detected
            && match files.read_limit(bash, 128 * 1024) {
                // Unix launch uses Bash when present; another resolver cannot
                // establish compatibility for that script.
                Ok(Some(bytes)) => compatible_script(bash, bytes),
                Err(_) => false,
                Ok(None) => [
                    ".specify/scripts/python/common.py",
                    ".specify/scripts/powershell/common.ps1",
                ]
                .iter()
                .any(|path| {
                    files
                        .read_limit(path, 128 * 1024)
                        .ok()
                        .flatten()
                        .is_some_and(|bytes| compatible_script(path, bytes))
                }),
            };
        Ok(Detection { detected, layout: "spec-kit-artifacts-v1", launch: compatible,
            reason: if !detected { "No .specify directory" }
                else if compatible { "Explicit feature-context access syntax found; runtime behavior unverified" }
                else { "Artifact reading available; launch requires explicit root, feature-directory and no-persist context support" }.into() })
    }

    fn works(&self, files: &Files<'_>) -> Result<Vec<Work>> {
        let mut works = Vec::new();
        for path in files.directories("specs")? {
            if files.path(&format!("{path}/spec.md"))?.is_file() {
                works.push(Work {
                    title: path.clone(),
                    id: path,
                });
            }
        }
        Ok(works)
    }

    fn context(&self, files: &Files<'_>, work: &str) -> Result<Context> {
        super::files::relative(work, false)?;
        if !files.directory(work)? {
            return Err(Error::new(
                "plugin_binding_stale",
                "bound feature/spec.md is missing; explicitly rebind the workspace",
            ));
        }
        let mut artifacts = Vec::new();
        for name in [
            "spec.md",
            "plan.md",
            "tasks.md",
            "research.md",
            "data-model.md",
            "quickstart.md",
        ] {
            let path = format!("{work}/{name}");
            if let Some(bytes) = files.read_limit(&path, MAX_CONTEXT_ARTIFACT)? {
                let digest = crate::interface::hash::digest(&bytes);
                let text = String::from_utf8(bytes)
                    .map_err(|_| Error::new("plugin_artifact", "Spec Kit artifact is not UTF-8"))?;
                artifacts.push(Artifact { path, digest, text });
            } else if name == "spec.md" {
                return Err(Error::new(
                    "plugin_binding_stale",
                    "bound feature/spec.md is missing; explicitly rebind the workspace",
                ));
            }
        }
        let mut warnings = Vec::new();
        if git_conflict(files)? {
            warnings.push("Spec Kit's Git extension is installed; native workflows may change branches. Coordinate its hooks before launch.".into());
        }
        Ok(Context {
            work: work.into(),
            artifacts,
            warnings,
        })
    }

    fn environment(&self, root: &Path, work: &str) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "SPECIFY_INIT_DIR".into(),
                root.to_string_lossy().into_owned(),
            ),
            (
                "SPECIFY_FEATURE_DIRECTORY".into(),
                root.join(work).to_string_lossy().into_owned(),
            ),
            (
                "SPECIFY_FEATURE".into(),
                Path::new(work)
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned(),
            ),
            ("SPECIFY_FEATURE_NO_PERSIST".into(), "1".into()),
        ])
    }
}

fn external_id(id: &str) -> bool {
    id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn git_conflict(files: &Files<'_>) -> Result<bool> {
    if !files.directory(".specify/extensions/git")? {
        return Ok(false);
    }
    let Some(bytes) = files.read(".specify/extensions.yml")? else {
        return Ok(true);
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(true);
    };
    // Spec Kit permits null optional hook fields; do not impose Hub's stricter
    // authoring dialect on this external configuration.
    let options = serde_saphyr::options! {
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
        merge_keys: serde_saphyr::MergeKeyPolicy::Error,
        strict_booleans: true,
        reject_unsupported_tags: true,
        with_snippet: false,
        budget: serde_saphyr::budget! { max_depth: 32, max_documents: 1,
            max_nodes: 8192, max_events: 16384, max_aliases: 0, max_anchors: 0,
            max_total_scalar_bytes: 32768 },
    };
    let Ok(configuration) = serde_saphyr::from_str_with_options::<serde_json::Value>(text, options)
    else {
        return Ok(true);
    };
    let Some(hooks) = configuration["hooks"].as_object() else {
        return Ok(true);
    };
    for event in ["before_specify", "before_constitution"] {
        let Some(hook) = hooks.get(event) else {
            continue;
        };
        let hooks: Vec<_> = hook
            .as_array()
            .map_or_else(|| vec![hook], |hooks| hooks.iter().collect());
        for hook in hooks {
            if !hook.is_object() {
                return Ok(true);
            }
            if hook["enabled"] == false {
                continue;
            }
            if hook["extension"] == "git"
                || hook["command"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("speckit.git."))
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
