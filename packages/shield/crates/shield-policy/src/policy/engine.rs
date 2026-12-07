//! Pack compatibility for a request running under a verified MCP generation.
use semver::Version;
use std::{cell::RefCell, marker::PhantomData, rc::Rc};

thread_local! {
    static VERIFIED: RefCell<Option<Version>> = const { RefCell::new(None) };
}

#[must_use]
pub fn verified() -> Option<Version> {
    VERIFIED.with(|version| version.borrow().clone())
}

///
/// # Errors
/// Returns a parse error when the embedded release version is invalid.
pub fn current() -> Result<Version, semver::Error> {
    verified().map_or_else(|| Version::parse(env!("CARGO_PKG_VERSION")), Ok)
}

/// The caller may select only a native worker build authenticated against
/// the resident policy fingerprint. This never changes native hook behavior.
#[must_use]
pub fn enter(version: Option<Version>) -> Scope {
    Scope(VERIFIED.replace(version), PhantomData)
}

pub struct Scope(Option<Version>, PhantomData<Rc<()>>);

impl Drop for Scope {
    fn drop(&mut self) {
        VERIFIED.replace(self.0.take());
    }
}
