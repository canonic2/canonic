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

## Move the mouse naturally in a browser

By default the mouse appears at each target at once and nothing waits. To test
hover effects and menus that follow the mouse, ask for natural movement when you
create a context or launch a browser:

```json
{"viewport": {"width": 1280, "height": 720}, "deviceScaleFactor": 1, "pointerMotion": "natural"}
```

In Rust, set `pointer_motion: Motion::Natural` in `ContextOptions`. The mouse
then travels to the target of every click, hover, check, drag and wheel action in
that context. Each movement takes up to 1.2 seconds, and an element `drag` in
Chrome makes two. Allow for that in the request's timeout, above all for a batch.
Other contexts aren't affected.

The page can react while the mouse is on its way, so it may already have seen
movement when an error says that the action wasn't sent. An element action finds
and checks its element again when the mouse arrives. Coordinate input goes to the
point you gave, whatever is there by then. If the page navigates on the way, the
action is refused.

Some input keeps its own path: touch, a `mouse_move` with `steps` above 1, and
everything a person does through the viewer. In Firefox and WebKit:

- An element `drag` travels to its start, then drags at once. To drag naturally,
  send `mouse_down`, `mouse_move` and `mouse_up`.
- The mouse travels to the middle of an element, and the action then picks its
  own point on it.
- With `force`, an element that isn't on the page yet is reached at once.

## Use a mouse on Android and iPad

Plan an action with `pointer::Mouse`, then play the plan on the device:

```rust
use canonic_driver_kit::{mouse::Button, pointer::{Mouse, MouseAction}, ui::Point};

let click = Mouse {
    action: MouseAction::Click {
        at: Point { x: 0.5, y: 0.4 },
        button: Button::Right,
        count: 1,
        modifiers: vec![],
    },
    travel_from: None,
};
android.play(serial, &click.plan()?, None, timeout).await?;
```

Points are fractions of the display. `MouseAction` has `Move`, `Click`, `Drag` and
`Scroll`. A click takes the left, right or middle button, one to three presses,
and the modifiers `shift`, `control`, `alt` and `meta`. Each action is complete:
no button stays down afterwards. Apps receive real mouse events, so hover
effects, right-click menus and drag selection react as they do to a mouse.

| Target | How to play the plan |
| --- | --- |
| Android | `android::Android::play`. Android may not draw its mouse cursor. |
| iPad | `ios::Runner::play`, through the bundled XCTest runner. XCTest confirms a move or a scroll about five seconds later. |
| iPhone | Mouse actions return `CAPABILITY_UNAVAILABLE`, because an iPhone has no mouse pointer. |
| iOS Simulator | `simulator::input::protocol::Action::play` takes natural swipes only and refuses mouse actions. |

The mouse appears at its target at once. To let it travel there as a person's
hand would, set `travel_from` to where it was, which is `MouseAction::end` of the
action before. A drag then bends and changes speed too, in the same
`duration_ms`. The way there takes up to 1.2 seconds. Allow for it in the timeout,
along with the drag and a few seconds to start the helper on the device. When an
Android timeout ends first, the device still finishes the action.

`pointer::natural_swipe` plans a finger's swipe that bends slightly and speeds
up. It takes the same time as a plain swipe and plays on Android, on iPhone and
iPad through the XCTest runner, and in the iOS Simulator. Other swipes stay
straight.

After `OUTCOME_UNKNOWN`, the device may have received part of the input. Look at
the screen before you act again.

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
