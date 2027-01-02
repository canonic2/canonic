# Let people move their settings

People with two computers want the same settings on both. Storage Kit can keep
an application's settings in a folder that iCloud Drive, Dropbox, Google Drive
or OneDrive syncs, or in any other folder, such as a Git repository. The
service does the syncing. Your application keeps calling `storage.settings()`.

Only settings move. Data, state, cache and runtime files always stay on the
computer, so keep approvals and paths in `state()`, and passwords in the
system's credential store.

## Add the command

The `command` feature has a ready-made command for applications that use
[clap](https://docs.rs/clap) 4:

```sh
cargo add canonic-storage-kit --features command
```

```rust,ignore
use canonic_storage_kit::{
    Storage,
    command::{self, App, Command},
};

#[derive(clap::Subcommand)]
enum Commands {
    /// Choose where your settings are kept.
    #[command(subcommand)]
    Storage(Command),
}

fn storage(command: Command, terminal: bool) -> command::Result<()> {
    let app = App {
        name: "acme",
        folder: "Acme/reports",
    };
    let storage = Storage::for_user(app.name)?;
    let reply = command::run(command, storage.settings(), app, terminal)?;
    println!("{}", reply.text());
    Ok(())
}
```

`App::folder` is the application's own folder inside the one a person chooses.
Keep it the same between releases, because other computers look for the same
name. Give each application a different one.

`terminal` says whether a person can answer questions. `Reply` and the code
from `Error::code` can be serialized for structured output.

## What people can do

| Command | Result |
| --- | --- |
| `acme storage show` | Shows where settings are and whether the folder can be reached |
| `acme storage move` | Lists the synced folders on this computer, shows what changes, then moves |
| `acme storage move --to icloud --yes` | Moves without questions. `--to` also takes `dropbox`, `google-drive`, `onedrive` and `computer` |
| `acme storage move --folder ~/dotfiles --yes` | Uses another folder. It has to exist |
| `acme storage conflicts` | Chooses between a setting and the second copy a sync service made |
| `acme storage conflicts FILE --keep copy` | Keeps that second copy without questions. `--keep setting` deletes it |

A move copies the files, reads them back and then switches. If it fails before
that, settings stay where they were. The earlier folder keeps its files.

On the next computer, the same command finds the settings that are already in
the folder and joins them with the ones there. If both have a different version
of a setting, the person chooses, or a script passes `--keep current` or
`--keep chosen`.

## When the folder can't be reached

Each computer keeps a copy of the settings it has read. When a drive is
disconnected or a service is signed out, reads return that copy and changes fail
with `Error::Unavailable`. A setting this computer has no copy of is also an
error, not a missing file.

Services download files one by one, so a file can be missing from a folder that
is there. Reads then return this computer's copy too, until the file arrives.
`Settings::remove` leaves a record in the folder, which tells other computers
that a setting is gone. Removing settings by deleting their files doesn't.

To change a setting you read, use `Settings::replace`. It refuses the change if
what you read was an older copy.

Use `location` to tell people which settings they are looking at:

```rust
use canonic_storage_kit::{Location, Storage};
# let root = tempfile::tempdir().unwrap();
# let storage = Storage::under(root.path());

if let Location::Offline(folder) = storage.settings().location()? {
    eprintln!("{} can't be reached. Using the last copy.", folder.display());
}
# Ok::<(), canonic_storage_kit::Error>(())
```

`acme storage move --to computer --last-copy --yes` stops using a folder that
won't come back, or that has a setting this computer can't read.

## When two computers change the same setting

Services keep both versions and give one of them another name, such as
`bank (conflicted copy).json`. `storage show` counts these files and
`storage conflicts` settles them. Git doesn't make second copies: people commit,
pull and merge that folder themselves.

Storage Kit's own locks don't reach other computers. Save small files that each
hold one thing, such as one login, so that two computers seldom change the same
one.

## Before you offer it

- Treat settings as input. Another computer, or anyone who can write to the
  folder, can change them. Keep an approval in `state()` or the credential
  store for a setting that decides where a secret goes, and compare it before
  use.
- Save what is true on every computer. Write `1password`, not the path of its
  program.
- Read a setting when you need it instead of once at startup, so that changes
  from other computers arrive.

## Known limits

- macOS can ask whether an application may open a synced folder. If a person
  refuses, the folder counts as one that can't be reached.
- On macOS 13 and earlier, iCloud Drive can replace a file with a hidden
  placeholder. A computer that has read the setting uses its copy. On another
  one the setting looks missing. Turn off **Optimize Mac Storage**, or use
  another folder.
- In the same way, a setting this computer never read looks missing until the
  service has downloaded it.
- OneDrive can name a second copy after the computer. If that name has only
  lowercase letters, digits and `-`, as in `bank-laptop.json`, it looks like
  another setting.
- A second copy of a whole folder, such as `logins (1)`, isn't reported. Neither
  is a second copy whose setting was removed.
- `--to` finds a service's folder in its usual place. For a folder that was
  moved or has a translated name, use `--folder`.
- A folder can remain after its service was turned off. Storage Kit finds the
  folder but can't tell whether it is still synced.

## Build your own

The command uses the library's public methods, so an application with a window
can do the same:

- `synced` lists the synced folders it finds.
- `Settings::compare` shows what a move would copy, add and replace.
- `Settings::move_to` and `Settings::move_back` move settings.
- `Settings::use_last_copy` leaves a folder that can't be reached, and
  `Settings::move_last_copy_to` leaves it for another folder.
- `Settings::conflicts` and `Settings::settle` handle second copies.
