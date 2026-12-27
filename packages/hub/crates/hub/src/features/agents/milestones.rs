//! The milestone feed of one agent execution: the few events an orchestrator
//! acts on, journaled in one sequence by the process that owns the terminal.
//!
//! A milestone is an observation. It carries no raw terminal output or token
//! stream, and it grants nothing: no milestone answers a prompt or approves.

use crate::{
    features::task::model::{Direction, Document, MessageKind},
    workspaces::model::now,
};
use serde_json::{Map, Value, json};
use std::{
    collections::{BTreeSet, VecDeque},
    time::Duration,
};

/// Text the agent wrote. Followers get it only when they ask for it.
pub(crate) const MESSAGE: &str = "agent.message";
/// Messages a journal keeps, and other milestones it keeps. A watcher further
/// behind learns how many it missed instead of receiving them.
const RETAINED: usize = 512;
/// Serialized milestone bytes in one observation, well inside a terminal
/// frame. At least one milestone is always returned.
const PAGE_BYTES: usize = 32 * 1024;
/// Characters of task or message text in a milestone. JSON escaping can grow
/// each to six bytes, so one milestone always fits a frame; the task or the
/// conversation has the rest.
const TEXT_CHARS: usize = 1000;

/// `text` cut to `TEXT_CHARS` characters, marked when cut.
pub(crate) fn clip(text: &str) -> String {
    let mut chars = text.chars();
    let mut clipped: String = chars.by_ref().take(TEXT_CHARS).collect();
    if chars.next().is_some() {
        clipped.push('…');
    }
    clipped
}

/// Where a milestone came from, in order of trust.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    /// An `agent_report` call.
    Report,
    /// A change to the workspace task.
    Task,
    /// The protocol an `agent_run` turn speaks with Hub.
    #[cfg(target_os = "macos")]
    Relay,
    /// The session file an interactive agent saves.
    Transcript,
    /// Hub's reading of an interactive terminal screen.
    Terminal,
}

impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Report => "report",
            Self::Task => "task",
            #[cfg(target_os = "macos")]
            Self::Relay => "relay",
            Self::Transcript => "transcript",
            Self::Terminal => "terminal",
        }
    }
}

/// A milestone before the journal assigns its place: its type, the natural
/// key of its deterministic ID when it has one, and its own fields.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Event {
    pub(crate) kind: &'static str,
    pub(crate) key: Option<String>,
    pub(crate) source: Source,
    pub(crate) occurred_at: u64,
    pub(crate) fields: Value,
}

impl Event {
    pub(crate) fn new(kind: &'static str, source: Source, fields: Value) -> Self {
        Self {
            kind,
            key: None,
            source,
            occurred_at: now(),
            fields,
        }
    }
}

/// A position in one journal: `<epoch>.<seq>`. The epoch is new for every
/// terminal owner, so a cursor from another owner is refused, never misread.
pub(crate) fn cursor(epoch: &str, seq: u64) -> String {
    format!("{epoch}.{seq}")
}

/// The epoch and sequence of a cursor, or `None` when `text` is not one.
pub(crate) fn parse_cursor(text: &str) -> Option<(&str, u64)> {
    let (epoch, seq) = text.split_once('.')?;
    if !crate::workspaces::model::valid_id(epoch) {
        return None;
    }
    Some((epoch, seq.parse().ok()?))
}

/// The newest `RETAINED` milestones of one feed, oldest first.
#[derive(Debug, Default)]
struct Retained {
    entries: VecDeque<(u64, Value)>,
    /// How many are no longer kept, and the sequence number of the last one.
    evicted: u64,
    last_evicted: u64,
}

impl Retained {
    fn push(&mut self, seq: u64, milestone: Value) {
        self.entries.push_back((seq, milestone));
        if self.entries.len() > RETAINED
            && let Some((seq, _)) = self.entries.pop_front()
        {
            self.evicted += 1;
            self.last_evicted = seq;
        }
    }

    /// How many a watcher at `since` missed. The two feeds share one
    /// sequence, so this can count some it had already seen, never fewer than
    /// it missed.
    fn missed(&self, since: u64) -> u64 {
        self.evicted.min(self.last_evicted.saturating_sub(since))
    }
}

