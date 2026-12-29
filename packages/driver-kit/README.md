# Driver Kit

Use one set of selectors for browser pages, desktop and mobile
apps. `canonic-driver-kit` manages named pages, popups, desktop sessions, device connections,
accessibility matching, input and cleanup. Your application implements the
transport to an authorized browser runtime or device manager. Use
`browser::Request` and `capability::Request` for operations beyond the
workflow vocabulary, including tracing, media, recording and diagnostics.

## Add the library

Use Rust 1.102 or newer. Add the dependency to your `Cargo.toml`.

```toml
[dependencies]
canonic-driver-kit = "0.3.0"
serde_json = "1"
```

Decode an operation with data that came from a workflow or a user interface.

```rust
use canonic_driver_kit::command::{Command, Surface};
use serde_json::json;

fn button() -> Result<(), String> {
    let args = json!({"element":{"role":"button","name":"Save"}});
    let Command::Click { element } = Surface::Browser.decode("click", args)? else {
        return Err("expected click".into());
    };
    let selector = element.element()?;
    let _browser = selector.locator();
    let _device = selector.mobile()?;
    Ok(())
}
```

## Choose a component

The main library includes all components. For a smaller dependency,
use the component that provides the API you need.

| Crate | Use |
| --- | --- |
| `canonic-driver-kit-core` | Decode commands and compile selectors without a session runtime |
| `canonic-driver-kit-browser` | Manage pages, popups, input and browser cleanup |
| `canonic-driver-kit-device` | Manage mobile sessions, accessibility observations and gestures |
| `canonic-driver-kit-desktop` | Launch or attach to desktop apps and act on scoped accessibility controls |

## Guides

- [Host guide](docs/README.md) explains the browser and device backends.
- [Desktop sessions](docs/desktop.md) covers supported launch modes, helpers and interaction limits.
- [Actions and selectors](docs/actions.md) lists request shapes.
- [Development](DEVELOPMENT.md) lists build and test commands.

See the [license](LICENSE), [third-party files](crates/driver-kit-core/third-party/playwright/)
and [changelog](CHANGELOG.md).
