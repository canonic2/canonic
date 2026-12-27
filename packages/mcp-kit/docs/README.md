# MCP Kit documentation

`canonic-mcp-kit` gives a Rust program a Model Context Protocol server: strict
framing, the initialization handshake, a validated tool catalog, argument
checks, bounded results, cancellation, deadlines, progress and host
confirmation. Your program supplies the tools and decides what they may do.

## Get started

- [Quick start](getting-started.md) builds a stdio server with one tool.
- [Test a server in memory](guides/testing.md) drives the same handler through
  private pipes, including cancellation and disconnects.

Guides that run a bundled example use the `packages/mcp-kit` folder of a clone
of the [Canonic repository](https://github.com/canonic2/canonic).

## Run a server

<a id="guides"></a>

- [Serve over stdio](guides/stdio.md) covers lanes, keys, deadlines, progress,
  extension methods and disconnection.
- [Serve over Streamable HTTP](guides/http.md) covers the `http-server` driver,
  request headers, SSE, cancellation and using your own HTTP server.
- [Protect an HTTP server with bearer tokens](guides/authorization.md) shows how
  to supply a token verifier, set per-tool scopes and read the caller's grant.
- [Issue tokens from your server](guides/authorization-server.md) covers the
  optional embedded OAuth 2.1 server, its clients, users and storage.
- [Replace implementations without reconnecting the host](guides/worker-replacement.md)
  shows how to update your server behind a stable frontend.
- [Serve draining application generations](guides/draining-generations.md)
  binds new calls and earlier workflows to their respective implementations.
- [Drive the session yourself](guides/session.md) shows how to use the protocol
  core from another runtime.

## Build tools

- [Register tools with their handlers](guides/router.md) covers raw and typed
  routes, server-owned services and generated schemas.
- [Validate tool arguments and results](guides/schemas.md) covers JSON Schema
  2020-12, bundled references, resource limits and output contracts.
- [Return a task for long-running work](guides/tasks.md) covers handles, durable
  state, polling, input and cancellation.
- [Return application lists in pages](guides/application-pagination.md) covers
  typed limits, scoped cursors and incremental item budgets.
- [Return audio and content hints](guides/audio.md) covers inline recordings and
  audience, priority and modification hints.
- [List tools in pages](guides/pagination.md) explains how hosts discover a
  large catalog.

## Ask the user

- [Ask the user to confirm](guides/confirmation.md) shows how to request
  confirmation through a form and continue after the answer.
- [Collect choices, fields and external consent](guides/elicitation.md) covers
  richer forms and consent at an external URL.

## Publish content

- [Publish resources and templates](guides/resources.md) shows how to serve
  guides, reports and binary artifacts by URI.
- [Publish bundled skills](guides/skills.md) covers offline workflows, verified
  manifests and generated skills.
- [Publish reusable prompts](guides/prompts.md) covers prompt catalogs,
  arguments and typed messages.
- [Publish an interactive MCP App](guides/apps.md) covers bundled HTML, linked
  tools, app-only actions and text fallback.
- [Bundle your guides as documentation tools](guides/documentation.md) shows how
  to give agents list, search and read tools for your docs.
- [Suggest argument values](guides/completion.md) covers contextual choices for
  prompt arguments and resource-template variables.
- [Notify hosts about changes](guides/subscriptions.md) covers change streams,
  filters, catalog replacement and resource updates.
- [Publish metadata and inspect trace context](guides/metadata.md) covers custom
  JSON, implementation details, icons and trace strings.

## Reference

- [API map](reference/api.md) helps you find the right type or function and
  build rustdoc.
- [Errors](reference/errors.md) lists reply codes and refusals, and what to do
  about them.

These guides describe the supported public API. Generated rustdoc supplies
exact signatures; the resource and Skills guides describe their publication
and content limits.
