//! Optional Chromium transport for the approved browser press action.
//! Build both event parameters from the chord. Never forward arbitrary
//! command lists, clipboard shortcuts or a host-native key code.
use super::{Action, Call, Error, Value, json};

/// The platform of the attached browser, which may be remote.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Mac,
    Other,
}

const ALT: u8 = 1;
const CTRL: u8 = 2;
const META: u8 = 4;
const SHIFT: u8 = 8;

fn parse(chord: &str) -> Result<(&str, u8), Error> {
    let mut fields = chord.trim().split('+');
    let key = fields
        .next_back()
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .ok_or(Error::Input)?;
    let mut flags = 0;
    for field in fields {
        flags |= match field.to_ascii_lowercase().as_str() {
            "alt" | "option" => ALT,
            "control" | "ctrl" => CTRL,
            "meta" | "super" | "command" | "cmd" => META,
            "shift" => SHIFT,
            _ => return Err(Error::Input),
        };
    }
    Ok((key, flags))
}

fn key_code(name: &str) -> Result<(&str, String, u8), Error> {
    const NAMED: [(&str, u8); 16] = [
        ("Backspace", 8),
        ("Tab", 9),
        ("Enter", 13),
        ("Escape", 27),
        ("Space", 32),
        ("PageUp", 33),
        ("PageDown", 34),
        ("End", 35),
        ("Home", 36),
        ("ArrowLeft", 37),
        ("ArrowUp", 38),
        ("ArrowRight", 39),
        ("ArrowDown", 40),
        ("Insert", 45),
        ("Delete", 46),
        ("ContextMenu", 93),
    ];
    let key = match name {
        "Return" => "Enter",
        "Esc" => "Escape",
        " " => "Space",
        value => value,
    };
    if let Some(&(code, value)) = NAMED
        .iter()
        .find(|(code, _)| key.eq_ignore_ascii_case(code))
    {
        return Ok((if code == "Space" { " " } else { code }, code.into(), value));
    }
    if let Some(number) = key
        .strip_prefix(['F', 'f'])
        .and_then(|s| s.parse::<u8>().ok())
        .filter(|n| (1..=12).contains(n))
    {
        return Ok((key, format!("F{number}"), 111 + number));
    }
    let mut chars = key.chars();
    let symbol = chars.next().ok_or(Error::Input)?;
    if chars.next().is_some() {
        return Err(Error::Input);
    }
    let upper = symbol.to_ascii_uppercase();
    let (code, value) = if symbol.is_ascii_alphabetic() {
        (
            format!("Key{upper}"),
            u8::try_from(upper).map_err(|_| Error::Input)?,
        )
    } else if symbol.is_ascii_digit() {
        (
            format!("Digit{symbol}"),
            u8::try_from(symbol).map_err(|_| Error::Input)?,
        )
    } else {
        (String::new(), 0)
    };
    Ok((key, code, value))
}

/// Return key down and key up parameters for one chord. Only macOS
/// Meta+A receives a select-all command, on the down event.
///
/// # Errors
/// Rejects unknown chords and clipboard or context-menu accelerators.
pub fn events(chord: &str, platform: Platform) -> Result<[Value; 2], Error> {
    let (main, modifiers) = parse(chord)?;
    let (key, code, vk) = key_code(main)?;
    let blocked = match vk {
        67 | 86 | 88 => modifiers & (META | CTRL) != 0,
        45 => modifiers & (CTRL | SHIFT) != 0,
        46 | 121 => modifiers & SHIFT != 0,
        93 => true,
        _ => false,
    };
    if blocked {
        return Err(Error::Denied);
    }
    let mut up = json!({"type":"keyUp","key":key,"modifiers":modifiers,"windowsVirtualKeyCode":vk});
    if !code.is_empty() {
        up["code"] = code.into();
    }
    let mut down = up.clone();
    down["type"] = "keyDown".into();
    if vk == 13 {
        down["text"] = "\r".into();
    } else if vk == 32 || (modifiers & (CTRL | ALT | META) == 0 && key.chars().count() == 1) {
        down["text"] = key.into();
    }
    if vk == 65 && platform == Platform::Mac && modifiers == META {
        down["commands"] = json!(["selectAll"]);
    }
    Ok([down, up])
}

impl Call<'_> {
    /// Preflight a complete sequence before sending the first event to
    /// this call's verified tab and document. Enforce host action budgets.
    ///
    /// # Errors
    /// Rejects other actions, malformed arguments or any disallowed chord.
    pub fn key_events(&self, platform: Platform) -> Result<Vec<[Value; 2]>, Error> {
        if self.action != Action::Press {
            return Err(Error::Input);
        }
        self.action.validate(self.input)?;
        self.input["keys"]
            .as_array()
            .ok_or(Error::Input)?
            .iter()
            .map(|key| events(key.as_str().ok_or(Error::Input)?, platform))
            .collect()
    }
}
