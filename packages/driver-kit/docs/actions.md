# Actions and selectors

[Desktop sessions](desktop.md), browser locators and mobile accessibility
matching share one literal selector shape through `element::Selector`.

## Select an element

```json
{
  "role": "button",
  "name": "Ship",
  "within": [{"role": "row", "name": "Order 42"}],
  "nth": 1
}
```

`role` takes a supported accessibility role or `text`, `field` or `testid`.
Use `name` for a literal label. The latter three selector kinds require a
name. A slash in a name stays literal. Supply enclosing entries nearest first.
For a browser frame, add `frame` with a frame name or title. `nth` starts at
one. With nested containers, put the immediate enclosing row before the
dialog that contains the row. You can supply up to four containers.

`Selector::element()` validates the selector. `Element::locator()` builds a
browser locator. `Element::mobile()` builds native queries and rejects
browser-only selectors. A host that supports patterns directly must validate
them before calling `Name::pattern`.

For repeated mobile observations, pass the result of `Element::mobile()` to
`device::Prepared::new` by reference. Call `find(&screen)` on the prepared
selector for each fresh screen. A partial view can establish a match, but
only a complete traversal of the full scope can establish absence. When a
search returns `INCONCLUSIVE`, refresh the screen or narrow the selection.

`element::State` (`visible`, `gone`, `enabled`, `disabled`, `on`, `off`, or
`{"value":"Ada"}`) and `element::Direction` (`up`, `down`, `left`, `right`)
provide shared UI state and gesture direction types.

## Native requests

- **Browser:** `canonic_driver_kit::browser_core::Request` models navigation,
  actions, reads, screenshots, HTTP interception, frames, storage, evaluation,
  debugging, tracing and profiling. Native keyboard, pointer and touch batches
  use `canonic_driver_kit::input::Action`.
- **Device capabilities:** `canonic_driver_kit::capability::Request` models
  app management, UI snapshots/finds/reads, waits, preview/recording streams,
  network control, playback, volume and audio probes with portable validation
  via `Request::validate()`.

See [Use Driver Kit](README.md) for the platform crates.