/// One execution's milestones in order, bounded.
#[derive(Debug, Default)]
pub(crate) struct Journal {
    epoch: String,
    envelope: Map<String, Value>,
    /// Kept apart, so an agent that writes a lot can't push out a prompt or a
    /// report. Both share one sequence.
    milestones: Retained,
    messages: Retained,
    /// The sequence number of the newest milestone; 0 before the first.
    end: u64,
    /// The unresolved `agent.needs_input`, if any, replayed to a watcher that
    /// starts while the agent is still waiting.
    pending: Option<Value>,
}

impl Journal {
    pub(crate) fn new(epoch: String, execution: &str, workspace: &str, kind: &str) -> Self {
        let mut envelope = Map::new();
        envelope.insert("workspace_id".into(), json!(workspace));
        envelope.insert("execution".into(), json!(execution));
        envelope.insert("agent_kind".into(), json!(kind));
        Self {
            epoch,
            envelope,
            ..Self::default()
        }
    }

    /// Adds this journal's position and the milestones a follower's `request`
    /// asks for to `observation`, with messages only when it asks for them. A
    /// follow from now also gets a pending prompt while the agent is `live`
    /// to answer it.
    #[cfg(target_os = "macos")]
    pub(crate) fn answer(
        &self,
        request: &Value,
        live: bool,
        observation: &mut Value,
    ) -> crate::workspaces::Result<()> {
        let invalid = |message: &str| crate::workspaces::Error::new("invalid_cursor", message);
        observation["epoch"] = json!(self.epoch);
        observation["end"] = json!(self.end);
        let since = if let Some(id) = request["since_id"].as_str() {
            self.position(id).ok_or_else(|| {
                invalid("that milestone is no longer retained or belongs to another terminal; follow without since")
            })?
        } else if let Some(seq) = request["since"].as_u64() {
            if request["epoch"] != self.epoch.as_str() || seq > self.end {
                return Err(invalid(
                    "that cursor belongs to another terminal owner; follow without since",
                ));
            }
            seq
        } else if request.get("since").is_some() {
            if let Some(pending) = self.pending().filter(|_| live) {
                observation["pending"] = pending.clone();
            }
            self.end
        } else {
            return Ok(());
        };
        let page = self.page(since, request["messages"] == true);
        if let (Value::Object(observation), Value::Object(page)) = (observation, page) {
            observation.extend(page);
        }
        Ok(())
    }

