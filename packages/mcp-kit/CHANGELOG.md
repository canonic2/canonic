# Changelog

## Unreleased

- Send replies that finish while the stdio output, an observer or a handler
  callback blocks. The stdio and HTTP drivers could miss them and wait until
  the next input or deadline.

## 0.30.0

- Relay elicitation questions from another process and withdraw pending stdio prompts when the source disconnects or no longer needs an answer.
- Publish, verify, and retain immutable executable images for compatible worker replacement.
- Update SHA-256 and schema validation dependencies, and use Process Kit 0.10 for the optional `worker-process` feature.

## 0.29.0

- First crates.io release of the MCP server library, with a protocol session
  core, stdio and Streamable HTTP drivers, and optional worker processes.
