# Development

This page is for working on Lattice itself. To use Lattice in an application,
start with the [guide](docs/README.md).

Use Node 24.12 or newer and pnpm 10.33.0. From the repository root:

```sh
pnpm --dir packages/lattice install --frozen-lockfile
pnpm --dir packages/lattice run browser:install
```

Run categories independently:

| Category                                                                   | Command from the repository root                     |
| -------------------------------------------------------------------------- | ---------------------------------------------------- |
| Lint, including JSDoc                                                      | `pnpm --dir packages/lattice run lint`               |
| Apply safe lint fixes                                                      | `pnpm --dir packages/lattice run lint:fix`           |
| Apply formatting                                                           | `pnpm --dir packages/lattice run format`             |
| Check formatting                                                           | `pnpm --dir packages/lattice run format:check`       |
| Check JavaScript/JSDoc types: pure, DOM and tooling configurations in turn | `pnpm --dir packages/lattice run typecheck`          |
| Node unit tests                                                            | `pnpm --dir packages/lattice test`                   |
| Watch unit tests                                                           | `pnpm --dir packages/lattice run test:watch`         |
| Chromium tests through Playwright                                          | `pnpm --dir packages/lattice run test:browser`       |
| Watch browser tests                                                        | `pnpm --dir packages/lattice run test:browser:watch` |

Append a test path to the relevant test command for focused verification.
The unit tests include `tests/package.test.js`, which packs the package with
`npm pack` and type-checks consumer fixtures. Unit
tests run with `--expose-gc` so retention tests can force garbage collection.
Browser tests use a real browser, not a DOM emulator. Vitest's development server
is test infrastructure; it is not a production build requirement.

Oxlint runs native JSDoc rules and the `require-jsdoc` rule from
`eslint-plugin-jsdoc` through its JavaScript plugin API. No ESLint CLI runs.
Oxfmt formats source, configuration and documentation. Dependencies are pinned
in `package.json` and `pnpm-lock.yaml`.

Oxlint's JavaScript plugin API is currently alpha. Tooling fixtures verify the
pinned combination against missing module/function/private-method documentation,
incorrect parameter names and a JSDoc type mismatch. The tooling uses the
TypeScript version pinned in `package.json`.
