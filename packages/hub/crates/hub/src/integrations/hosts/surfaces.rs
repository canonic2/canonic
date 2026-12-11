//! Hub's capability and evidence claims layered onto `canonic_agent_kit::SURFACES`.
//! Documented claims cite the vendor page they come from, retrieved on the
//! date shown; research notes live in the repository's `docs/agents/` pages.

use super::{Evidence, Feature, Support, Surface};

const IMPLEMENTED: Support = Support::Supported {
    evidence: &[Evidence::AdapterImplemented],
};

/// A claim documented by `$source` that Hub's encoder implements.
macro_rules! documented {
    ($source:expr) => {
        Support::Supported {
            evidence: &[
                Evidence::VendorDocumented {
                    source: $source,
                    retrieved: "2026-11-24",
                },
                Evidence::AdapterImplemented,
            ],
        }
    };
    ($source:expr, $test:expr) => {
        Support::Supported {
            evidence: &[
                Evidence::VendorDocumented {
                    source: $source,
                    retrieved: "2026-11-24",
                },
                Evidence::AdapterImplemented,
                Evidence::FixtureCovered { test: $test },
            ],
        }
    };
}

const fn str_eq(left: &str, right: &str) -> bool {
    let left = left.as_bytes();
    let right = right.as_bytes();
    if left.len() != right.len() {
        return false;
    }
    let mut index = 0;
    while index < left.len() {
        if left[index] != right[index] {
            return false;
        }
        index += 1;
    }
    true
}

const fn surface(id: &'static str, capabilities: &'static [(Feature, Support)]) -> Surface {
    let mut index = 0;
    while index < canonic_agent_kit::SURFACES.len() {
        let candidate = &canonic_agent_kit::SURFACES[index];
        if str_eq(candidate.id, id) {
            return Surface {
                surface: candidate,
                capabilities,
            };
        }
        index += 1;
    }
    panic!("unknown surface ID in Hub capability catalog")
}

const PUBLISHED: &str =
    "agent_config::publication::tests::remote_sources_publish_native_and_bridge_entries";

const HOOKS: &str =
    "agent_config::publication::tests::hooks_reach_each_agent_and_are_withdrawn_with_their_server";

const CLAUDE: &str = "https://code.claude.com/docs/en/mcp";
const CLAUDE_PERMISSIONS: &str = "https://code.claude.com/docs/en/permissions";
const CLAUDE_HOOKS: &str = "https://code.claude.com/docs/en/hooks";
const CODEX: &str = "https://learn.chatgpt.com/docs/extend/mcp.md?surface=cli";
const CODEX_HOOKS: &str = "https://learn.chatgpt.com/docs/hooks";
const VSCODE: &str = "https://code.visualstudio.com/docs/agents/reference/mcp-configuration";
const COPILOT_CLI: &str =
    "https://docs.github.com/en/copilot/how-tos/copilot-cli/customize-copilot/add-mcp-servers";
const CURSOR: &str = "https://cursor.com/docs/mcp";
const GEMINI: &str = "https://geminicli.com/docs/tools/mcp-server/";
const AGY: &str = "https://antigravity.google/docs/mcp/";
const GOOGLE_HOOKS: Support = Support::Supported {
    evidence: &[
        Evidence::AdapterImplemented,
        Evidence::FixtureCovered {
            test: "agent_config::publication::tests::google_hooks_preserve_native_shapes_ownership_and_permission_selection",
        },
    ],
};
const QWEN: &str = "https://qwenlm.github.io/qwen-code-docs/en/users/features/mcp/";
const KIRO: &str = "https://kiro.dev/docs/mcp/configuration/";
const KIMI: &str = "https://moonshotai.github.io/kimi-code/en/customization/mcp.html";
const OPENCODE: &str = "https://github.com/anomalyco/opencode/blob/dev/services/site/src/docs/v1/content/mcp-servers.mdx";
const OPENCODE_HOOKS: Support = Support::Supported {
    evidence: &[
        Evidence::AdapterImplemented,
        Evidence::FixtureCovered {
            test: "agent_config::publication::tests::opencode_v1_plugin_hooks_publish_adopt_and_withdraw",
        },
    ],
};
const KILO: &str = "https://kilo.ai/docs/automate/mcp/using-in-cli";
const KILO_SCHEMA: &str = "https://app.kilo.ai/config.json";
const AMP: &str = "https://ampcode.com/docs/customize/mcp";
const DROID: &str = "https://docs.factory.com/harness/mcp";
const CASCADE: &str = "https://docs.devin.ai/windsurf/plugins/cascade/mcp.md";
const CLINE: &str = "https://docs.cline.bot/mcp/mcp-overview.md";
const AUGGIE: &str = "https://docs.augmentcode.com/cli/integrations.md";
const GOOSE: &str = "https://github.com/aaif-goose/goose/blob/main/documentation/docs/getting-started/using-extensions.md";

