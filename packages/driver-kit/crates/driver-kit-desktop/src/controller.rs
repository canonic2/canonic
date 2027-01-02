//! Pointer, keyboard, screenshots, recordings and live streams under one
//! host-issued grant.
//! A grant covers the whole desktop or one running application.
mod input;
mod pointer;
mod stream;

use crate::{
    Backend,
    native::{Feed, Native},
    session::terminal,
};
use canonic_driver_kit_core::{
    error::{Error, Result},
    motion,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
    time::Duration,
};

pub use input::{Button, Input};
pub use pointer::{Cursor, Motion, Pointer};
pub use stream::{Packet, SoundSource, Stream};

/// What a controller can see and reach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    /// Every display, window and application in the session.
    Desktop,
    /// The windows of one running application.
    Application {
        /// Absolute bundle path on macOS, executable path elsewhere.
        path: PathBuf,
        /// Expected bundle identifier on macOS, host application key elsewhere.
        application: String,
        pid: NonZeroU32,
    },
}

/// Whose pointer and keyboard deliver input.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Observation only.
    None,
    /// Leave the operator's pointer and keyboard alone. Never falls back to `Shared`.
    Isolated,
    /// Use the operator's own pointer and keyboard.
    Shared,
}

/// How far [`Delivery::Isolated`] reaches into an application that isn't in front.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// Public system calls only. Most applications ignore clicks sent this way.
    #[default]
    Basic,
    /// Also say where in the window each pointer action is, with a private macOS
    /// call. Right clicks and scrolling arrive. As with a real pointer, a left
    /// press in an inactive window can do no more than select that window.
    Window,
    /// Also tell the application it is active during each click, drag and
    /// scroll, so left presses arrive too. Adds up to 0.3 seconds to each.
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Capture {
    None,
    Screenshot,
    /// Screenshots, video files and live streams.
    Recording,
}

/// Sound added to every recording and live stream. Needs [`Capture::Recording`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Sound {
    /// What the captured applications play. With application scope, only that one.
    pub system: bool,
    /// The operator's default microphone, whatever the scope.
    pub microphone: bool,
}

/// A host-issued grant. Never deserialize this from an input request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Access {
    pub scope: Scope,
    pub input: Delivery,
    pub capture: Capture,
    pub sound: Sound,
}

impl Access {
    fn validate(&self) -> Result<()> {
        if self.input == Delivery::None && self.capture == Capture::None {
            return Err(Error::invalid("desktop access grants nothing"));
        }
        if self.sound != Sound::default() && self.capture != Capture::Recording {
            return Err(Error::invalid("desktop sound needs recording access"));
        }
        if let Scope::Application {
            path, application, ..
        } = &self.scope
        {
            crate::identity(path, application)?;
        }
        Ok(())
    }
}

/// A display or window reported by [`Controller::surfaces`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub enum SurfaceId {
    Display(u32),
    Window(u32),
}

/// Bounds use the desktop's own coordinates. Input uses fractions of the surface.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Surface {
    pub id: SurfaceId,
    /// Empty for displays, and for macOS windows without Screen Recording permission.
    pub title: String,
    /// The process that owns a window.
    pub pid: Option<NonZeroU32>,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One page of the list taken by the latest first page.
#[derive(Clone, Debug, PartialEq)]
pub struct Surfaces {
    pub items: Vec<Surface>,
    /// Pass this as `after` for the next page.
    pub next: Option<SurfaceId>,
}

/// A finalized recording at the path the host chose.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub struct Clip {
    pub duration_ms: u64,
    pub bytes: u64,
}

/// Calls block. Run them on a dedicated worker.
pub struct Controller {
    native: Native,
    access: Access,
    pointer: Pointer,
    listed: Vec<Surface>,
    feed: Feed,
    streams: u32,
    failed: bool,
}

const PAGE_BYTES: usize = 256 * 1024;

impl Controller {
    /// # Errors
    /// Refuse unsupported access before starting a helper.
    pub fn open(mut native: Native, access: Access) -> Result<Self> {
        access.validate()?;
        native.admit_access(&access)?;
        let feed = Feed::new(access.sound);
        let live = (access.capture == Capture::Recording).then(|| feed.clone());
        if let Err(mut cause) = native.acquire::<Value>("access", &json!(access), live) {
            if let Err(cleanup) = native.close() {
                cause = cause.details(json!({"cleanup": cleanup.code}));
            }
            return Err(cause);
        }
        Ok(Self {
            native,
            access,
            pointer: Pointer::default(),
            listed: Vec::new(),
            feed,
            streams: 0,
            failed: false,
        })
    }

