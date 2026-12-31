//! Evidence shared by the host adapters.
use crate::hosts::{Evidence, Support};

pub(super) const IMPLEMENTED: Support = Support::Supported {
    evidence: &[Evidence::AdapterImplemented],
};

/// A claim documented by `$source` that the encoder implements.
macro_rules! documented {
    ($source:expr) => {
        $crate::hosts::Support::Supported {
            evidence: &[
                $crate::hosts::Evidence::VendorDocumented {
                    source: $source,
                    retrieved: "2026-11-24",
                },
                $crate::hosts::Evidence::AdapterImplemented,
            ],
        }
    };
    ($source:expr, $test:expr) => {
        $crate::hosts::Support::Supported {
            evidence: &[
                $crate::hosts::Evidence::VendorDocumented {
                    source: $source,
                    retrieved: "2026-11-24",
                },
                $crate::hosts::Evidence::AdapterImplemented,
                $crate::hosts::Evidence::FixtureCovered { test: $test },
            ],
        }
    };
}
pub(super) use documented;

pub(super) const PUBLISHED: &str =
    "agent_config::publication::tests::remote_sources_publish_native_and_bridge_entries";
pub(super) const HOOKS: &str =
    "agent_config::publication::tests::hooks_reach_each_agent_and_are_withdrawn_with_their_server";
pub(super) const GOOGLE_HOOKS: Support = Support::Supported {
    evidence: &[
        Evidence::AdapterImplemented,
        Evidence::FixtureCovered {
            test: "agent_config::publication::tests::google_hooks_preserve_native_shapes_ownership_and_permission_selection",
        },
    ],
};

pub(super) const SHARED_MCP_NOTE: &str = "VS Code agent sessions also read .mcp.json. Copilot CLI prefers nearer files and chooses .mcp.json over .github/mcp.json at the same level.";
