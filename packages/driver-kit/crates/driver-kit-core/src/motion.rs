//! Pointer movement that looks like a person's hand.
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// How the pointer reaches the next target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Motion {
    /// Appear there at once.
    #[default]
    Direct,
    /// Travel there as a person's hand would, in up to [`LONGEST`].
    Natural,
}

impl Motion {
    #[must_use]
    pub fn is_direct(&self) -> bool {
        *self == Self::Direct
    }
}

/// About one step per frame at 60 frames per second.
const FRAME_MS: f64 = 16.0;
/// No movement takes longer, whatever the distance.
pub const LONGEST: Duration = Duration::from_millis(1200);

/// Where the pointer is, and when, counted from the start of the movement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    pub after: Duration,
    pub at: [f64; 2],
}

/// Plan a movement between two points in screen units. It speeds up, slows
/// down before the target and bends slightly. Far targets take longer. Each
/// call varies the pace and the bend. The last step is exactly `to`.
#[must_use]
pub fn natural(from: [f64; 2], to: [f64; 2]) -> Vec<Step> {
    let random = uuid::Uuid::new_v4().into_bytes();
    // Skip bytes 6 and 8, where the version and variant are fixed.
    let vary = |byte: u8| f64::from(byte) / 127.5 - 1.0;
    plan(from, to, vary(random[0]), vary(random[1]))
}

/// `pace` and `bend` are between -1 and 1.
fn plan(from: [f64; 2], to: [f64; 2], pace: f64, bend: f64) -> Vec<Step> {
    let [dx, dy] = [to[0] - from[0], to[1] - from[1]];
    let distance = dx.hypot(dy);
    if !distance.is_finite() || distance < 2.0 {
        return vec![Step {
            after: Duration::ZERO,
            at: to,
        }];
    }
    // People need a similar extra time each time the distance doubles.
    let total = (120.0 + 110.0 * (distance / 8.0 + 1.0).log2()) * (1.0 + 0.15 * pace);
    let total = Duration::from_secs_f64(total / 1000.0).min(LONGEST);
    let bend = bend * (distance * 0.08).min(60.0);
    let mut steps = Vec::new();
    let mut after = Duration::ZERO;
    loop {
        after += Duration::from_secs_f64(FRAME_MS / 1000.0);
        if after >= total {
            steps.push(Step {
                after: total,
                at: to,
            });
            return steps;
        }
        // The exponent moves the top speed before the middle, as in a real reach.
        let t = after.div_duration_f64(total).powf(0.85);
        let along = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let across = bend * (std::f64::consts::PI * along).sin() / distance;
        steps.push(Step {
            after,
            at: [
                from[0] + dx * along - dy * across,
                from[1] + dy * along + dx * across,
            ],
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movement_advances_to_its_exact_target_in_bounded_time() {
        for (from, to) in [
            ([10.0, 20.0], [13.0, 20.0]),
            ([900.0, 700.0], [100.5, 50.25]),
            ([0.0, 0.0], [0.0, 90_000.0]),
        ] {
            for (pace, bend) in [(-1.0, -1.0), (0.0, 0.0), (1.0, 1.0)] {
                let steps = plan(from, to, pace, bend);
                assert!(steps.len() > 1);
                assert!(steps.is_sorted_by(|a, b| a.after < b.after));
                let last = steps.last().unwrap();
                assert_eq!(last.at, to);
                assert!(last.after <= LONGEST);
                let left = |step: &Step| (to[0] - step.at[0]).hypot(to[1] - step.at[1]);
                assert!(steps.is_sorted_by(|a, b| left(a) > left(b)));
            }
        }
    }

    #[test]
    fn movement_bends_and_changes_speed() {
        let steps = plan([0.0, 0.0], [1000.0, 0.0], 0.0, 1.0);
        let highest = steps.iter().map(|s| s.at[1]).fold(0.0, f64::max);
        assert!((50.0..=60.0).contains(&highest), "{highest}");
        let travelled: Vec<f64> = steps.windows(2).map(|s| s[1].at[0] - s[0].at[0]).collect();
        let fastest = travelled.iter().copied().fold(0.0, f64::max);
        assert!(travelled[0] < fastest / 4.0);
        assert!(travelled[travelled.len() - 2] < fastest / 4.0);
    }

    #[test]
    fn short_or_impossible_distances_go_straight_to_the_target() {
        for from in [[5.0, 5.0], [6.0, 5.0], [f64::NAN, 5.0]] {
            let steps = natural(from, [5.0, 5.0]);
            assert_eq!(steps.len(), 1);
            assert_eq!(steps[0].at, [5.0, 5.0]);
        }
    }
}
