//! Admission of a member's current configuration into its live Compose group, and
//! reuse of the group afterwards.

use super::{
    BTreeMap, Engine, Error, Instant, PLANNING_TIMEOUT, Path, Plan, Registry, Result,
    TargetPlanInputs, TargetPlanner, compose, config_failure, configuration, conflicts,
    fingerprint, graph_error, live_service_generations, process,
};
use crate::features::configuration::model::{Condition, InheritEnv, Recipe};
use crate::workspaces::model::{AdHoc, Workspace};

/// Changed inputs that `Recreation::between` already compares member by member, and
/// secrets, which this planning doesn't read.
const COMPARED_BY_MEMBER: [&str; 4] = [
    conflicts::ENVIRONMENT,
    conflicts::COMPOSE_MODEL,
    conflicts::COMPOSE_INPUTS,
    conflicts::SECRETS,
];

impl Engine {
    /// Plans the operation's target again, as a run would, and freezes what changes
    /// for its member. Starts and stops nothing.
    pub(super) fn member_recreation(
        &self,
        input: &AdHoc,
        workspace: &Workspace,
        operation: &compose::Maintenance,
    ) -> Result<compose::Recreation> {
        let (generation, target) = (&operation.generation, &operation.target);
        let member = operation
            .service
            .as_deref()
            .ok_or_else(|| Error::new("compose_service", "recreate requires a member"))?;
        let targets = std::slice::from_ref(target);
        let file = input.config.as_deref();
        let failed = |error| config_failure(error, &workspace.checkout.path, file, targets, false);
        let config = configuration::load_at(&workspace.checkout.path, file, &BTreeMap::new())
            .map_err(|error| failed(Error::new("runtime_configuration", error.to_string())))?;
        let selected = config
            .recipe
            .select(targets, true)
            .map_err(|error| failed(graph_error(&error)))?;
        let version = self.version();
        let missing = || Error::new("runtime_missing", "the live group's plan is missing");
        let current = version
            .state
            .node_plans
            .get(generation)
            .ok_or_else(missing)?;
        let declared = config.recipe.secrets.get(target).is_some_and(|secrets| {
            secrets.members.contains_key(member) || secrets.member_files.contains_key(member)
        });
        if declared || received_secrets(current, member) {
            return Err(Error::new(
                "compose_recreate_secrets",
                format!(
                    "{member} receives secrets from Hub, which only a new group can deliver. Stop its execution and start the target again."
                ),
            ));
        }

        let mut before = live_service_generations(&version.state, &workspace.id, &selected);
        before.insert(target.clone(), generation.clone());
        let mut planned = TargetPlanner::new(TargetPlanInputs {
            engine: self,
            workspace,
            config: &config,
            selected: &selected,
            environment: &input.environment,
            request: &input.request_id,
            detach: false,
            check_only: true,
            show_private: false,
            deadline: Instant::now() + PLANNING_TIMEOUT,
            root: version.root.clone(),
            root_id: version.root_id.clone(),
            before,
        })?
        .build()?;
        let incoming = planned.plans.get_mut(generation).ok_or_else(missing)?;
        compose::keep_admitted_results(incoming, current);
        let (Some(live), Some(next)) =
            (current.services.get(target), incoming.services.get(target))
        else {
            return Err(missing());
        };
        let group = version.state.runs[generation]
            .plan_path
            .with_file_name(target);
        let mut change = compose::Recreation::between(live, next, member, &group)?;
        change.waiting.extend(
            conflicts::changed_inputs(current, incoming)
                .into_iter()
                .filter(|label| !COMPARED_BY_MEMBER.contains(label))
                .map(str::to_owned),
        );
        if depends_on(&version.state, generation) != selected.nodes[target].depends_on {
            change.waiting.insert("target dependencies".into());
        }
        if change.waiting.is_empty() {
            change.applied = Some(own_fingerprint(incoming)?);
        }
        Ok(change)
    }
}

/// The request as a recreation's own record keeps it. The rest of the environment
/// configured the member and the operation only runs Docker, so the record leaves those
/// values out, and the operation doesn't require the keys the project inherits.
pub(super) fn docker_only(recipe: &mut Recipe, input: &AdHoc) -> AdHoc {
    recipe.inherit_env = InheritEnv::default();
    let mut input = input.clone();
    input
        .environment
        .retain(|key, _| process::plan::BASELINE.contains(&key.as_str()));
    input
}

/// Whether the group started with Hub secrets for `member`, which the configuration
/// may no longer declare. Its secret sources are named `member/KEY`.
fn received_secrets(group: &Plan, member: &str) -> bool {
    group.secrets.as_ref().is_some_and(|secrets| {
        secrets
            .sources
            .keys()
            .filter_map(|destination| destination.split_once('/'))
            .any(|(recipient, _)| recipient == member)
    })
}

/// The targets a live generation was admitted to depend on.
fn depends_on(state: &Registry, generation: &str) -> BTreeMap<String, Condition> {
    let instances = &state.executions.instances;
    instances
        .get(generation)
        .into_iter()
        .flat_map(|instance| &instance.dependencies)
        .filter_map(|(id, condition)| Some((instances.get(id)?.target.clone(), *condition)))
        .collect()
}

/// The fingerprint of `incoming` for reusing the live group admitted with `admitted`,
/// whose files are in `group`. Recreated members move a group away from its admitted
/// configuration, so it matches only the configuration its members now have.
pub(super) fn reuse_fingerprint(
    admitted: &Plan,
    incoming: &Plan,
    group: &Path,
    dependencies: &BTreeMap<String, String>,
) -> Result<String> {
    let Some(members) = compose::Members::recreated(group)? else {
        return fingerprint(incoming, dependencies);
    };
    if !applied(&members, incoming)? {
        return process::digest(&("recreated members", fingerprint(incoming, dependencies)?));
    }
    // Secrets and dependencies aren't part of what recreation applied, so a change
    // in either still prevents reuse.
    let live = Plan {
        secrets: incoming.secrets.clone(),
        ..admitted.clone()
    };
    fingerprint(&live, dependencies)
}

