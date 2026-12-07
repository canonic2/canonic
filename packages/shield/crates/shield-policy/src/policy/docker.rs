//! Reviewed Docker pack identities and the capability required by execution trust.

use super::model::PackDocument;

pub(super) const TRUSTED_EXEC_CAPABILITY: &str = "docker-context-exec-trust-v1";

pub(crate) enum ReviewedArtifact {
    Checked,
    TrustedExec,
}

/// Classify exact reviewed artifact bytes. Both classes support checked reads.
pub(crate) fn reviewed_artifact(digest: &str) -> Option<ReviewedArtifact> {
    Some(match digest {
        // 0.1.0
        "62e6739e83df2cfcdbca8fc353e1efee75ff72b339b92787964d627ae8a2a230" => {
            ReviewedArtifact::Checked
        }
        // 0.2.0 and 0.2.1
        "23f879d9d2342f0fc39b6732ffd5570cb648d38c9728218024c4ef556a1d0c4a"
        | "f7f1d3033ef5047f7076881778ea26a6b5ff779f9ea0dbe89c680e592b2a0dbf" => {
            ReviewedArtifact::TrustedExec
        }
        _ => return None,
    })
}

pub(super) fn required_capability(pack: &PackDocument) -> Option<&'static str> {
    (pack.id == "canonic/docker" && pack.variables.contains_key("docker_trusted_exec_contexts"))
        .then_some(TRUSTED_EXEC_CAPABILITY)
}
