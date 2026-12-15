//! Checkouts: the ordinary Git and optional Gate providers, revised checkout
//! preparation attempts and copied checkout paths.
pub(crate) mod base;
pub(crate) mod copy;
pub(crate) mod gate;
pub(crate) mod git;
pub(crate) mod hooks;
pub(crate) mod preparation;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

/// One caller's turns, keyed by path.
pub(crate) type Turns = OnceLock<Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>>;

/// The turn for `path` in `turns`: callers in this process that hold it run
/// one at a time. Other processes do not see it.
pub(crate) fn turn(turns: &'static Turns, path: &Path) -> Arc<Mutex<()>> {
    let mut turns = turns
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Arc::clone(turns.entry(path.to_owned()).or_default())
}
