//! Pointer movement that looks like a person's hand, planned here for every
//! kind of target. Planning never waits; each driver plays the steps its own way.
use serde::{Deserialize, Serialize};
use std::{f64::consts::PI, time::Duration};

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
const FRAME: Duration = Duration::from_millis(16);
/// A movement of more than 16 seconds gets slower steps instead of more.
const MOST: u32 = 1000;
/// No [`natural`] movement takes longer, whatever the distance.
pub const LONGEST: Duration = Duration::from_millis(1200);

/// Where the pointer is, and when, counted from the start of the movement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    pub after: Duration,
    pub at: [f64; 2],
}

impl Step {
    /// Seconds from the start, then the point, as the native helpers take it.
    #[must_use]
    pub fn timed(&self) -> [f64; 3] {
        [self.after.as_secs_f64(), self.at[0], self.at[1]]
    }
}

/// Plan a movement between two points in screen units. It speeds up, slows
/// down before the target and bends slightly. Far targets take longer. Each
/// call varies the pace and the bend. The last step is exactly `to`.
#[must_use]
pub fn natural(from: [f64; 2], to: [f64; 2]) -> Vec<Step> {
    let [pace, bend] = vary();
    reach(from, to, pace, bend)
}

/// A [`natural`] movement that takes the time you choose, such as a drag.
#[must_use]
pub fn natural_over(from: [f64; 2], to: [f64; 2], total: Duration) -> Vec<Step> {
    trace(from, to, total, vary()[1], smooth)
}

/// Plan a finger's swipe. It bends slightly, speeds up and is still fast when the
/// finger lifts, so content keeps scrolling as it does after a person's swipe.
#[must_use]
pub fn flick(from: [f64; 2], to: [f64; 2], total: Duration) -> Vec<Step> {
    trace(from, to, total, vary()[1], |t| t.powf(1.6))
}

/// Plan a straight movement at an even speed.
#[must_use]
pub fn straight(from: [f64; 2], to: [f64; 2], total: Duration) -> Vec<Step> {
    trace(from, to, total, 0.0, |t| t)
}

/// Plays a planned movement, for drivers that send one step at a time.
#[derive(Clone, Debug)]
pub struct Journey {
    steps: Vec<Step>,
    next: usize,
}

impl Journey {
    #[must_use]
    pub fn new(steps: Vec<Step>) -> Self {
        Self { steps, next: 0 }
    }

    /// When the next step is due, counted from the start. `None` after the target.
    #[must_use]
    pub fn due(&self) -> Option<Duration> {
        self.steps.get(self.next).map(|step| step.after)
    }

    /// The step to send at `elapsed` from the start. Ask after waiting until it was
    /// [`due`](Self::due): when late, this goes on from where the pointer should be
    /// by now. `None` after the target.
    pub fn next(&mut self, elapsed: Duration) -> Option<Step> {
        let late = |step: &Step| step.after <= elapsed;
        while self.steps.get(self.next + 1).is_some_and(late) {
            self.next += 1;
        }
        let step = self.steps.get(self.next).copied();
        self.next += 1;
        step
    }
}

/// Two random numbers between -1 and 1.
fn vary() -> [f64; 2] {
    let random = uuid::Uuid::new_v4().into_bytes();
    // Bytes 6 and 8 are not random, because they hold the version and variant.
    [random[0], random[1]].map(|byte| f64::from(byte) / 127.5 - 1.0)
}

/// `pace` and `bend` are between -1 and 1.
fn reach(from: [f64; 2], to: [f64; 2], pace: f64, bend: f64) -> Vec<Step> {
    let distance = distance(from, to);
    if !distance.is_finite() || distance < 2.0 {
        let after = Duration::ZERO;
        return vec![Step { after, at: to }];
    }
    // People need a similar extra time each time the distance doubles.
    let total = (120.0 + 110.0 * (distance / 8.0 + 1.0).log2()) * (1.0 + 0.15 * pace);
    let total = Duration::from_secs_f64(total / 1000.0).min(LONGEST);
    trace(from, to, total, bend, smooth)
}

fn distance(from: [f64; 2], to: [f64; 2]) -> f64 {
    (to[0] - from[0]).hypot(to[1] - from[1])
}

