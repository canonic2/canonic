//! Pure scalar double-quote expansion with known bindings; no splitting or execution.

use super::{
    Dialect, Error, State,
    report::ArgumentRewrite,
    structure::{HereDoc, Word},
};
use shield_shell_syntax::Fragment;
use std::{borrow::Cow, collections::BTreeSet};

pub(super) const DEFAULT_IFS: &str = " \t\n";
const GLOB: [char; 3] = ['*', '?', '['];

/// The variable to blame when it alone keeps words unresolved. A known value
/// only needs quotes, unless other text in the word is the cause.
pub(super) fn unresolved_variable(words: &[Word], state: &State) -> Option<ArgumentRewrite> {
    let mut unresolved = words.iter().filter(|word| word.literal.is_none());
    let word = unresolved.next()?;
    let name = only_variable(&word.raw)?;
    if !unresolved.all(|word| only_variable(&word.raw) == Some(name)) {
        return None;
    }
    let known = state
        .variables
        .get(name)
        .is_some_and(|value| value.literal().is_some());
    if !known {
        return Some(ArgumentRewrite::ResolveVariable(name.to_owned()));
    }
    (word.raw.strip_prefix('$') == Some(name) || word.raw == format!("${{{name}}}"))
        .then(|| ArgumentRewrite::QuoteVariable(name.to_owned()))
}

/// The text of one double-quoted word whose only expansion is a variable.
pub(super) fn quoted_variable(word: &Word) -> Option<&str> {
    only_variable(&word.raw)?;
    match word.fragments.as_slice() {
        [fragment] if fragment.kind == "double-quoted" && word.substitutions.is_empty() => {
            word.raw.strip_prefix('"')?.strip_suffix('"')
        }
        _ => None,
    }
}

/// The first of `names` that source text expands.
pub(super) fn mentioned<'a>(raw: &str, names: &'a BTreeSet<String>) -> Option<&'a str> {
    raw.split('$').skip(1).find_map(|reference| {
        let reference = reference.trim_start_matches(['{', '!', '#']);
        let end = reference
            .bytes()
            .take_while(|byte| *byte == b'_' || byte.is_ascii_alphanumeric())
            .count();
        names.get(&reference[..end]).map(String::as_str)
    })
}

/// The first word `blamed` selects, for guidance no narrower rewrite covers.
/// A word that request redaction would change, such as `--token="acme$x"`, or
/// that inline code cannot show is described without its source.
pub(super) fn unresolved_word(
    words: &[Word],
    blamed: impl Fn(&Word) -> bool,
) -> Option<ArgumentRewrite> {
    let at = words.iter().position(blamed)?;
    // Redaction reads names such as `TOKEN=` at the start of a word, which
    // quotes would hide.
    let unquoted: Vec<_> = words[..=at]
        .iter()
        .map(|word| word.raw.replace(['"', '\''], ""))
        .collect();
    let mut shown = serde_json::json!(unquoted);
    crate::evidence::redact(&mut shown);
    let word = &words[at];
    let safe = shown[at] == unquoted[at] && !word.raw.chars().any(|c| c.is_control() || c == '`');
    Some(ArgumentRewrite::Unresolved {
        word: safe.then(|| word.raw.clone()),
        substitution: !word.substitutions.is_empty(),
    })
}

/// The name in a word whose only expansion is `$name` or `${name}`.
fn only_variable(raw: &str) -> Option<&str> {
    let (before, reference) = raw.split_once('$')?;
    let (name, after) = if let Some(braced) = reference.strip_prefix('{') {
        braced.split_once('}')?
    } else {
        let end = reference
            .bytes()
            .take_while(|byte| *byte == b'_' || byte.is_ascii_alphanumeric())
            .count();
        let (name, after) = reference.split_at(end);
        // zsh expands even a quoted `$name[@]` to several words.
        if continues_expansion(after) {
            return None;
        }
        (name, after)
    };
    let plain = |text: &str| !text.contains(['$', '`', '\\', '\'']);
    (name.len() <= 128 && super::words::identifier(name) && plain(before) && plain(after))
        .then_some(name)
}

