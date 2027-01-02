# Storage Kit

Give a Rust application the right per-user folders on macOS, Linux and
Windows, and read and write its files there safely.

`canonic-storage-kit` separates files by how long they matter and whether they
can leave the computer: settings, data, state, cache and runtime files. Files
are replaced in one step, kept in the user's own folders and protected by locks
between processes. Settings can move to a folder that iCloud Drive, Dropbox or
another service syncs.

## Add the library

Storage Kit requires Rust 1.102 or newer. Until Rust 1.102 reaches the stable
channel, build with a nightly toolchain; `nightly-2026-11-09` is known to work.

```sh
cargo add canonic-storage-kit
```

## Save a setting

```rust,no_run
use canonic_storage_kit::Storage;

fn main() -> canonic_storage_kit::Result<()> {
    let storage = Storage::for_user("acme")?;
    storage.settings().write("theme.json", br#"{"name":"dark"}"#)?;
    Ok(())
}
```

On macOS this writes
`~/Library/Application Support/acme/settings/theme.json`.

## Documentation

- [Quick start](docs/getting-started.md) saves and reads a file, and changes it
  while another process may be using it.
- [Let people move their settings](docs/moving-settings.md) adds a command for
  keeping settings in a synced folder.
- [Folders](docs/folders.md) lists every location and what belongs in it.
- [Files and locks](docs/files.md) covers names, limits, links and errors.

## Development

See [Development](DEVELOPMENT.md) for the individual checks.

## License

Storage Kit is subject to the [Canonic Proprietary License](LICENSE).
Third-party components retain their own licenses and notices.
