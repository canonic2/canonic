//! Prepare a command without executing any template content. The host
//! reviews all expanded shell blocks and supplies the execution policy.
use super::definitions::{Catalog, Invalid};
use serde_json::Value;

/// A selected route and the exact reviewed blocks. Attachments remain
/// with the application. Input and command output never supply new blocks.
pub struct Plan {
    pub agent: String,
    pub model: Option<String>,
    pub background: bool,
    fragments: Vec<String>,
}

impl Plan {
    /// # Errors
    /// Rejects unknown commands or agents, malformed templates and invalid
    /// routing metadata. No callbacks run during preparation.
    pub fn prepare(
        catalog: &Catalog,
        id: &str,
        args: &str,
        current_agent: &str,
        current_model: Option<&str>,
    ) -> Result<Self, Invalid> {
        let (command, template) = catalog.template(id)?;
        let string = |v: &Value, key: &str| {
            v.get(key)
                .map(|item| {
                    item.as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or(Invalid)
                })
                .transpose()
        };
        let selection = string(command, "agent")?;
        let agent = selection.as_deref().unwrap_or(current_agent);
        let info = catalog.agent(agent).ok_or(Invalid)?;
        if info["hidden"] == true || info["disabled"] == true {
            return Err(Invalid);
        }
        let model = if let Some(explicit) = string(command, "model")? {
            Some(explicit)
        } else if selection.is_some() && info.get("model").is_some() {
            Some(if info["model"].is_object() {
                super::roles::Model::parse(&info["model"])?.compact()
            } else {
                string(info, "model")?.ok_or(Invalid)?
            })
        } else {
            current_model.map(str::to_owned)
        };
        let background = command
            .get("subagent")
            .or_else(|| command.get("subtask"))
            .map(|v| v.as_bool().ok_or(Invalid))
            .transpose()?
            .unwrap_or(info["mode"] == "subagent");
        // Mark trusted delimiters before positional expansion. A NUL is not
        // legal in either the template or an OS argument.
        if template.contains('\0') || args.contains('\0') {
            return Err(Invalid);
        }
        let mut parts = String::new();
        let mut rest = template;
        while let Some((before, after)) = rest.split_once("!`") {
            let (block, next) = after.split_once('`').ok_or(Invalid)?;
            if block.trim().is_empty() {
                return Err(Invalid);
            }
            push(&mut parts, before)?;
            push(&mut parts, "\0")?;
            push(&mut parts, block)?;
            push(&mut parts, "\0")?;
            rest = next;
        }
        push(&mut parts, rest)?;
        let fragments = expand(&parts, args)?
            .split('\0')
            .map(str::to_owned)
            .collect();
        Ok(Self {
            agent: agent.into(),
            model,
            background,
            fragments,
        })
    }

    pub fn blocks(&self) -> impl Iterator<Item = &str> {
        self.fragments.iter().skip(1).step_by(2).map(String::as_str)
    }

    /// Approve all commands before running the first. The caller owns the
    /// environment, work directory, timeout and output capture. A failure
    /// can follow a completed block. Never rerun automatically.
    ///
    /// # Errors
    /// Rejects denial, host execution errors and output overflow.
    pub fn render(
        self,
        review: impl FnOnce(&Self) -> bool,
        mut run: impl FnMut(&str) -> Result<String, Invalid>,
    ) -> Result<String, Invalid> {
        if !review(&self) {
            return Err(Invalid);
        }
        let mut output = String::new();
        for (index, fragment) in self.fragments.into_iter().enumerate() {
            if index % 2 == 0 {
                push(&mut output, &fragment)?;
            } else {
                push(&mut output, &run(&fragment)?)?;
            }
        }
        Ok(output)
    }
}

fn space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

fn image_end(input: &str) -> Option<usize> {
    if !input.get(..6)?.eq_ignore_ascii_case("[image") {
        return None;
    }
    let digits = input[6..].trim_start_matches(space);
    if digits.len() == input.len() - 6 {
        return None;
    }
    let count = digits.bytes().take_while(u8::is_ascii_digit).count();
    (count > 0 && digits[count..].starts_with(']'))
        .then_some(input.len() - digits.len() + count + 1)
}

