use super::definitions::Invalid;

// Parse arguments only when a positional is requested. Never reparse
// substituted input as a second template or execute shell syntax.
fn words(args: &str) -> Result<Vec<String>, Invalid> {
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
        words(args)?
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
            Some(n) => parsed.get(n - 1).map_or("", String::as_str),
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
