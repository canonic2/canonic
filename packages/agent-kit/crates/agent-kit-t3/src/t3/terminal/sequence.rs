//! Skip an escape sequence whose introducer is outside the snapshot.
//! This is a replay aid, not a sanitizer. Once in ground, leave parsing
//! to the host's terminal emulator.
use super::invalid;
use crate::relay::Result;

#[derive(Default, PartialEq, Eq)]
pub(super) enum Continuation {
    #[default]
    Ground,
    Escape,
    Intermediate,
    Csi,
    String,
    Osc,
}

impl Continuation {
    pub(super) fn from_wire(state: Option<u32>) -> Result<Self> {
        match state {
            None => Ok(Self::Ground),
            Some(1) => Ok(Self::Escape),
            Some(2) => Ok(Self::Intermediate),
            Some(3) => Ok(Self::Csi),
            Some(4 | 5) => Ok(Self::String),
            Some(6) => Ok(Self::Osc),
            // Rust strings cannot carry half a surrogate pair.
            _ => Err(invalid()),
        }
    }

    pub(super) fn filter(&mut self, input: String) -> String {
        if *self == Self::Ground || input.is_empty() {
            return input;
        }
        let mut kept = String::new();
        for (index, ch) in input.char_indices() {
            if *self == Self::Escape {
                *self = Self::Ground;
                if ch == '\\' {
                    kept.push_str(&input[index + 1..]);
                } else {
                    kept.push('\x1b');
                    kept.push_str(&input[index..]);
                }
                break;
            }
            match ch {
                '\x1b' => *self = Self::Escape,
                '\x18' | '\x1a' => *self = Self::Ground,
                '\x07' if *self == Self::Osc => *self = Self::Ground,
                '\0'..='\x0f' if *self == Self::Csi => kept.push(ch),
                '@'..='~' if *self == Self::Csi => *self = Self::Ground,
                '0'..='~' if *self == Self::Intermediate => *self = Self::Ground,
                _ if !ch.is_ascii() && *self != Self::Osc => self.encoded(ch, &mut kept),
                _ => {}
            }
            if *self == Self::Ground {
                kept.push_str(&input[index + ch.len_utf8()..]);
                break;
            }
        }
        kept
    }

    // Some VT parsers execute C1 bytes inside an unfinished control
    // sequence. Preserve their cursor actions in the seven-bit form.
    fn encoded(&mut self, ch: char, kept: &mut String) {
        let mut buf = [0; 4];
        let mut bytes = ch.encode_utf8(&mut buf).bytes();
        while let Some(b) = bytes.next() {
            match b {
                0x9d => {
                    *self = Self::Osc;
                    return;
                }
                0x90 | 0x98 | 0x9e | 0x9f => *self = Self::String,
                0x9b => *self = Self::Csi,
                0x80..=0x9f => {
                    if matches!(b, 0x84 | 0x85 | 0x88 | 0x8d) {
                        kept.push('\x1b');
                        kept.push(char::from(b - 0x40));
                    }
                    kept.extend(bytes.map(|_| char::REPLACEMENT_CHARACTER));
                    *self = Self::Ground;
                    return;
                }
                _ => {}
            }
        }
    }
}
