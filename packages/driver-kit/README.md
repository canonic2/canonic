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
bundled. Depend on a component directly or select a platform feature on
`canonic-driver-kit`.

| Crate | Use |
| --- | --- |
| `canonic-driver-kit-core` | Errors, keys, grants, target identities and compatibility exports |
| `canonic-driver-kit-build` | Build input fingerprinting and artifact caching for native helpers |
| `canonic-driver-kit-host` | Bounded process execution, private artifacts, leases, TLS, local IPC and schemas |
| `canonic-driver-kit-native` | Device media bridge and video track verification |
| `canonic-driver-kit-media` | Media framing, image capture/settling, audio probes and feed/viewer transport |
| `canonic-driver-kit-control` | Exclusive viewer input authority and same-user viewer channels |
| `canonic-driver-kit-browser-wire` | Pinned browser wire schemas, connections and concurrent transport lanes |
| `canonic-driver-kit-http` | HTTP contexts, cookies, proxy/TLS/SOCKS transport and response evidence |
| `canonic-driver-kit-browser` | Browser engine selection, connection ownership and public session API |
| `canonic-driver-kit-selectors` | Elements, locators, selectors and browser references |
| `canonic-driver-kit-browser-contracts` | Typed browser requests, pages and input |
| `canonic-driver-kit-device-tools` | Mobile tool schemas, validation and UI pagination |
| `canonic-driver-kit-browser-regexp` | ECMAScript matching for HTTP and browser routes |
| `canonic-driver-kit-browser-media` | Native browser capture and encoding bridges |
| `canonic-driver-kit-browser-preparation` | Pinned downloads, verification and cached browser bundles |
| `canonic-driver-kit-browser-network` | Request routing, network activity, diagnostics and HAR |
| `canonic-driver-kit-browser-devtools` | Debugging, heap snapshots, profiling, performance and audits |
| `canonic-driver-kit-browser-runtime` | Shared session state, input ownership and browser action validation |
| `canonic-driver-kit-browser-cdp` | Chrome and Chromium sessions over CDP |
| `canonic-driver-kit-browser-playwright` | Firefox and WebKit sessions through Playwright |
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

See the [license](LICENSE), [third-party files](crates/driver-kit-selectors/third-party/playwright/)
and [changelog](CHANGELOG.md).
