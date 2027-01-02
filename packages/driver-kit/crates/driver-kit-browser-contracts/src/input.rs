//! Typed native input, short-lived viewport observations and owned held state.

use crate::browser_reference::Reference;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    time::{Duration, Instant},
};
use uuid::Uuid;

pub const OBSERVATIONS: usize = 256;
pub const OBSERVATION_TTL: Duration = Duration::from_secs(10);
pub const HOLD_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Button {
    #[default]
    Left,
    Right,
    Middle,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    MouseMove {
        x: f64,
        y: f64,
        #[serde(default = "steps")]
        steps: u16,
    },
    MouseDown {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
    },
    MouseUp {
        #[serde(default)]
        button: Button,
    },
    MouseClick {
        x: f64,
        y: f64,
        #[serde(default)]
        button: Button,
        #[serde(default = "click_count")]
        click_count: u8,
        #[serde(default)]
        delay_ms: u16,
    },
    MouseWheel {
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
    },
    TouchTap {
        x: f64,
        y: f64,
    },
    KeyDown {
        key: String,
    },
    KeyUp {
        key: String,
    },
    KeyPress {
        key: String,
        #[serde(default)]
        delay_ms: u16,
    },
    Type {
        text: String,
        #[serde(default)]
        delay_ms: u16,
    },
    InsertText {
        text: String,
    },
    Delay {
        duration_ms: u16,
    },
}
fn steps() -> u16 {
    1
}
fn click_count() -> u8 {
    1
}

impl Action {
    #[must_use]
    pub fn point(&self) -> Option<(f64, f64)> {
        match self {
            Self::MouseMove { x, y, .. }
            | Self::MouseDown { x, y, .. }
            | Self::MouseClick { x, y, .. }
            | Self::MouseWheel { x, y, .. }
            | Self::TouchTap { x, y } => Some((*x, *y)),
            _ => None,
        }
    }
    #[must_use]
    pub fn release_only(&self) -> bool {
        matches!(self, Self::KeyUp { .. } | Self::MouseUp { .. })
    }
    fn validate(&self, key_code: fn(&str) -> Result<(), &'static str>) -> Result<(), &'static str> {
        if self.point().is_some_and(|(x, y)| {
            !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x >= 8192.0 || y >= 8192.0
        }) {
            return Err("INPUT_COORDINATE_BOUNDS");
        }
        match self {
            Self::MouseMove { steps, .. } if !(1..=100).contains(steps) => Err("INPUT_BOUNDS"),
            Self::MouseClick {
                click_count,
                delay_ms,
                ..
            } if !(1..=3).contains(click_count) || *delay_ms > 1000 => Err("INPUT_BOUNDS"),
            Self::MouseWheel {
                delta_x, delta_y, ..
            } if !delta_x.is_finite()
                || !delta_y.is_finite()
                || delta_x.abs() > 100_000.0
                || delta_y.abs() > 100_000.0 =>
            {
                Err("INPUT_BOUNDS")
            }
            Self::KeyDown { key } | Self::KeyUp { key } => key_code(key),
            Self::KeyPress { delay_ms, .. } if *delay_ms > 1000 => Err("INPUT_BOUNDS"),
            Self::Type { text, delay_ms }
                if text.len() > 16_384 || text.chars().count() > 4096 || *delay_ms > 1000 =>
            {
                Err("INPUT_BOUNDS")
            }
            Self::InsertText { text } if text.len() > 16_384 => Err("INPUT_BOUNDS"),
            Self::Delay { duration_ms } if *duration_ms > 30_000 => Err("INPUT_BOUNDS"),
            _ => Ok(()),
        }
    }
    #[must_use]
    pub fn delay_budget(&self) -> u64 {
        match self {
            Self::Type { text, delay_ms } => text.chars().count() as u64 * u64::from(*delay_ms),
            Self::KeyPress { delay_ms, .. } => u64::from(*delay_ms),
            Self::MouseClick {
                click_count,
                delay_ms,
                ..
            } => u64::from(*click_count) * u64::from(*delay_ms),
            Self::Delay { duration_ms } => u64::from(*duration_ms),
            _ => 0,
        }
    }
}

/// Validate a batch with the backend's key layout and chord parser.
/// # Errors
/// Reject invalid coordinates, delays, unsupported keys or missing observation identifiers.
pub fn validate(
    actions: &[Action],
    observation: Option<Reference>,
    key_code: fn(&str) -> Result<(), &'static str>,
    chord_len: fn(&str) -> Result<usize, &'static str>,
) -> Result<(), &'static str> {
    if actions.is_empty() || actions.len() > 64 {
        return Err("INPUT_BOUNDS");
    }
    if observation.is_none() && actions.iter().any(|action| !action.release_only()) {
        return Err("INPUT_OBSERVATION_REQUIRED");
    }
    let mut delay = 0;
    let mut text_bytes = 0;
    let mut keys = 0;
    for action in actions {
        action.validate(key_code)?;
        delay += action.delay_budget();
        match action {
            Action::Type { text, .. } => {
                text_bytes += text.len();
                keys += text.chars().count() * 2;
            }
            Action::InsertText { text } => text_bytes += text.len(),
            Action::KeyPress { key, .. } => keys += chord_len(key)?.min(8193) * 2,
            _ => keys += 1,
        }
    }
    if delay > 30_000 || text_bytes > 16_384 || keys > 8192 {
        return Err("INPUT_BOUNDS");
    }
    Ok(())
}

