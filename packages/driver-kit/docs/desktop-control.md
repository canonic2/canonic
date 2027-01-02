# Control a desktop

Use `desktop::Controller` to move the pointer, type, take screenshots, record
video and watch it live, with or without sound. You choose how much it can reach, from one background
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

`Recording` covers screenshots, video files and live streams. `sound` adds
what the captured apps play, the microphone, or both. It is off unless you set
it. See [Add sound](#add-sound).

`Isolated` posts events straight to the application. The pointer doesn't move
and other apps receive nothing. By default, keystrokes work in most apps, but
most windows and web pages ignore clicks, drags and scrolling, and the call still
succeeds. To click there, [extend the reach](#click-in-the-background) or send
`Press`. Check the effect of each action. An app can also bring itself to
the front when it receives input, as Firefox can when you type an address. That
ends input with `PRESENTATION_VIOLATION`. Use `Shared` when nothing else works. A
controller never switches to `Shared` by itself.

macOS can't give a second pointer to the whole desktop, so `Desktop` with
`Isolated` is refused there. Run the desktop in a virtual machine when you need
that.

`Shared` uses the operator's pointer and keyboard. With `Application` scope,
each click and each step of a drag first checks that the app's window would
receive it. Another program can still change the desktop between a check and
its event. Keystrokes need the app in front and go only to that app, so system
shortcuts such as Command-Space need `Desktop` scope.

## Control one application

Build `desktop::native::MACOS_CONTROLLER` with `swiftc`, sign it with your
application and pass its path to `Native`. Grant your application
Accessibility for input, Screen Recording for capture and Microphone for
microphone sound in System Settings.
Window titles are empty without Screen Recording. The helper never asks for
these permissions itself.

```rust
use canonic_driver_kit::{desktop::{
    Access, Button, Capture, Controller, Delivery, Input, Reach, Scope, Sound,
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
        sound: Sound::default(),
    })?;
    // Most background windows ignore clicks without this.
    desktop.set_reach(Reach::Active)?;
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
| `Press` | Presses the button, link or other control at that point through macOS accessibility. Never uses the pointer, even with `Shared` |
| `Drag` | Stays on one surface, for up to 10 seconds and half the native timeout |
| `Scroll` | Pixels. Positive values move right and toward the end of the content |
| `Key` | A named key, a printable ASCII character or `f1` to `f12`, with `shift`, `control`, `alt` or `meta`. Uses US key positions |
| `Text` | Up to 8 KiB, in any language. Text with many short lines takes longer. If it can't finish within the native timeout, nothing is typed and the call returns `INVALID_ARGUMENT` |
| `Focus` | Brings a window to the front. Requires `Shared` |

Each action releases its button or key before the call returns, even when it
stops partway. Only a helper that is killed mid-action can leave one pressed.
Input types into whatever field has the focus, password fields
included.

## Click in the background

`set_reach` chooses how far `Isolated` input reaches into the app, until you call
it again. The operator keeps their pointer and the app in front at every level:

```rust
use canonic_driver_kit::{desktop::{Controller, Reach}, error::Result};

fn prepare(desktop: &mut Controller) -> Result<()> {
    desktop.set_reach(Reach::Active)
}
```

| Level | What reaches the app |
| --- | --- |
| `Basic` | Keystrokes and pointer movement. Most apps ignore clicks, drags and scrolling. This is the default |
| `Window` | Also right clicks and scrolling. As with a real pointer, a left click or drag in an inactive window can do no more than select that window |
| `Active` | Also left clicks and drags, in ordinary windows, web pages and apps that draw their own canvas. Adds up to 0.3 seconds to each click, drag and scroll |

`Active` tells the app it is active during a click, drag or scroll, then that it
is inactive again. The app can react as it does when you switch to it and away,
for example by closing a menu. To open a menu with a right click and keep it
open, use `Window`. Movement, keystrokes and `Press` don't tell the app anything.

Right before a left press, `Active` also sends the app a press far outside its
window. If the call then returns `STALE_ELEMENT`, `TARGET_OBSCURED` or
`INCONCLUSIVE`, nothing in the window was pressed, so you can list the surfaces
and try again. If the operator switches to the app themselves, input ends with
`PRESENTATION_VIOLATION`. A helper that is killed in the middle of an action can
leave the app believing it is active, until the operator next switches to it.

An app that asks macOS about the mouse, instead of reading the event, still sees
the operator's pointer position and buttons. Some games do. Web pages in WebKit
also see a drag move with no button pressed, so drag and drop can fail there. Use
`Shared` for those. During an `Active` drag, an app can also notice the operator's own pointer
movement.

`Window` and `Active` use private macOS calls that a system update can remove.
`set_reach` then returns `CAPABILITY_UNAVAILABLE` and the previous level stays in
use. The helper's source names these calls even if you never use them, and Apple
doesn't accept private calls in App Store apps.

## Move naturally and show a cursor

By default the pointer appears at each target at once, without any wait, and
isolated input shows nothing on screen. `set_pointer` changes either one, until
you call it again:

```rust
use canonic_driver_kit::{
    desktop::{Controller, Cursor, Motion, Pointer},
    error::Result,
};

fn introduce(desktop: &mut Controller) -> Result<()> {
    desktop.set_pointer(Pointer {
        motion: Motion::Natural,
        cursor: Some(Cursor { label: "QA agent".into(), ..Cursor::default() }),
    })
}
```

`Motion::Natural` travels to each target the way a hand does: it speeds up, slows
down near the target and bends a little, differently each time. Use it to test
hover effects and menus that follow the pointer. It adds up to 1.2 seconds per
action and needs a native timeout of at least 5 seconds. With `Shared`, the
pointer passes over whatever lies on the way, other apps included. With
`Isolated`, the app sees the part of the way that is inside its window, and the
first action starts at its target unless a cursor is shown. A `Drag` travels to
its start, then follows its own straight path. The target is checked again on
arrival. If that returns `STALE_ELEMENT`, `TARGET_OBSCURED` or `INCONCLUSIVE`,
the pointer moved but nothing was pressed, so you can list the surfaces and try
again.

`cursor` draws an arrow where the controller works, with the color and label you
choose. It works with either kind of movement. Give each agent its own. It is
only a picture: clicks go through it, and it disappears with the controller.
Each action puts it right above the target window, so windows that cover that
window cover the cursor too. Between actions it stays where it is, even if the
window moves or closes.

To see the cursor in a screenshot, recording or stream, set it first, then
capture a display. With `Application` scope that still shows only your app and
the cursor. Set `captured: false` to leave the cursor out. Two kinds of capture
never include it: those of a single window, and those with `Application` scope
and system sound, because macOS could add the sound of other apps with it.

## Capture and record

`screenshot` returns a PNG. `record` writes a new H.264 MP4 file at up to
30 frames per second, for at most 10 minutes. A surface larger than 4096 pixels
on a side is scaled down to fit. The file must not exist yet. Recording stops at
its limit, when you call `finish_recording`, or when the controller closes. Call
`finish_recording` to learn the file's length and size. Treat captures as
sensitive, because they show whatever is on screen.

## Watch live

`stream` sends one window or display to your application while you keep
controlling it. The result is a blocking iterator, so read it on its own thread:

```rust
use canonic_driver_kit::{
    desktop::{Controller, Packet, SurfaceId},
    error::Result,
    video::Frame,
};
use std::thread::{JoinHandle, spawn};
use tokio::sync::mpsc::Sender;

fn watch(desktop: &mut Controller, window: SurfaceId, viewer: Sender<Frame>) -> Result<JoinHandle<()>> {
    let stream = desktop.stream(window)?;
    Ok(spawn(move || {
        for packet in stream {
            match packet {
                Packet::Video(frame) => if viewer.blocking_send(frame).is_err() { break },
                Packet::Sound { source, samples, .. } => println!("{source:?}: {} samples", samples.len()),
            }
        }
    }))
}
```

Video is H.264 in Annex B form, with the same size and rate limits as a recording.
A still picture repeats about once a second, and a keyframe comes at least every
three seconds, so a new viewer can start at any time. Sound is 48 kHz stereo.
Video and sound times count from the same start.

To show the video in Driver Kit's private viewers, enable the `media` feature
and pass the receiving half of that channel to `Media::video_preview`. Viewers
get no sound.

Capture goes on until you call `stop_stream` or close the controller, even when
nothing reads the stream. Stop it when your last viewer leaves. The iterator also
ends by itself when the window closes or the operator stops sharing. A reader
that falls 256 packets behind loses what follows, and video resumes at a
keyframe. That is about eight seconds of moving video without sound. One controller runs one stream at a time, alongside a recording if you
want both.

## Add sound

`sound` in the grant adds sound to every recording and stream of that controller.
It needs `capture: Capture::Recording`.

- `system` captures what apps play. With `Application` scope you hear only that
  app, even when you capture a display. macOS groups sound by whatever launched
  an app, so open the app through Finder, `open` or `NSWorkspace`. For an app that
  your program started directly as a child process, opening the controller
  returns `CAPABILITY_UNAVAILABLE`.
- `microphone` captures the default microphone, whatever the scope. Ask the
  people in the room first.

## Recover from a refusal

| Code | What to do |
| --- | --- |
| `STALE_ELEMENT` | List the surfaces again |
| `ELEMENT_NOT_FOUND` | `Press` found no enabled control at that point. Pick another point, or send `Click` |
| `TARGET_OBSCURED` | The point or drag path isn't over the app's window. Pick another one, or send `Focus` if you have `Shared` |
| `INCONCLUSIVE` | The action ran out of time before pressing anything, or macOS didn't answer. Try again, with a longer native timeout if it repeats |
| `TARGET_NOT_FOCUSED` | Send `Focus`, then type again |
| `PERMISSION_DENIED` | The grant or the system permission doesn't cover the call |
| `INPUT_UNCERTAIN` | The input may have arrived. Close the controller and check the app before sending more |
| `PRESENTATION_VIOLATION` | The app came to the front within a second of isolated input. That input or the next one returns this. Close the controller |
| `RECORDING_FAILED` | No usable recording exists. If `record` then returns `TARGET_BUSY`, close the controller |
| `TARGET_BUSY` | From `record` or `stream`, one is already running. Call `finish_recording` or `stop_stream` first |
| `STREAM_FAILED` | The live stream didn't start, or the system didn't confirm that it stopped and may still be capturing. Close the controller, then open a new one |
| `TARGET_EXITED` | The app quit. You can still call `finish_recording` |
