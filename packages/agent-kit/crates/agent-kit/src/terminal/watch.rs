//! Turn and prompt changes between successive terminal observations.
use super::stream::Screen;
use std::time::Duration;

/// A change visible to a terminal observer. Idle alone cannot establish success.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Transition {
    NeedsInput {
        kind: &'static str,
        id: Option<String>,
        excerpt: String,
    },
    InputResolved,
    TurnSettled {
        interrupted: bool,
    },
    Unknown(&'static str),
}

/// Feed screens in capture order, including fast transitions from
/// [`Tracker::collect`](super::stream::Tracker::collect). Use one watch per terminal.
#[derive(Debug, Default)]
pub struct ScreenWatch {
    asking: Option<(&'static str, Option<String>)>,
    working: bool,
    unknown: Option<&'static str>,
    /// How long the terminal had been silent at the last stall report.
    stalled: Option<Duration>,
}

impl ScreenWatch {
    /// Reports a terminal that is `silent` when its agent should be drawing,
    /// again each time the silence has doubled, so a follower that starts
    /// late or ignores the first one still hears of it.
    pub fn silence(&mut self, silent: Option<Duration>) -> Option<Duration> {
        let Some(silent) = silent else {
            self.stalled = None;
            return None;
        };
        if self
            .stalled
            .is_some_and(|reported| silent < reported.saturating_mul(2))
        {
            return None;
        }
        self.stalled = Some(silent);
        Some(silent)
    }

    /// Report a prompt only once across redraws. Resolve an old prompt before
    /// announcing a replacement. A progress report alone proves no resolution.
    pub fn update(&mut self, screen: Screen) -> Vec<Transition> {
        let mut events = Vec::new();
        let replaced = matches!((&self.asking, &screen),
            (Some((old_kind, old_id)), Screen::Attention { kind, id, .. })
                if old_kind != kind || (id.is_some() && old_id.is_some() && id != old_id));
        if self.asking.is_some()
            && (replaced || matches!(screen, Screen::Idle { .. } | Screen::Working))
        {
            self.asking = None;
            events.push(Transition::InputResolved);
        }
        match screen {
            Screen::Attention { kind, id, excerpt } => {
                self.unknown = None;
                if self.asking.is_none() {
                    self.asking = Some((kind, id.clone()));
                    events.push(Transition::NeedsInput { kind, id, excerpt });
                }
            }
            Screen::Working | Screen::Running => {
                self.unknown = None;
                self.working = true;
            }
            Screen::Idle { interrupted } => {
                self.unknown = None;
                if std::mem::take(&mut self.working) {
                    events.push(Transition::TurnSettled { interrupted });
                }
            }
            Screen::Unknown(reason) => {
                if self.unknown != Some(reason) {
                    self.unknown = Some(reason);
                    events.push(Transition::Unknown(reason));
                }
            }
        }
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalls_repeat_when_silence_doubles_and_reset_on_output() {
        let mut watch = ScreenWatch::default();
        let reported: Vec<_> = [120, 121, 239, 240, 479, 480]
            .into_iter()
            .filter_map(|seconds| watch.silence(Some(Duration::from_secs(seconds))))
            .map(|elapsed| elapsed.as_secs())
            .collect();
        assert_eq!(reported, [120, 240, 480]);
        assert_eq!(watch.silence(None), None);
        let stall = Some(Duration::from_secs(120));
        assert_eq!(watch.silence(stall), stall);
    }

    #[test]
    fn prompt_identity_survives_redraws_and_progress_without_a_screen() {
        let mut watch = ScreenWatch::default();
        let prompt = |id: &str| Screen::Attention {
            kind: "question",
            id: Some(id.to_owned()),
            excerpt: "Continue?".into(),
        };
        assert!(matches!(
            watch.update(prompt("first")).as_slice(),
            [Transition::NeedsInput { .. }]
        ));
        assert_eq!(watch.update(Screen::Running), [] as [Transition; 0]);
        assert_eq!(watch.update(prompt("first")), [] as [Transition; 0]);
        assert!(matches!(watch.update(prompt("second")).as_slice(),
            [Transition::InputResolved, Transition::NeedsInput { id: Some(id), .. }] if id == "second"));
        assert_eq!(
            watch.update(Screen::Idle { interrupted: true }),
            [
                Transition::InputResolved,
                Transition::TurnSettled { interrupted: true }
            ]
        );
        assert_eq!(
            watch.update(Screen::Idle { interrupted: false }),
            [] as [Transition; 0]
        );
    }
}
