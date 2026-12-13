//! Pack compatibility for a request running under a verified MCP generation.
use semver::{Version, VersionReq};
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

/// Whether a pack's Shield requirement accepts `running`. A prerelease build
/// such as `0.84.0-dev.1` counts as the release it leads to, since semver
/// otherwise makes every plain bound reject it.
#[must_use]
pub fn supports(requirement: &VersionReq, running: &Version) -> bool {
    requirement.matches(running) || requirement.matches(&release(running))
}

/// The release `version` belongs to, without prerelease or build labels.
pub(super) fn release(version: &Version) -> Version {
    Version::new(version.major, version.minor, version.patch)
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