    /// List 1 to 100 displays and windows in scope, windows front to back.
    /// Without `after`, take a new list. Input and capture refer to the latest one.
    ///
    /// # Errors
    /// Returns transport or target identity errors. An `after` outside the
    /// latest list returns `STALE_ELEMENT`; start again without it.
    pub fn surfaces(&mut self, limit: usize, after: Option<SurfaceId>) -> Result<Surfaces> {
        if !(1..=100).contains(&limit) {
            return Err(Error::invalid("surface limit must be between 1 and 100"));
        }
        let start = if let Some(after) = after {
            let last = self.listed.iter().position(|s| s.id == after);
            last.ok_or_else(|| Error::new("STALE_ELEMENT", "list the desktop surfaces again"))? + 1
        } else {
            self.listed = self.call(&json!({"op":"surfaces"}), false)?;
            0
        };
        let rest = &self.listed[start..];
        let mut bytes = 2;
        let mut count = 0;
        for surface in rest.iter().take(limit) {
            bytes += json!(surface).to_string().len() + 1;
            // A surface larger than the whole budget still gets its own page.
            if count > 0 && bytes > PAGE_BYTES {
                break;
            }
            count += 1;
        }
        let items = rest[..count].to_vec();
        let next = (count < rest.len()).then(|| items[count - 1].id);
        Ok(Surfaces { items, next })
    }

    /// Choose how the pointer moves and whether to draw a cursor, until the
    /// next call. By default it moves at once and nothing is drawn.
    ///
    /// # Errors
    /// Refuse a grant without input, a long label, and natural movement with a
    /// native timeout under five seconds.
    pub fn set_pointer(&mut self, pointer: Pointer) -> Result<()> {
        if self.access.input == Delivery::None {
            return Err(denied());
        }
        pointer.validate(self.native.timeout())?;
        self.call::<bool>(&json!({"op":"pointer","cursor":pointer.cursor}), false)?;
        self.pointer = pointer;
        Ok(())
    }

    /// Choose how far isolated input reaches, until the next call. By default it
    /// uses public system calls only.
    ///
    /// # Errors
    /// Refuse other deliveries. Returns `CAPABILITY_UNAVAILABLE`, and changes
    /// nothing, when this macOS version lacks a call the level needs.
    pub fn set_reach(&mut self, reach: Reach) -> Result<()> {
        if self.access.input != Delivery::Isolated {
            return Err(denied());
        }
        self.call::<bool>(&json!({"op":"reach","level":reach}), false)?;
        Ok(())
    }

    /// Deliver one complete action. No button or key stays pressed afterwards.
    ///
    /// # Errors
    /// Refuse ungranted, invalid, moved, covered or out-of-scope targets. Never
    /// retry when the result is uncertain.
    pub fn input(&mut self, input: &Input) -> Result<()> {
        let granted = match self.access.input {
            Delivery::None => false,
            // Changing the focus affects the operator.
            Delivery::Isolated => !matches!(input, Input::Focus { .. }),
            Delivery::Shared => true,
        };
        if !granted {
            return Err(denied());
        }
        let action = input.encode(self.native.timeout())?;
        let path = self.path(input)?;
        self.call::<bool>(&json!({"op":"input","action":action,"path":path}), true)?;
        Ok(())
    }

    /// The way to an action's target: seconds from the start, then a point on
    /// the desktop. Empty when the pointer appears there at once.
    fn path(&mut self, input: &Input) -> Result<Vec<[f64; 3]>> {
        // A press uses no pointer, so only a drawn cursor can show the way.
        let unseen = matches!(input, Input::Press { .. }) && self.pointer.cursor.is_none();
        if self.pointer.motion == Motion::Direct || unseen {
            return Ok(Vec::new());
        }
        let target = input
            .target()
            .and_then(|(id, at)| Some((self.listed.iter().find(|s| s.id == id)?, at)));
        // The helper refuses an unlisted surface.
        let Some((surface, at)) = target else {
            return Ok(Vec::new());
        };
        // The helper keeps the far edges inside the surface in the same way.
        let to = [
            surface.x + (at[0] * surface.width).min(surface.width - 1.0),
            surface.y + (at[1] * surface.height).min(surface.height - 1.0),
        ];
        // Isolated input has no position before its first action.
        let from: Vec<[f64; 2]> = self.call(&json!({"op":"locate"}), false)?;
        let steps = from.first().map(|from| motion::natural(*from, to));
        Ok(steps
            .iter()
            .flatten()
            .map(|step| [step.after.as_secs_f64(), step.at[0], step.at[1]])
            .collect())
    }

