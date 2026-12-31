//! Match accented Latin names without stripping marks in other scripts.
use unicode_normalization::UnicodeNormalization;

pub(super) fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut result = String::with_capacity(text.len());
    let mut latin = false;
    for c in text.to_lowercase().nfc() {
        if ('\u{300}'..='\u{36f}').contains(&c) {
            if !latin {
                result.push(c);
            }
            continue;
        }
        latin = c.is_ascii_alphabetic()
            || matches!(c as u32,
            0xc0..=0x24f | 0x1e00..=0x1eff | 0xa720..=0xa7ff | 0xfb00..=0xfb06);
        let replacement = match c {
            'ς' => "σ",
            'æ' => "ae",
            'œ' => "oe",
            'ß' => "ss",
            'þ' => "th",
            'đ' | 'ð' => "d",
            'ħ' => "h",
            'ı' => "i",
            'ł' | 'ŀ' => "l",
            'ŋ' | 'ŉ' => "n",
            'ø' => "o",
            'ĸ' => "q",
            'ŧ' => "t",
            _ if latin => {
                result.extend(
                    std::iter::once(c)
                        .nfkd()
                        .filter(|v| !('\u{300}'..='\u{36f}').contains(v)),
                );
                continue;
            }
            _ => {
                result.push(c);
                continue;
            }
        };
        result.push_str(replacement);
    }
    result
}
