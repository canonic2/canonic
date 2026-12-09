//! Policy preparation, request-scoped observations and evaluation.

/// Whether this build includes the isolated application test fixtures.
pub const TEST_SUPPORT: bool = cfg!(feature = "test-support");

pub mod agent_message;
pub mod configuration;
pub mod docker;
pub mod effects;
pub mod evidence;
mod git_file;
mod graphql;
pub mod http_client;
pub mod hub_workspace;
pub mod layout;
pub mod location;
pub mod mcp_connections;
pub mod policy;
pub mod policy_files;
pub mod proposal_draft;
pub mod shell;

use shield_json as json;
#[cfg(test)]
use shield_test_support as test_support;
