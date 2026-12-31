//! Shared mobile playback validation, schemas and bounded audio probe measurement.
use crate::error::{Error, Result};
use serde_json::{Value, json};

pub mod probe;
pub mod schema;

#[must_use]
pub fn operation(name: &str) -> bool {
    matches!(
        name,
        "media_status" | "media_send" | "volume_get" | "volume_set" | "audio_probe"
    )
}

#[must_use]
pub fn mutation(name: &str) -> bool {
    matches!(name, "media_send" | "volume_set" | "audio_probe")
}

/// What the selected target's platform supports. Android capture reroutes
/// output, so it needs the caller's explicit consent.
pub fn validate_platform(name: &str, args: &Value, android: bool) -> Result<()> {
    let unavailable = |message: &str| Err(Error::new("CAPABILITY_UNAVAILABLE", message));
    match name {
        "media_status" | "volume_get" | "volume_set" if !android => {
            unavailable("Media state and volume are available on Android only")
        }
        "media_send" if android && args["destination"]["kind"] == "system_player" => {
            unavailable("Android media commands need a media_session destination from media_status")
        }
        "media_send" if !android && args["destination"]["kind"] != "system_player" => {
            unavailable("iOS media commands go to the system_player destination")
        }
        "media_send" if !android && args.get("observeForMs").is_some() => {
            unavailable("iOS media commands cannot observe their effect")
        }
        "media_send"
            if android
                && args["command"]
                    .as_str()
                    .is_some_and(|c| c.starts_with("volume_")) =>
        {
            unavailable("Android volume buttons are sent with volume_set adjust")
        }
        "audio_probe" if android && args["acceptRouteChange"] != true => Err(Error::invalid(
            "Android audio capture changes output routing; supply acceptRouteChange: true",
        )),
        _ => Ok(()),
    }
}

pub fn validate(name: &str, args: &Value) -> Result<()> {
    let definition = schema::tools()
        .into_iter()
        .find(|v| v["name"] == name)
        .ok_or_else(|| Error::invalid("Media operation is not registered"))?;
    crate::schema::validate(&definition["inputSchema"], args)?;
    canonic_driver_kit_device::capability::validate_playback(name, args)
}

pub fn stamp(value: &mut Value, target: &crate::targets::Target) {
    value["targetId"] = json!(target.identity.target_id);
    value["generation"] = json!(target.identity.generation);
    value["observedAt"] = json!(
        time::OffsetDateTime::now_utc()
            .format(&time::format_description::well_known::Rfc3339)
            .unwrap_or_default()
    );
    value["audibility"] = json!("unverified");
}
