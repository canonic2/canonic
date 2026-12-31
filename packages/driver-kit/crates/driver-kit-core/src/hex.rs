//! Lowercase hexadecimal text for digests.
//!
//! Digest output names lock files, caches and journals, and fills `sha256`
//! fields in results and receipts. The text must stay what `{:x}` gave for
//! digest 0.10 output, or existing state stops matching.

/// `bytes` as lowercase hexadecimal: two digits per byte, no separators.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        text.push(char::from(DIGITS[usize::from(byte >> 4)]));
        text.push(char::from(DIGITS[usize::from(byte & 0x0f)]));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::encode;
    use sha1::Sha1;
    use sha2::{Digest, Sha256};

    #[test]
    fn encodes_digests_as_the_known_lowercase_vectors() {
        assert_eq!(
            encode(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            encode(&Sha1::digest(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
    }

    #[test]
    fn pads_every_byte_to_two_digits() {
        assert_eq!(encode(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
        assert_eq!(encode(&[]), "");
    }
}
