//! Lightweight, zero-subprocess `.gitignore` matcher for agent asset analysis native directory pruning.
//!
//! Works identically in Git repositories, Gate worktrees (no root `.git`), and plain folders.

use std::path::Path;

/// Maximum `.gitignore` file size read per directory (256 KiB).
pub(super) const MAX_GITIGNORE_BYTES: u64 = 262_144;

/// One pre-compiled segment of a `.gitignore` pattern.
#[derive(Clone, Debug)]
enum Segment {
    DoubleStar,
    Tokens(Vec<Token>),
}

/// One parsed `.gitignore` pattern with pre-tokenized segments.
#[derive(Clone, Debug)]
struct Rule {
    negated: bool,
    anchored: bool,
    segments: Vec<Segment>,
}

/// Rules loaded from one `.gitignore` file rooted at `base_rel` (`""` for project root).
#[derive(Clone, Debug)]
struct Layer {
    base_rel: String,
    rules: Vec<Rule>,
}

/// Cascading stack of `.gitignore` layers from project root down to the current directory.
#[derive(Clone, Debug, Default)]
pub(super) struct IgnoreStack {
    layers: Vec<Layer>,
}

impl IgnoreStack {
    /// Push a `.gitignore` layer for `base_rel` (`""` at root, `"a/b"` for nested directories).
    /// Returns `true` if a non-empty layer was pushed (caller must pair with [`Self::pop`]).
    pub(super) fn push(&mut self, base_rel: &str, text: &str) -> bool {
        let rules = parse_rules(text);
        if rules.is_empty() {
            return false;
        }
        self.layers.push(Layer {
            base_rel: if base_rel == "." {
                String::new()
            } else {
                base_rel.to_owned()
            },
            rules,
        });
        true
    }

    pub(super) fn pop(&mut self) {
        self.layers.pop();
    }

    /// Whether a non-agent directory at project-relative POSIX path `rel_dir` is ignored.
    /// Evaluates layers outer-to-inner, rule-by-rule; the last matching rule wins.
    pub(super) fn is_dir_ignored(&self, rel_dir: &str) -> bool {
        let rel_dir = rel_dir.trim_matches('/');
        if rel_dir.is_empty() || rel_dir == "." {
            return false;
        }
        let mut ignored = false;
        for layer in &self.layers {
            let Some(local_path) = strip_layer_base(rel_dir, &layer.base_rel) else {
                continue;
            };
            let path_segments: Vec<&str> = local_path.split('/').collect();
            let Some(&basename) = path_segments.last() else {
                continue;
            };
            for rule in &layer.rules {
                let matched = if rule.anchored {
                    match_segments(&rule.segments, &path_segments)
                } else {
                    rule.segments.first().is_some_and(|seg| match seg {
                        Segment::DoubleStar => true,
                        Segment::Tokens(tokens) => match_segment(tokens, basename),
                    })
                };
                if matched {
                    ignored = !rule.negated;
                }
            }
        }
        ignored
    }
}

fn strip_layer_base<'a>(rel_dir: &'a str, base_rel: &str) -> Option<&'a str> {
    if base_rel.is_empty() {
        Some(rel_dir)
    } else {
        rel_dir.strip_prefix(base_rel)?.strip_prefix('/')
    }
}

fn parse_rules(text: &str) -> Vec<Rule> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rules = Vec::new();
    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let trimmed = trim_unescaped_trailing_spaces(line);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, rest) = if let Some(after) = trimmed.strip_prefix('!') {
            (true, after)
        } else {
            (false, trimmed)
        };
        if rest.is_empty() {
            continue;
        }
        let without_trailing_slash = rest.strip_suffix('/').unwrap_or(rest);
        if without_trailing_slash.is_empty() {
            continue;
        }
        // Any `/` other than a trailing directory slash anchors the pattern to this layer's base.
        let anchored = without_trailing_slash.contains('/');
        let pattern = without_trailing_slash
            .strip_prefix('/')
            .unwrap_or(without_trailing_slash);
        let segments: Vec<Segment> = pattern
            .split('/')
            .filter(|seg| !seg.is_empty())
            .map(|seg| {
                if seg == "**" {
                    Segment::DoubleStar
                } else {
                    Segment::Tokens(tokenize_segment(seg))
                }
            })
            .collect();
        if segments.is_empty() {
            continue;
        }
        rules.push(Rule {
            negated,
            anchored,
            segments,
        });
    }
    rules
}

