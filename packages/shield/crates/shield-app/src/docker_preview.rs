//! Apply enrolled host policy to the bind sources identified by Docker observation.
use crate::docker::{Error, Review};
use crate::policy::{
    Decision, Request,
    resolution::normalized::{Context, Input},
};
use crate::review::runtime::consumer::ResourceRequest;
use std::path::Path;

pub(crate) fn preview_policy(observation: &mut Review, host_project: &Path) -> Result<(), Error> {
    let project = crate::runtime::Project::open(host_project).map_err(|_| Error::Policy)?;
    let snapshot = project.snapshot().map_err(|_| Error::Policy)?;
    let root = snapshot
        .identity()
        .project_root()
        .to_str()
        .ok_or(Error::Policy)?;
    observation.preview_policy(|path, action| file_policy(&snapshot, root, path, action))
}

fn file_policy(
    snapshot: &crate::runtime::Snapshot,
    root: &str,
    path: &str,
    action: &str,
) -> Result<Decision, Error> {
    let read = action == "read";
    let request = Request {
        executable: format!("shield:file-{action}"),
        arguments: vec![path.into()],
        cwd: root.into(),
        project: root.into(),
    };
    let resource = ResourceRequest {
        mcp: None,
        input: Input::File {
            action: action.into(),
            sources: if read { vec![path.into()] } else { vec![] },
            destination: (!read).then(|| path.into()),
            recursive: false,
            original_input: serde_json::json!({}),
        },
        context: Context {
            cwd: request.cwd.clone(),
            environment: None,
            working_files: None,
        },
    };
    let evaluation = snapshot
        .evaluate_resource(request, resource)
        .map_err(|_| Error::Policy)?;
    Ok(evaluation.evaluation().decision)
}

#[cfg(all(unix, test))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn previews_the_enrolled_projects_policy_for_the_mapped_host_file() {
        let directory = assert_fs::TempDir::new().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let target = root.join("config.yml");
        std::fs::write(&target, "fixture: true\n").unwrap();
        let rules = crate::policy::rules::document(&[
            json!({"id":"project-read", "decision":"allow", "reason":"Read workspace files.",
                "conditions":{"domain":"file","action":"read"},
                "requirements":{"targets":{"action":"read","all":{"within":{"root":"project"}}}},
                "on_unmet":{"decision":"deny"}}),
            json!({"id":"reject-write", "decision":"deny", "reason":"Preserve workspace files.",
                "conditions":{"domain":"file","action":"write"}}),
        ])
        .unwrap()
        .to_string();
        let bundle = crate::configuration::Bundle::capture(
            "schema_version: 1\npacks: []\nrules: rules.yml\n",
            &[],
            Some(&rules),
        )
        .unwrap();
        crate::review::initialize(&root, BTreeMap::from([("project".into(), json!(bundle))]))
            .unwrap();
        let mut observed = crate::docker::policy_preview_fixture(&target);
        preview_policy(&mut observed, &root).unwrap();
        assert_eq!(
            json!(observed)["paths"][0]["candidate_host_policy"],
            json!({"read":Decision::Allow,"write":Decision::Deny})
        );
    }
}
