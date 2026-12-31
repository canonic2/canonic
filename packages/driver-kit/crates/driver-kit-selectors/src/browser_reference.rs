//! Browser identity data; authorization requires a live resource table.
use serde::{Deserialize, Serialize};
use uuid::Uuid;
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Reference {
    pub connection_id: Uuid,
    pub id: Uuid,
    pub generation: Uuid,
}
pub const MAX_RESOURCES: usize = 256;
