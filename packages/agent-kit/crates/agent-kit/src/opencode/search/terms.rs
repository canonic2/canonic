use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub(super) fn fold(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for c in text.chars() {
        result.push_str(match c {
            'đ' | 'ð' => "d",
            'Đ' | 'Ð' => "D",
            'ł' => "l",
            'Ł' => "L",
            'ø' => "o",
            'Ø' => "O",
            'ħ' => "h",
            'Ħ' => "H",
            'ı' => "i",
            'ŋ' => "n",
            'Ŋ' => "N",
            'ß' => "ss",
            'æ' => "ae",
            'Æ' => "AE",
            'œ' => "oe",
            'Œ' => "OE",
            'þ' => "th",
            'Þ' => "TH",
            _ => {
                result.push(c);
                continue;
            }
        });
    }
    result
}

// Compile a conjunction of quoted literals. Only a trailing star may
// affect syntax. Nothing supplied by the caller is an FTS operator.
pub(super) fn expression(query: &str) -> String {
    let source = fold(&query.replace('\0', " "));
    let mut rest = source.as_str();
    let mut terms = Vec::new();
    while !rest.trim_start().is_empty() {
        rest = rest.trim_start();
        let (text, prefix) = if let Some(quoted) = rest.strip_prefix('"') {
            let (body, tail) = quoted.split_once('"').unwrap_or((quoted, ""));
            rest = tail.trim_start_matches('*');
            (body.to_owned(), tail.starts_with('*'))
        } else {
            let end = rest
                .find(|c: char| c.is_whitespace() || c == '"')
                .unwrap_or(rest.len());
            let word = &rest[..end];
            rest = &rest[end..];
            (
                word.trim_end_matches('*').replace('*', " "),
                word.ends_with('*'),
            )
        };
        let text = text.trim();
        if text.chars().any(char::is_alphanumeric) {
            let star = if prefix && text.ends_with(char::is_alphanumeric) {
                "*"
            } else {
                ""
            };
            terms.push(format!("\"{text}\"{star}"));
        }
    }
    terms.join(" AND ")
}

fn normalize(text: &str) -> String {
    fold(text)
        .nfd()
        .filter(|&c| !is_combining_mark(c) && !matches!(c, '^' | '`'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn stem(term: &str) -> &str {
    let mut root = [
        "ies", "ing", "ed", "es", "s", "ly", "er", "est", "tion", "ment", "ness",
    ]
    .iter()
    .find_map(|suffix| term.strip_suffix(suffix))
    .filter(|s| s.chars().count() >= 3)
    .unwrap_or(term);
    if root.len() >= 4
        && let Some(c) = root.chars().next_back()
        && "bcdfghjklmnpqrstvwxyz".contains(c)
        && root[..root.len() - 1].ends_with(c)
    {
        root = &root[..root.len() - 1];
    }
    root
}

pub(super) struct Snippets(Vec<String>);

impl Snippets {
    pub(super) fn new(query: &str) -> Self {
        let mut terms: Vec<_> = normalize(query)
            .split(|c: char| !c.is_alphanumeric())
            .filter(|s| !matches!(*s, "" | "and" | "or" | "not"))
            .map(str::to_owned)
            .collect();
        terms.sort_by_cached_key(|s| std::cmp::Reverse(s.encode_utf16().count()));
        Self(terms)
    }

    pub(super) fn extract(&self, text: &str) -> String {
        let mut folded = String::new();
        let mut origins = Vec::new();
        let mut units = 0usize;
        for c in text.chars().take(65536) {
            let before = folded.len();
            if c.is_ascii() {
                if !matches!(c, '^' | '`') {
                    folded.push(c.to_ascii_lowercase());
                }
            } else {
                folded.push_str(&normalize(c.encode_utf8(&mut [0; 4])));
            }
            origins.extend(std::iter::repeat_n(units, folded.len() - before));
            units += c.len_utf16();
        }
        let origin = self
            .0
            .iter()
            .find_map(|term| folded.find(term))
            .or_else(|| self.0.iter().find_map(|term| folded.find(stem(term))))
            .and_then(|i| origins.get(i).copied())
            .unwrap_or(0);
        let start = origin.saturating_sub(120);
        let mut pos = 0;
        let mut window = String::new();
        for c in text.chars().take(65536) {
            pos += c.len_utf16();
            if pos > origin + 120 {
                break;
            }
            if pos > start {
                window.push(c);
            }
        }
        let mut result = window.split_whitespace().collect::<Vec<_>>().join(" ");
        if start > 0 {
            result.insert(0, '…');
        }
        if units > origin + 120 {
            result.push('…');
        }
        result
    }
}
