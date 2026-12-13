# Lattice

Lattice provides native JavaScript primitives for state and Web Component
bindings, with no runtime dependencies.

Supported runtimes are **Node 24.12+** for pure entry points and tooling, and
**Chromium 133+** for browser use. Embedded hosts qualify by their Chromium
version. Other browser engines are unsupported; Lattice ships no polyfills.

## Try an example

Clone the repository and start the example host:

```sh
git clone --depth 1 https://github.com/canonic2/canonic.git
cd canonic
node packages/lattice/examples/serve.js
```

Open [the filters example](http://127.0.0.1:4177/examples/filters/) in a supported
browser. Type in one field: the other fields and summary update with it. The
[quick start](docs/guide/quick-start.md) explains the host, local imports and how
to build your own task control.

## Add the library

Install Lattice from npm in your application directory.

```sh
npm install @canonic2/lattice
```

The [guide](docs/README.md) starts with a working browser example and teaches
state, selections, components and lists step by step. The
[API reference](docs/api/README.md) collects signatures, options and public types.

| Entry point                    | Use it for                                                                          |
| ------------------------------ | ----------------------------------------------------------------------------------- |
| `@canonic2/lattice`            | Create stores, select values and watch state changes in Node or the browser         |
| `@canonic2/lattice/collection` | Manage keyed items, filtered views and aggregate summaries without loading DOM code |
| `@canonic2/lattice/elements`   | Capture and replay inputs when defining or upgrading Web Components                 |
| `@canonic2/lattice/testing`    | Check declared dependencies of selections in your tests                             |

Source files run unchanged in supported runtimes. There is no production build,
bundler, transpilation or CommonJS entry point. TypeScript checks JavaScript and
JSDoc with `noEmit`; it does not produce the shipped code.

Collections support atomic bulk membership through `updateMembership` and
reversible incremental summaries through `watchAggregate`. See
[collections](docs/guide/collections.md) and [counts and sums](docs/guide/aggregates.md)
for when to use each. Ordinary insert/remove still construct their own frozen
keys arrays; batching combines delivery rather than those individual copies.

## Using Lattice from TypeScript

Lattice ships JavaScript with JSDoc types and no declaration files. A
TypeScript consumer reads those types by adding these settings to its own
configuration:

```json
{
  "compilerOptions": {
    "allowJs": true,
    "maxNodeModuleJsDepth": 2
  }
}
```

Without them, TypeScript treats Lattice's exports as untyped. Annotate a
selection with `satisfies Selection<State, Value>` to check its fields and type
its `read`.

## Development

[Development](DEVELOPMENT.md) covers setup, checks and tests for working on
Lattice itself.

## License

Lattice is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
