# Registry Kit

A Rust library for installing packs from registries. It authenticates signed
catalogs, enrolls sources, reads artifacts with bounds, refuses rollback,
resolves dependency closures, caches verified bytes and validates lockfile
entries.

## Add the library

Registry Kit requires Rust 1.102 or newer. Add the dependency to your application's `Cargo.toml`:

```toml
[dependencies]
canonic-registry-kit = "0.10.0"
```

The optional `test-support` feature provides signed registry and HTTPS fixtures
for integration tests; see [Testing](docs/guides/testing.md).

## Acquire your first pack

The [quick start](docs/getting-started/quick-start.md) creates a local registry,
validates its catalog, acquires an example artifact and reads it back from the
digest cache. It prints the acquired release and the temporary files' location.

A registry is a local directory or an HTTPS origin serving `catalog.json` and
the artifacts it lists. See [Catalog format](docs/publishing/catalog-format.md)
for complete metadata and signing requirements.

HTTPS registries also serve `catalog-key.pub` and a detached Ed25519
`catalog.sig`. The library checks catalogs, identities and dependency graphs.
What a pack contains, how changes are reviewed and where state is stored
belong to the product.

Catalog v3 keeps current pack heads in discovery and authenticates per-pack
version trees. `Fetcher::history` resolves old pins through the selected branch
without fetching unrelated history. Flat v1/v2 catalogs remain supported.

Browse loaded catalogs with `Catalog::entries_page`, `heads_page`, `search_page`
and `releases_page`. Each takes a typed limit (default 50, maximum 100) and an
optional typed keyset position, and returns borrowed entries plus the next
position. Products own cursor encoding. See [Find and select packs](docs/guides/selecting-packs.md#browse-a-catalog).

## Documentation

- [Quick start](docs/getting-started/quick-start.md) acquires and caches your
  first pack.
- [Integration workflow](docs/guides/integration.md) covers enrollment,
  resolution and installation.
- [Hosting and signing](docs/publishing/hosting-and-signing.md) shows how to
  serve signed catalogs and releases.

The [full guide index](docs/README.md) groups all the guides.

## Development

[Development](DEVELOPMENT.md) covers the library's checks, tests and tools.

## License

Registry Kit is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
