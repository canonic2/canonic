//! Mouse actions and natural swipes for devices. They are planned here, so that
//! Android and iPad move the same way, and each platform only plays the plan.
use crate::ui::Point;
use canonic_driver_kit_core::{
    error::{Error, Result},
    keyboard,
    motion::{self, Step},
    mouse::{Button, SCROLL_MAX},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Movement is planned as if the display had this many units on each side.
/// Only its pace and bend depend on it, not where it goes.
const UNITS: f64 = 1000.0;

/// One complete mouse action. No button stays pressed afterwards.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum MouseAction {
    /// Move the mouse there, so that what is under it reacts.
    Move { at: Point },
    Click {
        at: Point,
        #[serde(default)]
        button: Button,
        /// Two for a double click, three for a triple click.
        #[serde(default = "once")]
        count: u8,
        #[serde(default)]
        modifiers: Vec<String>,
    },
    Drag {
        from: Point,
        to: Point,
        #[serde(default)]
        button: Button,
        duration_ms: u64,
    },
    /// Positive distances move toward the right and the end of the content, in
    /// the platform's own screen units.
    Scroll {
        at: Point,
        #[serde(default)]
        dx: i32,
        #[serde(default)]
        dy: i32,
    },
}

fn once() -> u8 {
    1
}

/// A mouse action, and how the mouse gets there.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Mouse {
    pub action: MouseAction,
    /// Travel from this point as a person's hand would, in up to
    /// [`motion::LONGEST`]. Pass the [`MouseAction::end`] of the action before. A
    /// drag then bends and changes speed too, in the same time. Without it, the
    /// mouse appears at the target at once and drags straight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel_from: Option<Point>,
}

impl MouseAction {
    /// Where the action leaves the mouse.
    #[must_use]
    pub fn end(&self) -> Point {
        match self {
            Self::Move { at }
            | Self::Click { at, .. }
            | Self::Scroll { at, .. }
            | Self::Drag { to: at, .. } => *at,
        }
    }

    fn start(&self) -> Point {
        match self {
            Self::Drag { from, .. } => *from,
            _ => self.end(),
        }
    }