#[derive(Clone)]
pub struct Observation {
    pub page: Reference,
    pub frame: Reference,
    pub geometry: Value,
    pub started: Instant,
    pub input_epoch: u64,
    pub document_epoch: u64,
    pub viewport_epoch: u64,
}

/// State retained after a release. A failed release can leave a specific
/// key or button unsafe to press again until the backend closes the page.
#[derive(Clone, Default)]
pub struct Cleanup {
    pub failed: bool,
    pub blocked_keys: BTreeSet<String>,
    pub blocked_buttons: BTreeSet<Button>,
}

#[derive(Clone, Default)]
pub struct Held {
    pub expires_at: Option<Instant>,
    pub expiry_attempted: bool,
    pub keys: BTreeMap<String, String>,
    pub buttons: BTreeSet<Button>,
    pub touch_uncertain: bool,
    pub uncertain: bool,
    pub cleanup: Cleanup,
    pub inflight: u32,
}
impl Held {
    #[must_use]
    pub fn empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty() && !self.touch_uncertain
    }
    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!({"possiblyHeldKeys":self.keys.len(),"possiblyHeldButtons":self.buttons,"touchUncertain":self.touch_uncertain,"uncertain":self.uncertain,"pendingNativeCalls":self.inflight,"cleanupFailed":self.cleanup.failed,"unknownKeyReleases":self.cleanup.blocked_keys.len(),"unknownButtonReleases":self.cleanup.blocked_buttons.len(),"holdExpiresInMs":self.expires_at.map(|deadline|deadline.saturating_duration_since(Instant::now()).as_millis()),"expiryAttempted":self.expiry_attempted})
    }
}

#[derive(Default)]
pub struct State {
    pub observations: BTreeMap<Reference, Observation>,
    pub held: BTreeMap<Reference, Held>,
    /// Where each page's mouse last travelled, in viewport coordinates.
    pub pointers: BTreeMap<Reference, [f64; 2]>,
    pub epochs: BTreeMap<Reference, (u64, u64)>,
}
impl State {
    pub fn observe(
        &mut self,
        page: Reference,
        frame: Reference,
        geometry: Value,
        started: Instant,
        input_epoch: u64,
    ) -> Reference {
        self.observations
            .retain(|_, observation| observation.started.elapsed() < OBSERVATION_TTL);
        if self.observations.len() >= OBSERVATIONS
            && let Some(oldest) = self
                .observations
                .iter()
                .min_by_key(|(_, observation)| observation.started)
                .map(|(reference, _)| *reference)
        {
            self.observations.remove(&oldest);
        }
        let reference = Reference {
            connection_id: page.connection_id,
            id: Uuid::new_v4(),
            generation: Uuid::new_v4(),
        };
        let (document_epoch, viewport_epoch) = *self.epochs.entry(page).or_default();
        self.observations.insert(
            reference,
            Observation {
                page,
                frame,
                geometry,
                started,
                input_epoch,
                document_epoch,
                viewport_epoch,
            },
        );
        reference
    }
    pub fn invalidate(&mut self, page: Reference) {
        self.observations
            .retain(|_, observation| observation.page != page);
        self.epochs.entry(page).or_default().1 += 1;
    }
    pub fn document_changed(&mut self, page: Reference) {
        self.invalidate(page);
        self.epochs.entry(page).or_default().0 += 1;
    }
    pub fn end(&mut self, page: Reference) {
        self.invalidate(page);
        self.held.remove(&page);
        self.pointers.remove(&page);
        self.epochs.remove(&page);
    }
    #[must_use]
    pub fn snapshot(&self) -> Value {
        json!({"observations":self.observations.len(),"observationTtlMs":OBSERVATION_TTL.as_millis(),"pages":self.held.iter().map(|(page,held)|json!({"page":page,"state":held.snapshot()})).collect::<Vec<_>>()})
    }
}

/// Normalize key names before the host checks its layout.
#[must_use]
pub fn key_name(key: &str) -> String {
    let mut modifiers = Vec::new();
    let mut rest = key;
    while let Some((prefix, after)) = rest.split_once(['-', '+']) {
        let modifier = match prefix.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => "Control",
            "alt" => "Alt",
            "shift" => "Shift",
            "meta" | "cmd" => "Meta",
            "controlormeta" => "ControlOrMeta",
            _ => break,
        };
        if after.is_empty() {
            break;
        }
        modifiers.push(modifier);
        rest = after;
    }
    let name = match rest.to_ascii_lowercase().as_str() {
        "esc" | "escape" => "Escape",
        "up" => "ArrowUp",
        "down" => "ArrowDown",
        "left" => "ArrowLeft",
        "right" => "ArrowRight",
        "space" => "Space",
        "enter" => "Enter",
        "tab" => "Tab",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "insert" => "Insert",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        _ => rest,
    };
    modifiers.push(name);
    modifiers.join("+")
}
