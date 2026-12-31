# Driver Kit

Automate browsers, desktop apps, Android devices, iOS simulators and physical
iOS devices, and isolated command-line, terminal and MCP programs from Rust.
`canonic-driver-kit` owns the concrete platform drivers, selectors, native
bridges, media streaming, viewer input fencing and process isolation so
products and automation apps can compose them directly.

## Add the library

Use Rust 1.102 or newer. Add the umbrella crate or the individual component
crates you need to your `Cargo.toml`.

```toml
[dependencies]
canonic-driver-kit = { version = "0.4.0", features = ["browser", "program"] }
```

Select an element once and compile it for web or mobile accessibility trees:

```rust
use canonic_driver_kit::element::Selector;
use serde_json::json;

fn button() -> Result<(), String> {
    let selector: Selector =
        serde_json::from_value(json!({"role":"button","name":"Save"}))
            .map_err(|e| e.to_string())?;
    let element = selector.element()?;
    let _browser = element.locator();
    let _device = element.mobile()?;
    Ok(())
}
```

## Choose a component

Every component is a separately publishable crate with its native assets
bundled. Depend on the exact crate you need, or enable its feature on
`canonic-driver-kit`.

| Crate | Use |
| --- | --- |
| `canonic-driver-kit-core` | Selectors, locators, browser request types, errors, keys and target identities |
| `canonic-driver-kit-build` | Build input fingerprinting and artifact caching for native helpers |
| `canonic-driver-kit-host` | Bounded process execution, private artifacts, leases, TLS, local IPC and schemas |
| `canonic-driver-kit-native` | Native OS FFI bridges (media capture, simulator bridge, ECMAScript regexp) |
| `canonic-driver-kit-media` | Media framing, image capture/settling, audio probes and feed/viewer transport |
| `canonic-driver-kit-control` | Exclusive viewer input authority and same-user viewer channels |
| `canonic-driver-kit-browser-wire` | Pinned browser wire schemas, connections and concurrent transport lanes |
| `canonic-driver-kit-http` | HTTP contexts, cookies, proxy/TLS/SOCKS transport and response evidence |
| `canonic-driver-kit-browser` | Native Rust Chrome CDP and Playwright Firefox/WebKit browser engines |
| `canonic-driver-kit-device` | Mobile actions, capability requests, lifecycle bounds and accessibility matching |
| `canonic-driver-kit-android` | Android ADB transport, UI hierarchy, input, capture, network and playback drivers |
| `canonic-driver-kit-ios` | iOS Simulator and physical iOS device automation, HID input, media and XCTest runner |
| `canonic-driver-kit-desktop` | macOS, Windows and Linux desktop sessions and accessibility controls |
| `canonic-driver-kit-program` | Isolated CLI command, PTY/vt100 terminal and MCP client target drivers |

## Guides

- [Host guide](docs/README.md) explains the driver crates and platform prerequisites.
- [Desktop sessions](docs/desktop.md) covers supported launch modes, helpers and interaction limits.
- [Actions and selectors](docs/actions.md) lists selector and request shapes.
- [Development](DEVELOPMENT.md) lists build and test commands.

See the [license](LICENSE), [third-party files](crates/driver-kit-core/third-party/playwright/)
and [changelog](CHANGELOG.md).
