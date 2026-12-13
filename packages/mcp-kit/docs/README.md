# MCP library documentation

`canonic-mcp-kit` gives a Rust program a Model Context Protocol server: strict
framing, the initialization handshake, a validated tool catalog, argument
checks, bounded results, cancellation, deadlines, progress and host
confirmation. Your program supplies the tools and decides what they may do.

Start with the [quick start](getting-started.md).

## Guides

Guides that run a bundled example use the `packages/mcp-kit` folder of a clone
of the [Canonic repository](https://github.com/canonic2/canonic).

- [Quick start](getting-started.md) — dependency, a first tool and a stdio server.
- [Serve over stdio](guides/stdio.md) — lanes, keys, deadlines, progress, extension methods and disconnection.
- [Replace implementations without reconnecting](guides/worker-replacement.md) — stable frontends, native process adapters, compatible cutover and resource ownership.
- [Serve over Streamable HTTP](guides/http.md) — the `http-server` driver, request headers, `x-mcp-header` arguments, SSE, cancellation and your own HTTP server.
- [Protect an HTTP server with bearer tokens](guides/authorization.md) — protected-resource metadata, your token verifier, per-tool scopes and the grant your handler receives.
- [Issue tokens from your server](guides/authorization-server.md) — the optional embedded OAuth 2.1 server: sign-in, clients, machine and enterprise users, refresh rotation and storage.
- [Return application lists in pages](guides/application-pagination.md) — typed limits, scoped cursors and incremental item budgets.
- [List tools in pages](guides/pagination.md) — opaque cursors, revision-specific visibility and large catalog discovery.
- [Notify hosts about changes](guides/subscriptions.md) — opt-in modern streams, filters, catalog replacement and resource updates.
- [Publish metadata and inspect trace context](guides/metadata.md) — custom JSON, implementation details, icons and request-local propagation strings.
- [Ask the user to confirm](guides/confirmation.md) — form confirmation and its continuation.
- [Publish resources and templates](guides/resources.md) — guides, reports and binary artifacts through validated URIs, tool-result links and embedded contents.
- [Publish an interactive MCP App](guides/apps.md) — bundled HTML, linked tools, app-only actions, text fallback and host boundaries.
- [Publish reusable prompts](guides/prompts.md) — optional catalogs, string arguments and typed conversation messages.
- [Suggest argument values](guides/completion.md) — optional contextual choices for prompt arguments and resource-template variables.
- [Return audio and content hints](guides/audio.md) — inline recordings, audience, priority and modification hints, and task persistence.
- [Validate arguments and results](guides/schemas.md) — prepared JSON Schema 2020-12, bundled references, resource limits and output contracts.
- [Publish bundled skills](guides/skills.md) — offline workflows, verified manifests, directory reads, generated skills, modern request context and legacy resource fallback.
- [Bundle your guides as documentation tools](guides/documentation.md) — build-time guide bundles and the list, search and read tools.
- [Return a task for long-running work](guides/tasks.md) — optional handles, durable consumer state, polling, input and cancellation.
- [Collect choices, fields and external consent](guides/elicitation.md) — rich forms and bounded legacy/modern interactions.
- [Drive the session yourself](guides/session.md) — use the protocol core from another runtime.

## Reference

- [API map](reference/api.md) — find the right type or function and build rustdoc.
- [Errors](reference/errors.md) — reply codes, refusals and what to do about them.

These guides describe the supported public API. Generated rustdoc supplies
exact signatures; the resource and Skills guides describe their publication
and content limits.