/// Whether a word names the system's `grep`.
pub(super) fn names_grep(word: &Word) -> bool {
    matches!(
        word.literal.as_deref(),
        Some("grep" | "/bin/grep" | "/usr/bin/grep")
    )
}

/// Suggest literal quoting when grep filters are the only unresolved arguments.
pub(super) fn quoted_grep_globs(words: &[Word]) -> Option<String> {
    let (command, arguments) = words.split_first()?;
    if !names_grep(command) {
        return None;
    }
    let end = arguments
        .iter()
        .position(|word| word.literal.as_deref() == Some("--"))
        .unwrap_or(arguments.len());
    let (options, operands) = arguments.split_at(end);
    if operands.iter().any(|word| word.literal.is_none()) {
        return None;
    }
    let filters = options
        .iter()
        .filter(|word| word.literal.is_none())
        .map(grep_filter)
        .collect::<Option<Vec<_>>>()?;
    (!filters.is_empty()).then(|| filters.join(" "))
}

/// The quoted form of one unquoted grep file filter that holds a wildcard.
pub(super) fn grep_filter(word: &Word) -> Option<String> {
    if word.literal.is_some()
        || !matches!(word.fragments.as_slice(), [fragment] if fragment.kind == "unquoted")
    {
        return None;
    }
    let (option, pattern) = word.raw.split_once('=')?;
    (matches!(option, "--include" | "--exclude" | "--exclude-dir")
        && pattern.len() <= 100
        && pattern.contains(['*', '?', '['])
        && pattern
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-/*?[]".contains(&byte)))
    .then(|| format!("{option}='{pattern}'"))
}

/// Recognize status-only uncertainty without inventing a literal runtime value.
pub(super) fn status_only(word: &Word, dialect: Dialect) -> Result<bool, Error> {
    let mut found = false;
    for fragment in &word.fragments {
        if matches!(fragment.raw.as_str(), "$?" | "${?}") {
            found = true;
        } else if fragment.kind == "double-quoted" {
            let Some(inner) = fragment
                .raw
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
            else {
                return Ok(false);
            };
            let mut chars = inner.chars().peekable();
            while let Some(ch) = chars.next() {
                match ch {
                    '\\' => {
                        chars.next();
                    }
                    '`' => return Ok(false),
                    '$' => {
                        match chars.next() {
                            Some('?') => {}
                            Some('{') if chars.next() == Some('?') && chars.next() == Some('}') => {
                            }
                            _ => return Ok(false),
                        }
                        found = true;
                    }
                    _ => {}
                }
            }
        } else if super::literal_words(&fragment.raw, dialect)?.is_none() {
            return Ok(false);
        }
    }
    Ok(found)
}

/// Unknown arithmetic and assigning parameters may alter the current shell.
pub(super) fn may_mutate(word: &Word, state: &State) -> bool {
    word.literal.is_none()
        && word.fragments.iter().any(|fragment| match fragment.kind {
            "arithmetic-expansion" => fragment
                .raw
                .strip_prefix("$((")
                .and_then(|value| value.strip_suffix("))"))
                .and_then(super::arithmetic::constant)
                .is_none(),
            "parameter-expansion" => fragment.raw.contains(['=', '[']),
            "double-quoted" => {
                fragment.raw.contains("${") && fragment.raw.contains(['=', '['])
                    || fragment.raw.contains("$((") && quoted_scalar(&fragment.raw, state).is_none()
            }
            _ => false,
        })
}

/// Quoted positional vectors concatenate at their first/last field, never split.
/// Unquoted expansions join other text only when their value stays one field.
pub(super) fn argument_words(
    word: &Word,
    state: &State,
    dialect: Dialect,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<Option<String>>>, Error> {
    checkpoint()?;
    if word.raw.len() > 4096 {
        return Err(Error::Limit);
    }
    if word.fragments.is_empty() {
        return Ok(None);
    }
    if word.fragments.len() == 1
        && matches!(
            word.fragments[0].kind,
            "unquoted" | "parameter-expansion" | "arithmetic-expansion"
        )
    {
        return unquoted_word(word, state, checkpoint);
    }
    // Older Bash can discard adjacent empty quote fragments with zero `$@`.
    // Keep that version-sensitive shape opaque rather than inventing a field.
    if state.positionals.as_ref().is_some_and(Vec::is_empty)
        && word.fragments.len() > 1
        && word
            .fragments
            .iter()
            .any(|fragment| fragment.kind == "double-quoted" && fragment.raw.contains('@'))
    {
        return Ok(None);
    }
    let expands = |fragment: &Fragment| {
        matches!(fragment.kind, "unquoted" | "parameter-expansion")
            && expansion_end(&fragment.raw).is_some()
    };
    let joined = word.fragments.iter().any(expands);
    let mut result = Vec::new();
    for fragment in &word.fragments {
        checkpoint()?;
        let values = if fragment.kind == "double-quoted" {
            quoted_arguments(&fragment.raw, state)
        } else if expands(fragment) {
            joined_field(&fragment.raw, state)
        } else if joined
            && fragment.kind == "unquoted"
            && (rewritten_by_shell(&fragment.raw)
                || rewritten_after(
                    result.last().and_then(Option::as_deref).unwrap_or_default(),
                    &fragment.raw,
                ))
            // The shell removes a continuation first, so it can extend a name.
            || fragment.raw == "\\\n"
        {
            None
        } else {
            scalar(std::slice::from_ref(fragment), state, dialect, false)?
                .map(|value| vec![Some(value)])
        };
        let Some(values) = values else {
            return Ok(None);
        };
        concatenate(&mut result, values);
        if result.len() > 256 || result.iter().flatten().any(|value| value.len() > 4096) {
            return Err(Error::Limit);
        }
    }
    Ok(Some(result))
}

fn unquoted_word(
    word: &Word,
    state: &State,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Option<Vec<Option<String>>>, Error> {
    let raw = word.raw.as_str();
    if raw == "~" || raw.starts_with("~/") {
        let Some(home) = state
            .variables
            .get("HOME")
            .and_then(super::provenance::Binding::literal)
        else {
            return Ok(None);
        };
        let suffix = &raw[1..];
        // Agents may run source submitted as POSIX in a shell that expands braces.
        if suffix.contains(['$', '`', '*', '?', '[', '{', '}', '\\', '"', '\'']) {
            return Ok(None);
        }
        let value = format!("{home}{suffix}");
        if value.len() > 4096 {
            return Err(Error::Limit);
        }
        return Ok(Some(vec![Some(value)]));
    }
    if !raw.starts_with('$') {
        return Ok(None);
    }
    let Some(ifs) = state
        .variables
        .get("IFS")
        .and_then(super::provenance::Binding::literal)
        .filter(|value| value.is_ascii())
    else {
        return Ok(None);
    };
    let values = if matches!(raw, "$@" | "${@}" | "$*" | "${*}") {
        let Some(args) = &state.positionals else {
            return Ok(None);
        };
        let Some(args) = args.iter().cloned().collect::<Option<Vec<_>>>() else {
            return Ok(None);
        };
        args
    } else {
        // Splitting applies to expansion results, not appended source literals.
        if expansion_end(raw) != Some(raw.len()) {
            return Ok(joined_field(raw, state));
        }
        let Some(value) = unquoted_value(raw, state) else {
            return Ok(None);
        };
        vec![value]
    };
    let mut result = Vec::new();
    for value in values {
        checkpoint()?;
        if value.len() > 4096 {
            return Err(Error::Limit);
        }
        if value.contains(GLOB) || ifs == DEFAULT_IFS && splits_by_default(&value) {
            return Ok(None);
        }
        result.extend(split_fields(&value, ifs, checkpoint)?.into_iter().map(Some));
        if result.len() > 256 {
            return Err(Error::Limit);
        }
    }
    Ok(Some(result))
}

/// End of the unquoted expansion that starts `raw`; the rest is source text.
fn expansion_end(raw: &str) -> Option<usize> {
    if raw.starts_with("${") && raw.ends_with('}') || raw.starts_with("$((") && raw.ends_with("))")
    {
        return Some(raw.len());
    }
    let name = raw.strip_prefix('$')?;
    let length = match name.as_bytes() {
        [b'#'] => 1,
        // Bash reads `$10` as `${1}0`, zsh as the tenth positional.
        [b'0'..=b'9', rest @ ..] if !rest.first().is_some_and(u8::is_ascii_digit) => 1,
        [b'_' | b'a'..=b'z' | b'A'..=b'Z', ..] => name
            .bytes()
            .take_while(|byte| *byte == b'_' || byte.is_ascii_alphanumeric())
            .count(),
        _ => return None,
    };
    Some(1 + length)
}

/// Value of one unquoted expansion before splitting and pathname expansion.
fn unquoted_value(expansion: &str, state: &State) -> Option<String> {
    // Unlike the quoted form, `${name:-~}` expands the tilde in its fallback,
    // and zsh matches files against a fallback's `(a|b)` or `<1-9>`.
    if expansion.contains('~')
        || expansion.starts_with("${") && expansion.contains(['(', ')', '|', '<'])
    {
        return None;
    }
    quoted_scalar(&format!("\"{expansion}\""), state)
}

/// Resolve an unquoted expansion, with any source text after it, inside a
/// longer word. Only a value every shell leaves as one field resolves; an
/// empty value adds no field of its own.
fn joined_field(raw: &str, state: &State) -> Option<Vec<Option<String>>> {
    if state.variables.get("IFS")?.literal()? != DEFAULT_IFS {
        return None;
    }
    let (expansion, text) = raw.split_at(expansion_end(raw)?);
    let mut value = unquoted_value(expansion, state)?;
    if value.contains(GLOB)
        || splits_by_default(&value)
        || rewritten_by_shell(text)
        || rewritten_after(&value, text)
        || continues_expansion(text)
    {
        return None;
    }
    value.push_str(text);
    if value.len() > 4096 {
        return None;
    }
    Some(if value.is_empty() {
        Vec::new()
    } else {
        vec![Some(value)]
    })
}

/// Bash splits such a value on the default IFS but zsh does not.
fn splits_by_default(value: &str) -> bool {
    value.contains([' ', '\t', '\n'])
}

/// Unquoted source text that globbing, brace or tilde expansion may act on.
fn rewritten_by_shell(text: &str) -> bool {
    text.contains(GLOB) || text.contains(['{', '}']) || text.contains("=~") || text.contains(":~")
}

/// Shells expand a word's leading tilde, and zsh a leading `=command`, even
/// after an expansion that left nothing. A tilde after `=` or `:` can expand too.
fn rewritten_after(value: &str, text: &str) -> bool {
    value.is_empty() && text.starts_with(['~', '='])
        || value.ends_with(['=', ':']) && text.starts_with('~')
}

/// Whether a shell reads the text after an unbraced expansion as part of it,
/// quoted or not. zsh applies `$name:h` modifiers and `$name[1]` subscripts and
/// reads `$10` as the tenth positional. Names can continue through line
/// continuations and, in zsh, non-ASCII letters.
fn continues_expansion(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        None => false,
        Some('[' | '0'..='9') => true,
        // Other letters, as in `$image:v1`, are not zsh modifiers.
        Some(':') => match chars.next() {
            Some('\\') => chars.next() == Some('\n'),
            next => next.is_some_and(|ch| "acefghlqrstuwAFPQW&".contains(ch)),
        },
        Some('\\') => chars.next() == Some('\n'),
        Some(ch) => continues_name(ch),
    }
}

/// Whether zsh may read a non-ASCII character as part of a name. Punctuation,
/// arrows, symbols and emoji end one.
fn continues_name(ch: char) -> bool {
    !ch.is_ascii()
        && (ch.is_alphanumeric()
            || !matches!(
                ch,
                '\u{a0}'..='\u{bf}'
                    | '\u{d7}'
                    | '\u{f7}'
                    | '\u{2000}'..='\u{2bff}'
                    | '\u{3001}'..='\u{3003}'
                    | '\u{3008}'..='\u{3011}'
                    | '\u{ff01}'..='\u{ff0f}'
                    | '\u{1f300}'..='\u{1faff}'
            ))
}

/// Whether a shell expands `$` before this text, which starts no portable
/// expansion. zsh has `$=name`, `$~name`, `$^name`, `$+name` and `$[1+1]`.
fn continues_dollar(text: &str) -> bool {
    text.starts_with("\\\n")
        || text.starts_with(|ch| matches!(ch, '=' | '~' | '^' | '+' | '[') || continues_name(ch))
}

fn split_fields(
    value: &str,
    ifs: &str,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<Vec<String>, Error> {
    let whitespace = |ch: char| matches!(ch, ' ' | '\t' | '\n') && ifs.contains(ch);
    let mut chars = value.trim_matches(whitespace).chars().peekable();
    let mut result = Vec::new();
    let mut field = String::new();
    let mut steps = 0;
    while let Some(ch) = chars.next() {
        steps += 1;
        if steps % 128 == 0 {
            checkpoint()?;
        }
        if !ifs.contains(ch) {
            field.push(ch);
            continue;
        }
        let mut nonwhite = !whitespace(ch);
        if !nonwhite {
            while chars.peek().is_some_and(|ch| whitespace(*ch)) {
                chars.next();
            }
            if chars.peek().is_some_and(|ch| ifs.contains(*ch)) {
                chars.next();
                nonwhite = true;
            }
        }
        while chars.peek().is_some_and(|ch| whitespace(*ch)) {
            chars.next();
        }
        if nonwhite || !field.is_empty() {
            result.push(std::mem::take(&mut field));
        }
    }
    if !field.is_empty() {
        result.push(field);
    }
    Ok(result)
}

fn concatenate(result: &mut Vec<Option<String>>, mut values: Vec<Option<String>>) {
    if result.is_empty() {
        result.append(&mut values);
    } else if !values.is_empty() {
        let first = values.remove(0);
        let last = result.last_mut().expect("nonempty result");
        *last = last
            .as_ref()
            .zip(first)
            .map(|(left, right)| format!("{left}{right}"));
        result.append(&mut values);
    }
}

fn quoted_arguments(raw: &str, state: &State) -> Option<Vec<Option<String>>> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut result = Vec::new();
    let mut offset = 0;
    let mut start = 0;
    let mut vector = false;
    while offset < inner.len() {
        let rest = &inner[offset..];
        if rest.starts_with('\\') {
            offset += 1;
            offset += inner[offset..].chars().next()?.len_utf8();
            continue;
        }
        // `$$@` is the process ID before a literal `@`.
        if rest.starts_with("$$") {
            return None;
        }
        let token = ["$@", "${@}", "$*", "${*}"]
            .into_iter()
            .find(|token| rest.starts_with(token));
        let Some(token) = token else {
            offset += rest.chars().next()?.len_utf8();
            continue;
        };
        if !token.ends_with('}') && continues_expansion(&rest[token.len()..]) {
            return None;
        }
        let prefix = quoted_scalar(&format!("\"{}\"", &inner[start..offset]), state)?;
        if !prefix.is_empty() {
            concatenate(&mut result, vec![Some(prefix)]);
        }
        let arguments = state.positionals.as_ref()?;
        let values = if token.contains('@') {
            arguments.clone()
        } else {
            let args: Option<Vec<_>> = arguments.iter().cloned().collect();
            let args = args?;
            let separator = if args.len() < 2 {
                String::new()
            } else {
                let ifs = state.variables.get("IFS")?.literal()?;
                if !ifs.is_ascii() {
                    return None;
                }
                ifs.chars()
                    .next()
                    .map_or_else(String::new, |ch| ch.to_string())
            };
            vec![Some(args.join(&separator))]
        };
        concatenate(&mut result, values);
        offset += token.len();
        start = offset;
        vector = true;
    }
    let suffix = quoted_scalar(&format!("\"{}\"", &inner[start..]), state)?;
    if !vector || !suffix.is_empty() {
        concatenate(&mut result, vec![Some(suffix)]);
    }
    Some(result)
}

pub(super) fn assignment_word(
    word: &Word,
    state: &State,
    dialect: Dialect,
) -> Result<Option<String>, Error> {
    if let Some(value) = &word.literal {
        return Ok(Some(value.clone()));
    }
    scalar(&word.fragments, state, dialect, true)
}

fn scalar(
    fragments: &[Fragment],
    state: &State,
    dialect: Dialect,
    assignment: bool,
) -> Result<Option<String>, Error> {
    if fragments.is_empty() {
        return Ok(None);
    }
    let mut result = String::new();
    for fragment in fragments {
        let value = if fragment.kind == "double-quoted" {
            quoted_scalar(&fragment.raw, state)
        } else if assignment
            && (fragment.kind == "parameter-expansion"
                || fragment.kind == "unquoted" && fragment.raw.starts_with('$'))
        {
            // Assignment values do not undergo field splitting or globbing.
            quoted_scalar(&format!("\"{}\"", fragment.raw), state)
        } else if fragment.kind == "arithmetic-expansion" {
            fragment
                .raw
                .strip_prefix("$((")
                .and_then(|value| value.strip_suffix("))"))
                .and_then(super::arithmetic::constant)
        } else {
            super::literal_words(&fragment.raw, dialect)?.and_then(|mut words| {
                if words.len() == 1 { words.pop() } else { None }
            })
        };
        let Some(value) = value else { return Ok(None) };
        result.push_str(&value);
        if result.len() > 4096 {
            return Err(Error::Limit);
        }
    }
    Ok(Some(result))
}

/// Result of expanding a here-document body in the outer shell's state.
pub(super) struct HeredocExpansion<'a> {
    pub(super) source: Cow<'a, str>,
    pub(super) complete: bool,
}

/// Unquoted here-document expansions that may assign or index-mutate outer state.
pub(super) fn heredoc_may_mutate(body: &HereDoc) -> bool {
    if !body.expand {
        return false;
    }
    let mut chars = body.source.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                chars.next();
            }
            '`' => {
                consume_backtick(&mut chars);
            }
            '$' => match chars.clone().next() {
                Some('{') => {
                    let braced = consume_balanced(&mut chars, '{', '}');
                    let inner = braced
                        .strip_prefix('{')
                        .and_then(|value| value.strip_suffix('}'))
                        .unwrap_or(&braced);
                    if inner.contains(['=', '[']) {
                        return true;
                    }
                    if let Some((_, rest)) = split_parameter_name(inner)
                        && let Some(after) = rest.strip_prefix(':')
                        && !after.starts_with(['-', '+', '?'])
                    {
                        return true;
                    }
                }
                Some('[') => return true,
                Some('(') => {
                    if chars.clone().nth(1) == Some('(') {
                        let mut probe = chars.clone();
                        if arithmetic_inline(&mut probe).is_none() {
                            return true;
                        }
                        chars = probe;
                    } else {
                        consume_balanced(&mut chars, '(', ')');
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    false
}

pub(super) fn heredoc_body<'a>(
    body: &'a HereDoc,
    state: &State,
    limit: usize,
    checkpoint: &dyn Fn() -> Result<(), Error>,
) -> Result<HeredocExpansion<'a>, Error> {
    if !body.expand || !body.source.contains(['\\', '$', '`']) {
        return Ok(HeredocExpansion {
            source: Cow::Borrowed(&body.source),
            complete: true,
        });
    }
    let mut chars = body.source.chars();
    let mut result = String::with_capacity(body.source.len().min(limit));
    let mut complete = true;
    let mut steps = 0usize;
    while let Some(ch) = chars.next() {
        steps += 1;
        if steps.is_multiple_of(128) {
            checkpoint()?;
        }
        match ch {
            '`' => {
                complete = false;
                result.push_str(&consume_backtick(&mut chars));
            }
            '\\' => {
                let Some(next) = chars.next() else {
                    complete = false;
                    result.push('\\');
                    continue;
                };
                // POSIX 2.7.4: double quotes are ordinary characters in an
                // unquoted here-document; backslash only escapes `$`, `` ` ``,
                // `\` and newline.
                match next {
                    '\n' => {}
                    '$' | '`' | '\\' => result.push(next),
                    _ => {
                        result.push('\\');
                        result.push(next);
                    }
                }
            }
            '$' => {
                let mut probe = chars.clone();
                if let Some(value) = dollar_scalar(&mut probe, state) {
                    chars = probe;
                    result.push_str(&value);
                } else {
                    complete = false;
                    result.push_str(&consume_unresolved_dollar(&mut chars));
                }
            }
            _ => result.push(ch),
        }
        if result.len() > limit {
            return Err(Error::Limit);
        }
    }
    Ok(HeredocExpansion {
        source: Cow::Owned(result),
        complete,
    })
}

fn consume_unresolved_dollar(chars: &mut std::str::Chars<'_>) -> String {
    match chars.clone().next() {
        Some('(') if chars.clone().nth(1) != Some('(') => {
            format!("${}", consume_balanced(chars, '(', ')'))
        }
        Some('(') => {
            chars.next();
            consume_balanced(chars, '(', ')');
            if chars.clone().next() == Some(')') {
                chars.next();
            }
            "$$".into()
        }
        Some('{') => {
            consume_balanced(chars, '{', '}');
            "$$".into()
        }
        Some('[') => {
            consume_balanced(chars, '[', ']');
            "$$".into()
        }
        Some(ch) if ch == '_' || ch.is_ascii_alphabetic() => {
            while chars
                .clone()
                .next()
                .is_some_and(|ch| ch == '_' || ch.is_ascii_alphanumeric())
            {
                chars.next();
            }
            "$$".into()
        }
        Some(_) => {
            chars.next();
            "$$".into()
        }
        None => "$".into(),
    }
}

fn consume_backtick(chars: &mut std::str::Chars<'_>) -> String {
    let mut text = String::from('`');
    while let Some(ch) = chars.next() {
        text.push(ch);
        if ch == '\\' {
            if let Some(next) = chars.next() {
                text.push(next);
            }
        } else if ch == '`' {
            break;
        }
    }
    text
}

fn consume_balanced(chars: &mut std::str::Chars<'_>, open: char, close: char) -> String {
    let mut text = String::new();
    let Some(first) = chars.next() else {
        return text;
    };
    text.push(first);
    if first != open {
        return text;
    }
    let mut depth = 1usize;
    let mut quote: Option<char> = None;
    while let Some(ch) = chars.next() {
        text.push(ch);
        if ch == '\\' && quote != Some('\'') {
            if let Some(next) = chars.next() {
                text.push(next);
            }
            continue;
        }
        if quote == Some(ch) {
            quote = None;
        } else if quote.is_none() && matches!(ch, '\'' | '"') {
            quote = Some(ch);
        } else if quote.is_none() {
            if ch == open {
                depth += 1;
            } else if ch == close {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
        }
    }
    text
}

pub(super) fn quoted_scalar(raw: &str, state: &State) -> Option<String> {
    let inner = raw.strip_prefix('"')?.strip_suffix('"')?;
    let mut chars = inner.chars();
    let mut result = String::new();
    while let Some(ch) = chars.next() {
        match ch {
            '"' | '`' => return None,
            '\\' => {
                let next = chars.next()?;
                match next {
                    '\n' => {}
                    '$' | '`' | '"' | '\\' => result.push(next),
                    _ => {
                        result.push('\\');
                        result.push(next);
                    }
                }
            }
            '$' => result.push_str(&dollar_scalar(&mut chars, state)?),
            _ => result.push(ch),
        }
        if result.len() > 4096 {
            return None;
        }
    }
    Some(result)
}

fn dollar_scalar(chars: &mut std::str::Chars<'_>, state: &State) -> Option<String> {
    let Some(next) = chars.clone().next() else {
        return Some("$".into());
    };
    let mut name = String::new();
    let braced = next == '{';
    if braced {
        chars.next();
        loop {
            let next = chars.next()?;
            if next == '}' {
                break;
            }
            name.push(next);
        }
    } else if next.is_ascii_digit() || next == '#' {
        name.push(chars.next()?);
    } else if next == '_' || next.is_ascii_alphabetic() {
        while chars
            .clone()
            .next()
            .is_some_and(|ch| ch == '_' || ch.is_ascii_alphanumeric())
        {
            name.push(chars.next()?);
        }
    } else if next == '(' {
        return arithmetic_inline(chars);
    } else if matches!(next, '@' | '*' | '?' | '$' | '!' | '-') || continues_dollar(chars.as_str())
    {
        return None;
    } else {
        return Some("$".into());
    }
    if !braced && continues_expansion(chars.as_str()) {
        return None;
    }
    parameter(&name, state)
}

fn arithmetic_inline(chars: &mut std::str::Chars<'_>) -> Option<String> {
    if chars.next()? != '(' || chars.next()? != '(' {
        return None;
    }
    let mut depth = 1usize;
    let mut source = String::new();
    for ch in chars.by_ref() {
        if ch == '(' {
            depth += 1;
        }
        if ch == ')' {
            depth -= 1;
        }
        if depth == 0 {
            return (chars.next()? == ')')
                .then(|| super::arithmetic::constant(&source))
                .flatten();
        }
        if depth > 32 || source.len() > 4096 {
            return None;
        }
        source.push(ch);
    }
    None
}

fn parameter(expr: &str, state: &State) -> Option<String> {
    if let Some(inner) = expr.strip_prefix('#') {
        if inner.contains('#') {
            return None;
        }
        let value = simple_parameter(inner, state)?;
        return value.is_ascii().then(|| value.len().to_string());
    }
    let (name, rest) = split_parameter_name(expr)?;
    if rest.is_empty() {
        return simple_parameter(name, state);
    }
    for operator in ["%%", "%", "##", "#"] {
        if let Some(pattern) = rest.strip_prefix(operator) {
            // zsh also matches `(a|b)` groups and `<1-9>` ranges.
            if pattern.contains([
                '$', '`', '\\', '"', '\'', '*', '?', '[', ']', '(', ')', '|', '<',
            ]) {
                return None;
            }
            let value = simple_parameter(name, state)?;
            return Some(if operator.starts_with('%') {
                value.strip_suffix(pattern).unwrap_or(&value).to_owned()
            } else {
                value.strip_prefix(pattern).unwrap_or(&value).to_owned()
            });
        }
    }
    for operator in [":-", ":+", "-", "+"] {
        if let Some(fallback) = rest.strip_prefix(operator) {
            if fallback.contains(['$', '`', '\\', '"', '\'', '{', '}']) {
                return None;
            }
            let (set, value) = if name.bytes().all(|byte| byte.is_ascii_digit()) && name != "0" {
                let index = name.parse::<usize>().ok()?.checked_sub(1)?;
                match state.positionals.as_ref()?.get(index) {
                    Some(value) => (true, value.clone()?),
                    None => (false, String::new()),
                }
            } else {
                (true, simple_parameter(name, state)?)
            };
            let present = set && (!operator.starts_with(':') || !value.is_empty());
            return Some(if operator.ends_with('-') {
                if present { value } else { fallback.into() }
            } else if present {
                fallback.into()
            } else {
                String::new()
            });
        }
    }
    None
}

fn split_parameter_name(expr: &str) -> Option<(&str, &str)> {
    let bytes = expr.as_bytes();
    let end = match bytes.first()? {
        b'0'..=b'9' => bytes
            .iter()
            .take_while(|byte| byte.is_ascii_digit())
            .count(),
        b'_' | b'a'..=b'z' | b'A'..=b'Z' => bytes
            .iter()
            .take_while(|byte| **byte == b'_' || byte.is_ascii_alphanumeric())
            .count(),
        _ => return None,
    };
    Some(expr.split_at(end))
}

fn simple_parameter(name: &str, state: &State) -> Option<String> {
    match name {
        "0" => state.arg0.clone(),
        "#" => state
            .positionals
            .as_ref()
            .map(|args| args.len().to_string()),
        value if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) => {
            let index = value.parse::<usize>().ok()?.checked_sub(1)?;
            state
                .positionals
                .as_ref()?
                .get(index)
                .cloned()
                .unwrap_or(Some(String::new()))
        }
        value
            if !value.is_empty()
                && value.bytes().enumerate().all(|(index, byte)| {
                    byte == b'_'
                        || byte.is_ascii_alphabetic()
                        || (index > 0 && byte.is_ascii_digit())
                }) =>
        {
            (!super::bindings::dynamic_variable(value))
                .then(|| {
                    state
                        .variables
                        .get(value)
                        .and_then(super::provenance::Binding::literal)
                        .map(str::to_owned)
                })
                .flatten()
        }
        _ => None,
    }
}
