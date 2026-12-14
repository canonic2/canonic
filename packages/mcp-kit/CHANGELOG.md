# Changelog

## 0.30.1

- Send completed replies as soon as blocked output, observers or handler callbacks resume. The stdio and HTTP drivers could previously wait for new input or a deadline.
- Update the quick start and guides to show how to install MCP Kit from crates.io.
- Include the development guide linked from the README in the crate.
- Require Process Kit 0.10.3 or later in the 0.10 series for the optional `worker-process` feature.

## 0.30.0

- Relay elicitation questions from another process and withdraw pending stdio prompts when the source disconnects or no longer needs an answer.
- Publish, verify, and retain immutable executable images for compatible worker replacement.
- Update SHA-256 and schema validation dependencies, and use Process Kit 0.10 for the optional `worker-process` feature.

## 0.29.0

- First crates.io release of the MCP server library, with a protocol session
  core, stdio and Streamable HTTP drivers, and optional worker processes.
