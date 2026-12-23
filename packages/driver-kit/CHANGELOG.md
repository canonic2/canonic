# Driver Kit changelog

## 0.1.0

- Manage browser pages, popups and mobile apps through host-supplied
  backends. Track which connections each run owns during cleanup.
- Decode structured operations, resolve selectors and check display and
  element references against current observations.
- Distinguish refused input from an uncertain outcome so callers can
  avoid repeating actions. Enable `mcp` to convert driver errors to MCP errors.
