# Quick start

Ask a question in the terminal with one function call, then see how a component
fits into an interface you render yourself.

## Before you begin

You need Rust 1.102 or newer, a Rust application, and an interactive terminal.

## 1. Add the library

```sh
cargo add canonic-tui-kit
```

Rust code imports the crate as `canonic_tui_kit`.

## 2. Ask a question

Save this as your application's `src/main.rs`:

```rust,no_run
use canonic_tui_kit::runtime::prompts::choose;
use std::io;

fn main() -> io::Result<()> {
    let environments = ["Local", "Staging"];
    let choices = environments.map(String::from).to_vec();
    match choose("Environment", choices, Some(0))? {
        Some(index) => println!("Using {}", environments[index]),
        None => println!("Nothing selected"),
    }
    Ok(())
}
```

Run `cargo run`. Use the arrow keys and Enter to choose, and the program prints
your choice. Escape or Ctrl-C prints `Nothing selected`; leaving the prompt never
picks the default.

The prompt owns the terminal while it is open and restores it afterwards. An
unsupported terminal returns an error, so keep your own plain and structured
output for noninteractive runs.

## 3. Use a component in your own interface

<a id="use-components-in-your-application"></a>

Components also work without a prompt. They take input events and return actions:

```rust
use canonic_tui_kit::{picker::{Action, Picker}, event::{Event, KeyCode, KeyEvent, KeyModifiers}};

let mut picker = Picker::new("Review", vec!["Allow once".into(), "Cancel".into()], Some(1));
let result = picker.update(&Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
assert_eq!(result, Action::Selected(1));
```

The host dispatches events and renders components in its Ratatui frame. Components
return actions; the host decides how to execute or reject them.
`TerminalSession` is an optional host helper for one full-screen event loop;
inline integrations can own their own runtime. Never acquire another terminal
session for a nested picker.

## Next steps

- [Build consistent CLI prompts](cli-prompts.md) for guided steps, multiple
  choices, text input and reviews.
- [Components and gallery](usage.md) to try each component and learn its keys,
  states and host responsibilities.
