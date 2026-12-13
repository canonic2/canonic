# Registry Kit documentation

`canonic-registry-kit` provides the registry operations for a Rust application that
installs packs: source enrollment, catalog authentication, verified downloads,
dependency resolution, retained artifacts and lockfile validation. Your
application defines the pack format and controls review and installation.

## Get started

<a id="getting-started"></a>

- [Quick start](getting-started/quick-start.md) acquires a release from a local
  registry and reads it back from the cache.
- [Installation](getting-started/installation.md) covers dependencies, the Rust
  version and optional features.
- [Core concepts](getting-started/concepts.md) explains packs, sources,
  identities and retained state.

## Install packs

<a id="guides"></a>

- [Integration workflow](guides/integration.md) shows how to coordinate a
  complete installation in your application.
- [Sources and trust](guides/sources-and-trust.md) shows how to discover, review
  and authenticate sources.
- [Registrations](guides/registrations.md) covers aliases, defaults, scopes and
  safe persistence.
- [Find and select packs](guides/selecting-packs.md) covers references, catalog
  queries and installed selectors.
- [Resolve dependencies](guides/dependencies.md) covers candidates, constraints,
  pins and levels.
- [Cache artifacts](guides/cache.md) covers verified storage and offline reads.
- [Lock and reproduce installs](guides/lockfiles.md) covers portable entries,
  updates and restoration.
- [Test your integration](guides/testing.md) covers signed HTTPS fixtures and
  failure scenarios.

## Publish a registry

<a id="publishing"></a>

- [Catalog format](publishing/catalog-format.md) describes the schema, release
  entries and paths.
- [Hosting and signing](publishing/hosting-and-signing.md) shows how to publish
  and renew a registry.

## Reference

- [API map](reference/api.md) helps you find the right type or function and
  build rustdoc.
- [Limits](reference/limits.md) lists size, count and time budgets.
- [Errors and troubleshooting](reference/errors.md) lists refusals and recovery
  steps.

These guides describe the supported public API. Generated rustdoc supplies exact
signatures and error variants.
