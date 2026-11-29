//! Standard padded base64, so arbitrary command output survives JSON framing.

use super::model::{Error, Result};
use ::base64::{
    Engine as _,
    alphabet::STANDARD,
    engine::{GeneralPurpose, GeneralPurposeConfig},
};

/// Decoding accepts nonzero trailing bits; padding must be canonical.
const ENGINE: GeneralPurpose = GeneralPurpose::new(
    &STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

pub(crate) fn encode(bytes: &[u8]) -> String {
    ENGINE.encode(bytes)
}

pub(crate) fn decode(text: &str) -> Result<Vec<u8>> {
    ENGINE
        .decode(text)
        .map_err(|_| Error::new("protocol_frame", "invalid base64 output"))
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};

    #[test]
    fn round_trips_every_byte_and_length_and_refuses_malformed_text() {
        let bytes: Vec<u8> = (0..=255).cycle().take(1027).collect();
        for length in 0..bytes.len() {
            assert_eq!(decode(&encode(&bytes[..length])).unwrap(), &bytes[..length]);
        }
        assert_eq!(encode(b"Hub"), "SHVi");
        for text in ["R2F0ZQ", "R2F=ZQ==", "R===", "R2F!ZQ==", "AA==AAAA"] {
            assert!(decode(text).is_err(), "{text}");
        }
    }
}
