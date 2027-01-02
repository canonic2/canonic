# Files and locks

`Folder` reads and writes whole files. It suits settings and small records. For
databases, logs and large files, get the path from `Folder::prepare` and open
them yourself.

`Settings`, which `storage.settings()` returns, has the same `read`, `write`,
`replace`, `remove` and `list`. It has no `prepare`, because settings
[can move](moving-settings.md).

## Names

A name is relative to its folder and uses `/` between parts on every platform,
such as `credentials/bank.json`. It has at most 128 characters in all. Each
part:

- uses the lowercase letters `a` to `z`, digits, `.`, `-` and `_`;
- starts with a letter or digit and doesn't end with `.`;
- isn't a name Windows reserves, with or without an extension: `con`, `prn`,
  `aux`, `nul`, `com0` to `com9` and `lpt0` to `lpt9`.

Application and lock names follow the same rules and have a single part. The
rules make a name mean the same file on every filesystem. Another name returns
`Error::InvalidName` before anything is touched. To store something under a name
the user typed, save that name inside the file and use a simpler one for the
file itself.

## Writing

`write` and `replace` prepare the complete file beside its destination and
then put it in place in one step. Readers see the old contents or the new ones.
If a write fails, the old contents stay.

| Method | Use it when |
| --- | --- |
| `write` | The new contents don't depend on the old ones |
| `replace` | You read the file first and want to notice a change made since |

`replace` compares the file with what you read right before it puts the new
contents in place. A program that saves in the moment between the two can still
lose its change, so take a [lock](#locks) in every process of your application.

On macOS and Linux, new folders and files are private to the user: folders are
created with mode `0700` and files with `0600`. A folder that already exists
keeps its permissions. On Windows, files inherit their permissions, which are
private in the user's own application folders.

Windows refuses to replace a file while another program has it open, such as a
virus scanner or a sync client. Writes try again for up to half a second before
they return `Error::Io`.

Files are limited to 16 MiB. A larger one returns `Error::TooLarge`.

## Listing

`list` returns the names of the files directly inside a folder, or at the top
for `""`, in alphabetical order. It leaves out folders, links and names that
Storage Kit wouldn't write, such as `.DS_Store`. Names come in pages of 50 by
default and 100 at most:

```rust
use canonic_storage_kit::{PageLimit, Storage};
# let root = tempfile::tempdir().unwrap();
# let storage = Storage::under(root.path());

let mut after = None;
loop {
    let page = storage
        .settings()
        .list("credentials", after.as_deref(), PageLimit::default())?;
    for name in &page.names {
        println!("{name}");
    }
    after = page.next;
    if after.is_none() {
        break;
    }
}
# Ok::<(), canonic_storage_kit::Error>(())
```

## Links

The folder itself may be a link. A symbolic link inside it returns
`Error::Linked`, because replacing a linked file would detach it from its
destination. To keep settings elsewhere, [move them](moving-settings.md).

## Locks

`Storage::lock` excludes other processes that take a lock with the same name,
and waits up to the time you give it. The lock ends when its value is dropped,
or when the process ends.

A lock doesn't stop programs that ignore it, such as a text editor. Locks are
kept in the state folder, so they are never synced and don't exclude other
computers.

## Errors

| Error | Meaning | What to do |
| --- | --- | --- |
| `NoHome` | The system reports no home folder for this user | Ask for a folder and use `Storage::under` |
| `SharedSettings` | The environment puts another folder inside the settings folder | Ask the user to change `XDG_CONFIG_HOME` |
| `InvalidName` | The name wouldn't work on every platform | Choose another name |
| `InvalidLimit` | A page limit is 0 or more than 100 | Use 1 to 100 |
| `Unavailable` | The folder links to somewhere that is missing, or settings moved to a folder that can't be reached | Ask the user to reconnect or sign in to it |
| `InvalidFolder` | Settings can't move to this folder | Use an absolute path outside the application's own folders |
| `Different` | Both folders have a different version of these settings. Nothing moved | Ask which version to keep and pass a `Prefer` |
| `Damaged` | The record of where settings moved can't be read | Show the message, which names the file to delete |
| `Linked` | A file or folder inside is a link | Ask the user to link the whole folder instead |
| `NotFile`, `NotFolder` | Something else has that name | Name the path in your message |
| `TooLarge` | The contents exceed 16 MiB | Open the file yourself |
| `Changed` | The file changed since it was read | Read it again and repeat the change |
| `Busy` | Another process held the lock, or was changing settings, for the whole wait | Try again later |
| `Io` | The system refused the operation | Show the path and the cause |
