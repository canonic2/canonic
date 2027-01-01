//! Optional operations on an authorized device. A backend owns evidence,
//! platform support and session authority.
use crate::ui::{
    Query, TextMatch,
    semantic::{Condition, Target},
};
use canonic_driver_kit_core::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// # Errors
/// Reject inconsistent destination identities and conflicting volume commands.
pub fn validate_playback(name: &str, args: &serde_json::Value) -> Result<()> {
    let destination = &args["destination"];
    if destination.is_object()
        && (destination["kind"] == "media_session") != destination["id"].is_string()
    {
        return Err(Error::invalid(
            "destination needs an id for media_session and no id otherwise",
        ));
    }
    if name == "volume_set" && args.get("value").is_some() == args.get("adjust").is_some() {
        return Err(Error::invalid("Supply exactly one of value or adjust"));
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Scope {
    Display,
    System,
    App {
        #[serde(rename = "appId")]
        app_id: String,
    },
}

impl Scope {
    fn validate(&self) -> Result<()> {
        if matches!(self, Self::App { app_id } if app_id.trim().is_empty()) {
            return Err(Error::invalid("Missing app identity"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    #[default]
    Fast,
    Evidence,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    H264,
    Jpeg,
    Hevc,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Online,
    Offline,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Method {
    Airplane,
    Radios,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Play,
    Pause,
    PlayPause,
    Next,
    Previous,
    Stop,
    VolumeUp,
    VolumeDown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Destination {
    MediaSession { id: String },
    SystemPlayer,
    MusicStream,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Adjustment {
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Owner {
    Agent,
    Viewer,
}

/// Check the opaque viewer identity shared by requests and control handoffs.
///
/// # Errors
/// Rejects an empty identity, more than 128 bytes or unsupported characters.
pub fn validate_viewer_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(Error::invalid(
            "viewerId must be a bounded opaque host identity",
        ));
    }
    Ok(())
}

/// Device capabilities independent of connection setup or a particular runtime.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", rename_all_fields = "camelCase")]
pub enum Request {
    AppList {
        #[serde(default)]
        all: bool,
        name: Option<TextMatch>,
    },
    AppInstall {
        path: PathBuf,
        #[serde(default)]
        replace: bool,
    },
    AppUninstall {
        app_id: String,
    },
    Observe {
        #[serde(default)]
        profile: Profile,
    },
    ClipboardRead {},
    UiSnapshot {
        scope: Scope,
        #[serde(default)]
        allow_partial: bool,
        max_bytes: Option<usize>,
        limit: Option<usize>,
    },
    UiFind {
        scope: Scope,
        #[serde(default)]
        allow_partial: bool,
        query: Query,
        limit: Option<usize>,
    },
    UiRead {
        element: Target,
        #[serde(default)]
        allow_partial: bool,
    },
    Wait {
        conditions: Vec<Condition>,
        #[serde(default = "crate::ui::semantic::default_wait_ms")]
        timeout_ms: u64,
        #[serde(default)]
        allow_partial: bool,
    },
    ControlStatus {},
    ControlAcquire {
        owner: Owner,
        viewer_id: Option<String>,
        expected_version: u64,
    },
    ControlRelease {
        expected_version: u64,
    },
    PreviewStart {
        format: Option<Format>,
    },
    PreviewStatus {
        preview_id: String,
    },
    PreviewStop {
        preview_id: String,
    },
    RecordingStart {
        max_duration_ms: Option<u64>,
    },
    RecordingStatus {
        recording_id: String,
    },
    RecordingStop {
        recording_id: String,
    },
    NetworkSet {
        mode: Mode,
        method: Option<Method>,
        timeout_ms: Option<u64>,
    },
    MediaStatus {},
    MediaSend {
        destination: Destination,
        command: Button,
        observe_for_ms: Option<u64>,
    },
    VolumeGet {
        destination: Destination,
    },
    VolumeSet {
        destination: Destination,
        value: Option<u32>,
        adjust: Option<Adjustment>,
        observe_for_ms: Option<u64>,
    },
    AudioProbe {
        duration_ms: Option<u64>,
        #[serde(default)]
        retain_clip: bool,
        accept_route_change: Option<bool>,
    },
}

impl Destination {
    fn validate(&self, volume: bool, observe_for_ms: Option<u64>) -> Result<()> {
        if matches!(
            (self, volume),
            (Self::MusicStream, false) | (Self::SystemPlayer, true)
        ) {
            return Err(Error::invalid("Invalid media destination"));
        }
        if observe_for_ms.is_some_and(|ms| ms > 2000) {
            return Err(Error::invalid("Invalid media observation duration"));
        }
        if matches!(self, Self::MediaSession{id} if id.is_empty() || id.len()>128) {
            return Err(Error::invalid("Invalid media session"));
        }
        Ok(())
    }
}

impl Request {
    /// # Errors
    /// Reject invalid options before any call to the platform.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::AppList {
                name: Some(search), ..
            } => search.validate(),
            Self::UiSnapshot {
                scope,
                max_bytes,
                limit,
                ..
            } => {
                scope.validate()?;
                if max_bytes.is_some_and(|n| !(1024..=65_536).contains(&n))
                    || limit.is_some_and(|n| !(1..=65_536).contains(&n))
                {
                    return Err(Error::invalid("Invalid snapshot bounds"));
                }
                Ok(())
            }
            Self::UiFind {
                scope,
                query,
                limit,
                ..
            } => {
                scope.validate()?;
                if limit.is_some_and(|n| !(1..=200).contains(&n)) {
                    return Err(Error::invalid("Invalid match limit"));
                }
                query.validate()
            }
            Self::UiRead { element, .. } => element.validate(),
            Self::Wait {
                conditions,
                timeout_ms,
                ..
            } => crate::ui::semantic::validate_wait(conditions, *timeout_ms),
            Self::PreviewStatus { preview_id: id }
            | Self::PreviewStop { preview_id: id }
            | Self::RecordingStatus { recording_id: id }
            | Self::RecordingStop { recording_id: id }
            | Self::AppUninstall { app_id: id }
                if id.trim().is_empty() =>
            {
                Err(Error::invalid("Missing resource identity"))
            }
            Self::AppInstall { path, .. } if path.as_os_str().is_empty() => {
                Err(Error::invalid("Missing installation path"))
            }
            Self::ControlAcquire {
                expected_version: 0,
                ..
            }
            | Self::ControlRelease {
                expected_version: 0,
            } => Err(Error::invalid("Missing control version")),
            Self::ControlAcquire {
                owner, viewer_id, ..
            } => match (owner, viewer_id.as_deref()) {
                (Owner::Agent, None) => Ok(()),
                (Owner::Viewer, Some(id)) => validate_viewer_id(id),
                _ => Err(Error::invalid("Supply viewerId only for a viewer")),
            },
            Self::RecordingStart {
                max_duration_ms: Some(ms),
            } if !(100..=600_000).contains(ms) => Err(Error::invalid("Invalid recording duration")),
            Self::NetworkSet {
                timeout_ms: Some(ms),
                ..
            } if !(1000..=60_000).contains(ms) => Err(Error::invalid("Invalid network timeout")),
            Self::AudioProbe {
                duration_ms,
                accept_route_change,
                ..
            } if duration_ms.is_some_and(|n| !(100..=10_000).contains(&n))
                || *accept_route_change == Some(false) =>
            {
                Err(Error::invalid("Invalid audio capture options"))
            }
            Self::VolumeSet {
                value,
                adjust,
                destination,
                observe_for_ms,
                ..
            } => {
                if value.is_some() == adjust.is_some()
                    || value.is_some_and(|v| v > i32::MAX.cast_unsigned())
                {
                    return Err(Error::invalid("Supply one volume value or adjustment"));
                }
                destination.validate(true, *observe_for_ms)
            }
            Self::VolumeGet { destination } => destination.validate(true, None),
            Self::MediaSend {
                destination,
                observe_for_ms,
                ..
            } => destination.validate(false, *observe_for_ms),
            _ => Ok(()),
        }
    }
}