/// Speeds up, then slows down. The exponent moves the top speed before the middle,
/// as in a real reach.
fn smooth(t: f64) -> f64 {
    let t = t.powf(0.85);
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

/// Evenly spaced steps, about one per frame. `ease` turns the share of the time
/// into the share of the way.
fn trace(
    from: [f64; 2],
    to: [f64; 2],
    total: Duration,
    bend: f64,
    ease: impl Fn(f64) -> f64,
) -> Vec<Step> {
    let distance = distance(from, to);
    let [dx, dy] = [to[0] - from[0], to[1] - from[1]];
    let end = Step {
        after: total,
        at: to,
    };
    if !distance.is_finite() || distance == 0.0 {
        return vec![end];
    }
    let bend = bend * (distance * 0.08).min(60.0);
    let count = u32::try_from(total.as_nanos() / FRAME.as_nanos())
        .unwrap_or(MOST)
        .clamp(1, MOST);
    let step = |index: u32| {
        let along = ease(f64::from(index) / f64::from(count));
        let across = bend * (PI * along).sin() / distance;
        Step {
            after: total / count * index,
            at: [
                from[0] + dx * along - dy * across,
                from[1] + dy * along + dx * across,
            ],
        }
    };
    (1..count).map(step).chain([end]).collect()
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
                let steps = reach(from, to, pace, bend);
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

    /// How far each step goes to the right.
    fn strides(steps: &[Step]) -> Vec<f64> {
        steps.windows(2).map(|s| s[1].at[0] - s[0].at[0]).collect()
    }

    #[test]
    fn movement_bends_and_changes_speed() {
        let steps = reach([0.0, 0.0], [1000.0, 0.0], 0.0, 1.0);
        let highest = steps.iter().map(|s| s.at[1]).fold(0.0, f64::max);
        assert!((50.0..=60.0).contains(&highest), "{highest}");
        let travelled = strides(&steps);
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

    #[test]
    fn timed_movements_take_the_time_they_are_given() {
        let total = Duration::from_millis(320);
        let (from, to) = ([0.0, 0.0], [800.0, 0.0]);
        for steps in [
            straight(from, to, total),
            natural_over(from, to, total),
            flick(from, to, total),
            straight(to, to, total),
        ] {
            assert_eq!(steps.last().unwrap().timed(), [0.32, 800.0, 0.0]);
            assert!(steps.is_sorted_by(|a, b| a.after < b.after));
        }
        let even = strides(&straight(from, to, total));
        assert!(even.iter().all(|stride| (stride - 40.0).abs() < 1e-6));
        // A flick is fastest when the finger lifts. A drag comes to rest.
        let swipe = strides(&flick(from, to, total));
        assert!(swipe.is_sorted());
        let drag = strides(&natural_over(from, to, total));
        assert!(drag[drag.len() - 1] < 10.0);
        // No time at all still reaches the target.
        assert_eq!(flick(from, to, Duration::ZERO).len(), 1);
    }

    #[test]
    fn a_late_journey_skips_ahead_but_always_reaches_its_target() {
        let steps = straight([0.0, 0.0], [100.0, 0.0], Duration::from_millis(160));
        let mut journey = Journey::new(steps.clone());
        assert_eq!(journey.due(), Some(steps[0].after));
        assert_eq!(journey.next(steps[0].after), Some(steps[0]));
        assert_eq!(journey.due(), Some(steps[1].after));
        // The wait for the second step ends when the fifth is already due.
        assert_eq!(journey.next(steps[4].after), Some(steps[4]));
        assert_eq!(journey.due(), Some(steps[5].after));
        assert_eq!(journey.next(Duration::from_secs(9)), steps.last().copied());
        assert_eq!(journey.due(), None);
        assert_eq!(journey.next(Duration::from_secs(9)), None);
    }

    #[test]
    fn steps_are_evenly_spaced_and_bounded_for_any_duration() {
        let count = |total| straight([0.0, 0.0], [90.0, 0.0], total).len();
        assert_eq!(count(Duration::from_millis(17)), 1);
        let steps = straight([0.0, 0.0], [90.0, 0.0], Duration::from_millis(300));
        assert_eq!(steps.len(), 18);
        assert!(
            strides(&steps)
                .iter()
                .all(|stride| (stride - 5.0).abs() < 1e-6)
        );
        assert_eq!(count(Duration::MAX), 1000);
    }
}
