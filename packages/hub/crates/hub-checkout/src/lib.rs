//! Native checkout providers and copy effects, independent of workspace lifecycle.
//! The caller owns admission, journals, retries and all manager authority.
pub mod base;
pub mod copy;
pub mod gate;
pub mod git;
pub mod reference;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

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
