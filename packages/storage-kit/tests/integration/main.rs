//! Behavior through the public interface, in folders each test owns.

mod files;
mod folders;
mod locks;
mod pages;

use canonic_storage_kit::{Folder, PageLimit, Storage};
use tempfile::TempDir;

/// Storage in a temporary folder that is deleted with the returned guard.
fn storage() -> (TempDir, Storage) {
    let root = tempfile::tempdir().unwrap();
    let storage = Storage::under(root.path().join("acme"));
    (root, storage)
}

/// The first page of names inside `folder`.
fn names(storage: &Folder, folder: &str) -> Vec<String> {
    storage
        .list(folder, None, PageLimit::default())
        .unwrap()
        .names
}
