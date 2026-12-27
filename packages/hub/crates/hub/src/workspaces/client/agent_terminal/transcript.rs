//! What a Claude Code agent writes while it works, as `agent.message`
//! milestones. The terminal shows that text only as a changing screen, so Hub
//! reads it from the session file Claude Code saves.

use super::{Duration, Instant, State, json};
use crate::{
    features::agents::milestones::{Event, MESSAGE, Source, clip},
    integrations::agent_config::publication::checkout::claude_user_config_dir,
};
use canonic_agent_kit::claude::{
    UserConfigDir, session,
    transcript::{Error, Messages},
};

/// How often Hub looks for a session file that isn't there yet.
const SEARCH: Duration = Duration::from_secs(1);

/// The state of the terminal that decides what a read returns.
#[derive(Clone, Copy)]
pub(super) struct Moment {
    /// When output last reached the terminal.
    changed: Option<Instant>,
    pub(super) closed: bool,
    /// Someone is attached, or their session isn't cleared yet.
    private: bool,
}

impl Moment {
    pub(super) fn of(state: &State) -> Self {
        Self {
            changed: state.changed,
            closed: state.closed,
            private: state.capture_unavailable().is_some(),
        }
    }
}

pub(super) struct Transcript {
    profile: UserConfigDir,
    session: String,
    /// `None` until Claude Code saves the conversation's first turn.
    messages: Option<Messages>,
    searched: Option<Instant>,
    /// What was written since someone attached is still to be passed over.
    private: bool,
}

impl Transcript {
    /// Follows the conversation that a launch's `arguments` name. A resumed
    /// one continues after what it already holds. `None` when they name no
    /// conversation, or when Hub can't tell what it holds.
    pub(super) fn new(arguments: &[String]) -> Option<Self> {
        Self::in_profile(claude_user_config_dir().ok()?, arguments)
    }

    fn in_profile(profile: UserConfigDir, arguments: &[String]) -> Option<Self> {
        let session = session::launched(arguments)?.to_owned();
        let messages = after_saved(&profile, &session).ok()?;
        Some(Self {
            profile,
            session,
            messages,
            searched: None,
            private: false,
        })
    }

    /// What the agent wrote since the last read. What it saved while someone
    /// was attached is passed over once they are gone.
    pub(super) fn read(&mut self, now: Moment) -> Vec<Event> {
        self.private |= now.private;
        if self.private {
            // Until this succeeds, nothing after the attachment is read.
            if !now.private
                && let Ok(messages) = after_saved(&self.profile, &self.session)
            {
                self.messages = messages;
                self.private = false;
            }
            return Vec::new();
        }
        if self.messages.is_none() && (now.closed || self.may_have_appeared(now)) {
            self.searched = Some(Instant::now());
            self.messages = session::file(&self.profile, &self.session)
                .ok()
                .flatten()
                .map(|path| Messages::from_start(&self.session, path));
        }
        let Some(messages) = &mut self.messages else {
            return Vec::new();
        };
        // A failed read keeps its position, and the next one continues there.
        messages
            .read()
            .unwrap_or_default()
            .into_iter()
            .map(|message| Event {
                key: Some(message.id),
                ..Event::new(
                    MESSAGE,
                    Source::Transcript,
                    json!({"text": clip(&message.text)}),
                )
            })
            .collect()
    }

    /// An idle terminal saves nothing, so Hub looks again only after output.
    fn may_have_appeared(&self, now: Moment) -> bool {
        self.searched.is_none_or(|searched| {
            searched.elapsed() >= SEARCH && now.changed.is_some_and(|changed| changed > searched)
        })
    }
}

/// Follows `session` after everything it holds now, or `None` when Claude
/// Code hasn't saved it yet.
fn after_saved(profile: &UserConfigDir, session: &str) -> Result<Option<Messages>, Error> {
    session::file(profile, session)?
        .map(|path| Messages::from_end(session, path))
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io::Write, os::unix::fs::PermissionsExt, path::PathBuf};

    const SESSION: &str = "0b8f7a52-7c1e-4d0a-9f3b-2f6f0a1c9d11";
    const OPEN: Moment = Moment {
        changed: None,
        closed: false,
        private: false,
    };
    const CLOSED: Moment = Moment {
        closed: true,
        ..OPEN
    };
    const ATTACHED: Moment = Moment {
        private: true,
        ..OPEN
    };

    struct Profile {
        temp: tempfile::TempDir,
        file: PathBuf,
    }

    impl Profile {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let project = temp.path().join("projects/acme");
            fs::create_dir_all(&project).unwrap();
            let file = project.join(format!("{SESSION}.jsonl"));
            Self { temp, file }
        }

        fn open(&self, arguments: &[String]) -> Transcript {
            let profile = UserConfigDir::Override(self.temp.path().into());
            Transcript::in_profile(profile, arguments).unwrap()
        }

        fn write(&self, uuid: &str) {
            let row = json!({"type": "assistant", "uuid": uuid, "sessionId": SESSION,
                "message": {"content": [{"type": "text", "text": "x".repeat(2000)}]}});
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.file)
                .unwrap();
            writeln!(file, "{row}").unwrap();
        }
    }

    fn keys(events: Vec<Event>) -> Vec<String> {
        events.into_iter().filter_map(|event| event.key).collect()
    }

    #[test]
    fn a_new_conversation_is_read_whole_and_a_resumed_one_from_its_end() {
        let profile = Profile::new();
        let mut new = profile.open(&session::start(SESSION));
        assert_eq!(new.read(OPEN), []);
        profile.write("first");
        // Nothing reached the terminal since the search a moment ago.
        assert_eq!(new.read(OPEN), []);
        let events = new.read(CLOSED);
        assert_eq!(events[0].kind, MESSAGE);
        assert_eq!(events[0].fields["text"], format!("{}…", "x".repeat(1000)));
        assert_eq!(keys(events), ["first.0"]);

        let mut resumed = profile.open(&session::resume(SESSION));
        assert_eq!(resumed.read(OPEN), []);
        profile.write("second");
        assert_eq!(keys(resumed.read(OPEN)), ["second.0"]);
        assert!(Transcript::new(&["--model".into(), "acme".into()]).is_none());
    }

    #[test]
    fn text_written_while_someone_is_attached_stays_private() {
        let profile = Profile::new();
        // One conversation's file is first found after the person detaches.
        // The other is already being read when they attach.
        let mut unsaved = profile.open(&session::start(SESSION));
        assert_eq!(unsaved.read(OPEN), []);
        profile.write("before");
        let mut saved = profile.open(&session::resume(SESSION));
        for transcript in [&mut unsaved, &mut saved] {
            assert_eq!(transcript.read(ATTACHED), []);
        }
        profile.write("private");
        // Hub can't pass over what it can't read yet, so it reads nothing.
        let folder = profile.file.parent().unwrap().parent().unwrap();
        let readable = fs::metadata(folder).unwrap().permissions();
        fs::set_permissions(folder, fs::Permissions::from_mode(0o000)).unwrap();
        for transcript in [&mut unsaved, &mut saved] {
            assert_eq!(transcript.read(OPEN), []);
        }
        fs::set_permissions(folder, readable).unwrap();
        for transcript in [&mut unsaved, &mut saved] {
            assert_eq!(transcript.read(OPEN), []);
        }
        profile.write("after");
        for transcript in [&mut unsaved, &mut saved] {
            assert_eq!(keys(transcript.read(OPEN)), ["after.0"]);
        }
    }
}
