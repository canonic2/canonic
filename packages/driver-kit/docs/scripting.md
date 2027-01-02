# Run scripts on macOS

`desktop::scripting` runs AppleScript and JavaScript for Automation. Use it to
work with an application's own commands and documents, such as reading the open
mailbox or exporting a file, without finding controls on screen.

```rust
use canonic_driver_kit::{desktop::scripting::{Language, Script}, error::Result};

async fn first_line(document: &str) -> Result<String> {
    let mut script = Script::new(Language::AppleScript, r#"
        on run argv
            tell application "TextEdit"
                return paragraph 1 of document (item 1 of argv)
            end tell
        end run
    "#);
    script.arguments = vec![document.into()];
    script.run().await
}
```

Pass values in `arguments` instead of inserting them into the script text, so
quotes in a value can't change the script. JavaScript receives them in
`function run(argv)`.

## Know what a script can do

Driver Kit doesn't restrict scripts. Your application decides which ones to run.
A script starts with your application's own rights. It can control other
applications, run shell commands with `do shell script`, and bring windows to
the front. It can also ask the user for an administrator password.

macOS has its own limits. It asks the user before your application controls
another one for the first time. Your application needs:

- `NSAppleEventsUsageDescription` in its `Info.plist`;
- the `com.apple.security.automation.apple-events` entitlement, if it uses the
  Hardened Runtime;
- an entitlement that covers the applications it controls, if it's sandboxed;
- Accessibility access, for scripts that click or type through System Events.

## Choose the options

| Field | Use |
| --- | --- |
| `source` | `Source::Text`, or `Source::File` with the absolute path of a text or compiled script |
| `language` | `AppleScript` or `JavaScript`. A compiled script keeps its own language |
| `arguments` | Text values for the script's `run` handler |
| `literal` | Returns the value as source. A list comes back as `{"a", "b"}` instead of `a, b` |
| `timeout` | 30 seconds unless you change it. Allow time for the user to answer a permission prompt |

In JavaScript, return `JSON.stringify(value)` to get structured data. A result
can be up to 8 MiB. Text a script writes with `log` or `console.log` isn't returned.

## Find an application's commands

`scripting::dictionary` returns the commands, classes and properties an
application offers to scripts, as XML. It uses Apple's `sdef` tool, which needs
Xcode. Applications without a dictionary return `PLATFORM_FAILED`. You can still
control their windows through System Events.

## Handle errors

| Code | What to do |
| --- | --- |
| `SCRIPT_FAILED` | Read `message` and `number` in the details |
| `TIMEOUT` | The script and its shell commands were stopped. A command that detached itself can still be running, and applications may have acted already, so check before running it again |
| `INVALID_ARGUMENT` | Use an absolute path to an existing file, and arguments without NUL characters |
| `CAPABILITY_UNAVAILABLE` | Scripts need macOS |

Common script error numbers:

| Number | Meaning |
| --- | --- |
| `-1743` | The user hasn't allowed your application to control that one. They can change it in System Settings, under Privacy & Security, Automation |
| `-1728` | The object doesn't exist, such as a document that isn't open |
| `-600` | The application isn't running |
| `-2741` | The script has a syntax error |
