//! Version 1 messages, their bounded exchange and the mutual launch proof.
//! `docs/rejoin.md` specifies these bytes for helpers in other languages.

use super::{EVIDENCE_LIMIT, Failure, Process, Result, Target, platform};
use crate::{
    Error,
    frame::{self, Deadline},
    net::Stream,
};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::Sha256;
use std::{
    fmt::Write,
    io,
    time::{Duration, Instant},
};

pub(super) const VERSION: u32 = 1;
pub(super) const LIMIT: usize = EVIDENCE_LIMIT + 4 * 1024;
/// How long the rest of a frame may take once its first byte has arrived.
pub(super) const FRAME: Duration = Duration::from_secs(2);
/// How often a blocked wait checks for cancellation.
pub(super) const SLICE: Duration = Duration::from_millis(50);

/// Why a helper refused. A refusal had no effect on the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// No common protocol version.
    Incompatible,
    /// The message is malformed or not valid at this point.
    Invalid,
    Key,
    Policy,
    /// Another launch, or a launch that has not been armed.
    Launch,
    /// The root or the helper's lock was replaced, or no worker holds the lease.
    Root,
    /// The product's evidence was larger than [`EVIDENCE_LIMIT`].
    Evidence,
    Proof,
    /// The helper already controls an application.
    Busy,
    /// A newer controller has taken over from this connection.
    Fenced,
    /// The application has exited.
    Exited,
    /// A code from a later protocol version.
    #[serde(other)]
    Unknown,
}

/// Empty messages have braces because Serde accepts unknown fields on a unit
/// variant whatever `deny_unknown_fields` says.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Message {
    /// Opens the first controller connection, before the application exists.
    Launch {
        versions: Vec<u32>,
        key: String,
        policy: String,
    },
    Accepted {
        version: u32,
    },
    Launched {
        application: Process,
    },
    /// Sent once the record is published. The helper is unarmed until then.
    Arm {
        launch: String,
        secret: String,
    },
    Armed {
        generation: u64,
        window_ms: u64,
    },
    /// Opens a successor's connection.
    Join {
        versions: Vec<u32>,
        key: String,
        policy: String,
        launch: String,
        nonce: String,
    },
    Challenge {
        version: u32,
        generation: u64,
        nonce: String,
        application: Process,
        evidence: Value,
        proof: String,
    },
    Prove {
        proof: String,
    },
    Joined {
        generation: u64,
        window_ms: u64,
    },
    Check {},
    Running {},
    Handoff {},
    Retained {
        window_ms: u64,
    },
    Stop {
        budget_ms: u64,
    },
    Stopped {},
    Unconfirmed {},
    Refused {
        code: Code,
    },
}

/// The part of an opening message that every protocol version shares.
#[derive(Deserialize)]
struct Opening {
    versions: Vec<u32>,
}

pub(super) fn send(stream: &Stream, message: &Message, until: Instant) -> Result<()> {
    Ok(frame::write_json(
        &mut Deadline::new(stream, until),
        message,
        LIMIT,
    )?)
}

/// Best effort: the caller closes the stream whether or not this arrives.
pub(super) fn refuse(stream: &Stream, code: Code) {
    let _ = send(stream, &Message::Refused { code }, Instant::now() + FRAME);
}

fn frame(stream: &Stream, until: Instant) -> Result<Vec<u8>> {
    let until = until.min(Instant::now() + FRAME);
    Ok(frame::read(&mut Deadline::new(stream, until), LIMIT)?)
}

fn decode(bytes: &[u8]) -> Result<Message> {
    serde_json::from_slice(bytes).map_err(|_| Error::Envelope.into())
}

/// Read one frame that has already begun to arrive.
pub(super) fn receive(stream: &Stream, until: Instant) -> Result<Message> {
    decode(&frame(stream, until)?)
}

