//! Reviewed Docker pack identities and the capability required by execution trust.

use super::model::PackDocument;

pub(super) const TRUSTED_EXEC_CAPABILITY: &str = "docker-context-exec-trust-v1";

// SHA-256s of reviewed registry artifacts. Pack names and rule IDs alone
// cannot authorize execution trust.
const CHECKED_RUNTIME_0_1_0: &str =
    "62e6739e83df2cfcdbca8fc353e1efee75ff72b339b92787964d627ae8a2a230";
pub(crate) const TRUSTED_EXEC_ARTIFACT: &str =
    "23f879d9d2342f0fc39b6732ffd5570cb648d38c9728218024c4ef556a1d0c4a"; // 0.2.0
pub(crate) const CHECKED_RUNTIME_ARTIFACTS: [&str; 2] =
    [CHECKED_RUNTIME_0_1_0, TRUSTED_EXEC_ARTIFACT];

pub(super) fn required_capability(pack: &PackDocument) -> Option<&'static str> {
    (pack.id == "canonic/docker" && pack.variables.contains_key("docker_trusted_exec_contexts"))
        .then_some(TRUSTED_EXEC_CAPABILITY)
}
