# Changelog

## 0.40.0

- **Breaking:** the optional `worker-process` feature now requires `canonic-supervisor-kit` 0.14. Its `worker` traits and `Origin::identity` expose Supervisor Kit types, so servers that implement them or name those types must depend on `canonic-supervisor-kit` 0.14 as well. The worker wire protocol is unchanged.
- Update `cc`, `libc`, `rustix` and `thiserror` in the lockfile.

## 0.39.0

- **Breaking:** The `worker-process` feature now uses `canonic-supervisor-kit` 0.13, the new name of `canonic-process-kit`. The `worker` API exposes its types, so change your dependency from `canonic-process-kit` to `canonic-supervisor-kit` 0.13 and your imports from `canonic_process_kit` to `canonic_supervisor_kit`. The worker wire protocol is unchanged.
- On macOS, `worker-process` builds now include `libproc`, which generates its bindings with `bindgen` and needs `libclang`. The Xcode Command Line Tools include it.

## 0.38.0

- **Breaking:** worker protocol version 4 requires matching frontend and worker builds so the frontend can decode state-only retries. Restart a running frontend when upgrading across wire versions.
- Align core, stdio and HTTP drivers with MCP `2026-07-28`: accept unversioned `notifications/cancelled` on stdio even when legacy protocols are disabled, send `notifications/cancelled` before server-initiated subscription completions, check HTTP `Origin` before rejecting unsupported methods, return HTTP `400` for missing or mistyped `_meta` protocol version or client capabilities, echo readable request IDs and omit `id` on unreadable or fatal modern frames, support bounded state-only retries (`RequestContext::state_only`), and reject conflicting or over-capacity approval continuation state (`Approvals::keep_continuation`).
- Add server composition and testing APIs: `router::ToolRouter`, `router::Route`, typed tool registration and server-owned service injection (`Route::typed`, `router::Services` with the `typed-tools` feature), `resource::ResourceRouter`, `middleware::Stack` (`RateLimit`, `Telemetry`), `Catalog::select` and `tool::Visibility` / `tool::ToolView` with `Session::receive_with_grant`, `subscription::Bus` / `MemoryBus`, and `testing::Host` for in-memory server tests.
- Add optional runtime adapters and storage: `http::tower` (`tower` feature) for Tokio/Tower HTTP services and async handlers, `http::EndpointPolicy` and `http::Continuations`, `oauth::JwtVerifier` and `oauth::ClientDocuments`, atomic SQLite OAuth grant storage (`oauth::open_sqlite` with the `durable-grants` feature) with current client policy rechecks and replay revocation error surfacing, `files::FileRoot` (`files` feature) for directory-relative resource reads and skills snapshots, and `jobs::Store` (`task-runtime`, with Unix crash recovery in `durable-tasks`) for independent background job execution.
- Report expected patterns, lengths, numeric bounds and property descriptions when tool arguments fail JSON Schema validation.

## 0.37.0

- **Breaking:** the optional `worker-process` feature requires Process Kit 0.12. Its worker traits and `Origin::identity` use Process Kit types, so servers that implement them or name those types must depend on Process Kit 0.12 as well.
- On Windows, `worker-process` no longer uses unstable Rust features. It has the same toolchain requirement as the rest of the library: Rust 1.102 or newer.

## 0.36.0

- The `authorization-server` feature now includes ML-DSA-65 verification. New trusted issuers and `private_key_jwt` clients require ML-DSA-65 signatures by default. The `ml-dsa` feature remains available as an alias.
- For interoperability, explicitly allow RS256 or ES256 in `TrustedIssuer::algorithms` or the new `AuthorizationServerOptions::client_assertion_algorithms` field. Update struct literals and exhaustive matches when upgrading. Client metadata and inline keys are checked against the selected algorithms before sign-in.
- Identity and client assertions can each be up to 12 KiB to accommodate larger signatures.

## 0.35.0

- Enable the optional `ml-dsa` feature and select `SigningAlgorithm::MlDsa65` for an enterprise issuer to verify ML-DSA-65 assertions with its AKP public keys. Existing issuer defaults and client authentication algorithms are unchanged.

## 0.34.1

- Argument errors for a union without a tag describe the variants that fit the value's type and fields. A mistake could previously be reported as an unsupported field from an unrelated variant, even when that field was valid.
- Accepts `jsonschema` and `referencing` 0.66 and 0.67.

## 0.34.0

- **Breaking:** `ElicitationPolicy::max_rounds` is an `Option<u8>`. Pass `Some(n)` to keep a limit within 1–64, or `None` for no limit, such as when a handler relays another program's questions. The default stays at eight rounds.
- Argument errors for a tagged union, such as an object selected by its `action` field, describe the variant the tag selects instead of a general mismatch.
- When an object only lacks fields that its union variants require, the error names them, such as `arguments.options requires width and scale, or device`.

## 0.33.0

- **Breaking:** `Tool` has a new public `approval` field. Code that builds `Tool` with a struct literal must set it, or use `Tool::new` and `Tool::with_approval`.
- Tools carry a built-in approval, `ToolApproval::Allow` (the default), `Ask`, `Review` or `Required`. `Catalog::with_approvals` applies `ask` or `allow` settings from a server's own configuration over those defaults, and refuses a setting that names an unknown tool or allows a `Required` one, so mistakes fail at startup.
- The stdio driver asks before running a tool whose effective approval asks: a confirmation form for legacy clients, or an input-required round with single-use `requestState` for modern ones. A declined or unavailable answer returns an error result and the tool never runs. `Review` and `Required` tools keep their own review, and `Catalog::asks` tells their handlers whether to show it.
- Servers with their own transport can apply the same rules with `Approvals::check`, `Catalog::driver_asks`, `approval::message` and `approval::refused`.
- New `pending::Store`, a bounded store for open questions that servers can share between their own transports.
- `getrandom` is a regular dependency, since pending input rounds need unguessable state. The `authorization-server` feature no longer adds it.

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