/// Read an opening message, negotiating its version before its other fields.
pub(super) fn receive_opening(
    stream: &Stream,
    until: Instant,
) -> Result<std::result::Result<Message, Code>> {
    let bytes = frame(stream, until)?;
    Ok(match serde_json::from_slice::<Opening>(&bytes) {
        Err(_) => Err(Code::Invalid),
        Ok(opening) if !opening.versions.contains(&VERSION) => Err(Code::Incompatible),
        Ok(_) => decode(&bytes).map_err(|_| Code::Invalid),
    })
}

/// Wait for one message, turning a refusal into its failure.
pub(super) fn await_message(
    stream: &Stream,
    until: Instant,
    cancelled: &dyn Fn() -> bool,
) -> Result<Message> {
    loop {
        if cancelled() {
            return Err(Failure::Cancelled);
        }
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::Timeout);
        }
        if platform::readable(stream, remaining.min(SLICE))? {
            break;
        }
    }
    match receive(stream, until)? {
        Message::Refused { code } => Err(Failure::Refused(code)),
        message => Ok(message),
    }
}

pub(super) fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Fresh random bytes from the operating system, as lowercase hexadecimal.
pub(super) fn random<const BYTES: usize>() -> Result<String> {
    let mut bytes = [0; BYTES];
    getrandom::fill(&mut bytes).map_err(|_| io::Error::other("randomness unavailable"))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !is_hex(text, text.len()) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|at| u8::from_str_radix(&text[at..at + 2], 16).ok())
        .collect()
}

/// Whether `text` is exactly `length` lowercase hexadecimal digits.
pub(super) fn is_hex(text: &str, length: usize) -> bool {
    text.len() == length
        && text
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

#[derive(Clone, Copy)]
pub(super) enum Role {
    Helper,
    Controller,
}

/// Everything a proof covers. Fresh nonces from both sides make it useless on
/// another connection, and the role keeps one side from echoing the other.
pub(super) struct Transcript<'a> {
    pub target: &'a Target,
    pub launch: &'a str,
    pub generation: u64,
    pub controller_nonce: &'a str,
    pub helper_nonce: &'a str,
}

impl Transcript<'_> {
    fn mac(&self, secret: &str, role: Role) -> Result<Hmac<Sha256>> {
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
            .map_err(|_| Failure::Kit(Error::Envelope))?;
        let role = match role {
            Role::Helper => "helper",
            Role::Controller => "controller",
        };
        // No field can contain a line feed, so the encoding is unambiguous.
        for line in [
            "canonic-rejoin-v1",
            role,
            self.target.key(),
            self.target.policy(),
            self.launch,
            &self.generation.to_string(),
            self.controller_nonce,
            self.helper_nonce,
        ] {
            mac.update(line.as_bytes());
            mac.update(b"\n");
        }
        Ok(mac)
    }

    pub(super) fn prove(&self, secret: &str, role: Role) -> Result<String> {
        Ok(hex(&self.mac(secret, role)?.finalize().into_bytes()))
    }

    /// Compare in constant time.
    pub(super) fn verify(&self, secret: &str, role: Role, proof: &str) -> Result<bool> {
        let Some(proof) = unhex(proof) else {
            return Ok(false);
        };
        Ok(self.mac(secret, role)?.verify_slice(&proof).is_ok())
    }
}