fn trim_unescaped_trailing_spaces(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b' ' {
        let mut backslashes = 0usize;
        let mut idx = end - 1;
        while idx > 0 && bytes[idx - 1] == b'\\' {
            backslashes += 1;
            idx -= 1;
        }
        if backslashes % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &line[..end]
}

/// Match compiled pattern segments against path segments in O(P * S) time, supporting `**`.
fn match_segments(pattern: &[Segment], path: &[&str]) -> bool {
    let s_len = path.len();
    let mut dp = vec![false; s_len + 1];
    dp[0] = true;

    for (idx, seg) in pattern.iter().enumerate() {
        let mut next = vec![false; s_len + 1];
        match seg {
            Segment::DoubleStar => {
                // `dir/**` requires at least one descendant; leading/interior `**`
                // may consume zero segments. Both use the same prefix accumulation.
                let min_segments = usize::from(idx + 1 == pattern.len() && pattern.len() > 1);
                let mut seen = false;
                for (&matched, slot) in dp.iter().zip(next.iter_mut().skip(min_segments)) {
                    seen |= matched;
                    *slot = seen;
                }
            }
            Segment::Tokens(tokens) => {
                for j in 0..s_len {
                    if dp[j] && match_segment(tokens, path[j]) {
                        next[j + 1] = true;
                    }
                }
            }
        }
        dp = next;
    }
    dp[s_len]
}

#[derive(Clone, Debug)]
enum Token {
    Star,
    AnyChar,
    Literal(char),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

#[derive(Clone, Copy, Debug)]
enum ClassItem {
    Single(char),
    Range(char, char),
}

fn tokenize_segment(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut tokens = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                tokens.push(Token::Literal(chars[i + 1]));
                i += 2;
            }
            '*' => {
                if !matches!(tokens.last(), Some(Token::Star)) {
                    tokens.push(Token::Star);
                }
                i += 1;
            }
            '?' => {
                tokens.push(Token::AnyChar);
                i += 1;
            }
            '[' => {
                if let Some((token, next_i)) = parse_char_class(&chars, i) {
                    tokens.push(token);
                    i = next_i;
                } else {
                    tokens.push(Token::Literal('['));
                    i += 1;
                }
            }
            ch => {
                tokens.push(Token::Literal(ch));
                i += 1;
            }
        }
    }
    tokens
}

fn parse_char_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let mut i = start + 1;
    if i >= chars.len() {
        return None;
    }
    let negated = matches!(chars[i], '!' | '^');
    if negated {
        i += 1;
    }
    let mut items = Vec::new();
    let first_item_idx = i;
    while i < chars.len() {
        if chars[i] == ']' && i > first_item_idx {
            return Some((Token::Class { negated, items }, i + 1));
        }
        let ch = if chars[i] == '\\' && i + 1 < chars.len() {
            i += 1;
            chars[i]
        } else {
            chars[i]
        };
        if i + 2 < chars.len() && chars[i + 1] == '-' && chars[i + 2] != ']' {
            let end_idx = if chars[i + 2] == '\\' && i + 3 < chars.len() {
                i + 3
            } else {
                i + 2
            };
            items.push(ClassItem::Range(ch, chars[end_idx]));
            i = end_idx + 1;
        } else {
            items.push(ClassItem::Single(ch));
            i += 1;
        }
    }
    None
}

fn match_segment(tokens: &[Token], text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let mut t = 0usize;
    let mut c = 0usize;
    let mut star_t: Option<usize> = None;
    let mut star_c = 0usize;

    while c < chars.len() {
        if t < tokens.len() && matches_single_token(&tokens[t], chars[c]) {
            t += 1;
            c += 1;
        } else if t < tokens.len() && matches!(tokens[t], Token::Star) {
            star_t = Some(t);
            star_c = c;
            t += 1;
        } else if let Some(st) = star_t {
            star_c += 1;
            c = star_c;
            t = st + 1;
        } else {
            return false;
        }
    }
    while t < tokens.len() && matches!(tokens[t], Token::Star) {
        t += 1;
    }
    t == tokens.len()
}

fn matches_single_token(token: &Token, ch: char) -> bool {
    match token {
        Token::AnyChar => true,
        Token::Literal(lit) => *lit == ch,
        Token::Class { negated, items } => {
            let hit = items.iter().any(|item| match *item {
                ClassItem::Single(c) => c == ch,
                ClassItem::Range(lo, hi) => lo <= ch && ch <= hi,
            });
            if *negated { !hit } else { hit }
        }
        Token::Star => false,
    }
}

/// Read `<dir>/.gitignore` if it is a regular non-symlink file within the byte cap.
/// Git does not follow symlinked `.gitignore` files in the working tree; decoding lossily
/// ensures a single non-UTF-8 byte in a comment does not discard the rest of the file.
pub(super) fn read_dir_gitignore(dir: &Path) -> Option<String> {
    let path = dir.join(".gitignore");
    let meta = std::fs::symlink_metadata(&path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_GITIGNORE_BYTES {
        return None;
    }
    let bytes = std::fs::read(&path).ok()?;
    if bytes.len() as u64 > MAX_GITIGNORE_BYTES {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}
