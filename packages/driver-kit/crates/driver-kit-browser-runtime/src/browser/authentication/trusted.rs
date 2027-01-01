//! In-process, single-use authentication. No socket or serializable value channel.
use super::{Error, Instant, MAX_VALUE_BYTES, Reference, Secret, Values};
use std::sync::{Arc, Mutex};

type Read = Box<dyn FnOnce(std::time::Instant) -> Option<Values> + Send>;

struct Pending {
    page: Reference,
    origin: String,
    account: String,
    active: Box<dyn Fn() -> bool + Send + Sync>,
    read: Mutex<Option<Read>>,
}

/// One attempt bound to a private, previously unshared page. Clones share consumption.
/// Only trusted hosts can supply the callbacks. Never attach it to an agent-supplied journey.
#[derive(Clone)]
pub struct TrustedLogin(Arc<Pending>);

impl std::fmt::Debug for TrustedLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TrustedLogin(..)")
    }
}

impl Values {
    /// Construct an ephemeral reply inside the trusted callback.
    #[must_use]
    pub fn login(username: Option<&str>, password: &str, otp: Option<&str>) -> Option<Self> {
        if [username, Some(password), otp]
            .into_iter()
            .flatten()
            .any(|s| s.is_empty() || s.len() > MAX_VALUE_BYTES || s.contains('\0'))
        {
            return None;
        }
        let secret = |s: &str| Secret(s.to_owned());
        Some(Self {
            username: username.map(secret),
            password: secret(password),
            otp: otp.map(secret),
        })
    }
}

impl TrustedLogin {
    /// Read on a blocking worker only after page checks. Recheck authority before entry.
    pub fn new(
        page: Reference,
        origin: String,
        account: String,
        active: impl Fn() -> bool + Send + Sync + 'static,
        read: impl FnOnce(std::time::Instant) -> Option<Values> + Send + 'static,
    ) -> Self {
        Self(Arc::new(Pending {
            page,
            origin,
            account,
            active: Box::new(active),
            read: Mutex::new(Some(Box::new(read))),
        }))
    }

    pub(super) fn check(&self) -> Result<(), Error> {
        if (self.0.active)() {
            Ok(())
        } else {
            Err("ACCESS_DENIED".into())
        }
    }

    pub(super) async fn resolve(
        &self,
        page: Reference,
        account: &str,
        origin: &str,
        deadline: Instant,
    ) -> Result<Values, Error> {
        if page != self.0.page || origin != self.0.origin || account != self.0.account {
            return Err("ACCESS_DENIED".into());
        }
        self.check()?;
        let read = self
            .0
            .read
            .lock()
            .map_err(|_| "BROKER_REFUSED")?
            .take()
            .ok_or("ACCESS_DENIED")?;
        let join = tokio::task::spawn_blocking(move || {
            if Instant::now() >= deadline {
                return None;
            }
            read(deadline.into_std())
        });
        tokio::time::timeout_at(deadline, join)
            .await
            .map_err(|_| "BROKER_TIMEOUT")?
            .map_err(|_| "BROKER_REFUSED")?
            .ok_or_else(|| "BROKER_REFUSED".into())
    }
}