/// What a person must still do or know after Hub writes this host's project
/// file, shown in the publication review.
pub(crate) fn project_note(id: &str) -> Option<&'static str> {
    match id {
        "claude" | "copilot-cli" => Some(
            "VS Code agent sessions also read .mcp.json. Copilot CLI prefers nearer files and chooses .mcp.json over .github/mcp.json at the same level.",
        ),
        "amp" => Some("Approve workspace MCP servers in Amp before running them"),
        _ => None,
    }
}

/// Every known coding-agent surface, layered with Hub's capability claims.
pub(crate) const SURFACES: &[Surface] = &[
    surface(
        "claude",
        &[
            (Feature::Stdio, documented!(CLAUDE)),
            (Feature::StdioEnv, documented!(CLAUDE)),
            (Feature::EnvReference, documented!(CLAUDE)),
            (Feature::Http, documented!(CLAUDE, PUBLISHED)),
            (Feature::HttpHeaders, documented!(CLAUDE)),
            (Feature::NativeOAuth, documented!(CLAUDE, PUBLISHED)),
            (Feature::ToolApproval, IMPLEMENTED),
            (Feature::ToolDeny, documented!(CLAUDE_PERMISSIONS)),
            (Feature::Hooks, documented!(CLAUDE_HOOKS, HOOKS)),
        ],
    ),
    surface(
        "codex",
        &[
            (Feature::Stdio, documented!(CODEX)),
            (Feature::StdioCwd, documented!(CODEX)),
            (Feature::StdioEnv, documented!(CODEX)),
            // `env_vars` forwards a variable under its own name only.
            (Feature::EnvReference, documented!(CODEX)),
            (Feature::Http, documented!(CODEX, PUBLISHED)),
            (Feature::HttpHeaders, documented!(CODEX)),
            (Feature::NativeOAuth, documented!(CODEX)),
            (Feature::ToolApproval, IMPLEMENTED),
            (Feature::ToolDeny, documented!(CODEX)),
            (Feature::ToolExposure, documented!(CODEX)),
            (Feature::Hooks, documented!(CODEX_HOOKS, HOOKS)),
        ],
    ),
    surface(
        "copilot-vscode",
        &[
            (Feature::Stdio, documented!(VSCODE)),
            (Feature::StdioCwd, documented!(VSCODE)),
            (Feature::StdioEnv, documented!(VSCODE)),
            (Feature::EnvReference, documented!(VSCODE)),
            (Feature::Http, documented!(VSCODE)),
            (Feature::HttpHeaders, documented!(VSCODE)),
            (
                Feature::NativeOAuth,
                Support::Unavailable {
                    reason: "VS Code documents oauth.clientId only; callback URL and port are not configurable",
                },
            ),
        ],
    ),
    surface(
        "copilot-cli",
        &[
            // The vendor example uses `type: local`; the shared file carries
            // Claude Code's `stdio`, which this surface is not documented to read.
            (Feature::Stdio, IMPLEMENTED),
            (Feature::Http, documented!(COPILOT_CLI)),
            (Feature::HttpHeaders, documented!(COPILOT_CLI)),
            (
                Feature::Hooks,
                Support::Supported {
                    evidence: &[
                        Evidence::AdapterImplemented,
                        Evidence::FixtureCovered {
                            test: "agent_config::publication::tests::copilot_hooks_publish_and_withdraw_in_project_and_user_scope",
                        },
                    ],
                },
            ),
        ],
    ),
    surface(
        "cursor",
        &[
            (Feature::Stdio, documented!(CURSOR)),
            (Feature::StdioEnv, documented!(CURSOR)),
            (Feature::EnvReference, documented!(CURSOR)),
            (Feature::Http, documented!(CURSOR)),
            (Feature::HttpHeaders, documented!(CURSOR)),
            (
                Feature::NativeOAuth,
                Support::Unavailable {
                    reason: "Cursor auth config has no configurable callback URL or port",
                },
            ),
        ],
    ),
    surface(
        "gemini",
        &[
            (Feature::Stdio, documented!(GEMINI)),
            (Feature::StdioCwd, documented!(GEMINI)),
            (Feature::StdioEnv, documented!(GEMINI)),
            (Feature::EnvReference, documented!(GEMINI)),
            (Feature::Http, documented!(GEMINI)),
            (Feature::HttpHeaders, documented!(GEMINI)),
            (Feature::NativeOAuth, documented!(GEMINI)),
            (Feature::Hooks, GOOGLE_HOOKS),
        ],
    ),
    surface(
        "agy",
        &[
            (Feature::Stdio, documented!(AGY)),
            (Feature::StdioEnv, documented!(AGY)),
            (Feature::Http, documented!(AGY)),
            (Feature::Hooks, GOOGLE_HOOKS),
        ],
    ),
    surface(
        "kilo",
        &[
            (Feature::Stdio, documented!(KILO)),
            (Feature::StdioCwd, IMPLEMENTED),
            (Feature::StdioEnv, documented!(KILO)),
            (Feature::EnvReference, documented!(KILO)),
            (Feature::Http, documented!(KILO)),
            (Feature::HttpHeaders, documented!(KILO)),
            (Feature::NativeOAuth, documented!(KILO_SCHEMA)),
        ],
    ),
    surface(
        "kiro",
        &[
            (Feature::Stdio, documented!(KIRO)),
            (Feature::StdioEnv, documented!(KIRO)),
            (Feature::EnvReference, documented!(KIRO)),
            (Feature::Http, documented!(KIRO)),
            (Feature::HttpHeaders, documented!(KIRO)),
            (Feature::NativeOAuth, documented!(KIRO)),
        ],
    ),
    surface(
        "kimi",
        &[
            (Feature::Stdio, documented!(KIMI)),
            (Feature::StdioCwd, documented!(KIMI)),
            (Feature::StdioEnv, documented!(KIMI)),
            (Feature::Http, documented!(KIMI)),
            (Feature::HttpHeaders, documented!(KIMI)),
        ],
    ),
    surface(
        "opencode",
        // The version 1 schema; version 2 moves servers under `mcp.servers`.
        &[
            (Feature::Stdio, documented!(OPENCODE)),
            (Feature::StdioCwd, documented!(OPENCODE)),
            (Feature::StdioEnv, documented!(OPENCODE)),
            (Feature::EnvReference, documented!(OPENCODE)),
            (Feature::Http, documented!(OPENCODE)),
            (Feature::HttpHeaders, documented!(OPENCODE)),
            (
                Feature::NativeOAuth,
                Support::Unavailable {
                    reason: "OpenCode 1.x oauth config has no callback URL or port; those require OpenCode 2.x",
                },
            ),
            (Feature::Hooks, OPENCODE_HOOKS),
        ],
    ),
    surface(
        "qwen",
        &[
            (Feature::Stdio, documented!(QWEN)),
            (Feature::StdioCwd, documented!(QWEN)),
            (Feature::StdioEnv, documented!(QWEN)),
            (Feature::EnvReference, documented!(QWEN)),
            (Feature::Http, documented!(QWEN)),
            (Feature::HttpHeaders, documented!(QWEN)),
            (Feature::NativeOAuth, documented!(QWEN)),
        ],
    ),
    surface(
        "amp",
        &[
            (Feature::Stdio, documented!(AMP)),
            (Feature::StdioEnv, documented!(AMP)),
            (Feature::EnvReference, documented!(AMP)),
            (Feature::Http, documented!(AMP)),
            (Feature::HttpHeaders, documented!(AMP)),
        ],
    ),
    surface(
        "droid",
        &[
            (Feature::Stdio, documented!(DROID)),
            (Feature::StdioEnv, documented!(DROID)),
            (Feature::EnvReference, documented!(DROID)),
            (Feature::Http, documented!(DROID)),
            (Feature::HttpHeaders, documented!(DROID)),
            (
                Feature::NativeOAuth,
                Support::Unavailable {
                    reason: "Factory Droid requires authorizationServerIssuer alongside oauth.clientId",
                },
            ),
        ],
    ),
    surface("windsurf", &[(Feature::Stdio, documented!(CASCADE))]),
    surface("cline", &[]),
    surface("cline-cli", &[(Feature::Stdio, documented!(CLINE))]),
    surface("augment", &[]),
    surface(
        "augment-cli",
        &[
            (Feature::Stdio, documented!(AUGGIE)),
            (Feature::StdioEnv, documented!(AUGGIE)),
            (Feature::EnvReference, documented!(AUGGIE)),
            (Feature::Http, documented!(AUGGIE)),
            (Feature::HttpHeaders, documented!(AUGGIE)),
        ],
    ),
    surface(
        "goose",
        &[
            (Feature::Stdio, documented!(GOOSE)),
            (
                Feature::Http,
                Support::Unavailable {
                    reason: "Hub has no Goose streamable_http adapter yet",
                },
            ),
            (
                Feature::NativeOAuth,
                Support::Unavailable {
                    reason: "Goose config.yaml documents client_id only; OAuth callback URL is not configurable and callback port uses GOOSE_OAUTH_CALLBACK_PORT",
                },
            ),
        ],
    ),
];