    pub(crate) fn execution(&self) -> &str {
        self.envelope
            .get("execution")
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(crate) fn end(&self) -> u64 {
        self.end
    }

    /// Records `event` as the next milestone.
    pub(crate) fn push(&mut self, event: Event) {
        self.end += 1;
        let kind = event.kind;
        let milestone = self.envelope(event, self.end);
        match kind {
            "agent.needs_input" => self.pending = Some(milestone.clone()),
            "agent.input_resolved" | "agent.turn_settled" | "agent.exited" => self.pending = None,
            _ => {}
        }
        let feed = if kind == MESSAGE {
            &mut self.messages
        } else {
            &mut self.milestones
        };
        feed.push(self.end, milestone);
    }

    /// The envelope every milestone shares, then its own fields.
    fn envelope(&self, event: Event, seq: u64) -> Value {
        let id = match &event.key {
            Some(key) => format!("{}:{key}", event.kind),
            None => format!("{}:{}:{seq}", event.kind, self.execution()),
        };
        let mut milestone = Map::new();
        milestone.insert("type".into(), json!(event.kind));
        milestone.insert("id".into(), json!(id));
        milestone.insert("occurred_at".into(), json!(event.occurred_at));
        milestone.extend(self.envelope.clone());
        milestone.insert("source".into(), json!(event.source.name()));
        milestone.insert("cursor".into(), json!(cursor(&self.epoch, seq)));
        if let Value::Object(fields) = event.fields {
            for (name, value) in fields {
                milestone.entry(name).or_insert(value);
            }
        }
        Value::Object(milestone)
    }

    /// The sequence number of the retained milestone `id`.
    pub(crate) fn position(&self, id: &str) -> Option<u64> {
        [&self.milestones, &self.messages]
            .into_iter()
            .flat_map(|feed| &feed.entries)
            .find(|(_, milestone)| milestone["id"] == id)
            .map(|(seq, _)| *seq)
    }

    /// The milestones after `since`, as many as fit one page, with the
    /// agent's messages when `messages` asks for them: `milestones`, `next`
    /// (the position to continue from), `end` and `dropped`, the count no
    /// longer retained.
    pub(crate) fn page(&self, since: u64, messages: bool) -> Value {
        let feeds = [Some(&self.milestones), messages.then_some(&self.messages)];
        let dropped: u64 = feeds.iter().flatten().map(|feed| feed.missed(since)).sum();
        let mut entries: Vec<_> = feeds
            .into_iter()
            .flatten()
            .flat_map(|feed| &feed.entries)
            .filter(|(seq, _)| *seq > since)
            .collect();
        entries.sort_unstable_by_key(|(seq, _)| *seq);
        let mut milestones = Vec::new();
        let mut bytes = 0;
        let mut last = since;
        // Once everything asked for is returned, the position is the end, past
        // any messages left out.
        let mut next = self.end;
        for (seq, milestone) in entries {
            let size = milestone.to_string().len();
            if !milestones.is_empty() && bytes + size > PAGE_BYTES {
                next = last;
                break;
            }
            bytes += size;
            let mut item = milestone.clone();
            if item["type"] == "agent.needs_input" && self.pending.as_ref() != Some(milestone) {
                item["resolved"] = json!(true);
            }
            milestones.push(item);
            last = *seq;
        }
        json!({
            "milestones": milestones,
            "next": next,
            "end": self.end,
            "dropped": dropped,
        })
    }

    pub(crate) fn pending(&self) -> Option<&Value> {
        self.pending.as_ref()
    }
}

/// Turns task changes after a baseline into milestones: this agent's
/// reports, step and check changes, and added notes.
#[derive(Debug, Default)]
pub(crate) struct TaskWatch {
    /// Changes at or before this revision were already journaled.
    seen: u64,
    notes: BTreeSet<String>,
}

impl TaskWatch {
    /// Starts after `document`, so only later changes count.
    pub(crate) fn new(document: &Document) -> Self {
        Self {
            seen: document.revision,
            notes: document.notes.iter().map(|note| note.id.clone()).collect(),
        }
    }

    /// The task's revision as of the last change journaled.
    pub(crate) fn seen(&self) -> u64 {
        self.seen
    }

    /// The milestones `document` adds since the last call, oldest first. A
    /// step or check changed several times since then yields one milestone
    /// with its latest state. Only reports verified as this execution's count,
    /// and notes verified as another execution's are omitted.
    pub(crate) fn changes(&mut self, document: &Document, execution: &str) -> Vec<Event> {
        if document.revision <= self.seen {
            return Vec::new();
        }
        let since = self.seen;
        let mut changes: Vec<(u64, Event)> = Vec::new();
        for message in &document.messages {
            if message.direction != Direction::FromAgent
                || message.revision <= since
                || message.kind == MessageKind::Message
                || message.execution_id.as_deref() != Some(execution)
            {
                continue;
            }
            changes.push((
                message.revision,
                Event {
                    kind: "agent.report",
                    key: Some(message.id.clone()),
                    source: Source::Report,
                    occurred_at: message.recorded_at,
                    fields: json!({
                        "kind": message.kind,
                        "text": message.text,
                        "identity": message.identity,
                        "revision": message.revision,
                    }),
                },
            ));
        }
        for step in document.steps.values() {
            if step.updated_revision > since {
                changes.push((
                    step.updated_revision,
                    Event {
                        kind: "task.step_changed",
                        key: Some(format!("{}@{}", step.id, step.updated_revision)),
                        source: Source::Task,
                        occurred_at: step.updated_at,
                        fields: json!({
                            "step_id": step.id,
                            "title": clip(&step.title),
                            "status": step.status,
                            "result": clip(&step.result),
                            "revision": step.updated_revision,
                        }),
                    },
                ));
            }
        }
        for check in &document.checks {
            if check.updated_revision > since {
                changes.push((
                    check.updated_revision,
                    Event {
                        kind: "task.check_changed",
                        key: Some(format!("{}@{}", check.id, check.updated_revision)),
                        source: Source::Task,
                        occurred_at: check.updated_at,
                        fields: json!({
                            "check_id": check.id,
                            "text": clip(&check.text),
                            "state": check.state,
                            "result": clip(&check.result),
                            "revision": check.updated_revision,
                        }),
                    },
                ));
            }
        }
        for note in &document.notes {
            if self.notes.insert(note.id.clone())
                && note
                    .execution_id
                    .as_deref()
                    .is_none_or(|id| id == execution)
            {
                changes.push((
                    note.updated_revision,
                    Event {
                        kind: "task.note_added",
                        key: Some(note.id.clone()),
                        source: Source::Task,
                        occurred_at: note.created_at,
                        fields: json!({
                            "note_id": note.id,
                            "text": clip(&note.text),
                            "revision": note.updated_revision,
                        }),
                    },
                ));
            }
        }
        changes.sort_by_key(|(revision, _)| *revision);
        self.seen = document.revision;
        changes.into_iter().map(|(_, event)| event).collect()
    }
}

pub(crate) use canonic_agent_kit::terminal::stream::Screen;

/// Maps the terminal observer's changes to this execution's journal.
#[derive(Debug, Default)]
pub(crate) struct ScreenWatch(canonic_agent_kit::terminal::ScreenWatch);

impl ScreenWatch {
    pub(crate) fn silence(&mut self, silent: Option<Duration>) -> Option<Event> {
        let elapsed = self.0.silence(silent)?;
        Some(Event::new(
            "agent.stalled",
            Source::Terminal,
            json!({"silent_seconds": elapsed.as_secs()}),
        ))
    }

