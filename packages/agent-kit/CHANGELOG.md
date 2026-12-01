# Changelog

## Unreleased

- Setup records the tools it offered with each saved approval selection: Hub
  and Box definitions gain an `# Offered without approval:` comment and Claude
  ownership records gain a `tools` list. Repeat setup keeps the tools a user
  left unapproved and gives tools added to the catalog since their default
  approval, in a reviewed change. An unapproved tool that leaves the catalog
  stays recorded, never approved, so it stays unapproved if it returns. Hub
  and Box definitions and Claude selections saved before this release keep
  every unapproved tool and their saved shape until the user chooses approvals
  again with `--tool-permissions` or `--reset-tool-permissions`. Codex entries
  already named every offered tool, so a saved Codex selection approves tools
  added since by default after review.
- Setup adopts an unowned Hub or Box definition that exactly matches what an
  earlier release generated, keeping its shape.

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
