//! Controller input requests and the exact release set for uncertain commands.
use crate::{
    error::{Error, Result},
    keyboard::Stroke,
};
use canonic_driver_kit_device::pointer::Plan;
use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Gesture {
        start: [f64; 2],
        end: [f64; 2],
        duration: u32,
    },
    /// Touch along a planned way: seconds since the finger went down, then the point.
    Path {
        steps: Vec<[f64; 3]>,
    },
    Keys {
        strokes: Vec<Stroke>,
    },
    Release {
        touch: bool,
        keys: Vec<u32>,
    },
    Close,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub id: String,
    pub geometry: Option<[u32; 2]>,
    pub input: Action,
}
impl Action {
    /// Play a natural swipe.
    ///
    /// # Errors
    /// Refuse a mouse action, because simulator input is touch.
    pub fn play(plan: &Plan) -> Result<Self> {
        let steps = plan.touch().ok_or_else(|| {
            Error::new(
                "CAPABILITY_UNAVAILABLE",
                "Simulator input has no mouse; use a physical iPad through its XCTest runner",
            )
        })?;
        Ok(Self::Path { steps })
    }
    /// What the native side plays for a touch. It lifts the finger at the last step.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn touch_steps(&self) -> Vec<[f64; 3]> {
        use canonic_driver_kit_core::motion::{self, Step};
        match self {
            Self::Gesture {
                start,
                end,
                duration,
            } => {
                let total = std::time::Duration::from_millis(u64::from(*duration));
                let way = motion::straight(*start, *end, total);
                std::iter::once([0.0, start[0], start[1]])
                    .chain(way.iter().map(Step::timed))
                    .collect()
            }
            Self::Path { steps } => steps.clone(),
            _ => Vec::new(),
        }
    }
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Path { steps } => {
                // A plan has one step per frame for at most 10 seconds.
                let inside =
                    |[_, x, y]: &[f64; 3]| (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y);
                if !(2..=1000).contains(&steps.len())
                    || !steps.iter().all(inside)
                    || !steps.iter().all(|[after, ..]| (0.0..=10.0).contains(after))
                    || !steps.is_sorted_by(|a, b| a[0] <= b[0])
                {
                    return Err(Error::invalid("Invalid touch path"));
                }
            }
            Self::Gesture {
                start,
                end,
                duration,
            } => {
                if start
                    .iter()
                    .chain(end)
                    .any(|v| !v.is_finite() || !(0.0..=1.0).contains(v))
                {
                    return Err(Error::invalid("Gesture point is out of bounds"));
                }
                crate::ui::validate_gesture_duration(u64::from(*duration))?;
            }
            Self::Keys { strokes }
                if (strokes.len() > 65537
                    || strokes
                        .iter()
                        .any(|s| s.usage == 0 || s.usage > 255 || s.modifiers > 15)) =>
            {
                return Err(Error::invalid("Invalid native key sequence"));
            }
            Self::Release { keys, .. }
                if keys.len() > 256 || keys.iter().any(|k| *k == 0 || *k > 255) =>
            {
                return Err(Error::invalid("Invalid native release set"));
            }
            _ => {}
        }
        Ok(())
    }
    pub fn release(&self) -> Self {
        let mut keys = std::collections::BTreeSet::new();
        if let Self::Keys { strokes } = self {
            for s in strokes {
                keys.insert(s.usage);
                for (bit, key) in [225, 224, 226, 227].into_iter().enumerate() {
                    if s.modifiers & (1 << bit) != 0 {
                        keys.insert(key);
                    }
                }
            }
        }
        Self::Release {
            touch: matches!(self, Self::Gesture { .. } | Self::Path { .. }),
            keys: keys.into_iter().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use canonic_driver_kit_device::pointer::{Mouse, natural_swipe};
    use serde_json::json;

    #[test]
    fn a_natural_swipe_starts_at_its_first_point_and_releases_an_uncertain_touch() {
        let point = |x, y| crate::ui::Point { x, y };
        let plan = natural_swipe(point(0.5, 0.8), point(0.5, 0.2), 300).unwrap();
        let action = Action::play(&plan).unwrap();
        action.validate().unwrap();
        let steps = action.touch_steps();
        assert_eq!(steps[0], [0.0, 0.5, 0.8]);
        assert_eq!(*steps.last().unwrap(), [0.3, 0.5, 0.2]);
        assert!(matches!(
            action.release(),
            Action::Release { touch: true, .. }
        ));
        let Action::Path { mut steps } = action else {
            panic!("expected a path");
        };
        steps.swap(1, 2);
        assert!(Action::Path { steps }.validate().is_err());
    }

    #[test]
    fn a_plain_gesture_still_goes_straight_and_a_tap_stays_in_place() {
        let gesture = |end, duration| Action::Gesture {
            start: [0.2, 0.2],
            end,
            duration,
        };
        let steps = gesture([0.6, 0.2], 64).touch_steps();
        assert_eq!(steps.len(), 5);
        assert!((steps[2][1] - 0.4).abs() < 1e-9 && steps[2][2] == 0.2);
        assert_eq!(steps[4], [0.064, 0.6, 0.2]);
        let tap = gesture([0.2, 0.2], 170).touch_steps();
        assert_eq!(tap, [[0.0, 0.2, 0.2], [0.17, 0.2, 0.2]]);
    }

    #[test]
    fn a_simulator_refuses_the_mouse_instead_of_touching() {
        let request = json!({"action":{"kind":"click","at":{"x":0.5,"y":0.5}}});
        let mouse: Mouse = serde_json::from_value(request).unwrap();
        let error = Action::play(&mouse.plan().unwrap()).err().unwrap();
        assert_eq!(error.code, "CAPABILITY_UNAVAILABLE");
    }
}
