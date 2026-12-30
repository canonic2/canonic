//! Resolve decoded string values only. References come exclusively from
//! the input text, even if an environment value looks like a file token.
use super::{Invalid, LIMIT, Reference, Value};

pub(super) fn expand(
    value: &mut Value,
    native: bool,
    resolve: impl FnMut(Reference<'_>) -> Result<Option<String>, Invalid>,
) -> Result<(), Invalid> {
    let remaining = usize::try_from(LIMIT).map_err(|_| Invalid)?;
    Expansion {
        resolve,
        remaining,
        native,
    }
    .visit(value)
}

struct Expansion<R> {
    resolve: R,
    remaining: usize,
    native: bool,
}

fn name(value: &str) -> Result<(), Invalid> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(Invalid);
    }
    Ok(())
}

impl<R: FnMut(Reference<'_>) -> Result<Option<String>, Invalid>> Expansion<R> {
    fn visit(&mut self, value: &mut Value) -> Result<(), Invalid> {
        match value {
            Value::Object(map) => map.values_mut().try_for_each(|v| self.visit(v)),
            Value::Array(list) => list.iter_mut().try_for_each(|v| self.visit(v)),
            Value::String(s) if s.contains('{') => {
                *s = self.string(s)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn resolve(&mut self, token: Reference<'_>, out: &mut String) -> Result<(), Invalid> {
        let trim = self.native && matches!(token, Reference::File(_));
        if let Some(text) = (self.resolve)(token)? {
            self.remaining = self.remaining.checked_sub(text.len()).ok_or(Invalid)?;
            out.push_str(if trim { text.trim() } else { &text });
        }
        Ok(())
    }

    fn environment<'a>(&mut self, tail: &'a str, out: &mut String) -> Result<&'a str, Invalid> {
        let (key, next) = tail.split_once('}').ok_or(Invalid)?;
        name(key)?;
        if key.contains('{') {
            return Err(Invalid);
        }
        self.resolve(Reference::Environment(key), out)?;
        Ok(next)
    }

    fn file<'a>(&mut self, mut tail: &'a str, out: &mut String) -> Result<&'a str, Invalid> {
        let mut path = String::new();
        loop {
            let end = tail.find(['{', '}']).ok_or(Invalid)?;
            path.push_str(&tail[..end]);
            if let Some(next) = tail[end..].strip_prefix('}') {
                name(&path)?;
                self.resolve(Reference::File(&path), out)?;
                return Ok(next);
            }
            if !self.native {
                return Err(Invalid);
            }
            let key = tail[end..].strip_prefix("{env:").ok_or(Invalid)?;
            tail = self.environment(key, &mut path)?;
        }
    }

    fn string(&mut self, mut rest: &str) -> Result<String, Invalid> {
        let mut out = String::new();
        while let Some((prefix, after)) = rest.split_once('{') {
            out.push_str(prefix);
            rest = if let Some(tail) = after.strip_prefix("env:") {
                self.environment(tail, &mut out)?
            } else if let Some(tail) = after.strip_prefix("file:") {
                self.file(tail, &mut out)?
            } else {
                out.push('{');
                after
            };
        }
        out.push_str(rest);
        Ok(out)
    }
}
