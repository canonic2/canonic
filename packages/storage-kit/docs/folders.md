# Folders

An application has five folders. Choose by asking whether the file should
follow the user to another computer and what happens if it is deleted.

| Folder | Use it for | If it is deleted |
| --- | --- | --- |
| `settings()` | Choices the user made, references to secrets kept elsewhere | The user sets the application up again |
| `data()` | Content kept for the user, such as databases and downloaded tools | The user loses content |
| `state()` | Facts about this computer: approvals, history, logs, locks | The application forgets, and may ask again |
| `cache()` | Files the application can create again | Nothing but time |
| `runtime()` | Sockets and process files of something that is running | Running processes lose contact |

Only settings are meant to be synced between computers. Keep passwords and
tokens out of every folder: store them in the system's credential store and
save a reference in the settings. Keep paths and other facts that differ
between computers in `state()`.

## Locations

For an application named `acme`:

| Folder | macOS | Linux | Windows |
| --- | --- | --- | --- |
| `settings()` | `~/Library/Application Support/acme/settings` | `~/.config/acme` | `%APPDATA%\acme` |
| `data()` | `~/Library/Application Support/acme/data` | `~/.local/share/acme` | `%LOCALAPPDATA%\acme\data` |
| `state()` | `~/Library/Application Support/acme/state` | `~/.local/state/acme` | `%LOCALAPPDATA%\acme\state` |
| `cache()` | `~/Library/Caches/acme` | `~/.cache/acme` | `%LOCALAPPDATA%\acme\cache` |
| `runtime()` | `~/Library/Application Support/acme/run` | `$XDG_RUNTIME_DIR/acme` | `%LOCALAPPDATA%\acme\run` |

On Linux, absolute paths in `XDG_CONFIG_HOME`, `XDG_DATA_HOME`,
`XDG_STATE_HOME` and `XDG_CACHE_HOME` replace the defaults above. Without
`XDG_RUNTIME_DIR`, as in many containers, `runtime()` is `.run` inside the state
folder. If these variables put another folder inside the settings folder,
`for_user` returns `Error::SharedSettings`, because settings must be able to
move on their own.

`Storage::under(root)` uses `settings`, `data`, `state`, `cache` and `run`
inside `root` on every platform.

## Keep settings somewhere else

The settings folder can be a link to another folder, such as one in a synced
drive or a Git repository. Storage Kit follows that link, and a link higher up
the path. If the destination is missing, for example because a drive isn't
connected, reads and writes return `Error::Unavailable`. Report it to the user
instead of continuing with default settings.

Storage Kit notices a missing place only through a link. A `Storage::under` root
on a drive that isn't connected looks like a first use, and so does a link to an
empty mount point. Link to a folder inside the drive, or check that the
root is there before you use it.

On Windows, files inherit the permissions of the folder they are in. Keep a
linked folder or your own root somewhere only the user can read.

## Databases and sockets

For a file that another library opens, create the folder and take its path:

```rust,no_run
# use canonic_storage_kit::Storage;
# let storage = Storage::for_user("acme")?;
let database = storage.data().prepare()?.join("history.db");
let socket = storage.runtime().prepare()?.join("acme.sock");
# Ok::<(), canonic_storage_kit::Error>(())
```

Systems limit the length of a socket's path to about 100 bytes. Keep the
application and socket names short, and report a path that is too long.
