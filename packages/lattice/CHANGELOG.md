# Changelog

## 0.1.1

- Simplify how stores and keyed collections deliver batched updates, including membership changes and aggregate notifications.
- Consolidate mutation checks in the selection test helpers and cover writes to collection keys and attempts to make collection views non-extensible.
- Update the development tooling to TypeScript 7 and restore the compiler and package checks.

## 0.1.0

- First npm release, with stores, keyed collections, Web Component bindings,
  and selection test helpers.
- Use the JavaScript entry points directly with no runtime dependencies or
  production build step.
