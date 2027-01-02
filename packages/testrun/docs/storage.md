# Keep settings on several computers

Testrun's settings hold your [saved logins](credentials.md): the site, the
sign-in page and where to find the password, never the password itself. Move
them to a folder that iCloud Drive, Dropbox, Google Drive or OneDrive syncs, and
your other computers can use them too.

## Move your settings

```sh
testrun storage move
```

Testrun lists the synced folders it finds on this computer. Choose one, check
the review and confirm. Settings go to `Canonic/testrun` inside that folder.

Run the same command on your other computer and choose the same service. Testrun
adds the settings that are already there. If a setting differs, it asks which
version to keep.

Then approve each login on that computer with `testrun credential add` and its
name. A synced file can't approve itself, so a changed file never sends your
password to another site.

## Use another folder or Git

```sh
testrun storage move --folder ~/dotfiles
```

The folder has to exist. Testrun saves files there and leaves commits, pulls and
merges to you.

## Move without questions

```sh
testrun storage move --to icloud --yes
```

`--to` takes `icloud`, `dropbox`, `google-drive`, `onedrive` or `computer`. Add
`--keep current` or `--keep chosen` to settle settings that differ. If a service
has several accounts on this computer, give the path of one with `--folder`.

## Check where settings are

```sh
testrun storage show
```

Add `--json` for structured output. It lists up to 16 second copies and their
number.

If the folder can't be reached, Testrun uses the last copy on this computer and
can't save changes. Reconnect the drive or sign in to the service.

To bring settings back to this computer, run
`testrun storage move --to computer`. Your other computers keep using the
folder. If it is gone for good, add `--last-copy` to continue with the copy on
this computer.

## Choose between two versions

If two computers change the same login, a sync service keeps both versions.
`testrun storage show` tells you, and `testrun storage conflicts` asks which one
to keep. In a script, give the second copy's path and add `--keep setting` or
`--keep copy`.

## What stays on each computer

Passwords, approvals, history and downloaded tools never move. Approve your
logins once on each computer.

macOS can ask whether your terminal may open the synced folder. Allow it, or
Testrun can't read the settings there.

On macOS 13 and earlier, turn off **Optimize Mac Storage** if you use iCloud
Drive. It can hide files that Testrun needs.
