# Connection Kit changelog

## 0.1.0

- Use `canonic-connection-kit` or depend directly on
  `canonic-connection-kit-oauth` and `canonic-connection-kit-store`.
- Bind named accounts to specific endpoints, HTTP methods and MCP tools.
  Resolve the current credential when an authorized request runs.
- Support OAuth discovery, client registration, authorization code and
  device flows, refresh and revocation.
- Store credentials in memory or through the native adapters for macOS,
  Windows and Linux.
