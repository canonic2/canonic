# Driver Kit changelog

## 0.3.0

- **Breaking:** Browser backends implement typed startup, submission, receipt polling and dialog handling, and pages use generation-scoped references. Device backends implement connection, installation, observation, capture, validation and action methods. See the [host guide](docs/README.md).
- **Breaking:** The optional `mcp` feature requires MCP Kit 0.38.
- Share page and native input validation, browser transfers, device inspection, media, network control and diagnostic operations across hosts.
- Refuse inconclusive absence and truncated selections. Validate replacement support before focus changes and allow a fresh query after focus.

## 0.2.0

- **Breaking:** the optional `mcp` feature requires MCP Kit 0.37. Its `From<canonic_mcp_kit::page::Error>` conversion for `Error` uses MCP Kit's pagination error type, so callers enabling `mcp` must depend on MCP Kit 0.37 as well.

## 0.1.0

- Use `canonic-driver-kit` or depend directly on
  `canonic-driver-kit-core`, `canonic-driver-kit-browser` and `canonic-driver-kit-device`.
- Manage browser pages, popups and mobile apps through host-supplied
  backends. Track which connections each run owns during cleanup.
- Decode structured operations, resolve selectors and check display and
  element references against current observations.
- Distinguish refused input from an uncertain outcome so callers can
  avoid repeating actions. Enable `mcp` to convert driver errors to MCP errors.