/// Whether recreating `members` left the group with the whole configuration in `incoming`.
pub(super) fn applied(members: &compose::Members, incoming: &Plan) -> Result<bool> {
    Ok(members.applied() == Some(own_fingerprint(incoming)?.as_str()))
}

/// A target's own configuration, without its secrets and dependencies.
fn own_fingerprint(plan: &Plan) -> Result<String> {
    let plan = Plan {
        secrets: None,
        ..plan.clone()
    };
    fingerprint(&plan, &BTreeMap::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspaces::storage;
    use serde_json::{Value, json};

    #[test]
    fn a_recreated_group_is_reused_only_for_the_configuration_its_members_have() {
        let group = assert_fs::TempDir::new().unwrap();
        let checkout = storage::binding(group.path()).unwrap();
        let command = json!({
            "executable":process::plan::executable_receipt(Path::new("/usr/bin/true")).unwrap(),
            "arguments":[],"cwd":checkout,"environment":{},
        });
        let plan = |password: &str| -> Plan {
            serde_json::from_value(json!({
                "version":3,"root_id":"root","workspace_id":"workspace","generation_id":"generation",
                "checkout":checkout,"services":{"stack":{
                    "command":command,"job":false,"dependencies":{},"deadline_ms":1000,
                    "compose":{"engine":"engine","endpoint":"unix:///fixture","context":"fixture",
                        "directory":group.path(),"project":"owned","owner":"owner",
                        "generation":"generation","inputs":[],"volumes":{},
                        "model":{"services":{"exporter":{"environment":{"PASSWORD":password}}}}},
                }},
            }))
            .unwrap()
        };
        let (admitted, incoming) = (plan("first"), plan("second"));
        let dependencies = BTreeMap::from([("jobs".into(), "fingerprint".into())]);
        let reuse = |incoming: &Plan| {
            reuse_fingerprint(&admitted, incoming, group.path(), &dependencies).unwrap()
        };
        // What a refused run says is still different.
        let unapplied = |incoming: &Plan| {
            let members = compose::Members::recreated(group.path()).unwrap();
            conflicts::unapplied_inputs(&admitted, incoming, members.as_ref())
        };
        let live = fingerprint(&admitted, &dependencies).unwrap();
        assert_eq!(reuse(&admitted), live);
        assert_ne!(reuse(&incoming), live);
        assert_eq!(unapplied(&incoming), [conflicts::COMPOSE_MODEL]);

        let replacement = json!({"id":"new","name":"owned-exporter-1","created":"now","labels":{}});
        let record = |applied: Option<String>, container: &Value| {
            let members = json!({"applied":applied,"recreated":{"exporter":{
                "spec":{},"inputs":[],"retired":{},"container":container}}});
            storage::atomic(
                &group.path().join("members.json"),
                members.to_string().as_bytes(),
            )
            .unwrap();
        };
        let applied = own_fingerprint(&incoming).unwrap();
        record(Some(applied.clone()), &replacement);
        assert_eq!(reuse(&incoming), live);
        assert_ne!(reuse(&admitted), live);
        assert_eq!(unapplied(&incoming), [""; 0]);
        assert_eq!(unapplied(&admitted), ["recreated Compose members"]);

        // Without its new container, or while another change waits, no
        // configuration matches the group.
        for (applied, container) in [(Some(applied), &Value::Null), (None, &replacement)] {
            record(applied, container);
            assert_ne!(reuse(&incoming), live);
            assert_ne!(reuse(&admitted), live);
            assert_eq!(unapplied(&incoming), [conflicts::COMPOSE_MODEL]);
        }
    }

    #[test]
    fn a_recreations_own_record_needs_no_project_environment() {
        let mut recipe: Recipe =
            serde_json::from_value(json!({"version":2,"inherit_env":["DATABASE_URL"]})).unwrap();
        let input = AdHoc {
            codex_hook_review: false,
            agent_kind: None,
            secret_profile: None,
            compose: None,
            workspace: "acme".into(),
            request_id: "request".into(),
            kind: "exec".into(),
            argv: Vec::new(),
            cwd: None,
            timeout_ms: None,
            execution: None,
            environment: BTreeMap::from([
                ("PATH".into(), "/usr/bin".into()),
                ("DATABASE_URL".into(), "private".into()),
            ]),
            terminal: None,
            config: None,
        };
        let kept = docker_only(&mut recipe, &input).environment;
        assert_eq!(kept.into_keys().collect::<Vec<_>>(), ["PATH"]);
        assert!(recipe.inherit_env.is_empty());
    }

    #[test]
    fn a_removed_secret_declaration_does_not_hide_what_a_member_received() {
        let identity = json!({"device":1,"inode":1});
        let group = |sources: Value| -> Plan {
            serde_json::from_value(json!({
                "version":3,"root_id":"root","workspace_id":"workspace","generation_id":"generation",
                "checkout":{"path":"/checkout"},"services":{},
                "secrets":{"name":"input-1","identity":identity,"project_identity":identity,
                    "digest":"digest","authority":"authority","sources":sources},
            }))
            .unwrap()
        };
        let delivered = group(json!({"exporter/TOKEN":"env","api/file/settings/KEY":"env"}));
        assert!(received_secrets(&delivered, "exporter"));
        assert!(received_secrets(&delivered, "api"));
        assert!(!received_secrets(&delivered, "database"));
        assert!(!received_secrets(&group(json!({"TOKEN":"env"})), "TOKEN"));
    }
}
