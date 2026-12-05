//! The one key grammar for terminal targets: names such as `Enter`, `Up`,
//! `PageDown` and `F5`, single characters, and modifier prefixes `Ctrl-`,
//! `Alt-` and `Shift-` (also written with `+`). Keys encode as xterm byte
//! sequences, honoring the terminal's application cursor mode.

const NAMES: &[&str] = &[
    "Enter",
    "Tab",
    "Escape",
    "Esc",
    "Backspace",
    "Delete",
    "Insert",
    "Space",
    "Up",
    "Down",
    "Left",
    "Right",
    "Home",
    "End",
    "PageUp",
    "PageDown",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
];

/// Encodes one key. `application_cursor` selects `ESC O` arrows.
pub(crate) fn encode(key: &str, application_cursor: bool) -> Result<Vec<u8>, String> {
    let (mut ctrl, mut alt, mut shift) = (false, false, false);
    let mut rest = key;
    loop {
        let lower = rest.to_ascii_lowercase();
        let prefix = [
            "ctrl-", "ctrl+", "control-", "alt-", "alt+", "meta-", "shift-", "shift+",
        ]
        .into_iter()
        .find(|prefix| lower.starts_with(prefix) && rest.len() > prefix.len());
        let Some(prefix) = prefix else { break };
        match &prefix[..prefix.len() - 1] {
            "ctrl" | "control" => ctrl = true,
            "alt" | "meta" => alt = true,
            _ => shift = true,
        }
        rest = &rest[prefix.len()..];
    }
    let error = || {
        format!(
            "unknown key `{key}`; use a single character, one of {}, with optional Ctrl-, Alt- or Shift-",
            NAMES.join(", ")
        )
    };
    let modifier = 1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl);
    let mut chars = rest.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        return Ok(character(c, ctrl, alt, shift));
    }
    let name = NAMES
        .iter()
        .find(|name| name.eq_ignore_ascii_case(rest))
        .ok_or_else(error)?;
    let csi = |final_byte: char, application_mode: bool| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[1;{modifier}{final_byte}").into_bytes()
        } else if application_mode {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |number: u8| -> Vec<u8> {
        if modifier > 1 {
            format!("\x1b[{number};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{number}~").into_bytes()
        }
    };
    let mut bytes = match *name {
        "Enter" => b"\r".to_vec(),
        "Tab" if shift => b"\x1b[Z".to_vec(),
        "Tab" => b"\t".to_vec(),
        "Escape" | "Esc" => b"\x1b".to_vec(),
        "Backspace" if ctrl => b"\x08".to_vec(),
        "Backspace" => b"\x7f".to_vec(),
        "Space" if ctrl => vec![0],
        "Space" => b" ".to_vec(),
        "Up" => csi('A', application_cursor),
        "Down" => csi('B', application_cursor),
        "Right" => csi('C', application_cursor),
        "Left" => csi('D', application_cursor),
        "Home" => csi('H', application_cursor),
        "End" => csi('F', application_cursor),
        "Insert" => tilde(2),
        "Delete" => tilde(3),
        "PageUp" => tilde(5),
        "PageDown" => tilde(6),
        "F1" => csi('P', true),
        "F2" => csi('Q', true),
        "F3" => csi('R', true),
        "F4" => csi('S', true),
        other => tilde(match other {
            "F5" => 15,
            "F6" => 17,
            "F7" => 18,
            "F8" => 19,
            "F9" => 20,
            "F10" => 21,
            "F11" => 23,
            _ => 24,
        }),
    };
    // Alt on keys without a modifier form is an ESC prefix.
    if alt
        && matches!(
            *name,
            "Enter" | "Tab" | "Escape" | "Esc" | "Backspace" | "Space"
        )
    {
        bytes.insert(0, 0x1b);
    }
    Ok(bytes)
}

fn character(c: char, ctrl: bool, alt: bool, shift: bool) -> Vec<u8> {
    let c = if shift { c.to_ascii_uppercase() } else { c };
    let mut bytes = if ctrl {
        match c.to_ascii_lowercase() {
            letter @ 'a'..='z' => vec![letter as u8 & 0x1f],
            '@' | ' ' | '2' => vec![0],
            '[' | '3' => vec![0x1b],
            '\\' | '4' => vec![0x1c],
            ']' | '5' => vec![0x1d],
            '^' | '6' => vec![0x1e],
            '_' | '7' | '/' => vec![0x1f],
            '?' | '8' => vec![0x7f],
            other => other.to_string().into_bytes(),
        }
    } else {
        c.to_string().into_bytes()
    };
    if alt {
        bytes.insert(0, 0x1b);
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::encode;

    #[test]
    fn encodes_the_grammar() {
        assert_eq!(encode("Enter", false).unwrap(), b"\r");
        assert_eq!(encode("Up", false).unwrap(), b"\x1b[A");
        assert_eq!(encode("Up", true).unwrap(), b"\x1bOA");
        assert_eq!(encode("Ctrl-Left", true).unwrap(), b"\x1b[1;5D");
        assert_eq!(encode("ctrl+c", false).unwrap(), [3]);
        assert_eq!(encode("Ctrl-C", false).unwrap(), [3]);
        assert_eq!(encode("Alt-x", false).unwrap(), b"\x1bx");
        assert_eq!(encode("Shift-Tab", false).unwrap(), b"\x1b[Z");
        assert_eq!(encode("PageDown", false).unwrap(), b"\x1b[6~");
        assert_eq!(encode("Shift-Delete", false).unwrap(), b"\x1b[3;2~");
        assert_eq!(encode("F5", false).unwrap(), b"\x1b[15~");
        assert_eq!(encode("F1", false).unwrap(), b"\x1bOP");
        assert_eq!(encode("é", false).unwrap(), "é".as_bytes());
        assert!(encode("Hyper-Q", false).is_err());
        assert!(encode("Return", false).is_err());
    }
}
