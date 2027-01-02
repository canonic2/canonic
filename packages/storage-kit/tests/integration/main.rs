//! Behavior through the public interface, in folders each test owns.

mod files;
mod folders;
mod locks;
mod pages;
mod settings;

use canonic_storage_kit::{PageLimit, Settings, Storage};
use tempfile::TempDir;

/// Storage in a temporary folder that is deleted with the returned guard.
fn storage() -> (TempDir, Storage) {
    let root = tempfile::tempdir().unwrap();
    let storage = Storage::under(root.path().join("acme"));
    (root, storage)
}

/// The first page of names inside `folder`.
fn names(settings: &Settings, folder: &str) -> Vec<String> {
    settings
        .list(folder, None, PageLimit::default())
        .unwrap()
        .names
}
