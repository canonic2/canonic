# Quick start

Save a setting, read it back and change it while other processes may be doing
the same.

## Open the application's storage

Create one `Storage` with your application's name. It touches no files yet.

```rust,no_run
use canonic_storage_kit::Storage;

let storage = Storage::for_user("acme")?;
println!("{}", storage.settings().path().display());
# Ok::<(), canonic_storage_kit::Error>(())
```

The name becomes part of every path, so keep it the same between releases.

## Save and read a file

Each folder stores whole files of bytes. Use the format your application
already has, such as JSON.

```rust
use canonic_storage_kit::Storage;
# let root = tempfile::tempdir().unwrap();
# let storage = Storage::under(root.path());

let settings = storage.settings();
assert_eq!(settings.read("theme.json")?, None);

settings.write("theme.json", b"dark")?;
assert_eq!(settings.read("theme.json")?.as_deref(), Some(&b"dark"[..]));
# Ok::<(), canonic_storage_kit::Error>(())
```

`read` returns `None` when the file doesn't exist. Missing folders are created
by the first write.

## Change a file safely

Two processes that read a file, change it and write it back can undo each
other's work. Take a lock around all three steps, and pass what you read to
`replace` so that it can notice an edit from a program that takes no lock.

```rust
use canonic_storage_kit::Storage;
use std::time::Duration;
# let root = tempfile::tempdir().unwrap();
# let storage = Storage::under(root.path());

let _lock = storage.lock("settings", Duration::from_secs(5))?;
let current = storage.settings().read("recent")?;
let mut next = current.clone().unwrap_or_default();
next.extend_from_slice(b"report.pdf\n");
storage.settings().replace("recent", &next, current.as_deref())?;
# Ok::<(), canonic_storage_kit::Error>(())
```

If the file changed in between, `replace` writes nothing and returns
`Error::Changed`. Read the file again and repeat the change.

## Use temporary storage in tests

`Storage::under` keeps every folder below one you choose, so tests never touch
the user's files.

```rust
use canonic_storage_kit::Storage;

let root = tempfile::tempdir().unwrap();
let storage = Storage::under(root.path());
assert!(storage.settings().path().starts_with(root.path()));
```

Next, see [which folder to use](https://github.com/canonic2/canonic/blob/main/packages/storage-kit/docs/folders.md)
for each kind of file.
