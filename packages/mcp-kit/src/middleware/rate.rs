//! Monotonic, fixed windows with bounded key and entry counts.

use super::{Layer, Next};
use crate::{
    RpcError, rpc,
    stdio::{Context, Outcome, Request},
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type Scope = dyn Fn(&Request, &Context) -> Option<String> + Send + Sync;

/// Invalid fixed-window configuration.
#[derive(Debug, thiserror::Error)]
#[error("a rate limit needs nonzero calls and duration and 1 to 65536 scopes")]
pub struct LimitError;

/// A shared fixed-window execution limit. Choose keys from verified identity
/// or server state. Never use caller-supplied identifiers for authorization.
pub struct RateLimit {
    calls: u32,
    period: Duration,
    capacity: usize,
    scope: Box<Scope>,
    windows: Mutex<Windows>,
}

#[derive(Default)]
struct Windows {
    counts: HashMap<Arc<str>, u32>,
    order: VecDeque<(Instant, Arc<str>)>,
}

impl RateLimit {
    /// Limits each scope to `calls` per `period`, starting with its first
    /// accepted operation. Missing, empty or over-256-byte keys fail closed.
    /// Full capacity refuses new scopes without evicting live counters.
    ///
    /// # Errors
    /// Refuses zero limits and capacities above 65,536 active scopes.
    pub fn new(
        calls: u32,
        period: Duration,
        capacity: usize,
        scope: impl Fn(&Request, &Context) -> Option<String> + Send + Sync + 'static,
    ) -> Result<Self, LimitError> {
        if calls == 0 || period.is_zero() || !(1..=65_536).contains(&capacity) {
            return Err(LimitError);
        }
        Ok(Self {
            calls,
            period,
            capacity,
            scope: Box::new(scope),
            windows: Mutex::default(),
        })
    }

    fn take(&self, key: &str, now: impl FnOnce() -> Instant) -> bool {
        if key.is_empty() || key.len() > 256 {
            return false;
        }
        let Ok(mut state) = self.windows.lock() else {
            return false;
        };
        let now = now();
        while state
            .order
            .front()
            .is_some_and(|(start, _)| now.duration_since(*start) >= self.period)
        {
            if let Some((_, expired)) = state.order.pop_front() {
                state.counts.remove(&expired);
            }
        }
        if let Some(count) = state.counts.get_mut(key) {
            if *count >= self.calls {
                return false;
            }
            *count += 1;
        } else {
            if state.counts.len() >= self.capacity {
                return false;
            }
            let key = Arc::<str>::from(key);
            state.order.push_back((now, Arc::clone(&key)));
            state.counts.insert(key, 1);
        }
        true
    }
}

impl Layer for RateLimit {
    fn handle(&self, next: Next<'_>) -> Outcome {
        let key = (self.scope)(next.request(), next.context());
        if key.is_some_and(|key| self.take(&key, Instant::now)) {
            next.run()
        } else {
            Outcome::Method(Err(RpcError::new(
                rpc::SERVER_ERROR,
                "Request rate limit reached",
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_expire_in_order_without_resetting_live_windows() {
        let period = Duration::from_secs(10);
        let limit = RateLimit::new(2, period, 2, |_, _| None).expect("limits");
        let start = Instant::now();
        let later = start + Duration::from_secs(3);
        assert!(limit.take("a", || start));
        assert!(limit.take("b", || later));
        assert!(limit.take("a", || later));
        assert!(!limit.take("a", || later));
        assert!(!limit.take("c", || later));
        assert!(limit.take("c", || start + period));
        assert!(limit.take("b", || start + period));
        assert!(!limit.take("b", || start + period));
        assert!(limit.take("b", || later + period));
        assert!(!limit.take(&"x".repeat(257), Instant::now));
    }
}
