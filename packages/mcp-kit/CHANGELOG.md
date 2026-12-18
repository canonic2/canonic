# Changelog

## 0.32.0

- **Breaking:** the optional `worker-process` feature requires Process Kit 0.11. Its worker traits and `Origin::identity` use Process Kit types, so servers that implement them or name those types must depend on Process Kit 0.11 as well.

## 0.31.0

- **Breaking:** `stdio::Options` has a new `generations` field with the `worker-process` feature. Code that builds `Options` with a struct literal must add `..Options::default()` or set the field.
- New `worker::generations` routes each call to the newest application process while earlier processes drain, as an alternative to `Options::worker`'s exclusive cutover. Calls are bound to their exact process before they queue, confirmation and elicitation continuations stay with the original process, and `Context::generation_origin` retains a call's process for workflows that outlive the reply. Failed work is never replayed; `reap` retires idle draining processes only after the adapter proves they settled. The new draining generations guide covers the adapter, router and contract.
- The worker compatibility contract also compares `Options::budget_start`.
- Requires Process Kit 0.10.4 or later in the 0.10 series for the optional `worker-process` feature.
- Accepts `jsonschema` and `referencing` 0.65, and updates `getrandom`, `iri-string`, `memchr`, `r-efi`, `serde` and `serde_json` in the lockfile.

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
