# Changelog

## 0.8.0

- Added `Options::tool_permissions` and the `--tool-permissions` flag to open
  the permissions picker. Callers that initialize every field of `Options`
  must supply the new field. Set it to `false` for ordinary setup.
- Repeat setup preserves each agent's saved approvals and can verify or repair
  an exact owned registration without prompting. Material changes and removal
  still follow the consumer's confirmation policy.

## 0.7.0

- First crates.io release of the Rust library for registering MCP servers and
  managing the configuration entries an application owns.
- Review configuration changes before applying them, and repair or remove
  registrations while preserving unrelated agent settings.
