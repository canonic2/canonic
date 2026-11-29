//! List filtering uses compact task summaries and starts no resources.

use serde_json::Value;

#[derive(
    Debug, Clone, Default, PartialEq, Eq, clap::Args, serde::Serialize, serde::Deserialize,
)]
pub struct Filters {
    #[arg(long,value_parser=["planned","active","complete","cancelled"])]
    pub(crate) work_status: Option<String>,
    #[arg(long,value_parser=["low","normal","high","urgent"])]
    pub(crate) priority: Option<String>,
    #[arg(long = "label")]
    pub(crate) labels: Vec<String>,
    /// Select workspaces with steps waiting for prerequisites that are not done.
    #[arg(long,num_args=0..=1,default_missing_value="true")]
    pub(crate) obstructed: Option<bool>,
    #[arg(long)]
    pub(crate) runtime_state: Option<String>,
}

impl Filters {
    pub(crate) fn from_json(value: &Value) -> Self {
        Self {
            work_status: value["work_status"].as_str().map(str::to_owned),
            priority: value["priority"].as_str().map(str::to_owned),
            labels: value["labels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
            obstructed: value["obstructed"].as_bool(),
            runtime_state: value["runtime_state"].as_str().map(str::to_owned),
        }
    }
    pub(crate) fn matches(&self, workspace: &Value) -> bool {
        let work = &workspace["work"];
        self.work_status
            .as_ref()
            .is_none_or(|s| work["work_status"] == *s)
            && self
                .priority
                .as_ref()
                .is_none_or(|p| work["priority"] == *p)
            && self
                .runtime_state
                .as_ref()
                .is_none_or(|s| workspace["state"] == *s)
            && self.labels.iter().all(|label| {
                work["labels"]
                    .as_array()
                    .is_some_and(|labels| labels.iter().any(|l| l == label))
            })
            && self
                .obstructed
                .is_none_or(|wanted| (work["obstructed_steps"].as_u64().unwrap_or(0) > 0) == wanted)
    }
}
