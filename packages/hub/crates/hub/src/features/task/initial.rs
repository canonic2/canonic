//! The initial task is frozen with registration, before checkout effects.

use super::model::{Check, Document, Priority};
use crate::workspaces::{
    Result,
    model::{id, now},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, clap::Args)]
#[serde(default, deny_unknown_fields)]
pub struct Initial {
    /// The task's desired outcome.
    #[arg(long)]
    pub(crate) goal: Option<String>,
    /// Markdown context, scope, constraints and approach.
    #[arg(long)]
    pub(crate) description: Option<String>,
    #[arg(long,value_parser=["low","normal","high","urgent"])]
    pub(crate) priority: Option<String>,
    #[arg(long, value_delimiter = ',')]
    pub(crate) labels: Vec<String>,
    /// A task-level "done when" check; repeat for several.
    #[arg(long = "check")]
    pub(crate) checks: Vec<String>,
    /// Read the goal from a UTF-8 file.
    #[arg(long, conflicts_with = "goal")]
    #[serde(skip)]
    pub(crate) goal_file: Option<PathBuf>,
    /// Read the description from a UTF-8 file.
    #[arg(long, conflicts_with = "description")]
    #[serde(skip)]
    pub(crate) description_file: Option<PathBuf>,
}

impl Initial {
    pub(crate) fn normalized(&self) -> Result<Option<Self>> {
        let mut initial = self.clone();
        if let Some(file) = initial.goal_file.take() {
            initial.goal = Some(super::api::file_text(&file)?);
        }
        if let Some(file) = initial.description_file.take() {
            initial.description = Some(super::api::file_text(&file)?);
        }
        initial.document("")?;
        Ok((initial != Self::default()).then_some(initial))
    }

    pub(crate) fn document(&self, workspace_id: &str) -> Result<Document> {
        let mut doc = Document {
            workspace_id: workspace_id.into(),
            goal: self.goal.clone(),
            description: self.description.clone().unwrap_or_default(),
            labels: self.labels.clone(),
            priority: self.priority.as_ref().map_or(Ok(Priority::Normal), |p| {
                super::records::decode(serde_json::json!(p))
            })?,
            revision: 1,
            ..Document::default()
        };
        for text in &self.checks {
            doc.checks.push(Check {
                id: id()?,
                text: text.clone(),
                created_at: now(),
                updated_at: now(),
                updated_revision: 1,
                ..Check::default()
            });
        }
        super::validation::validate(&doc)?;
        Ok(doc)
    }
}
