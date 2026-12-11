//! The catalog's surfaces, their registration files and capability claims.
//! Documented claims cite the vendor page they come from, retrieved on the
//! date shown; research notes live in the repository's `docs/agents/` pages.

use super::{Evidence, Feature, File, Format, Scope, Support, Surface, VersionRequirement};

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

const fn json(path: &'static str, key: &'static str) -> File {
    File {
        path,
        key,
        format: Format::Json,
    }
}

const MCP_SERVERS: &str = "mcpServers";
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

/// Every known coding-agent surface, including those Hub cannot configure
/// automatically, with the reason.
pub(crate) const SURFACES: &[Surface] = &[
    Surface {
        id: "claude",
        name: "Claude Code",
        executables: &["claude"],
        project: Ok(json(".mcp.json", MCP_SERVERS)),
        user: Ok(json(".claude.json", MCP_SERVERS)),
        shares_project_file_with: &["copilot-cli"],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "codex",
        name: "Codex",
        executables: &["codex"],
        project: Ok(File {
            path: ".codex/config.toml",
            key: "mcp_servers",
            format: Format::Toml,
        }),
        user: Ok(File {
            path: ".codex/config.toml",
            key: "mcp_servers",
            format: Format::Toml,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "copilot-vscode",
        name: "GitHub Copilot in VS Code",
        executables: &[],
        project: Ok(File {
            path: ".vscode/mcp.json",
            key: "servers",
            format: Format::Jsonc,
        }),
        user: Err(
            "Select the VS Code profile's MCP configuration manually; automatic user scope is unavailable",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "copilot-cli",
        name: "GitHub Copilot CLI",
        // Also names an unrelated infrastructure CLI.
        executables: &[],
        project: Ok(json(".mcp.json", MCP_SERVERS)),
        user: Ok(json(".copilot/mcp-config.json", MCP_SERVERS)),
        shares_project_file_with: &["claude"],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "cursor",
        name: "Cursor",
        executables: &[],
        project: Ok(json(".cursor/mcp.json", MCP_SERVERS)),
        user: Ok(json(".cursor/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "gemini",
        name: "Gemini CLI",
        executables: &["gemini"],
        project: Ok(json(".gemini/settings.json", MCP_SERVERS)),
        user: Ok(json(".gemini/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(GEMINI)),
            (Feature::StdioCwd, documented!(GEMINI)),
            (Feature::StdioEnv, documented!(GEMINI)),
            (Feature::EnvReference, documented!(GEMINI)),
            (Feature::Http, documented!(GEMINI)),
            (Feature::HttpHeaders, documented!(GEMINI)),
            (Feature::NativeOAuth, documented!(GEMINI)),
            (Feature::Hooks, GOOGLE_HOOKS),
        ],
    },
    Surface {
        id: "agy",
        name: "Antigravity CLI",
        executables: &["agy"],
        project: Ok(json(".agents/mcp_config.json", MCP_SERVERS)),
        user: Ok(json(".gemini/config/mcp_config.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(AGY)),
            (Feature::StdioEnv, documented!(AGY)),
            (Feature::Http, documented!(AGY)),
            (Feature::Hooks, GOOGLE_HOOKS),
        ],
    },
    Surface {
        id: "kilo",
        name: "Kilo Code",
        executables: &[],
        project: Ok(File {
            path: ".kilo/kilo.jsonc",
            key: "mcp",
            format: Format::Jsonc,
        }),
        user: Ok(File {
            path: ".config/kilo/kilo.jsonc",
            key: "mcp",
            format: Format::Jsonc,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(KILO)),
            (Feature::StdioCwd, IMPLEMENTED),
            (Feature::StdioEnv, documented!(KILO)),
            (Feature::EnvReference, documented!(KILO)),
            (Feature::Http, documented!(KILO)),
            (Feature::HttpHeaders, documented!(KILO)),
            (Feature::NativeOAuth, documented!(KILO_SCHEMA)),
        ],
    },
    Surface {
        id: "kiro",
        name: "Kiro",
        executables: &[],
        project: Ok(json(".kiro/settings/mcp.json", MCP_SERVERS)),
        user: Ok(json(".kiro/settings/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(KIRO)),
            (Feature::StdioEnv, documented!(KIRO)),
            (Feature::EnvReference, documented!(KIRO)),
            (Feature::Http, documented!(KIRO)),
            (Feature::HttpHeaders, documented!(KIRO)),
            (Feature::NativeOAuth, documented!(KIRO)),
        ],
    },
    Surface {
        id: "kimi",
        name: "Kimi Code",
        executables: &["kimi"],
        project: Ok(json(".kimi-code/mcp.json", MCP_SERVERS)),
        user: Ok(json(".kimi-code/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(KIMI)),
            (Feature::StdioCwd, documented!(KIMI)),
            (Feature::StdioEnv, documented!(KIMI)),
            (Feature::Http, documented!(KIMI)),
            (Feature::HttpHeaders, documented!(KIMI)),
        ],
    },
    Surface {
        id: "opencode",
        name: "OpenCode",
        executables: &["opencode"],
        project: Ok(json("opencode.json", "mcp")),
        user: Ok(json(".config/opencode/opencode.json", "mcp")),
        shares_project_file_with: &[],
        version_requirement: Some(VersionRequirement {
            scope: None,
            reason: "Select opencode explicitly for OpenCode 1.x. OpenCode 2.x uses mcp.servers and must be configured manually.",
        }),
        // The version 1 schema; version 2 moves servers under `mcp.servers`.
        capabilities: &[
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
    },
    Surface {
        id: "qwen",
        name: "Qwen Code",
        executables: &["qwen"],
        project: Ok(json(".qwen/settings.json", MCP_SERVERS)),
        user: Ok(json(".qwen/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(QWEN)),
            (Feature::StdioCwd, documented!(QWEN)),
            (Feature::StdioEnv, documented!(QWEN)),
            (Feature::EnvReference, documented!(QWEN)),
            (Feature::Http, documented!(QWEN)),
            (Feature::HttpHeaders, documented!(QWEN)),
            (Feature::NativeOAuth, documented!(QWEN)),
        ],
    },
    Surface {
        id: "amp",
        name: "Amp",
        executables: &["amp"],
        project: Ok(json(".amp/settings.json", "amp.mcpServers")),
        user: Ok(json(".amp/settings.json", "amp.mcpServers")),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
            (Feature::Stdio, documented!(AMP)),
            (Feature::StdioEnv, documented!(AMP)),
            (Feature::EnvReference, documented!(AMP)),
            (Feature::Http, documented!(AMP)),
            (Feature::HttpHeaders, documented!(AMP)),
        ],
    },
    Surface {
        id: "droid",
        name: "Factory Droid",
        executables: &["droid"],
        project: Ok(json(".factory/mcp.json", MCP_SERVERS)),
        user: Ok(json(".factory/mcp.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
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
    },
    Surface {
        id: "windsurf",
        name: "Windsurf",
        executables: &[],
        project: Err(
            "Windsurf/Devin project MCP registration is unverified; user scope must be selected explicitly",
        ),
        user: Ok(json(".config/devin/mcp_config.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[(Feature::Stdio, documented!(CASCADE))],
    },
    Surface {
        id: "cline",
        name: "Cline",
        executables: &[],
        project: Err(
            "cline: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Err(
            "cline: automatic registration for this scope is unverified; configure this host manually",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[],
    },
    Surface {
        id: "cline-cli",
        name: "Cline CLI",
        executables: &["cline"],
        project: Err(
            "cline-cli: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Ok(json(
            ".cline/data/settings/cline_mcp_settings.json",
            MCP_SERVERS,
        )),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[(Feature::Stdio, documented!(CLINE))],
    },
    Surface {
        id: "augment",
        name: "Augment",
        executables: &[],
        project: Err(
            "augment: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Err(
            "augment: automatic registration for this scope is unverified; configure this host manually",
        ),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[],
    },
    Surface {
        id: "augment-cli",
        name: "Augment CLI",
        executables: &["auggie"],
        // Auggie 1.x; earlier releases document only the user file.
        project: Ok(json(".augment/settings.json", MCP_SERVERS)),
        user: Ok(json(".augment/settings.json", MCP_SERVERS)),
        shares_project_file_with: &[],
        version_requirement: Some(VersionRequirement {
            scope: Some(Scope::Project),
            reason: "Select augment-cli explicitly for Auggie 1.x prerelease at project scope. For Auggie 0.x, use user scope.",
        }),
        capabilities: &[
            (Feature::Stdio, documented!(AUGGIE)),
            (Feature::StdioEnv, documented!(AUGGIE)),
            (Feature::EnvReference, documented!(AUGGIE)),
            (Feature::Http, documented!(AUGGIE)),
            (Feature::HttpHeaders, documented!(AUGGIE)),
        ],
    },
    Surface {
        id: "goose",
        name: "Goose",
        // Also names an unrelated database migration CLI.
        executables: &[],
        project: Err(
            "goose: automatic registration for this scope is unverified; configure this host manually",
        ),
        user: Ok(File {
            path: ".config/goose/config.yaml",
            key: "extensions",
            format: Format::Yaml,
        }),
        shares_project_file_with: &[],
        version_requirement: None,
        capabilities: &[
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
    },
];