fn quoted_end(input: &str) -> Option<usize> {
    let mark = input.chars().next().filter(|&c| matches!(c, '\'' | '"'))?;
    let end = input[1..].find(mark)? + 2;
    input[end..].chars().next().is_none_or(space).then_some(end)
}

/// Split positional arguments using the `OpenCode` 2.7 command grammar.
/// Whole quoted phrases and numbered image placeholders each count as
/// one argument. No escapes, shell evaluation or token substitution.
///
/// # Errors
/// Refuses NUL and inputs beyond the command byte budget.
pub fn parse_arguments(input: &str) -> Result<Vec<&str>, Invalid> {
    if input.len() as u64 > crate::storage::LIMIT || input.contains('\0') {
        return Err(Invalid);
    }
    let mut rest = input;
    let mut result = Vec::new();
    while !rest.is_empty() {
        let next = rest.trim_start_matches(space);
        if next.is_empty() {
            break;
        }
        let boundary = next.len() != rest.len() || result.is_empty();
        let end = image_end(next)
            .or_else(|| if boundary { quoted_end(next) } else { None })
            .unwrap_or_else(|| next.find(space).unwrap_or(next.len()));
        let (word, tail) = next.split_at(end);
        let bytes = word.as_bytes();
        result.push(
            if end >= 2 && matches!(bytes[0], b'\'' | b'"') && bytes[0] == bytes[end - 1] {
                &word[1..end - 1]
            } else {
                word
            },
        );
        rest = tail;
    }
    Ok(result)
}

// MCP prompts retain strict, balanced quoting before disclosure.
#[cfg(feature = "relay")]
///
/// # Errors
/// Rejects malformed or excessive arguments.
pub fn words(args: &str) -> Result<Vec<String>, Invalid> {
    let mut words = Vec::new();
    let mut word = None;
    let mut quote = None;
    for ch in args.chars() {
        if let Some(end) = quote {
            if end == ch {
                quote = None;
            } else {
                word.get_or_insert_with(String::new).push(ch);
            }
        } else if matches!(ch, '\'' | '"') {
            quote = Some(ch);
            word.get_or_insert_with(String::new);
        } else if ch.is_whitespace() {
            if let Some(w) = word.take() {
                words.push(w);
            }
        } else {
            word.get_or_insert_with(String::new).push(ch);
        }
    }
    if quote.is_some() {
        return Err(Invalid);
    }
    words.extend(word);
    Ok(words)
}

fn push(output: &mut String, value: &str) -> Result<(), Invalid> {
    if output.len().saturating_add(value.len()) as u64 > crate::storage::LIMIT {
        return Err(Invalid);
    }
    output.push_str(value);
    Ok(())
}

pub(super) fn expand(template: &str, args: &str) -> Result<String, Invalid> {
    let mut pieces = Vec::new();
    let mut rest = template;
    let mut highest = 0;
    while let Some((prefix, suffix)) = rest.split_once('$') {
        let used = suffix.bytes().take_while(u8::is_ascii_digit).count();
        if let Some(after) = suffix.strip_prefix("ARGUMENTS") {
            pieces.push((prefix, Some(0)));
            rest = after;
        } else if used != 0 && !suffix.starts_with('0') {
            let index = suffix[..used].parse::<usize>().map_err(|_| Invalid)?;
            pieces.push((prefix, Some(index)));
            highest = highest.max(index);
            rest = &suffix[used..];
        } else {
            pieces.push((prefix, None));
            rest = suffix;
        }
    }
    let parsed = if highest == 0 {
        Vec::new()
    } else {
        parse_arguments(args)?
    };
    let tail = if highest == 0 {
        String::new()
    } else {
        parsed.get(highest - 1..).unwrap_or_default().join(" ")
    };
    let mut output = String::new();
    let mut bound = false;
    for (prefix, index) in pieces {
        push(&mut output, prefix)?;
        bound |= index.is_some();
        let replacement = match index {
            None => "$",
            Some(0) => args,
            Some(n) if n == highest => &tail,
            Some(n) => parsed.get(n - 1).copied().unwrap_or_default(),
        };
        push(&mut output, replacement)?;
    }
    push(&mut output, rest)?;
    if !bound && !args.is_empty() {
        push(&mut output, "\n\n")?;
        push(&mut output, args)?;
    }
    Ok(output)
}
