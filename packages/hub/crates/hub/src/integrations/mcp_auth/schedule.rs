//! When a session refreshes and when an unused session is logged out. Pure
//! functions over wall-clock seconds, so a computer that slept past a deadline
//! acts on it as soon as it wakes.

use super::{record::Record, settings::Policy};

/// Treat an access token this close to expiry as expired for a request.
pub(crate) const EXPIRY_MARGIN: u64 = 30;

/// The time to refresh: when `refresh_remaining` percent of the access token's
/// lifetime remains, and at least once per `idle_refresh` when that is set.
/// `None` means nothing schedules a refresh.
pub(crate) fn next_refresh(record: &Record, policy: &Policy) -> Option<u64> {
    let by_expiry = record.expires_at.map(|expires| {
        let lifetime = expires.saturating_sub(record.issued_at);
        let remaining = lifetime * u64::from(policy.refresh_remaining) / 100;
        expires.saturating_sub(remaining)
    });
    // Timed from the current tokens, which every login and successful refresh
    // issues. A failed attempt does not count: its retry follows the backoff.
    let by_idle = policy
        .idle_refresh
        .map(|interval| record.issued_at.saturating_add(interval.as_secs()));
    match (by_expiry, by_idle) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// When the session is logged out if it stays unused.
pub(crate) fn logout_at(record: &Record, policy: &Policy) -> u64 {
    record
        .last_used
        .max(record.created_at)
        .saturating_add(policy.logout_after.as_secs())
}

/// Whether the access token can no longer be sent.
pub(crate) fn expired(record: &Record, now: u64) -> bool {
    record
        .expires_at
        .is_some_and(|expires| expires <= now.saturating_add(EXPIRY_MARGIN))
}

/// Retry delay after a temporary refresh failure: 30 s doubling to 30 minutes.
pub(crate) fn backoff(failures: u32) -> u64 {
    30u64.saturating_mul(1 << failures.min(6)).min(30 * 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::mcp_auth::key::SessionKey;
    use crate::integrations::mcp_auth::record::{Outcome, Refresh, sample};
    use std::time::Duration;

    fn record() -> Record {
        sample(SessionKey {
            resource: "https://mcp.example.com/mcp".into(),
            adapter: crate::integrations::mcp_auth::key::Adapter::Oauth,
            client_id: Some("1234.5678".into()),
            project_id: None,
        })
    }

    fn policy(percent: u8, idle: Option<u64>) -> Policy {
        Policy {
            session_mode: super::super::settings::SessionMode::Shared,
            refresh_remaining: percent,
            idle_refresh: idle.map(Duration::from_secs),
            logout_after: Duration::from_hours(90 * 24),
        }
    }

    #[test]
    fn refresh_happens_when_the_configured_share_of_lifetime_remains() {
        let mut record = record();
        record.issued_at = 1_000;
        record.expires_at = Some(4_600);
        assert_eq!(next_refresh(&record, &policy(20, None)), Some(4_600 - 720));
        assert_eq!(
            next_refresh(&record, &policy(30, None)),
            Some(4_600 - 1_080)
        );
    }

    #[test]
    fn idle_refresh_covers_tokens_without_expiry_and_long_lifetimes() {
        let mut record = record();
        record.expires_at = None;
        assert_eq!(next_refresh(&record, &policy(20, None)), None);
        assert_eq!(next_refresh(&record, &policy(20, Some(600))), Some(1_600));
        // A successful refresh issues new tokens; the interval restarts there.
        record.issued_at = 2_000;
        record.last_refresh = Some(Refresh {
            at: 2_000,
            outcome: Outcome::Refreshed,
        });
        assert_eq!(next_refresh(&record, &policy(20, Some(600))), Some(2_600));
        record.expires_at = Some(2_000 + 1_000_000);
        assert_eq!(next_refresh(&record, &policy(20, Some(600))), Some(2_600));
    }

    #[test]
    fn a_failed_idle_refresh_stays_due_so_the_backoff_decides_the_retry() {
        let mut record = record();
        record.expires_at = None;
        for outcome in [Outcome::TemporaryFailure, Outcome::ProviderError] {
            record.last_refresh = Some(Refresh { at: 1_700, outcome });
            // Still due at 1_600: the scheduler waits only for the backoff.
            assert_eq!(next_refresh(&record, &policy(20, Some(600))), Some(1_600));
        }
    }

    #[test]
    fn logout_follows_the_last_use_and_refreshes_do_not_count() {
        let mut record = record();
        record.last_used = 5_000;
        record.last_refresh = Some(Refresh {
            at: 9_000,
            outcome: Outcome::Refreshed,
        });
        assert_eq!(logout_at(&record, &policy(20, None)), 5_000 + 90 * 86_400);
    }

    #[test]
    fn tokens_near_expiry_count_as_expired_and_backoff_is_capped() {
        let record = record();
        assert!(!expired(&record, 4_500));
        assert!(expired(&record, 4_571));
        assert_eq!(backoff(0), 30);
        assert_eq!(backoff(3), 240);
        assert_eq!(backoff(40), 1_800);
    }
}
