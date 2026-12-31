//! JavaScript JSON display for approved transcript and event fragments.
//! Display rounds numbers as in a JS host. Never use as an identity or key.
use serde_json::Value;

pub(super) enum Error {
    Limit,
    Invalid,
}

pub(super) fn append(
    out: &mut String,
    limit: usize,
    pretty: bool,
    value: &Value,
) -> Result<(), Error> {
    Writer { out, limit, pretty }.json(value, 0)
}

struct Writer<'a> {
    out: &'a mut String,
    limit: usize,
    pretty: bool,
}

impl Writer<'_> {
    fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.out.len())
    }

    fn append(&mut self, text: &str) -> Result<(), Error> {
        if text.len() > self.remaining() {
            return Err(Error::Limit);
        }
        self.out.push_str(text);
        Ok(())
    }

    fn quoted(&mut self, text: &str) -> Result<(), Error> {
        if text.len() > self.remaining() {
            return Err(Error::Limit);
        }
        self.append(&serde_json::to_string(text).map_err(|_| Error::Invalid)?)
    }

    // Match JSON.stringify's index order and Number display without
    // constructing a second unbounded, pretty-printed input document.
    fn json(&mut self, value: &Value, depth: usize) -> Result<(), Error> {
        if depth > 128 {
            return Err(Error::Invalid);
        }
        match value {
            Value::String(text) => self.quoted(text),
            Value::Number(n) => {
                let n = n.as_f64().ok_or(Error::Invalid)?;
                if n == 0.0 {
                    return self.append("0");
                }
                if (1e-6..1e21).contains(&n.abs()) {
                    return self.append(&n.to_string());
                }
                let exp = format!("{n:e}");
                self.append(&if n.abs() >= 1e21 {
                    exp.replace('e', "e+")
                } else {
                    exp
                })
            }
            Value::Object(map) if !map.is_empty() => {
                if map.len() > self.remaining() / 4 {
                    return Err(Error::Limit);
                }
                let mut fields: Vec<_> = map.iter().collect();
                fields.sort_by_key(|(key, _)| index_key(key));
                self.append("{")?;
                for (i, (key, child)) in fields.into_iter().enumerate() {
                    self.line(depth + 1, i > 0)?;
                    self.quoted(key)?;
                    self.append(if self.pretty { ": " } else { ":" })?;
                    self.json(child, depth + 1)?;
                }
                self.line(depth, false)?;
                self.append("}")
            }
            Value::Array(items) if !items.is_empty() => {
                self.append("[")?;
                for (i, child) in items.iter().enumerate() {
                    self.line(depth + 1, i > 0)?;
                    self.json(child, depth + 1)?;
                }
                self.line(depth, false)?;
                self.append("]")
            }
            _ => self.append(&value.to_string()),
        }
    }

    fn line(&mut self, depth: usize, comma: bool) -> Result<(), Error> {
        if !self.pretty {
            return self.append(if comma { "," } else { "" });
        }
        self.append(if comma { ",\n" } else { "\n" })?;
        for _ in 0..depth {
            self.append("  ")?;
        }
        Ok(())
    }
}

fn index_key(key: &str) -> u32 {
    match key.parse::<u32>() {
        Ok(index) if index.to_string() == key => index,
        _ => u32::MAX,
    }
}
