# Driver Kit

Use one set of selectors and session rules for browser pages and mobile
apps. `canonic-driver-kit` manages named pages, popups, device connections,
accessibility matching, input and cleanup. Your application implements the
transport to an authorized browser runtime or device manager.

Add this source package to a sibling Rust 1.102 project under `packages/`.

```toml
[dependencies]
canonic-driver-kit = { path = "../driver-kit" }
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

- [Host guide](docs/README.md) explains the browser and device backends.
- [Actions and selectors](docs/actions.md) lists request shapes.
- [Development](DEVELOPMENT.md) lists build and test commands.

See the [license](LICENSE), [third-party files](third-party/playwright/)
and [changelog](CHANGELOG.md).