    /// Capture one surface as PNG. With application scope, a display shows
    /// only that application's windows.
    ///
    /// # Errors
    /// Refuse ungranted captures and surfaces that changed since the latest list.
    pub fn screenshot(&mut self, surface: SurfaceId) -> Result<Vec<u8>> {
        if self.access.capture == Capture::None {
            return Err(denied());
        }
        let data: String = self.call(&json!({"op":"screenshot","surface":surface}), false)?;
        data_encoding::BASE64
            .decode(data.as_bytes())
            .map_err(|_| Error::new("INVALID_OBSERVATION", "invalid desktop screenshot"))
    }

    /// Start recording one surface to a new MP4 file. Recording ends at
    /// `limit`, on [`Self::finish_recording`] or when the controller closes.
    ///
    /// # Errors
    /// Refuse ungranted recordings, existing files and a second recording.
    pub fn record(&mut self, surface: SurfaceId, file: &Path, limit: Duration) -> Result<()> {
        if self.access.capture != Capture::Recording {
            return Err(denied());
        }
        if !(Duration::from_millis(100)..=Duration::from_mins(10)).contains(&limit) {
            return Err(Error::invalid(
                "recording limit must be between 100 ms and 10 minutes",
            ));
        }
        if !file.is_absolute()
            || file.extension().is_none_or(|e| e != "mp4")
            || file.to_str().is_none_or(|s| s.contains('\0'))
        {
            return Err(Error::invalid("expected an absolute .mp4 path"));
        }
        self.call::<bool>(
            &json!({"op":"record","surface":surface,"file":file,"limit_ms":limit.as_millis()}),
            false,
        )?;
        Ok(())
    }

    /// Finalize the recording, including one that already reached its limit.
    /// A controller that stopped after a failed action can still keep its evidence.
    ///
    /// # Errors
    /// Reports a missing or failed recording.
    pub fn finish_recording(&mut self) -> Result<Clip> {
        if self.access.capture != Capture::Recording {
            return Err(denied());
        }
        self.native.call(&json!({"op":"finish_recording"}), false)
    }

    /// Start sending one surface live. Capture continues until
    /// [`Self::stop_stream`] or until the controller closes, even when nothing
    /// reads the stream. The system can also end it, for example when the window
    /// closes.
    ///
    /// # Errors
    /// Refuse ungranted streams and a second live stream.
    pub fn stream(&mut self, surface: SurfaceId) -> Result<Stream> {
        if self.access.capture != Capture::Recording {
            return Err(denied());
        }
        self.streams += 1;
        let id = self.streams;
        // Route first. The opening keyframe can arrive before the reply.
        let packets = self.feed.open(id).ok_or_else(|| {
            Error::new(
                "STREAM_FAILED",
                "the desktop helper stopped sending media; close the controller",
            )
        })?;
        let request = json!({"op":"stream","surface":surface,"stream":id});
        if let Err(error) = self.call::<bool>(&request, false) {
            self.feed.close(id);
            return Err(error);
        }
        Ok(Stream(packets))
    }

    /// Stop the live stream. Succeeds when none is running, and works after a
    /// failed action.
    ///
    /// # Errors
    /// Reports a stream the system did not confirm as stopped. Close the controller.
    pub fn stop_stream(&mut self) -> Result<()> {
        if self.access.capture != Capture::Recording {
            return Err(denied());
        }
        let result = self
            .native
            .call::<bool>(&json!({"op":"stop_stream"}), false);
        self.feed.clear();
        result.map(|_| ())
    }

    /// Finalize any recording, stop any stream and release the desktop.
    ///
    /// # Errors
    /// Reports release failure. Dropping instead only attempts cleanup.
    pub fn close(mut self) -> Result<()> {
        self.release()
    }

    fn release(&mut self) -> Result<()> {
        let result = self.native.close();
        // A process the helper left behind can still hold the media channel open.
        self.feed.end();
        result
    }

    fn call<T: serde::de::DeserializeOwned>(&mut self, request: &Value, input: bool) -> Result<T> {
        if self.failed {
            return Err(Error::new(
                "SESSION_STOPPED",
                "close the failed desktop controller",
            ));
        }
        let result = self.native.call(request, input);
        if let Err(error) = &result {
            self.failed |= terminal(error);
        }
        result
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        // Closing twice has no effect, so an explicit close is safe here.
        let _ = self.release();
    }
}

fn denied() -> Error {
    Error::new("PERMISSION_DENIED", "desktop access does not include this")
}