    pub(crate) fn update(&mut self, screen: Screen) -> Vec<Event> {
        use canonic_agent_kit::terminal::Transition;
        self.0
            .update(screen)
            .into_iter()
            .map(|change| {
                let (kind, fields) = match change {
                    Transition::InputResolved => ("agent.input_resolved", json!({})),
                    Transition::NeedsInput { kind, excerpt, .. } => {
                        ("agent.needs_input", json!({"kind":kind,"excerpt":excerpt}))
                    }
                    Transition::TurnSettled { interrupted } => {
                        let outcome = if interrupted {
                            "interrupted"
                        } else {
                            "unknown"
                        };
                        ("agent.turn_settled", json!({"outcome":outcome}))
                    }
                    Transition::Unknown(reason) => ("agent.unknown", json!({"reason":reason})),
                };
                Event::new(kind, Source::Terminal, fields)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::task::model::{Check, Identity, Message, Note, Step, StepStatus};

    const EXECUTION: &str = "0123456789abcdef0123456789abcdef";
    const EPOCH: &str = "fedcba9876543210fedcba9876543210";

    fn journal() -> Journal {
        Journal::new(EPOCH.into(), EXECUTION, "workspace", "claude")
    }

    #[test]
    fn milestones_share_an_envelope_with_deterministic_ids_and_cursors() {
        let mut journal = journal();
        journal.push(Event::new(
            "agent.needs_input",
            Source::Terminal,
            json!({"kind":"approval","excerpt":"Do you want to proceed?"}),
        ));
        let mut report = Event::new("agent.report", Source::Report, json!({"kind":"done"}));
        report.key = Some("m1".into());
        journal.push(report);
        let page = journal.page(0, false);
        let [asked, reported] = page["milestones"].as_array().unwrap().as_slice() else {
            panic!("{page}")
        };
        assert_eq!(asked["id"], format!("agent.needs_input:{EXECUTION}:1"));
        assert_eq!(asked["cursor"], format!("{EPOCH}.1"));
        assert_eq!(
            (
                &asked["workspace_id"],
                &asked["agent_kind"],
                &asked["source"]
            ),
            (&json!("workspace"), &json!("claude"), &json!("terminal"))
        );
        assert_eq!(asked["kind"], "approval");
        assert_eq!(reported["id"], "agent.report:m1");
        assert_eq!(
            (page["next"].as_u64(), page["end"].as_u64()),
            (Some(2), Some(2))
        );
        assert_eq!(journal.position("agent.report:m1"), Some(2));
        assert_eq!(journal.pending().unwrap()["id"], asked["id"]);
        assert_eq!(parse_cursor(&format!("{EPOCH}.2")), Some((EPOCH, 2)));
        for invalid in ["2", "agent.report:m1", "short.2", &format!("{EPOCH}.x")] {
            assert_eq!(parse_cursor(invalid), None, "{invalid}");
        }
        journal.push(Event::new(
            "agent.input_resolved",
            Source::Terminal,
            json!({}),
        ));
        assert!(journal.pending().is_none());
        assert_eq!(journal.page(0, false)["milestones"][0]["resolved"], true);
    }

    #[test]
    fn a_journal_stays_bounded_and_reports_what_a_late_watcher_missed() {
        let mut journal = journal();
        for _ in 0..RETAINED + 10 {
            journal.push(Event::new(
                "agent.unknown",
                Source::Terminal,
                json!({"reason":"x".repeat(200)}),
            ));
        }
        let page = journal.page(0, false);
        assert_eq!(page["dropped"], 10);
        assert_eq!(page["milestones"][0]["cursor"], format!("{EPOCH}.11"));
        // A page fits a terminal frame; the rest follows from `next`.
        let returned = page["milestones"].as_array().unwrap().len();
        assert!(returned < RETAINED, "{returned}");
        let next = journal.page(page["next"].as_u64().unwrap(), false);
        assert_eq!(next["dropped"], 0);
        assert_eq!(
            next["milestones"][0]["cursor"],
            format!("{EPOCH}.{}", 11 + returned)
        );
        let caught_up = journal.page(journal.end(), false);
        assert_eq!(caught_up["milestones"], json!([]));
        assert_eq!(caught_up["next"], journal.end());
    }

    #[test]
    fn messages_are_left_out_unless_asked_for_and_never_evict_a_milestone() {
        let mut journal = journal();
        let settled = || {
            Event::new(
                "agent.turn_settled",
                Source::Terminal,
                json!({"outcome":"completed"}),
            )
        };
        journal.push(settled());
        for index in 0..RETAINED + 10 {
            journal.push(Event {
                key: Some(format!("{index}.0")),
                ..Event::new(MESSAGE, Source::Transcript, json!({"text":"Working."}))
            });
        }
        journal.push(settled());
        let count = |page: &Value| page["milestones"].as_array().unwrap().len();
        let quiet = journal.page(0, false);
        assert_eq!((count(&quiet), &quiet["dropped"]), (2, &json!(0)));
        // Messages left out still count as passed, so nothing seems pending.
        let skipped = journal.page(1, false);
        assert_eq!(skipped["next"], skipped["end"]);

        let mut page = journal.page(0, true);
        assert_eq!(page["dropped"], 10);
        let mut seen = Vec::new();
        loop {
            seen.extend(page["milestones"].as_array().unwrap().clone());
            if page["next"] == page["end"] {
                break;
            }
            page = journal.page(page["next"].as_u64().unwrap(), true);
            assert_eq!(page["dropped"], 0);
        }
        assert_eq!(seen.len(), RETAINED + 2);
        assert_eq!(seen[0]["cursor"], format!("{EPOCH}.1"));
        assert_eq!(seen[1]["id"], "agent.message:10.0");
        assert_eq!(seen[1]["source"], "transcript");
        assert_eq!(seen[RETAINED + 1]["type"], "agent.turn_settled");
        assert_eq!(journal.position("agent.message:10.0"), Some(12));
    }

    #[test]
    fn task_changes_after_the_baseline_become_collapsed_milestones() {
        let other = "f".repeat(32);
        let report = |revision, kind, execution: Option<&str>| Message {
            id: format!("m{revision}"),
            revision,
            direction: Direction::FromAgent,
            kind,
            text: "tests pass".into(),
            identity: Identity::Verified,
            execution_id: execution.map(str::to_owned),
            ..Message::default()
        };
        let mut document = Document {
            revision: 3,
            notes: vec![Note {
                id: "old".into(),
                ..Note::default()
            }],
            ..Document::default()
        };
        let mut watch = TaskWatch::new(&document);
        assert_eq!(watch.changes(&document, EXECUTION), Vec::new());
        document.revision = 7;
        document.messages = vec![
            report(2, MessageKind::Question, Some(EXECUTION)),
            report(4, MessageKind::Progress, Some(EXECUTION)),
            report(5, MessageKind::Blocked, Some(&other)),
            // An unverified report from another session must not end this execution's wait.
            Message {
                identity: Identity::Unknown,
                ..report(6, MessageKind::Done, None)
            },
        ];
        document.steps.insert(
            "s".into(),
            Step {
                id: "s".into(),
                status: StepStatus::Done,
                updated_revision: 7,
                ..Step::default()
            },
        );
        document.checks.push(Check {
            id: "c".into(),
            updated_revision: 3,
            ..Check::default()
        });
        document.notes.push(Note {
            id: "sibling".into(),
            updated_revision: 4,
            execution_id: Some(other.clone()),
            ..Note::default()
        });
        document.notes.push(Note {
            id: "own".into(),
            updated_revision: 5,
            execution_id: Some(EXECUTION.into()),
            ..Note::default()
        });
        document.notes.push(Note {
            id: "new".into(),
            updated_revision: 6,
            ..Note::default()
        });
        let events = watch.changes(&document, EXECUTION);
        let ids: Vec<_> = events
            .iter()
            .map(|event| (event.kind, event.key.clone().unwrap()))
            .collect();
        assert_eq!(
            ids,
            [
                ("agent.report", "m4".to_owned()),
                ("task.note_added", "own".into()),
                ("task.note_added", "new".into()),
                ("task.step_changed", "s@7".into()),
            ]
        );
        assert_eq!(events[3].fields["status"], "done");
        assert_eq!(watch.seen(), 7);
        assert_eq!(watch.changes(&document, EXECUTION), Vec::new());
    }

    #[test]
    fn task_text_that_json_escaping_expands_still_fits_one_frame() {
        let mut document = Document::default();
        let mut watch = TaskWatch::new(&document);
        document.revision = 1;
        document.notes.push(Note {
            id: "n".into(),
            text: "\u{1}".repeat(12_000),
            updated_revision: 1,
            ..Note::default()
        });
        let mut journal = journal();
        for event in watch.changes(&document, EXECUTION) {
            journal.push(event);
        }
        let page = journal.page(0, false);
        assert!(
            page["milestones"][0]["text"]
                .as_str()
                .unwrap()
                .ends_with('…')
        );
        assert!(page.to_string().len() < crate::execution::process::terminal::MAX_FRAME / 4);
    }

    #[test]
    fn a_stall_reports_the_duration_in_seconds() {
        let mut watch = ScreenWatch::default();
        let event = watch.silence(Some(Duration::from_secs(120))).unwrap();
        assert_eq!(event.kind, "agent.stalled");
        assert_eq!(event.fields["silent_seconds"], 120);
    }

    #[test]
    fn screens_yield_one_milestone_per_prompt_turn_and_unknown_reason() {
        let mut watch = ScreenWatch::default();
        let kinds = |events: Vec<Event>| -> Vec<(&str, Value)> {
            events
                .into_iter()
                .map(|event| (event.kind, event.fields))
                .collect()
        };
        let prompt = || Screen::Attention {
            kind: "approval",
            id: None,
            excerpt: "Do you want to proceed?".into(),
        };
        assert_eq!(
            kinds(watch.update(prompt())),
            [(
                "agent.needs_input",
                json!({"kind":"approval","excerpt":"Do you want to proceed?"})
            )]
        );
        assert_eq!(watch.update(prompt()), Vec::new());
        // A turn known only from its progress report, such as a redraw of
        // the prompt without its controls, leaves the prompt pending.
        assert_eq!(watch.update(Screen::Running), Vec::new());
        // An attached person answering is unknown to Hub until the screen
        // settles again.
        let attached = watch.update(Screen::Unknown("operator_attached"));
        assert_eq!(attached[0].kind, "agent.unknown");
        assert_eq!(
            watch.update(Screen::Unknown("operator_attached")),
            Vec::new()
        );
        assert_eq!(
            kinds(watch.update(Screen::Working)),
            [("agent.input_resolved", json!({}))]
        );
        assert_eq!(watch.update(Screen::Working), Vec::new());
        assert_eq!(
            kinds(watch.update(Screen::Idle { interrupted: false })),
            [("agent.turn_settled", json!({"outcome":"unknown"}))]
        );
        // Idle again without a turn in between is not another turn.
        assert_eq!(
            watch.update(Screen::Idle { interrupted: false }),
            Vec::new()
        );
        watch.update(Screen::Working);
        assert_eq!(
            kinds(watch.update(Screen::Idle { interrupted: true })),
            [("agent.turn_settled", json!({"outcome":"interrupted"}))]
        );
    }
}
