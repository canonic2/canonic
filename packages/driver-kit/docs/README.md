# Use Driver Kit

For application launch, attachment and background controls on a desktop,
see [Desktop sessions](desktop.md). For pointer and keyboard input, screenshots
and recordings, see [Control a desktop](desktop-control.md).

Driver Kit provides concrete Rust drivers for browsers, Android devices, iOS
simulators and physical iOS devices, desktop apps, and isolated command-line,
terminal and MCP programs, along with shared [selectors and actions](actions.md).

## Platform crates

Add only the crates your application needs, or enable a platform feature on
`canonic-driver-kit`:

- **Browser** (`canonic-driver-kit-browser`, `canonic-driver-kit-http`,
  `canonic-driver-kit-browser-wire`): native Rust Chrome/Chromium CDP and
  Playwright Firefox/WebKit engines, page/frame reading, routing, HAR, storage,
  tracing and capture. For HTTP contexts alone use `canonic-driver-kit-http`.
  On Linux, browser capture requires the GStreamer core and base development
  packages. HTTP clients can build without them.
  For browser sign-in with an external broker, add `trusted: None` to Rust
  `authentication::Journey` literals. The JSON shape is unchanged. A trusted
  Rust host can attach a one-use `TrustedLogin` to a private page instead.
  Custom `Pages` implementations must supply `main_document` with a committed
  HTTP or HTTPS origin and the matching frame generation from the browser
  protocol. Sign-in and status refuse when this evidence is unavailable.
- **Android** (`canonic-driver-kit-android`): ADB transport, UI hierarchy,
  gestures, screenshots, app management, network control and playback helper.
  Requires JDK 17+ and Android SDK platform 36 / Build Tools 36.0.0 at build time.
- **iOS** (`canonic-driver-kit-ios`): iOS Simulator (`simctl` and native Obj-C
  capture/input) and physical iOS devices (`usbmux`, HID keyboard/pointer,
  continuous media streaming, playback buttons and bundled XCTest runner sources
  via `canonic_driver_kit_ios::runner`).
- **Desktop** (`canonic-driver-kit-desktop`): macOS, Windows and Linux desktop
  sessions with bundled native accessibility helpers, and macOS pointer,
  keyboard, screenshot and recording control.
- **Program / Terminal / MCP** (`canonic-driver-kit-program`): isolated CLI
  command runner, PTY/`vt100` terminal emulator with PNG frame rendering, MCP
  stdio/HTTP target client, and run-root/guard/container isolation.
- **Shared runtime** (`canonic-driver-kit-core`, `canonic-driver-kit-device`,
  `canonic-driver-kit-host`, `canonic-driver-kit-media`,
  `canonic-driver-kit-control`, `canonic-driver-kit-native`,
  `canonic-driver-kit-build`): selectors, semantic UI matching, private
  artifacts, leases, TLS, media framing/capture/audio probes and exclusive
  viewer input fencing.

## Safety and ownership

Your host application authorizes each target, executable, app identifier,
installation and artifact path. Workflow orchestration, test suites, assertions
and multi-client queueing belong to consuming products above Driver Kit.