    fn validate(&self) -> Result<()> {
        self.start().validate()?;
        self.end().validate()?;
        match self {
            Self::Click {
                count, modifiers, ..
            } => {
                if !(1..=3).contains(count) {
                    return Err(Error::invalid("click count must be between 1 and 3"));
                }
                keyboard::modifier_bits(modifiers)?;
            }
            Self::Drag { duration_ms, .. } => crate::ui::validate_gesture_duration(*duration_ms)?,
            Self::Scroll { dx, dy, .. }
                if dx.unsigned_abs() > SCROLL_MAX || dy.unsigned_abs() > SCROLL_MAX =>
            {
                return Err(Error::invalid("scroll distance exceeds 10000"));
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Tool {
    Mouse,
    Touch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
struct Press {
    button: Button,
    count: u8,
    /// Bits for shift, control, alt and meta, from the lowest.
    modifiers: u32,
}

/// What a platform plays: reach a point, then press, drag or scroll there. Each
/// point is the seconds since its list began, then fractions of the display. Its
/// JSON form is what the helpers on the devices read. Only this module makes one,
/// so a plan is always valid.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    tool: Tool,
    /// Never empty. A single point is reached at once.
    travel: Vec<[f64; 3]>,
    press: Option<Press>,
    /// The way with the button or finger down. Empty for a click.
    drag: Vec<[f64; 3]>,
    /// Distances to the right and toward the end of the content.
    scroll: Option<[i32; 2]>,
}

impl Plan {
    /// Where a finger goes down, and its way until it lifts. `None` for a mouse
    /// action.
    #[must_use]
    pub fn touch(&self) -> Option<Vec<[f64; 3]>> {
        let way = self.travel.last().into_iter().chain(&self.drag).copied();
        (self.tool == Tool::Touch).then(|| way.collect())
    }
}

impl Mouse {
    /// Check the action without planning it.
    ///
    /// # Errors
    /// Reject points outside the display and values out of range.
    pub fn validate(&self) -> Result<()> {
        if let Some(from) = self.travel_from {
            from.validate()?;
        }
        self.action.validate()
    }

    /// # Errors
    /// Reject points outside the display and values out of range.
    pub fn plan(&self) -> Result<Plan> {
        self.validate()?;
        let start = self.action.start();
        let natural = self.travel_from.is_some();
        let travel = match self.travel_from {
            Some(from) => timed(from, start, motion::natural),
            None => vec![[0.0, start.x, start.y]],
        };
        let mut plan = Plan {
            tool: Tool::Mouse,
            travel,
            press: None,
            drag: Vec::new(),
            scroll: None,
        };
        match &self.action {
            MouseAction::Move { .. } => {}
            MouseAction::Click {
                button,
                count,
                modifiers,
                ..
            } => {
                plan.press = Some(Press {
                    button: *button,
                    count: *count,
                    modifiers: keyboard::modifier_bits(modifiers)?,
                });
            }
            MouseAction::Drag {
                from,
                to,
                button,
                duration_ms,
            } => {
                plan.press = Some(once_with(*button));
                let total = Duration::from_millis(*duration_ms);
                plan.drag = timed(*from, *to, |from, to| {
                    if natural {
                        motion::natural_over(from, to, total)
                    } else {
                        motion::straight(from, to, total)
                    }
                });
            }
            MouseAction::Scroll { dx, dy, .. } => plan.scroll = Some([*dx, *dy]),
        }
        Ok(plan)
    }
}

/// A finger's swipe that bends slightly and speeds up, as a person's does. It
/// takes the same time as a plain swipe.
///
/// # Errors
/// Reject points outside the display and durations over 10 seconds.
pub fn natural_swipe(from: Point, to: Point, duration_ms: u64) -> Result<Plan> {
    from.validate()?;
    to.validate()?;
    crate::ui::validate_gesture_duration(duration_ms)?;
    let total = Duration::from_millis(duration_ms);
    Ok(Plan {
        tool: Tool::Touch,
        travel: vec![[0.0, from.x, from.y]],
        press: Some(once_with(Button::Left)),
        drag: timed(from, to, |from, to| motion::flick(from, to, total)),
        scroll: None,
    })
}

fn once_with(button: Button) -> Press {
    Press {
        button,
        count: 1,
        modifiers: 0,
    }
}

/// Plan in display units, then return to fractions. A bend stays on the display.
fn timed(from: Point, to: Point, plan: impl Fn([f64; 2], [f64; 2]) -> Vec<Step>) -> Vec<[f64; 3]> {
    let units = |point: Point| [point.x * UNITS, point.y * UNITS];
    let mut steps: Vec<_> = plan(units(from), units(to))
        .iter()
        .map(Step::timed)
        .map(|[after, x, y]| {
            let fraction = |n: f64| (n / UNITS).clamp(0.0, 1.0);
            [after, fraction(x), fraction(y)]
        })
        .collect();
    if let Some([_, x, y]) = steps.last_mut() {
        (*x, *y) = (to.x, to.y);
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mouse(value: serde_json::Value) -> Mouse {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn a_mouse_appears_at_its_target_unless_it_is_told_where_to_travel_from() {
        let click = json!({"kind":"click","at":{"x":0.3,"y":0.7}});
        let plan = mouse(json!({"action":click})).plan().unwrap();
        assert_eq!(plan.travel, [[0.0, 0.3, 0.7]]);
        let press = Press {
            button: Button::Left,
            count: 1,
            modifiers: 0,
        };
        assert_eq!(plan.press, Some(press));
        assert!(plan.drag.is_empty() && plan.scroll.is_none());

        let natural = json!({"action":click,"travelFrom":{"x":0.9,"y":0.0}});
        let plan = mouse(natural).plan().unwrap();
        assert!(plan.travel.len() > 2);
        let [seconds, x, y] = *plan.travel.last().unwrap();
        assert_eq!([x, y], [0.3, 0.7]);
        assert!(seconds <= motion::LONGEST.as_secs_f64());
        let inside = |[_, x, y]: &[f64; 3]| (0.0..=1.0).contains(x) && (0.0..=1.0).contains(y);
        assert!(plan.travel.iter().all(inside));
    }

    #[test]
    fn a_drag_takes_its_time_and_says_where_it_leaves_the_mouse() {
        let action = json!({"kind":"drag","from":{"x":0.1,"y":0.1},"to":{"x":0.5,"y":0.5},
            "button":"middle","durationMs":320});
        let direct = mouse(json!({"action":action}));
        let plan = direct.plan().unwrap();
        assert_eq!(plan.travel, [[0.0, 0.1, 0.1]]);
        assert_eq!(plan.press.unwrap().button, Button::Middle);
        assert_eq!(*plan.drag.last().unwrap(), [0.32, 0.5, 0.5]);
        assert!(plan.drag.iter().all(|[_, x, y]| (x - y).abs() < 1e-9));
        let end = direct.action.end();
        assert_eq!([end.x, end.y], [0.5, 0.5]);

        let natural = mouse(json!({"action":action,"travelFrom":{"x":0.1,"y":0.1}}));
        let plan = natural.plan().unwrap();
        assert_eq!(*plan.drag.last().unwrap(), [0.32, 0.5, 0.5]);
        assert!(plan.drag.iter().any(|[_, x, y]| (x - y).abs() > 1e-9));
    }

    #[test]
    fn values_out_of_range_are_refused_before_anything_is_planned() {
        let at = json!({"x":0.5,"y":0.5});
        for action in [
            json!({"kind":"move","at":{"x":1.1,"y":0.5}}),
            json!({"kind":"click","at":at,"count":0}),
            json!({"kind":"click","at":at,"count":4}),
            json!({"kind":"click","at":at,"modifiers":["hyper"]}),
            json!({"kind":"drag","from":at,"to":at,"durationMs":10_001}),
            json!({"kind":"scroll","at":at,"dy":-10_001}),
        ] {
            let error = mouse(json!({"action":action})).plan().unwrap_err();
            assert_eq!(error.code, "INVALID_ARGUMENT", "{action}");
        }
        let outside = json!({"action":{"kind":"move","at":at},"travelFrom":{"x":-1.0,"y":0.0}});
        assert!(mouse(outside).plan().is_err());
    }

    #[test]
    fn a_natural_swipe_touches_bends_and_keeps_its_duration() {
        let (from, to) = (Point { x: 0.5, y: 0.8 }, Point { x: 0.5, y: 0.2 });
        let plan = natural_swipe(from, to, 300).unwrap();
        let way = plan.touch().unwrap();
        assert_eq!(way[0], [0.0, 0.5, 0.8]);
        assert_eq!(*way.last().unwrap(), [0.3, 0.5, 0.2]);
        assert!(way.iter().any(|[_, x, _]| (x - 0.5).abs() > 1e-9));
        let tap = mouse(json!({"action":{"kind":"click","at":from}}));
        assert_eq!(tap.plan().unwrap().touch(), None);
        assert!(natural_swipe(from, to, 10_001).is_err());
    }
}
