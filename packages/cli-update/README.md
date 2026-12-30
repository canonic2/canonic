# CLI updates

The Canonic commands use this internal Rust crate to compare release versions,
display terminal progress and run the embedded installers. The website serves
the same templates with update mode disabled. Its release key and the key in
`src/installer/` must match.

The installer reports a validated version before it writes to the installation.
The host either stops the check or allows that exact release to proceed.
Only the installer owns staging, archive verification, publication and cleanup.
The host owns command parsing, error reporting and structured output.

From this folder, run `cargo test --lib` for release selection, rendering and
offline installer fixtures. Run `cargo fmt` to format the crate.