#[cfg(test)]
mod tests {
    //! The published byte fixtures, which other languages also test against.

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixtures {
        #[expect(dead_code, reason = "a note for people reading the file")]
        about: String,
        proof: Proof,
        frames: Vec<Frame>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Proof {
        secret: String,
        key: String,
        policy: String,
        launch: String,
        generation: u64,
        controller_nonce: String,
        helper_nonce: String,
        helper: String,
        controller: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Frame {
        name: String,
        json: Value,
        hex: String,
    }

    fn fixtures() -> Fixtures {
        serde_json::from_str(include_str!("../../docs/rejoin-v1.json")).unwrap()
    }

    #[test]
    fn published_frames_decode_and_encode_to_the_same_message() {
        for fixture in fixtures().frames {
            let bytes = unhex(&fixture.hex).unwrap();
            let body = frame::read(&mut bytes.as_slice(), LIMIT).unwrap();
            assert_eq!(body.len() + 4, bytes.len(), "{}", fixture.name);
            assert_eq!(
                serde_json::from_slice::<Value>(&body).unwrap(),
                fixture.json,
                "{}",
                fixture.name
            );
            let message = decode(&body).unwrap_or_else(|_| panic!("{}", fixture.name));
            assert_eq!(
                serde_json::to_value(&message).unwrap(),
                fixture.json,
                "{}",
                fixture.name
            );
        }
    }

    #[test]
    fn published_proofs_match_and_bind_role_generation_and_nonces() {
        let proof = fixtures().proof;
        let target = Target::new(proof.key, proof.policy).unwrap();
        let transcript = Transcript {
            target: &target,
            launch: &proof.launch,
            generation: proof.generation,
            controller_nonce: &proof.controller_nonce,
            helper_nonce: &proof.helper_nonce,
        };
        let prove = |role| transcript.prove(&proof.secret, role).unwrap();
        assert_eq!(prove(Role::Helper), proof.helper);
        assert_eq!(prove(Role::Controller), proof.controller);
        let verify = |transcript: &Transcript<'_>, role, proof: &str, secret: &str| {
            transcript.verify(secret, role, proof).unwrap()
        };
        let secret = proof.secret.as_str();
        assert!(verify(&transcript, Role::Helper, &proof.helper, secret));
        // Neither the other side's proof nor a damaged one is accepted.
        assert!(!verify(
            &transcript,
            Role::Controller,
            &proof.helper,
            secret
        ));
        assert!(!verify(
            &transcript,
            Role::Helper,
            &proof.helper[2..],
            secret
        ));
        assert!(!verify(
            &transcript,
            Role::Helper,
            "not hexadecimal",
            secret
        ));
        assert!(!verify(&transcript, Role::Helper, &proof.helper, "00"));
        let next = Transcript {
            generation: proof.generation + 1,
            ..transcript
        };
        assert!(!verify(&next, Role::Helper, &proof.helper, secret));
        let replayed = Transcript {
            generation: proof.generation,
            helper_nonce: &proof.controller_nonce,
            ..next
        };
        assert!(!verify(&replayed, Role::Helper, &proof.helper, secret));
    }

    #[test]
    fn an_opening_negotiates_its_version_before_its_other_fields() {
        let open = |value: &Value| {
            let (left, right) = Stream::pair().unwrap();
            let until = Instant::now() + Duration::from_secs(5);
            frame::write_json(&mut Deadline::new(&left, until), value, LIMIT).unwrap();
            receive_opening(&right, until).unwrap().map(drop)
        };
        let known = serde_json::json!({
            "type": "launch", "versions": [2, 1], "key": "acme", "policy": "p1"
        });
        assert_eq!(open(&known), Ok(()));
        let later = serde_json::json!({"type": "launch", "versions": [2], "shape": "unknown"});
        assert_eq!(open(&later), Err(Code::Incompatible));
        let extra = serde_json::json!({
            "type": "launch", "versions": [1], "key": "acme", "policy": "p1", "extra": 1
        });
        assert_eq!(open(&extra), Err(Code::Invalid));
        assert_eq!(open(&serde_json::json!({})), Err(Code::Invalid));
    }

    #[test]
    fn unknown_fields_and_types_are_refused() {
        for message in [
            &br#"{"type":"check","extra":1}"#[..],
            br#"{"type":"stop","budget_ms":1,"extra":1}"#,
            br#"{"type":"added_later"}"#,
        ] {
            assert!(matches!(
                decode(message),
                Err(Failure::Kit(Error::Envelope))
            ));
        }
    }

    #[test]
    fn a_refusal_code_from_a_later_version_still_decodes() {
        let message = decode(br#"{"type":"refused","code":"added_later"}"#).unwrap();
        assert!(matches!(
            message,
            Message::Refused {
                code: Code::Unknown
            }
        ));
    }
}
