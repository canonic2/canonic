# Changelog

## 0.1.0

- Added `Storage`, which gives an application its standard settings, data, state, cache and runtime folders on macOS, Linux and Windows.
- Added `Folder`, which reads, writes, replaces, lists and removes whole files, and `Storage::lock`, which excludes other processes while a file changes.
- Added `Settings`, which can move to a folder that another program syncs. Each computer keeps the last copy it has read for when that folder can't be reached.
- Added the `command` feature, with a `storage` command that shows where settings are, moves them to iCloud Drive, Dropbox, Google Drive, OneDrive or another folder, and settles conflicting copies.
