//! Bounded JSON for two JavaScript consumers with different object ordering.
use super::definitions::Invalid;
use serde_json::{Number, Value};

#[derive(Clone, Copy)]
pub enum Order {
    Canonical,
    JavaScript,
}

/// # Errors
/// Rejects values that cannot be encoded within the supplied byte limit.
pub fn stringify(value: &Value, limit: usize, order: Order) -> Result<String, Invalid> {
    let mut out = Vec::new();
    encode(&mut out, value, limit, 0, order)?;
    String::from_utf8(out).map_err(|_| Invalid)
}

// Array indices precede ordinary property names in JSON.stringify.
// Ties at u32::MAX keep insertion order, including "01" and "4294967295".
fn property(key: &str) -> u32 {
    if key.len() > 10 || key.starts_with('+') || key.len() > 1 && key.starts_with('0') {
        return u32::MAX;
    }
    key.parse().unwrap_or(u32::MAX)
}

fn encode(
    out: &mut Vec<u8>,
    value: &Value,
    limit: usize,
    depth: usize,
    order: Order,
) -> Result<(), Invalid> {
    if depth > 100 || out.len() >= limit {
        return Err(Invalid);
    }
    match value {
        Value::Array(items) => {
            out.push(b'[');
            for (index, item) in items.iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                encode(out, item, limit, depth + 1, order)?;
            }
            out.push(b']');
        }
        Value::Object(fields) => {
            if fields.len() > limit.saturating_sub(out.len()) / 4 {
                return Err(Invalid);
            }
            let mut keys: Vec<_> = fields.keys().collect();
            match order {
                Order::Canonical => {
                    keys.sort_unstable_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
                }
                Order::JavaScript => keys.sort_by_key(|key| property(key)),
            }
            out.push(b'{');
            for (index, key) in keys.into_iter().enumerate() {
                if index != 0 {
                    out.push(b',');
                }
                if key.len() > limit {
                    return Err(Invalid);
                }
                serde_json::to_writer(&mut *out, key).map_err(|_| Invalid)?;
                out.push(b':');
                encode(out, &fields[key], limit, depth + 1, order)?;
            }
            out.push(b'}');
        }
        Value::Number(n) => out.extend_from_slice(number(n)?.as_bytes()),
        Value::String(v) if v.len() > limit => return Err(Invalid),
        _ => serde_json::to_writer(&mut *out, value).map_err(|_| Invalid)?,
    }
    if out.len() > limit {
        return Err(Invalid);
    }
    Ok(())
}

// Reuse the shortest round-tripping decimal. JavaScript uses fixed
// notation from 1e-6 (inclusive) to 1e21 (exclusive).
fn number(input: &Number) -> Result<String, Invalid> {
    let value = input.as_f64().ok_or(Invalid)?;
    if value == 0.0 {
        return Ok("0".into());
    }
    let encoded = Number::from_f64(value.abs()).ok_or(Invalid)?.to_string();
    let (mantissa, exponent) = encoded.split_once('e').unwrap_or((&encoded, "0"));
    let digits = mantissa.replace('.', "");
    let start = digits.len() - digits.trim_start_matches('0').len();
    let decimal = mantissa.find('.').unwrap_or(mantissa.len());
    let places = i32::try_from(decimal).map_err(|_| Invalid)?
        - i32::try_from(start).map_err(|_| Invalid)?
        + exponent.parse::<i32>().map_err(|_| Invalid)?;
    let digits = digits.trim_matches('0');
    let sign = if value.is_sign_negative() { "-" } else { "" };
    let text = if !(-5..=21).contains(&places) {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        format!("{sign}{first}{dot}{rest}e{:+}", places - 1)
    } else if places <= 0 {
        format!(
            "{sign}0.{}{digits}",
            "0".repeat(places.unsigned_abs() as usize)
        )
    } else {
        let whole = usize::try_from(places).map_err(|_| Invalid)?;
        if whole < digits.len() {
            format!("{sign}{}.{}", &digits[..whole], &digits[whole..])
        } else {
            format!("{sign}{digits}{}", "0".repeat(whole - digits.len()))
        }
    };
    // Refuse to silently merge distinct integer values from a Rust host.
    if !input.is_f64() && text != input.to_string() {
        return Err(Invalid);
    }
    Ok(text)
}
