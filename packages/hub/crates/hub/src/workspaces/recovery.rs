//! Read-only plan of the unsettled records automatic reconciliation settles,
//! in dependency order; diagnostics show the same steps.

#[cfg(unix)]
use super::model::Error;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) fn step(workspace: &str, operation: &str, generation: &str) -> Value {
    json!({"workspace_id":workspace,"operation":operation,"generation":generation,"depends_on":[]})
}

/// The diagnostic view of [`steps`]: the first 64 with the total. Inspection
/// never resumes or signals anything.
pub(crate) fn plan(pending: &Value, workspace: Option<&str>) -> Value {
    let mut steps = steps(pending, workspace);
    let total = steps.len();
    steps.truncate(64);
    json!({"steps":steps,"step_count":total,"truncated":total > 64})
}

/// Every step, in dependency order: runtime generations precede their
/// execution coordinator, and a closure follows its workspace's other steps.
/// Reconciliation runs all of them, so records ordered after blocked ones are
/// still attempted and no dependency falls outside the planned set.
pub(crate) fn steps(pending: &Value, workspace: Option<&str>) -> Vec<Value> {
    let selected = |value: &Value| workspace.is_none_or(|id| value["workspace_id"] == id);
    let mut steps = BTreeMap::new();
    for operation in pending["operations"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| selected(v))
    {
        if let (Some(id), Some(generation), Some(workspace)) = (
            operation["id"].as_str(),
            operation["generation_id"].as_str(),
            operation["workspace_id"].as_str(),
        ) {
            steps.insert(
                (id.to_owned(), generation.to_owned()),
                step(workspace, id, generation),
            );
        }
    }
    for run in pending["runtimes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| selected(v))
    {
        if let (Some(id), Some(operation), Some(workspace)) = (
            run["id"].as_str(),
            run["operation_id"].as_str(),
            run["workspace_id"].as_str(),
        ) {
            // Start/stop records can name the same runtime generation. Its
            // current operation owns the step; stale aliases are dropped.
            steps.retain(|(_, generation), _| generation != id);
            steps.insert(
                (operation.to_owned(), id.to_owned()),
                step(workspace, operation, id),
            );
        }
    }
    for execution in pending["executions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| selected(v))
    {
        let Some(id) = execution["id"].as_str() else {
            continue;
        };
        let Some(workspace) = execution["workspace_id"].as_str() else {
            continue;
        };
        // The coordinator settles by execution ID, not by the distinct
        // operation ID whose generation names it. Keep one canonical step.
        steps.retain(|(_, generation), _| generation != id);
        let dependencies: Vec<_> = steps
            .values()
            .filter(|step| {
                execution["nodes"]
                    .as_array()
                    .is_some_and(|nodes| nodes.contains(&step["generation"]))
                    || execution["service_references"]
                        .as_array()
                        .is_some_and(|nodes| nodes.contains(&step["generation"]))
            })
            .map(|step| step["generation"].clone())
            .collect();
        let coordinator = steps
            .entry((id.to_owned(), id.to_owned()))
            .or_insert_with(|| step(workspace, id, id));
        coordinator["depends_on"] = json!(dependencies);
    }
    for close in pending["closures"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|close| selected(close))
    {
        if let (Some(id), Some(workspace)) = (close["id"].as_str(), close["workspace_id"].as_str())
        {
            let mut closing = step(workspace, id, id);
            closing["depends_on"] = json!(
                steps
                    .values()
                    .filter(|step| step["workspace_id"] == workspace)
                    .map(|step| step["generation"].clone())
                    .collect::<Vec<_>>()
            );
            steps.insert((id.into(), id.into()), closing);
        }
    }
    let mut steps: Vec<_> = steps.into_values().collect();
    steps.sort_by_key(|step| !step["depends_on"].as_array().is_none_or(Vec::is_empty));
    steps
}

/// An execution whose generations are still settling: reconciliation retries
/// it once they stop.
#[cfg(unix)]
pub(crate) fn generations_pending(plan: Value) -> Error {
    let mut error = Error::new(
        "generations_pending",
        "the execution's generations are still settling; it settles after them",
    );
    error.context.insert("plan".into(), plan);
    error
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_orders_dependencies_and_filters_workspaces() {
        let pending = json!({"operations":[
            {"id":"execution-operation","generation_id":"aaa","workspace_id":"workspace"},
            {"id":"old","generation_id":"zzz","workspace_id":"workspace"},
            {"id":"other","generation_id":"other","workspace_id":"neighbor"}],
            "runtimes":[{"id":"zzz","operation_id":"runtime-operation","workspace_id":"workspace"}],
            "executions":[{"id":"aaa","nodes":["zzz"],"workspace_id":"workspace"}]});
        let plan = plan(&pending, Some("workspace"));
        assert_eq!(plan["step_count"], 2);
        assert_eq!(plan["steps"].as_array().unwrap().len(), 2);
        assert_eq!(plan["steps"][0]["operation"], "runtime-operation");
        assert_eq!(plan["steps"][0]["generation"], "zzz");
        assert_eq!(plan["steps"][1]["operation"], "aaa");
        assert_eq!(plan["steps"][1]["generation"], "aaa");
        assert_eq!(plan["steps"][1]["depends_on"], json!(["zzz"]));
        assert!(plan["steps"][0].get("command").is_none());
    }

    #[test]
    fn reconciliation_steps_reach_records_ordered_after_64_others() {
        // Blocked records sort first; the recoverable one and the execution
        // that waits on it come after them.
        let mut operations: Vec<Value> = (0..70)
            .map(|index| json!({"id":format!("blocked-{index:02}"),"generation_id":format!("g-{index:02}"),"workspace_id":"workspace"}))
            .collect();
        operations.push(
            json!({"id":"zz-recoverable","generation_id":"zz-node","workspace_id":"workspace"}),
        );
        let pending = json!({"operations":operations,
            "executions":[{"id":"zz-execution","nodes":["zz-node"],"workspace_id":"workspace"}]});
        let steps = steps(&pending, None);
        assert_eq!(steps.len(), 72);
        assert!(
            steps
                .iter()
                .any(|step| step["operation"] == "zz-recoverable")
        );
        let execution = steps
            .iter()
            .position(|step| step["operation"] == "zz-execution")
            .unwrap();
        let node = steps
            .iter()
            .position(|step| step["generation"] == "zz-node")
            .unwrap();
        assert!(node < execution, "the dependency precedes its execution");
        // Diagnostics still show a bounded plan with the total.
        let plan = plan(&pending, None);
        assert_eq!(plan["steps"].as_array().unwrap().len(), 64);
        assert_eq!(plan["step_count"], 72);
        assert_eq!(plan["truncated"], true);
    }

    #[test]
    fn a_pending_execution_and_its_distinct_operation_are_one_step() {
        let pending = json!({"operations":[
            {"id":"operation","generation_id":"execution","workspace_id":"workspace"}],
            "executions":[{"id":"execution","nodes":[],"workspace_id":"workspace"}]});
        let plan = plan(&pending, Some("workspace"));
        assert_eq!(plan["step_count"], 1);
        assert_eq!(plan["steps"].as_array().unwrap().len(), 1);
        assert_eq!(plan["steps"][0]["depends_on"], json!([]));
        assert_eq!(plan["steps"][0]["operation"], "execution");
        assert_eq!(plan["steps"][0]["generation"], "execution");
        assert_eq!(plan["truncated"], false);
    }
}
