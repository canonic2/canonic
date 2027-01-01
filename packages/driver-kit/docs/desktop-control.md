# Control a desktop

Use `desktop::Controller` to move the pointer, type, take screenshots and
record video. You choose how much it can reach, from one background
application to the whole desktop.

Controllers run on macOS 15 or later, or in an isolated environment your host
provides. Windows and Linux desktops refuse with `CAPABILITY_UNAVAILABLE`. To
press buttons and read labels by name without pixels, use
[desktop sessions](desktop.md), which cover all three systems.

## Choose the access

Your application issues one `Access` grant per controller. Never build it from
an input request.

| Goal | `scope` | `input` | `capture` |
| --- | --- | --- | --- |
| Watch one app | `Application` | `None` | `Screenshot` or `Recording` |
| Work in one app while the operator keeps their pointer and keyboard | `Application` | `Isolated` | Any |
| Work in one app with the real pointer and keyboard | `Application` | `Shared` | Any |
| Record everything on screen | `Desktop` | `None` | `Recording` |
| Full control | `Desktop` | `Shared` | `Recording` |

`Isolated` posts events straight to the application. The pointer doesn't move
and other apps receive nothing. Keystrokes work in most apps. Some apps,
including many that draw web content, ignore clicks and scrolling while they
are in the background, and the call still succeeds, so check the effect of each
action. An app can also bring itself to the front when it receives a key, as
Firefox can when you type an address. That ends input with
`PRESENTATION_VIOLATION`. Use `Shared` for those apps. A controller never
switches to `Shared` by itself. macOS can't give a second pointer to the whole desktop, so
`Desktop` with `Isolated` is refused there. Run the desktop in a virtual
machine when you need that.

`Shared` uses the operator's pointer and keyboard. With `Application` scope,
each click and each step of a drag first checks that the app's window would
receive it. Another program can still change the desktop between a check and
its event. Keystrokes need the app in front and go only to that app, so system
shortcuts such as Command-Space need `Desktop` scope.

## Control one application

Build `desktop::native::MACOS_CONTROLLER` with `swiftc`, sign it with your
application and pass its path to `Native`. Grant your application
Accessibility for input and Screen Recording for capture in System Settings.
Window titles are empty without Screen Recording. The helper never asks for
these permissions itself.

```rust
use canonic_driver_kit::{desktop::{
    Access, Button, Capture, Controller, Delivery, Input, Scope,
    native::{Native, Platform},
}, error::{Error, Result}};
use std::{num::NonZeroU32, path::{Path, PathBuf}, process::Command, time::Duration};

fn run(pid: NonZeroU32, lease: PathBuf, video: &Path) -> Result<()> {
    let helper = Command::new("/Applications/Acme Manager.app/Contents/Helpers/desktop-controller");
    let native = Native::new(Platform::Mac, helper, lease, Duration::from_secs(20));
    let mut desktop = Controller::open(native, Access {
        scope: Scope::Application {
            path: "/Applications/Acme.app".into(),
            application: "com.example.acme".into(),
            pid,
        },
        input: Delivery::Isolated,
        capture: Capture::Recording,
    })?;
    let surfaces = desktop.surfaces(50, None)?;
    let window = surfaces.items.iter().find(|s| s.title == "Orders")
        .ok_or_else(|| Error::new("ELEMENT_NOT_FOUND", "Orders is not open"))?.id;
    desktop.record(window, video, Duration::from_secs(60))?;
    desktop.input(&Input::Click {
        surface: window, at: [0.5, 0.2], button: Button::Left, count: 1, modifiers: vec![],
    })?;
    desktop.input(&Input::Text { text: "Order 42".into() })?;
    let clip = desktop.finish_recording()?;
    println!("{} ms", clip.duration_ms);
    desktop.close()
}
```

Calls block, so use a dedicated worker. Set the native timeout to at least 20
seconds. Keep the lease file in a private directory. Controllers that share
input need one lease for the whole desktop, because there is one pointer. Use
a different lease from the app's [desktop session](desktop.md).

For full control, set `scope: Scope::Desktop` and `input: Delivery::Shared`.

## Find a surface

`surfaces` lists displays, then visible windows from front to back, up to 100
at a time. While `next` has a value, pass it as `after` for the next page. A call
without `after` takes a new list. With `Application` scope the windows are only
that app's. Input and capture name a
surface from the latest list, and points are fractions of it: `[0.0, 0.0]` is
the top left and `[1.0, 1.0]` the bottom right. If a window moved, resized or
closed since, the call returns `STALE_ELEMENT`. List the surfaces again.

Use a display to capture or drag across several windows. With `Application`
scope, a display capture shows only the app's windows, and a pointer action on
a display must land on one of them. With `Shared`, a drag's whole path must stay
over them.

## Send input

`Input` also deserializes from JSON, for example
`{"kind":"click","surface":{"kind":"window","id":42},"at":[0.5,0.2]}`.

| Action | Notes |
| --- | --- |
| `Move` | Moves the pointer |
| `Click` | `left`, `right` or `middle`, one to three clicks, with optional modifiers |
| `Drag` | Stays on one surface, for up to 10 seconds and half the native timeout |
| `Scroll` | Pixels. Positive values move right and toward the end of the content |
| `Key` | A named key, a printable ASCII character or `f1` to `f12`, with `shift`, `control`, `alt` or `meta`. Uses US key positions |
| `Text` | Up to 8 KiB, in any language. Text with many short lines takes longer. If it can't finish within the native timeout, nothing is typed and the call returns `INVALID_ARGUMENT` |
| `Focus` | Brings a window to the front. Requires `Shared` |

Each action releases its button or key before the call returns, even when it
stops partway. Only a helper that is killed mid-action can leave one pressed.
Input types into whatever field has the focus, password fields
included.

## Capture and record

`screenshot` returns a PNG. `record` writes a new H.264 MP4 file without sound,
at up to 30 frames per second and for at most 10 minutes. A surface larger than
4096 pixels on a side is scaled down to fit. The file must not exist yet. Recording stops at its
limit, when you call `finish_recording`, or when the controller closes. Call
`finish_recording` to learn the file's length and size. Treat captures as
sensitive, because they show whatever is on screen.

## Recover from a refusal

| Code | What to do |
| --- | --- |
| `STALE_ELEMENT` | List the surfaces again |
| `TARGET_OBSCURED` | The point or drag path isn't over the app's window. Pick another one, or send `Focus` if you have `Shared` |
| `TARGET_NOT_FOCUSED` | Send `Focus`, then type again |
| `PERMISSION_DENIED` | The grant or the system permission doesn't cover the call |
| `INPUT_UNCERTAIN` | The input may have arrived. Close the controller and check the app before sending more |
| `PRESENTATION_VIOLATION` | The app came to the front within a second of isolated input. That input or the next one returns this. Close the controller |
| `RECORDING_FAILED` | No usable recording exists. If `record` then returns `TARGET_BUSY`, close the controller |
| `TARGET_EXITED` | The app quit. You can still call `finish_recording` |
